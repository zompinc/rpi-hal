//! The chip's hardware random number generator (`RNG200`), started as Linux's
//! `bcm2835-rng` driver does.

use crate::{PERIPHERAL_BASE, mmio};

const BASE: usize = PERIPHERAL_BASE + 0x10_4000;
const CTRL: usize = BASE;
const STATUS: usize = BASE + 0x04;
const DATA: usize = BASE + 0x08;
const INT_MASK: usize = BASE + 0x10;

const CTRL_ENABLE: u32 = 1;
/// Discard the first numbers the generator makes after it is enabled.
const WARMUP_COUNT: u32 = 0x4_0000;
const INT_OFF: u32 = 1;

/// The hardware random number generator.
#[derive(Debug)]
pub struct Rng(());

impl Rng {
    /// Starts the generator, if the firmware has not already.
    #[must_use]
    pub fn new() -> Self {
        if mmio::read(CTRL) & CTRL_ENABLE == 0 {
            mmio::write(STATUS, WARMUP_COUNT);
            mmio::write(INT_MASK, mmio::read(INT_MASK) | INT_OFF);
            mmio::write(CTRL, CTRL_ENABLE);
        }
        Self(())
    }

    /// A random 32-bit word, waiting for the generator to make one.
    pub fn next_u32(&mut self) -> u32 {
        // The top byte of STATUS counts the words ready in the FIFO.
        while mmio::read(STATUS) >> 24 == 0 {
            core::hint::spin_loop();
        }
        mmio::read(DATA)
    }

    /// A random 64-bit word.
    pub fn next_u64(&mut self) -> u64 {
        u64::from(self.next_u32()) << 32 | u64::from(self.next_u32())
    }

    /// Fills `dest` with random bytes.
    pub fn fill_bytes(&mut self, dest: &mut [u8]) {
        for chunk in dest.chunks_mut(4) {
            let word = self.next_u32().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
}

impl Default for Rng {
    fn default() -> Self {
        Self::new()
    }
}
