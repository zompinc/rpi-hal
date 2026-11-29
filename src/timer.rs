//! The 1 MHz system timer, as a clock and an `embedded-hal` delay.

use crate::{PERIPHERAL_BASE, mmio};

const BASE: usize = PERIPHERAL_BASE + 0x3000;
const CS: usize = BASE;
const CLO: usize = BASE + 0x04;
const CHI: usize = BASE + 0x08;
const C1: usize = BASE + 0x10;
/// `CS.M1`: compare channel 1 matched. Writing it 1 clears it.
const CS_M1: u32 = 1 << 1;
/// The soonest an alarm can be set for, so the counter doesn't pass the
/// compare value while it is being written.
const MIN_LEAD_US: u64 = 2;
/// The furthest an alarm can be set for: the compare register holds the
/// counter's low 32 bits, so it must not wrap past the target.
const MAX_LEAD_US: u64 = 1 << 31;

/// Arms compare channel 1 (`irq::Interrupt::SystemTimer1`) to match at
/// `at_us`, or as soon as it can if that is past. An alarm further than
/// 35 minutes away fires early; check the time when it does.
pub fn set_alarm(at_us: u64) {
    let now = now_us();
    let at = at_us.clamp(now + MIN_LEAD_US, now + MAX_LEAD_US);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the compare register is the low 32 bits"
    )]
    mmio::write(C1, at as u32);
    // If the counter passed the target while it was written, the match was
    // missed: try again a little later.
    if now_us() >= at && mmio::read(CS) & CS_M1 == 0 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the compare register is the low 32 bits"
        )]
        mmio::write(C1, (now_us() + MIN_LEAD_US) as u32);
    }
}

/// Clears compare channel 1's match, which also clears its interrupt.
pub fn clear_alarm() {
    mmio::write(CS, CS_M1);
}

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
