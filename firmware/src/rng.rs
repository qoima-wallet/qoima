//! Random numbers: the RP2350 TRNG feeding an HMAC-DRBG (qoima-crypto).
//! The DRBG is seeded at boot and reseeded with fresh TRNG output before
//! every request, so a weak moment of either source alone does not
//! decide the output.

use embassy_rp::peripherals::TRNG;
use embassy_rp::trng::Trng;
use qoima_crypto::drbg::{HmacDrbg, MAX_REQUEST};
use qoima_crypto::zeroize::Zeroizing;
use qoima_storage::device::Rng;

/// The device's random number generator.
pub struct DeviceRng {
    trng: Trng<'static, TRNG>,
    drbg: HmacDrbg,
}

impl DeviceRng {
    /// Seeds the DRBG with 32 bytes of entropy and a 16-byte nonce from
    /// the TRNG.
    pub fn new(mut trng: Trng<'static, TRNG>) -> Self {
        let mut seed = Zeroizing::new([0u8; 48]);
        trng.blocking_fill_bytes(&mut seed[..]);
        let drbg = HmacDrbg::new_unchecked(&seed[..32], &seed[32..], b"qoima firmware");
        DeviceRng { trng, drbg }
    }
}

impl Rng for DeviceRng {
    fn fill(&mut self, out: &mut [u8]) {
        let mut fresh = Zeroizing::new([0u8; 32]);
        self.trng.blocking_fill_bytes(&mut fresh[..]);
        self.drbg.reseed_unchecked(&fresh[..], b"");
        for chunk in out.chunks_mut(MAX_REQUEST) {
            // Cannot fail: each chunk is within MAX_REQUEST and the
            // reseed above resets the counter.
            if self.drbg.generate(chunk, b"").is_err() {
                panic!("drbg");
            }
        }
    }
}
