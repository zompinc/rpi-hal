//! Brings up the Bluetooth controller in the WiFi chip (see `common/bt.rs`)
//! and ends with `PASS` or `FAIL: <step>` on the console.
//!
//! The patch comes from scripts/fetch-bt-firmware.sh.

#![no_std]
#![no_main]

use core::fmt::Write;
use rpi_hal::mini_uart::MiniUart;

#[path = "common/bt.rs"]
mod bt;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} bt_probe", env!("FIRMWARE_VERSION")).ok();
    match bt::bring_up(&mut uart) {
        Ok(_) => writeln!(uart, "PASS").ok(),
        Err(step) => writeln!(uart, "FAIL: {step}").ok(),
    };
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
