//! The 1 MHz system timer, as a clock and an `embedded-hal` delay.

use crate::{PERIPHERAL_BASE, mmio};

const BASE: usize = PERIPHERAL_BASE + 0x3000;
const CLO: usize = BASE + 0x04;
const CHI: usize = BASE + 0x08;

/// Microseconds since the system timer started (at power-on, before the GPU
/// firmware runs), so it also measures how long booting took.
#[must_use]
pub fn now_us() -> u64 {
    loop {
        let hi = mmio::read(CHI);
        let lo = mmio::read(CLO);
        if mmio::read(CHI) == hi {
            return u64::from(hi) << 32 | u64::from(lo);
        }
    }
}

/// A busy-wait delay on the system timer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Delay;

impl embedded_hal::delay::DelayNs for Delay {
    fn delay_ns(&mut self, ns: u32) {
        self.delay_us(ns.div_ceil(1000));
    }

    fn delay_us(&mut self, us: u32) {
        let start = now_us();
        while now_us() - start < u64::from(us) {
            core::hint::spin_loop();
        }
    }
}

impl embedded_hal_async::delay::DelayNs for Delay {
    /// Busy-waits: nothing else runs on this core during the delay.
    async fn delay_ns(&mut self, ns: u32) {
        embedded_hal::delay::DelayNs::delay_ns(self, ns);
    }

    async fn delay_us(&mut self, us: u32) {
        embedded_hal::delay::DelayNs::delay_us(self, us);
    }
}
