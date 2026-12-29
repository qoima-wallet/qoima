//! RAM budget of the RP2350 build.
//!
//! The firmware uses SRAM0 to SRAM7 (512 KiB, `memory.x`). From the top:
//!
//! | Region | Size | Notes |
//! |---|---|---|
//! | stack | 32 KiB | `memory.x`; MSPLIM faults on overflow |
//! | heap | 416 KiB | `.uninit`, so boot does not clear it |
//! | other statics | the rest | measured by the CI size report |
//!
//! The largest single allocation is the Argon2id work area at unlock
//! (`Settings::DEVICE`, 256 KiB). Next to it on the heap live the display
//! band (15 KiB, allocated once at boot), the flash store's copy of the
//! vault directory and the flow's state; with a full vault (64 KiB of
//! records) that is under 100 KiB. The boot self-test allocates the work
//! area once with the band already in place, so a layout change that
//! breaks unlock shows up at boot, not at the first PIN.

use qoima_storage::device::Settings;

/// Stack size; must equal `_stack_size` in `memory.x`.
pub const STACK_SIZE: usize = 32 * 1024;

/// Heap size.
pub const HEAP_SIZE: usize = 416 * 1024;

/// Bytes of Argon2id memory at unlock.
pub const ARGON2_BYTES: usize = Settings::DEVICE.kdf.m_cost as usize * 1024;

/// Heap left for everything else while Argon2id runs.
pub const ARGON2_SPARE: usize = HEAP_SIZE - ARGON2_BYTES;

/// The display band (`qoima_ui::strip`).
pub const BAND_BYTES: usize = qoima_ui::strip::STRIP_BYTES;

/// Largest vault image the flash store holds in RAM while it rewrites
/// the vault, plus the decoded records: two copies at most.
pub const VAULT_RAM: usize = 2 * 64 * 1024;

const _: () = assert!(ARGON2_SPARE >= 128 * 1024, "Argon2id work area leaves too little heap");
const _: () = assert!(ARGON2_SPARE >= BAND_BYTES + VAULT_RAM, "Argon2id, the band and a full vault must fit together");
const _: () = assert!(STACK_SIZE + HEAP_SIZE <= 480 * 1024, "keep 32 KiB of RAM for the other statics");

/// Pattern written over the unused stack at boot.
const PAINT: u32 = 0x5157_4b53;

unsafe extern "C" {
    static _stack_limit: u8;
    static _stack_start: u8;
}

fn limit() -> usize {
    (&raw const _stack_limit) as usize
}

fn top() -> usize {
    (&raw const _stack_start) as usize
}

/// Sets MSPLIM to the bottom of the stack region and paints the unused
/// stack below the current frame, for [`stack_high_water`].
pub fn guard_and_paint_stack() {
    let bottom = limit();
    // SAFETY: MSPLIM only limits how far the main stack may grow; the
    // value is the bottom of the region `memory.x` reserves for it.
    unsafe { cortex_m::register::msplim::write(bottom as u32) };
    let sp = cortex_m::register::msp::read() as usize;
    // Leave 256 bytes below the current stack pointer alone: this
    // function's own frame and anything it calls live there.
    let end = sp.saturating_sub(256) & !3;
    let mut p = bottom;
    while p < end {
        // SAFETY: [bottom, end) is inside the stack region, below the
        // live part of the stack; no Rust object lives there yet.
        unsafe { (p as *mut u32).write_volatile(PAINT) };
        p += 4;
    }
}

/// Zeroes the stack below the current frame (leaving 256 bytes for the
/// caller), for the panic handler.
pub fn zero_unused_stack() {
    let sp = cortex_m::register::msp::read() as usize;
    let end = sp.saturating_sub(256) & !3;
    let mut p = limit();
    while p < end {
        // SAFETY: below the live part of the stack; nothing runs after
        // the panic handler that calls this.
        unsafe { (p as *mut u32).write_volatile(0) };
        p += 4;
    }
}

/// Deepest stack use since boot, in bytes: the distance from the top of
/// the stack to the lowest word that no longer holds the paint.
pub fn stack_high_water() -> usize {
    let mut p = limit();
    while p < top() {
        // SAFETY: reads a word inside the stack region.
        if unsafe { (p as *const u32).read_volatile() } != PAINT {
            break;
        }
        p += 4;
    }
    top() - p
}
