//! Bare-metal drivers for the Raspberry Pi Zero 2 W (BCM2710, Cortex-A53).
//!
//! Code runs at the exception level the firmware hands over (EL2), with the
//! MMU and caches off.

#![no_std]

pub mod gpio;
pub mod mailbox;
pub mod mini_uart;
mod mmio;
#[cfg(feature = "rt")]
pub mod rt;
pub mod sdhci;
pub mod timer;
pub mod watchdog;

/// ARM physical address of the peripheral window (bus address 0x7E00_0000).
pub const PERIPHERAL_BASE: usize = 0x3F00_0000;
