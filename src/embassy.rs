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
//! The executor sleeps when it has nothing to do: it polls ready tasks,
//! wakes the timers that have expired, and if nothing woke meanwhile, arms
//! system timer channel 1 for the next timer and waits for an interrupt
//! (`wfi`). Any interrupt wakes it: the timer's, or a driver's whose handler
//! wakes a task. A task that wakes itself (polls) keeps it awake.

use crate::{irq, timer};
use core::{
    arch::asm,
    cell::RefCell,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    task::Waker,
};
use critical_section::Mutex;
use embassy_executor::{Spawner, raw};
use embassy_time_queue_utils::Queue;

/// Set when a task is woken, from a task or an interrupt handler; cleared
/// before each poll.
static PENDED: AtomicBool = AtomicBool::new(false);

struct WfiPender;

embassy_executor::pender_impl!(WfiPender);

impl embassy_executor::pender::Pender for WfiPender {
    fn pend(_context: *mut ()) {
        // An interrupt handler that pends has already ended `wfi`; a task
        // that pends runs before the loop sleeps, which sees the flag.
        PENDED.store(true, Ordering::Release);
    }
}

/// Times the executor went to sleep, and the microseconds it spent asleep.
static SLEEPS: AtomicU32 = AtomicU32::new(0);
static ASLEEP_US: AtomicU64 = AtomicU64::new(0);

/// How many times the executor has slept, and for how many microseconds in
/// all: idle time, as a share of [`timer::now_us`] elapsed.
#[must_use]
pub fn idle_stats() -> (u32, u64) {
    (
        SLEEPS.load(Ordering::Relaxed),
        ASLEEP_US.load(Ordering::Relaxed),
    )
}

/// Runs the embassy executor on this core. `init` spawns the first tasks.
/// Sets up interrupts ([`irq::init`]) and takes system timer channel 1.
#[allow(unsafe_code)]
pub fn run(init: impl FnOnce(Spawner)) -> ! {
    static mut EXECUTOR: Option<raw::Executor> = None;
    let slot = &raw mut EXECUTOR;
    // SAFETY: `run` never returns, so it is entered once and the executor
    // lives as long as the program; nothing else names `EXECUTOR`.
    let slot = unsafe { &mut *slot };
    let executor = slot.insert(raw::Executor::new(core::ptr::null_mut()));

    irq::init();
    irq::set_handler(irq::Interrupt::SystemTimer1, timer::clear_alarm);
    timer::clear_alarm();
    irq::enable(irq::Interrupt::SystemTimer1);

    init(executor.spawner());
    loop {
        PENDED.store(false, Ordering::Release);
        // SAFETY: polled from this one place, never reentrantly.
        unsafe { executor.poll() };
        let next = DRIVER.wake_expired();

        // Sleep unless something woke: with interrupts masked, so a wake
        // between the check and `wfi` still ends it (`wfi` returns for a
        // pending interrupt even while masked), then unmasked to run the
        // handler.
        // SAFETY: masks and unmasks IRQs on this core only.
        unsafe { asm!("msr daifset, #2", options(nostack, preserves_flags)) };
        if !PENDED.load(Ordering::Acquire) {
            if next != u64::MAX {
                timer::set_alarm(next);
            }
            let start = timer::now_us();
            // SAFETY: waits for an interrupt; changes no state.
            unsafe { asm!("wfi", options(nostack, preserves_flags)) };
            SLEEPS.fetch_add(1, Ordering::Relaxed);
            ASLEEP_US.fetch_add(timer::now_us() - start, Ordering::Relaxed);
        }
        // SAFETY: as above.
        unsafe { asm!("msr daifclr, #2", options(nostack, preserves_flags)) };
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
    /// Wakes the timers that have expired, and returns when the next one is
    /// due (`u64::MAX`: none).
    fn wake_expired(&self) -> u64 {
        critical_section::with(|cs| {
            let next = self
                .queue
                .borrow_ref_mut(cs)
                .next_expiration(timer::now_us());
            NEXT_DUE.store(next, Ordering::Relaxed);
            next
        })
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
