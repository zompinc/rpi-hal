//! Bare-metal drivers for the Raspberry Pi Zero 2 W (BCM2710, Cortex-A53).
//!
//! Code runs at the exception level the firmware hands over (EL2), with the
//! MMU and caches on (see [`mmu`]).

#![no_std]

#[cfg(feature = "embassy")]
pub mod embassy;
pub mod gpio;
pub mod mailbox;
pub mod mini_uart;
mod mmio;
pub mod mmu;
#[cfg(feature = "rt")]
pub mod rt;
pub mod sdhci;
pub mod timer;
pub mod watchdog;

/// The version of this build, from git (`version.json` and the commit
/// height), for programs to print at boot.
pub const VERSION: &str = env!("RPI_HAL_VERSION");

/// ARM physical address of the peripheral window (bus address `0x7E00_0000`).
pub const PERIPHERAL_BASE: usize = 0x3F00_0000;
