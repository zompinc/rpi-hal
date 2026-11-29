//! Checks that the embassy executor sleeps when idle: a task ticks every
//! 100 ms for 3 s, reporting how late the ticks are and how much of the time
//! the core spent asleep (`rpi_hal::embassy::idle_stats`). Ends with `PASS`
//! when it slept most of the time and the ticks were on time.

#![no_std]
#![no_main]

use core::fmt::Write;

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use rpi_hal::{mini_uart::MiniUart, timer};

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} idle_probe", env!("FIRMWARE_VERSION")).ok();
    rpi_hal::embassy::run(|spawner: Spawner| spawner.spawn(app().unwrap()));
}

#[embassy_executor::task]
async fn app() -> ! {
    let mut uart = MiniUart::steal();
    let (sleeps0, asleep0) = rpi_hal::embassy::idle_stats();
    let start_us = timer::now_us();
    let start = Instant::now();
    let mut worst_late_us = 0;
    for tick in 1..=30u64 {
        let due = start + Duration::from_millis(100 * tick);
        Timer::at(due).await;
        worst_late_us = worst_late_us.max((Instant::now() - due).as_micros());
    }
    let elapsed = timer::now_us() - start_us;
    let (sleeps, asleep) = rpi_hal::embassy::idle_stats();
    let asleep = asleep - asleep0;
    let idle_permille = asleep * 1000 / elapsed;
    writeln!(
        uart,
        "30 ticks in {} ms, worst {} us late; asleep {}.{}% of the time in {} sleeps",
        elapsed / 1000,
        worst_late_us,
        idle_permille / 10,
        idle_permille % 10,
        sleeps - sleeps0
    )
    .ok();
    if idle_permille >= 990 && worst_late_us < 1000 {
        writeln!(uart, "PASS").ok();
    } else {
        writeln!(uart, "FAIL: expected over 99% asleep and ticks within 1 ms").ok();
    }
    // Stay resettable from the host: the executor sleeps between these.
    loop {
        uart.poll_reset_request();
        Timer::after_millis(50).await;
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
