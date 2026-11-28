//! The power-management watchdog, used to reset the board.

use crate::{PERIPHERAL_BASE, mmio};

const PM_RSTC: usize = PERIPHERAL_BASE + 0x10_001C;
const PM_WDOG: usize = PERIPHERAL_BASE + 0x10_0024;
const PM_PASSWORD: u32 = 0x5A00_0000;
const PM_RSTC_WRCFG_MASK: u32 = 0x30;
const PM_RSTC_WRCFG_FULL_RESET: u32 = 0x20;
/// Watchdog ticks (about 16 us each) before the reset fires.
const PM_WDOG_TICKS: u32 = 10;

/// Resets the whole board, as a power cycle would short of the PMIC: the
/// GPU firmware boots again from the SD card.
pub fn reset() -> ! {
    mmio::write(PM_WDOG, PM_PASSWORD | PM_WDOG_TICKS);
    let rstc = mmio::read(PM_RSTC) & !PM_RSTC_WRCFG_MASK;
    mmio::write(PM_RSTC, PM_PASSWORD | rstc | PM_RSTC_WRCFG_FULL_RESET);
    loop {
        core::hint::spin_loop();
    }
}
