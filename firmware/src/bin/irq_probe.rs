//! Checks `rpi_hal::irq`: system timer channel 1 interrupts every 10 ms for
//! a second (expect about 100), then a deliberate read of unmapped memory,
//! which the exception vectors should report on the console instead of
//! hanging. Ends with the exception report; `FAIL` if the count is off.

#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use rpi_hal::irq::{self, Interrupt};
use rpi_hal::{mini_uart::MiniUart, timer};

const PERIOD_US: u64 = 10_000;

static COUNT: AtomicU32 = AtomicU32::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);
/// The latest an interrupt ran after its alarm, in microseconds.
static WORST_LATENCY: AtomicU64 = AtomicU64::new(0);

rpi_hal::entry!(main);

fn on_alarm() {
    let due = NEXT.load(Ordering::Relaxed);
    let late = timer::now_us().saturating_sub(due);
    WORST_LATENCY.fetch_max(late, Ordering::Relaxed);
    timer::clear_alarm();
    COUNT.fetch_add(1, Ordering::Relaxed);
    let next = due + PERIOD_US;
    NEXT.store(next, Ordering::Relaxed);
    timer::set_alarm(next);
}

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} irq_probe", env!("FIRMWARE_VERSION")).ok();

    irq::init();
    irq::set_handler(Interrupt::SystemTimer1, on_alarm);
    let start = timer::now_us();
    NEXT.store(start + PERIOD_US, Ordering::Relaxed);
    timer::clear_alarm();
    timer::set_alarm(start + PERIOD_US);
    irq::enable(Interrupt::SystemTimer1);

    while timer::now_us() - start < 1_000_005 {
        core::hint::spin_loop();
    }
    irq::disable(Interrupt::SystemTimer1);
    let count = COUNT.load(Ordering::Relaxed);
    writeln!(
        uart,
        "{count} timer interrupts in 1 s, worst latency {} us",
        WORST_LATENCY.load(Ordering::Relaxed)
    )
    .ok();
    if !(99..=101).contains(&count) {
        writeln!(uart, "FAIL: expected 100").ok();
    }

    writeln!(uart, "reading unmapped memory; expect an exception report").ok();
    // SAFETY: deliberately faults, to show the exception vector report.
    #[allow(unsafe_code)]
    let value = unsafe { core::ptr::read_volatile(0x0000_8000_0000_0000 as *const u32) };
    writeln!(uart, "FAIL: no exception (read {value:#x})").ok();
    loop {
        uart.poll_reset_request();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = MiniUart::steal();
    writeln!(uart, "PANIC: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
