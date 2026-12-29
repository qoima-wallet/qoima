//! The device secret and a monotonic counter in one-time programmable
//! (OTP) memory: interfaces and a simulation. Nothing here programs real
//! OTP; the design and what is still missing are in `docs/otp.md`.
//!
//! OTP bits start at 0 and can only be set to 1, once. That makes OTP a
//! good home for two things flash cannot protect:
//!
//! * the device secret, written once at setup and then locked against
//!   reads from anything but secure code ([`DeviceSecret`]);
//! * a counter that cannot be rolled back by rewriting flash
//!   ([`MonotonicCounter`]). [`Thermometer`] builds one from OTP rows:
//!   every increment sets one more bit, and the value is the number of
//!   bits set.

use qoima_crypto::zeroize::Zeroizing;

/// An OTP operation failed. Carries no data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtpError;

/// Where the device secret comes from.
pub trait DeviceSecret {
    /// The 32-byte secret, or `None` if the device was never provisioned.
    fn device_secret(&mut self) -> Result<Option<Zeroizing<[u8; 32]>>, OtpError>;
}

/// A counter that only goes up and survives power loss and flash
/// rewrites.
pub trait MonotonicCounter {
    /// The current value.
    fn value(&mut self) -> Result<u32, OtpError>;
    /// Adds one. When this returns `Ok`, the new value is durable.
    fn increment(&mut self) -> Result<u32, OtpError>;
    /// Increments left before the counter is used up.
    fn remaining(&mut self) -> Result<u32, OtpError>;
}

/// Raw OTP rows of 24 bits, as the RP2350 exposes them.
pub trait OtpRows {
    /// Number of rows available to the user of this trait.
    fn rows(&self) -> u32;
    /// Reads a row (24 bits in the low bits of the result).
    fn read_row(&mut self, row: u32) -> Result<u32, OtpError>;
    /// Sets the bits of `bits` in a row. Bits already set stay set; bits
    /// cannot be cleared.
    fn program_row(&mut self, row: u32, bits: u32) -> Result<(), OtpError>;
}

/// Bits in one OTP row.
pub const ROW_BITS: u32 = 24;
const ROW_MASK: u32 = (1 << ROW_BITS) - 1;

/// A [`MonotonicCounter`] over OTP rows: the value is the number of bits
/// set. Increment sets the lowest clear bit of the first row that is not
/// full. Since bits can only be set, the value cannot go down, whatever
/// happens to flash; a torn program operation can only leave a bit set
/// or clear, so after a power cut the value is the old one or one more.
pub struct Thermometer<R: OtpRows> {
    rows: R,
}

impl<R: OtpRows> Thermometer<R> {
    /// A counter over all rows of `rows`.
    pub fn new(rows: R) -> Thermometer<R> {
        Thermometer { rows }
    }

    /// Gives the rows back.
    pub fn into_rows(self) -> R {
        self.rows
    }
}

impl<R: OtpRows> MonotonicCounter for Thermometer<R> {
    fn value(&mut self) -> Result<u32, OtpError> {
        let mut n = 0;
        for r in 0..self.rows.rows() {
            n += (self.rows.read_row(r)? & ROW_MASK).count_ones();
        }
        Ok(n)
    }

    fn increment(&mut self) -> Result<u32, OtpError> {
        let before = self.value()?;
        for r in 0..self.rows.rows() {
            let v = self.rows.read_row(r)? & ROW_MASK;
            if v != ROW_MASK {
                let bit = (!v & ROW_MASK).trailing_zeros();
                self.rows.program_row(r, 1 << bit)?;
                let after = self.value()?;
                return if after > before { Ok(after) } else { Err(OtpError) };
            }
        }
        Err(OtpError)
    }

    fn remaining(&mut self) -> Result<u32, OtpError> {
        Ok(self.rows.rows() * ROW_BITS - self.value()?)
    }
}

/// OTP rows in memory, for tests. [`SimOtp::fail_after`] makes the
/// n-th program operation fail, after setting the bit or not.
#[derive(Clone, Debug)]
pub struct SimOtp {
    rows: alloc::vec::Vec<u32>,
    programs: u32,
    fail: Option<(u32, bool)>,
}

impl SimOtp {
    /// `rows` rows, all bits clear.
    pub fn new(rows: u32) -> SimOtp {
        SimOtp { rows: alloc::vec![0; rows as usize], programs: 0, fail: None }
    }

    /// The `n`-th program operation from now fails; with `applied` the
    /// bits are set anyway (power lost after the write).
    pub fn fail_after(&mut self, n: u32, applied: bool) {
        self.fail = Some((self.programs + n, applied));
    }
}

impl OtpRows for SimOtp {
    fn rows(&self) -> u32 {
        self.rows.len() as u32
    }

    fn read_row(&mut self, row: u32) -> Result<u32, OtpError> {
        self.rows.get(row as usize).copied().ok_or(OtpError)
    }

    fn program_row(&mut self, row: u32, bits: u32) -> Result<(), OtpError> {
        let n = self.programs;
        self.programs += 1;
        let cell = self.rows.get_mut(row as usize).ok_or(OtpError)?;
        match self.fail {
            Some((at, applied)) if at == n => {
                if applied {
                    *cell |= bits & ROW_MASK;
                }
                Err(OtpError)
            }
            _ => {
                *cell |= bits & ROW_MASK;
                Ok(())
            }
        }
    }
}
