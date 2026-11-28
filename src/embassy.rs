//! Running embassy on the Pi: a critical section, a time driver on the
//! system timer, and an executor that polls both.
//!
//! ```ignore
//! rpi_hal::entry!(main);
//!
//! fn main() -> ! {
//!     rpi_hal::embassy::run(|spawner| spawner.spawn(app().unwrap()))
//! }
//!
//! #[embassy_executor::task]
//! async fn app() {
//!     embassy_time::Timer::after_millis(500).await;
//! }
//! ```
//!
//! There is one core and no interrupts yet, so the executor spins: it polls
//! ready tasks, then wakes the timers that have expired, forever.

use crate::timer;
use core::{
    arch::asm,
    cell::RefCell,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
    task::Waker,
};
use critical_section::Mutex;
use embassy_executor::{Spawner, raw};
use embassy_time_queue_utils::Queue;

struct SpinPender;

embassy_executor::pender_impl!(SpinPender);

impl embassy_executor::pender::Pender for SpinPender {
    fn pend(_context: *mut ()) {
        // The executor loop never sleeps, so there is nothing to wake.
    }
}

/// Runs the embassy executor on this core. `init` spawns the first tasks.
#[allow(unsafe_code)]
pub fn run(init: impl FnOnce(Spawner)) -> ! {
    static mut EXECUTOR: Option<raw::Executor> = None;
    let slot = &raw mut EXECUTOR;
    // SAFETY: `run` never returns, so it is entered once and the executor
    // lives as long as the program; nothing else names `EXECUTOR`.
    let slot = unsafe { &mut *slot };
    let executor = slot.insert(raw::Executor::new(core::ptr::null_mut()));
    init(executor.spawner());
    loop {
        // SAFETY: polled from this one place, never reentrantly.
        unsafe { executor.poll() };
        DRIVER.wake_expired();
    }
}

struct TimeDriver {
    queue: Mutex<RefCell<Queue>>,
}

/// Wakes scheduled through the time driver, for diagnostics.
static SCHEDULED: AtomicU32 = AtomicU32::new(0);
/// When the next timer is due, in microseconds since boot (`u64::MAX`: none).
static NEXT_DUE: AtomicU64 = AtomicU64::new(u64::MAX);

/// How many timer wakes have been scheduled, and when the next one is due
/// (microseconds since boot, `u64::MAX` for none), for diagnosing stalls.
#[must_use]
pub fn timer_stats() -> (u32, u64) {
    (
        SCHEDULED.load(Ordering::Relaxed),
        NEXT_DUE.load(Ordering::Relaxed),
    )
}

impl TimeDriver {
    fn wake_expired(&self) {
        critical_section::with(|cs| {
            let next = self
                .queue
                .borrow_ref_mut(cs)
                .next_expiration(timer::now_us());
            NEXT_DUE.store(next, Ordering::Relaxed);
        });
    }
}

impl embassy_time_driver::Driver for TimeDriver {
    fn now(&self) -> u64 {
        timer::now_us()
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        SCHEDULED.fetch_add(1, Ordering::Relaxed);
        critical_section::with(|cs| {
            self.queue.borrow_ref_mut(cs).schedule_wake(at, waker);
        });
    }
}

embassy_time_driver::time_driver_impl!(static DRIVER: TimeDriver = TimeDriver {
    queue: Mutex::new(RefCell::new(Queue::new())),
});

struct DaifCriticalSection;
critical_section::set_impl!(DaifCriticalSection);

// SAFETY: masking IRQ and FIQ makes the section exclusive on this single
// core, and release restores exactly the state acquire saved.
#[allow(unsafe_code)]
unsafe impl critical_section::Impl for DaifCriticalSection {
    unsafe fn acquire() -> critical_section::RawRestoreState {
        let daif: u64;
        // SAFETY: reads and masks the interrupt flags only.
        unsafe {
            asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif, options(nostack, preserves_flags));
        }
        daif
    }

    unsafe fn release(daif: critical_section::RawRestoreState) {
        // SAFETY: restores the flags `acquire` read.
        unsafe { asm!("msr daif, {}", in(reg) daif, options(nostack, preserves_flags)) };
    }
}
