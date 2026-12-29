//! qoima firmware for the RP2350: a Raspberry Pi Pico 2 with the Pimoroni
//! Pico Display Pack 2.0 and a microSD breakout on SPI1.
//!
//! Boot: stack guard, heap, clocks, display, self-tests, random number
//! generator, flash store and device secret, then the device flow of
//! `qoima-ui` with the buttons and the card. The RAM layout is in
//! `budget.rs`, the wiring and first-boot checks in `docs/bring-up.md`.
//!
//! | Function | Pins |
//! |---|---|
//! | display, SPI0 SCK and MOSI | GP18, GP19 |
//! | display CS, DC, backlight | GP17, GP16, GP20 |
//! | buttons A, B, X, Y (to ground) | GP12, GP13, GP14, GP15 |
//! | RGB LED red, green, blue (low is on) | GP6, GP7, GP8 |
//! | microSD, SPI1 SCK, MOSI, MISO | GP26, GP27, GP28 |
//! | microSD CS | GP22 |

#![no_std]
#![no_main]
// The boot block and the heap need `link_section` and a `static mut`,
// and the stack guard writes MSPLIM, which Rust counts as unsafe code.
#![allow(unsafe_code)]

extern crate alloc;

mod budget;
mod checks;
mod display;
mod flash;
mod rng;
mod sd;

use alloc::vec;
use cortex_m_rt::entry;
use display::Display;
use embassy_rp::block::ImageDef;
use embassy_rp::gpio::{Input, Level, Output, Pull};
use embassy_rp::peripherals::TRNG;
use embassy_rp::spi::{self, Spi};
use embassy_rp::trng::{self, Trng};
use embassy_rp::{bind_interrupts, flash::Blocking};
use embassy_time::Instant;
use embedded_alloc::LlffHeap as Heap;
use qoima_sd::FatCard;
use qoima_storage::device::Device;
use qoima_storage::flash::{FlashStore, Health, Layout, SecretError, development_secret};
use qoima_ui::boot::{self, BootInfo, StoreState};
use qoima_ui::strip::{self, STRIP_PIXELS};
use qoima_ui::view::View;
use qoima_ui::{App, Config};

/// Tells the boot ROM this is a secure Arm executable.
#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

#[global_allocator]
static HEAP: Heap = Heap::empty();

#[unsafe(link_section = ".uninit.heap")]
static mut HEAP_MEM: [core::mem::MaybeUninit<u8>; budget::HEAP_SIZE] =
    [core::mem::MaybeUninit::uninit(); budget::HEAP_SIZE];

/// On a panic: zero the heap and the unused stack, where keys and
/// decrypted entries may be, light the red LED and stop.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    cortex_m::interrupt::disable();
    let heap = (&raw mut HEAP_MEM).cast::<u8>();
    for i in 0..budget::HEAP_SIZE {
        // SAFETY: inside the heap buffer; nothing runs after this.
        unsafe { heap.add(i).write_volatile(0) };
    }
    budget::zero_unused_stack();
    // SIO GPIO_OUT_CLR (0xd000_0020 on the RP2350): drive GP6, the red
    // LED, low. The pin was set up as an output at boot.
    // SAFETY: a write-only set/clear register; only bit 6 changes.
    unsafe { (0xd000_0020 as *mut u32).write_volatile(1 << 6) };
    loop {
        cortex_m::asm::wfi();
    }
}

bind_interrupts!(struct Irqs {
    TRNG_IRQ => trng::InterruptHandler<TRNG>;
});

/// System clock after `embassy_rp::init`: 150 MHz.
pub const CYCLES_PER_MS: u32 = 150_000;

/// How often the buttons are sampled and the flow is stepped.
const TICK_MS: u64 = 5;

/// How long the boot summary stays on screen.
const SUMMARY_MS: u64 = 1500;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn millis() -> u64 {
    Instant::now().as_millis()
}

fn draw(display: &mut Display, buf: &mut [u16], view: &View) {
    // A failed SPI write only spoils the picture; the next redraw tries
    // again.
    let _ = strip::render(view, buf, |top, band| display.band(top, band));
}

/// Shows `view`, lights the red LED and stops. Nothing runs after this.
fn halt(display: &mut Display, buf: &mut [u16], red: &mut Output<'_>, view: &View) -> ! {
    draw(display, buf, view);
    red.set_low();
    loop {
        cortex_m::asm::wfi();
    }
}

fn store_state(health: [Health; 3]) -> StoreState {
    if health.contains(&Health::Unreadable) {
        StoreState::Damaged
    } else if health.iter().all(|h| *h == Health::Blank) {
        StoreState::Empty
    } else {
        StoreState::Ok
    }
}

#[entry]
fn main() -> ! {
    budget::guard_and_paint_stack();
    // SAFETY: called once, before any allocation; the buffer is used by
    // nothing else (the panic handler only zeroes it at the very end).
    unsafe { HEAP.init(&raw mut HEAP_MEM as usize, budget::HEAP_SIZE) }
    let p = embassy_rp::init(Default::default());

    // The pack's RGB LED, off.
    let mut red = Output::new(p.PIN_6, Level::High);
    let _green = Output::new(p.PIN_7, Level::High);
    let _blue = Output::new(p.PIN_8, Level::High);

    let mut cfg = spi::Config::default();
    cfg.frequency = display::SPI_HZ;
    let bus = Spi::new_blocking_txonly(p.SPI0, p.PIN_18, p.PIN_19, cfg);
    let mut display = Display::new(
        bus,
        Output::new(p.PIN_17, Level::High),
        Output::new(p.PIN_16, Level::Low),
        Output::new(p.PIN_20, Level::Low),
    );
    let _ = display.init();
    let mut buf = vec![0u16; STRIP_PIXELS];
    draw(&mut display, &mut buf, &boot::starting(VERSION));

    if let Err(what) = checks::run() {
        let line = alloc::format!("Failed: {what}");
        halt(&mut display, &mut buf, &mut red, &boot::halted("Self-test failed", &[&line]));
    }
    let stack_bytes = budget::stack_high_water();

    let mut rng = rng::DeviceRng::new(Trng::new(p.TRNG, Irqs, trng::Config::default()));

    let rom = embassy_rp::flash::Flash::<_, Blocking, { flash::FLASH_SIZE }>::new_blocking(p.FLASH);
    let mut store = match FlashStore::open(flash::RpFlash::new(rom), &Layout::standard(0)) {
        Ok(s) => s,
        Err(_) => {
            halt(&mut display, &mut buf, &mut red, &boot::halted("Flash error", &["The flash store cannot be read."]))
        }
    };
    let state = store_state(store.health());
    let (secret, secret_created) = match development_secret(&mut store, &mut rng) {
        Ok(s) => s,
        Err(SecretError::Missing) => halt(
            &mut display,
            &mut buf,
            &mut red,
            &boot::halted(
                "Device secret missing",
                &[
                    "There is a vault but no device",
                    "secret in flash, so the vault",
                    "cannot be opened. See",
                    "docs/bring-up.md.",
                ],
            ),
        ),
        Err(_) => halt(
            &mut display,
            &mut buf,
            &mut red,
            &boot::halted("Flash error", &["The device secret cannot be", "read or written."]),
        ),
    };

    let mut sd_cfg = spi::Config::default();
    sd_cfg.frequency = sd::INIT_HZ;
    let sd_bus = Spi::new_blocking(p.SPI1, p.PIN_26, p.PIN_27, p.PIN_28, sd_cfg);
    let card = FatCard::new(sd::SdBlocks::new(sd::SdSpi::new(sd_bus, Output::new(p.PIN_22, Level::High))));

    let keys = [
        Input::new(p.PIN_12, Pull::Up),
        Input::new(p.PIN_13, Pull::Up),
        Input::new(p.PIN_14, Pull::Up),
        Input::new(p.PIN_15, Pull::Up),
    ];

    let info = BootInfo { version: VERSION, stack_bytes, stack_size: budget::STACK_SIZE, store: state, secret_created };
    draw(&mut display, &mut buf, &boot::summary(&info));
    let shown = millis();
    while millis() - shown < SUMMARY_MS {}

    let mut app = App::new(Device::new(store), card, rng, secret, Config::device(), millis() as u32);
    let mut next = millis();
    loop {
        // Pressed buttons pull their pin to ground.
        let raw = keys.each_ref().map(|k| k.is_low());
        app.step(millis() as u32, raw);
        if app.take_redraw() {
            draw(&mut display, &mut buf, &app.view());
        }
        next += TICK_MS;
        let now = millis();
        if now > next + 100 {
            // After a slow job (Argon2id, signing, the card) start afresh
            // instead of running the missed ticks back to back.
            next = now;
        }
        while millis() < next {}
    }
}
