//! Prints what the firmware says about this boot: its reboot flags (bit 0
//! is tryboot), the command line it read, and the watchdog's reset status.
//! Built with `TRYBOOT=readback`, it sets the tryboot flag, reads it back
//! and clears it again. Built with `TRYBOOT=reset`, it resets without the
//! flag, to see that a tryboot lasts one boot. Built with `TRYBOOT=1`, it
//! sets the tryboot flag and resets, to see what the firmware boots next.
//! It also prints GPIO 26's function: `sd_probe`'s `tryboot.txt` makes it an
//! output, as a marker of a tryboot boot. Ends with `PASS` or `FAIL: <why>`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rpi_hal::mini_uart::MiniUart;
use rpi_hal::{PERIPHERAL_BASE, mailbox, watchdog};

const PM_RSTS: usize = PERIPHERAL_BASE + 0x10_0020;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} boot_probe", env!("FIRMWARE_VERSION")).ok();
    match probe(&mut uart) {
        Ok(()) => writeln!(uart, "PASS").ok(),
        Err(why) => writeln!(uart, "FAIL: {why}").ok(),
    };
    loop {
        uart.poll_reset_request();
    }
}

fn probe(uart: &mut MiniUart) -> Result<(), &'static str> {
    match mailbox::reboot_flags() {
        Ok(flags) => writeln!(uart, "reboot flags: {flags:#x}").ok(),
        Err(_) => writeln!(uart, "reboot flags: no answer").ok(),
    };
    let mut cmdline = [0u8; 256];
    match mailbox::command_line(&mut cmdline) {
        Ok(n) => writeln!(
            uart,
            "command line: {:?}",
            core::str::from_utf8(&cmdline[..n]).unwrap_or("(not UTF-8)")
        )
        .ok(),
        Err(_) => writeln!(uart, "command line: no answer").ok(),
    };
    // SAFETY: an aligned read of the power manager's reset status register.
    #[allow(unsafe_code)]
    let rsts = unsafe { core::ptr::read_volatile(PM_RSTS as *const u32) };
    writeln!(uart, "PM_RSTS: {rsts:#010x}").ok();
    writeln!(uart, "GPIO 26: {:?}", rpi_hal::gpio::function(26)).ok();
    if option_env!("TRYBOOT") == Some("reset") {
        writeln!(uart, "resetting without the tryboot flag").ok();
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        watchdog::reset();
    } else if option_env!("TRYBOOT") == Some("readback") {
        mailbox::set_reboot_flags(1).map_err(|_| "set reboot flags failed")?;
        let set = mailbox::reboot_flags().map_err(|_| "reboot flags read back failed")?;
        mailbox::set_reboot_flags(0).map_err(|_| "clear reboot flags failed")?;
        let cleared = mailbox::reboot_flags().map_err(|_| "reboot flags read back failed")?;
        writeln!(
            uart,
            "tryboot flag: set reads {set:#x}, cleared reads {cleared:#x}"
        )
        .ok();
    } else if option_env!("TRYBOOT").is_some() {
        mailbox::set_reboot_flags(1).map_err(|_| "set reboot flags failed")?;
        let flags = mailbox::reboot_flags().map_err(|_| "reboot flags read back failed")?;
        writeln!(uart, "tryboot flag set (reads back {flags:#x}); resetting").ok();
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        watchdog::reset();
    }
    Ok(())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = MiniUart::steal();
    writeln!(uart, "PANIC: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
