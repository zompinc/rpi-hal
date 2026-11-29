//! The power-management watchdog, used to reset the board.

use crate::{PERIPHERAL_BASE, mmio};

const PM_RSTC: usize = PERIPHERAL_BASE + 0x10_001C;
const PM_WDOG: usize = PERIPHERAL_BASE + 0x10_0024;
const PM_PASSWORD: u32 = 0x5A00_0000;
const PM_RSTC_WRCFG_MASK: u32 = 0x30;
const PM_RSTC_WRCFG_FULL_RESET: u32 = 0x20;
const PM_RSTC_RESET: u32 = 0x102;
/// Watchdog ticks (about 16 us each) before the reset fires.
const PM_WDOG_TICKS: u32 = 10;
/// The watchdog's counter: 20 bits of 16 us ticks, so at most about 16.7 s.
const PM_WDOG_TIME_MASK: u32 = 0x000F_FFFF;
const TICK_US: u32 = 16;

/// Resets the whole board, as a power cycle would short of the PMIC: the
/// GPU firmware boots again from the SD card.
pub fn reset() -> ! {
    arm_ticks(PM_WDOG_TICKS);
    loop {
        core::hint::spin_loop();
    }
}

/// Resets the board into the firmware's tryboot mode: for this one boot,
/// `bootcode.bin` and `start.elf` read `tryboot.txt` instead of
/// `config.txt`; the boot after it reads `config.txt` again. The firmware
/// clears the flag as it boots, so a program that needs to know it is on a
/// tryboot boot needs a marker in `tryboot.txt`, such as a `gpio=` line it
/// reads back with [`crate::gpio::function`] (see `docs/sd-card.md`).
///
/// # Errors
///
/// [`crate::mailbox::Error`] if the firmware does not take the flag; the
/// board is then not reset.
pub fn reset_into_tryboot() -> Result<core::convert::Infallible, crate::mailbox::Error> {
    crate::mailbox::set_reboot_flags(1)?;
    reset()
}

/// Arms the watchdog to reset the board after `ms` milliseconds (at most
/// about 16 700) unless [`disarm`] or another `arm` comes first. It runs on
/// hardware, so it fires even if the program hangs, timers included.
pub fn arm(ms: u32) {
    let ticks = (ms.saturating_mul(1000) / TICK_US).min(PM_WDOG_TIME_MASK);
    arm_ticks(ticks.max(1));
}

/// Stops an armed watchdog.
pub fn disarm() {
    mmio::write(PM_RSTC, PM_PASSWORD | PM_RSTC_RESET);
}

fn arm_ticks(ticks: u32) {
    mmio::write(PM_WDOG, PM_PASSWORD | (ticks & PM_WDOG_TIME_MASK));
    let rstc = mmio::read(PM_RSTC) & !PM_RSTC_WRCFG_MASK;
    mmio::write(PM_RSTC, PM_PASSWORD | rstc | PM_RSTC_WRCFG_FULL_RESET);
}
