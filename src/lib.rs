//! Bare-metal drivers for the Raspberry Pi Zero 2 W (BCM2710, Cortex-A53).
//!
//! Code runs at the exception level the firmware hands over (EL2), with the
//! MMU and caches on (see [`mmu`]).

#![no_std]

pub mod bluetooth;
#[cfg(feature = "embassy")]
pub mod embassy;
pub mod gpio;
pub mod irq;
pub mod mailbox;
pub mod mini_uart;
mod mmio;
pub mod mmu;
pub mod pl011;
pub mod rng;
#[cfg(feature = "rt")]
pub mod rt;
pub mod sdhci;
pub mod sdhost;
pub mod sdstore;
pub mod timer;
#[cfg(feature = "usb")]
pub mod usb;
pub mod watchdog;
#[cfg(feature = "wifi")]
pub mod wifi;

/// ARM physical address of the peripheral window (bus address `0x7E00_0000`).
pub const PERIPHERAL_BASE: usize = 0x3F00_0000;
