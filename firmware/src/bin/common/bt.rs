//! Bluetooth bring-up shared by the Bluetooth programs: includes Broadcom's
//! patch (from scripts/fetch-bt-firmware.sh), runs
//! [`rpi_hal::bluetooth::bring_up`] and prints what the controller reported.

use core::fmt::Write;
use rpi_hal::{
    bluetooth::{self, Version},
    mini_uart::MiniUart,
    pl011::Pl011,
};

/// Broadcom's patch for the BCM43430B0: a sequence of HCI commands.
static PATCH: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../artifacts/bt/BCM43430B0.hcd"
));

/// Brings the controller up, reporting it on `uart`, and returns the HCI
/// UART at 3 Mbaud.
///
/// # Errors
///
/// The step that failed, and how.
pub fn bring_up(uart: &mut MiniUart) -> Result<Pl011, bluetooth::Error> {
    let (hci, info) = bluetooth::bring_up(PATCH)?;
    let ms = |us: u32| us / 1000;
    writeln!(uart, "reset done {} ms after power-on", ms(info.reset_us)).ok();
    print_version(uart, "ROM", info.rom, &info.rom_name);
    writeln!(
        uart,
        "patch: {} commands, {} bytes, in {} ms",
        info.patch_commands,
        PATCH.len(),
        ms(info.patch_us)
    )
    .ok();
    print_version(uart, "patched", info.patched, &info.name);
    let a = info.bd_addr;
    writeln!(
        uart,
        "BD_ADDR {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, ready {} ms after power-on",
        a[0],
        a[1],
        a[2],
        a[3],
        a[4],
        a[5],
        ms(info.ready_us)
    )
    .ok();
    Ok(hci)
}

fn print_version(uart: &mut MiniUart, when: &str, v: Version, name: &bluetooth::Name) {
    writeln!(
        uart,
        "{when}: HCI {} rev {:#06x}, LMP {} subversion {:#06x}, manufacturer {}, name {name:?}",
        v.hci, v.hci_revision, v.lmp, v.lmp_subversion, v.manufacturer
    )
    .ok();
}
