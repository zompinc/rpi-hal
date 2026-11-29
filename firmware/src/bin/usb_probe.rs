//! Powers the USB controller (a Synopsys DWC2 at `0x3F98_0000`) on and
//! prints what its identity and hardware-configuration registers say, to
//! choose the settings embassy's `embassy-usb-synopsys-otg` driver needs:
//! the core version, PHY type, FIFO depth and endpoint counts. Works with
//! nothing plugged into the USB port. Ends with `PASS` or `FAIL: <why>`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rpi_hal::{PERIPHERAL_BASE, mailbox, mini_uart::MiniUart};

const USB: usize = PERIPHERAL_BASE + 0x98_0000;
const GOTGCTL: usize = 0x000;
const GUSBCFG: usize = 0x00C;
const GRSTCTL: usize = 0x010;
const GINTSTS: usize = 0x014;
const GRXFSIZ: usize = 0x024;
const GNPTXFSIZ: usize = 0x028;
const GSNPSID: usize = 0x040;
const GHWCFG1: usize = 0x044;
const GHWCFG2: usize = 0x048;
const GHWCFG3: usize = 0x04C;
const GHWCFG4: usize = 0x050;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} usb_probe", env!("FIRMWARE_VERSION")).ok();
    match probe(&mut uart) {
        Ok(()) => writeln!(uart, "PASS").ok(),
        Err(why) => writeln!(uart, "FAIL: {why}").ok(),
    };
    loop {
        uart.poll_reset_request();
    }
}

fn reg(offset: usize) -> u32 {
    // SAFETY: an aligned read of one of the DWC2's registers, which are
    // mapped as Device memory; reading them has no side effects.
    #[allow(unsafe_code)]
    unsafe {
        core::ptr::read_volatile((USB + offset) as *const u32)
    }
}

/// Bits `hi..=lo` of `value`.
fn bits(value: u32, hi: u32, lo: u32) -> u32 {
    (value >> lo) & ((1 << (hi - lo + 1)) - 1)
}

fn probe(uart: &mut MiniUart) -> Result<(), &'static str> {
    let on = mailbox::set_power(mailbox::Device::Usb, true).map_err(|_| "set power failed")?;
    writeln!(uart, "power: {}", if on { "on" } else { "off" }).ok();
    if !on {
        return Err("the firmware left the USB controller off");
    }

    let id = reg(GSNPSID);
    writeln!(
        uart,
        "GSNPSID {id:#010x}: core {}{:x}.{:02x}{}",
        if id >> 16 == 0x4F54 {
            "OTG "
        } else {
            "unknown "
        },
        bits(id, 15, 12),
        bits(id, 11, 4),
        char::from(b'a' + u8::try_from(bits(id, 3, 0).saturating_sub(0xA)).unwrap_or(0))
    )
    .ok();
    if id >> 16 != 0x4F54 {
        return Err("no DWC2 core ID");
    }

    for (name, offset) in [
        ("GOTGCTL", GOTGCTL),
        ("GUSBCFG", GUSBCFG),
        ("GRSTCTL", GRSTCTL),
        ("GINTSTS", GINTSTS),
        ("GRXFSIZ", GRXFSIZ),
        ("GNPTXFSIZ", GNPTXFSIZ),
        ("GHWCFG1", GHWCFG1),
        ("GHWCFG2", GHWCFG2),
        ("GHWCFG3", GHWCFG3),
        ("GHWCFG4", GHWCFG4),
    ] {
        writeln!(uart, "{name:<9} {:#010x}", reg(offset)).ok();
    }

    let h2 = reg(GHWCFG2);
    let h3 = reg(GHWCFG3);
    let h4 = reg(GHWCFG4);
    writeln!(
        uart,
        "mode {} ({}), {} ; HS PHY {}, FS PHY {}",
        bits(h2, 2, 0),
        [
            "HNP+SRP OTG",
            "SRP OTG",
            "non-OTG",
            "device SRP",
            "device",
            "host SRP",
            "host",
            "?"
        ][bits(h2, 2, 0) as usize],
        ["slave only", "external DMA", "internal DMA", "?"][bits(h2, 4, 3) as usize],
        ["none", "UTMI+", "ULPI", "UTMI+ and ULPI"][bits(h2, 7, 6) as usize],
        ["none", "dedicated", "via UTMI+", "via ULPI"][bits(h2, 9, 8) as usize],
    )
    .ok();
    writeln!(
        uart,
        "device endpoints {} besides 0, IN endpoints {}, periodic IN {}; dedicated TX FIFOs {}",
        bits(h2, 13, 10),
        bits(h4, 29, 26) + 1,
        bits(h4, 3, 0),
        bits(h4, 25, 25) == 1
    )
    .ok();
    writeln!(
        uart,
        "FIFO depth {} words; UTMI data width {}; transfer size {} bits, packet size {} bits",
        bits(h3, 31, 16),
        ["8 bit", "16 bit", "8 or 16 bit", "?"][bits(h4, 15, 14) as usize],
        bits(h3, 3, 0) + 11,
        bits(h3, 6, 4) + 4
    )
    .ok();
    writeln!(
        uart,
        "session valid (GOTGCTL.BSVLD) {}, current mode {}",
        bits(reg(GOTGCTL), 19, 19) == 1,
        if bits(reg(GINTSTS), 0, 0) == 1 {
            "host"
        } else {
            "device"
        }
    )
    .ok();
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
