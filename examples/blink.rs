//! Milestone 1: blinks the ACT LED and prints on the mini UART (GPIO 14,
//! 115200 8N1), starting with how long the board took to reach Rust.

#![no_std]
#![no_main]

use core::fmt::Write;
use embedded_hal::{delay::DelayNs, digital::OutputPin};
use rpi_hal::{gpio, mini_uart::MiniUart, timer};

/// The Zero 2 W's ACT LED, which is active-low.
const ACT_LED: u8 = 29;

rpi_hal::entry!(main);

fn main() -> ! {
    let boot_us = timer::now_us();
    let mut uart = MiniUart::new(115_200);
    let mut led = gpio::Output::new(ACT_LED);
    let mut delay = timer::Delay;

    writeln!(
        uart,
        "\nrpi-hal {} blink: reached Rust {}.{:03} ms after power-on, core clock {} MHz",
        env!("CARGO_PKG_VERSION"),
        boot_us / 1000,
        boot_us % 1000,
        uart.core_clock_hz() / 1_000_000
    )
    .ok();

    let mut ticks: u32 = 0;
    loop {
        led.set_low().ok();
        delay.delay_ms(250);
        led.set_high().ok();
        delay.delay_ms(250);
        uart.poll_reset_request();
        ticks = ticks.wrapping_add(1);
        writeln!(uart, "tick {ticks}").ok();
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // Flicker the LED fast so a panic is visible without a console, and
    // stay resettable from the host.
    let mut led = gpio::Output::new(ACT_LED);
    let mut delay = timer::Delay;
    let mut uart = MiniUart::steal();
    loop {
        led.set_low().ok();
        delay.delay_ms(50);
        led.set_high().ok();
        delay.delay_ms(50);
        uart.poll_reset_request();
    }
}
