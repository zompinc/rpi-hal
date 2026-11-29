//! GPIO pin functions, outputs and pulls.

use crate::{PERIPHERAL_BASE, mmio};
use core::convert::Infallible;

const BASE: usize = PERIPHERAL_BASE + 0x20_0000;
const GPFSEL0: usize = BASE;
const GPSET0: usize = BASE + 0x1C;
const GPCLR0: usize = BASE + 0x28;
const GPLEV0: usize = BASE + 0x34;
const GPPUD: usize = BASE + 0x94;
const GPPUDCLK0: usize = BASE + 0x98;

/// Number of GPIO lines on the BCM2710.
pub const PIN_COUNT: u8 = 54;

/// The function a pin is switched to (the 3-bit `GPFSEL` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Function {
    /// A digital input.
    Input = 0b000,
    /// A digital output.
    Output = 0b001,
    /// Alternate function 0 (the BCM2835 peripherals manual lists each pin's).
    Alt0 = 0b100,
    /// Alternate function 1.
    Alt1 = 0b101,
    /// Alternate function 2.
    Alt2 = 0b110,
    /// Alternate function 3.
    Alt3 = 0b111,
    /// Alternate function 4.
    Alt4 = 0b011,
    /// Alternate function 5.
    Alt5 = 0b010,
}

/// Pull-up or pull-down resistor setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Pull {
    /// No resistor: the pin floats unless driven.
    None = 0,
    /// Pulled to ground.
    Down = 1,
    /// Pulled to 3.3 V.
    Up = 2,
}

/// Selects the function of pin `pin`.
///
/// # Panics
///
/// If `pin` is not below [`PIN_COUNT`].
pub fn set_function(pin: u8, function: Function) {
    assert!(pin < PIN_COUNT);
    let reg = GPFSEL0 + 4 * usize::from(pin / 10);
    let shift = 3 * u32::from(pin % 10);
    let value = mmio::read(reg) & !(0b111 << shift) | (function as u32) << shift;
    mmio::write(reg, value);
}

/// The function pin `pin` is switched to now.
///
/// # Panics
///
/// If `pin` is not below [`PIN_COUNT`].
#[must_use]
pub fn function(pin: u8) -> Function {
    assert!(pin < PIN_COUNT);
    let reg = GPFSEL0 + 4 * usize::from(pin / 10);
    match (mmio::read(reg) >> (3 * u32::from(pin % 10))) & 0b111 {
        0b000 => Function::Input,
        0b001 => Function::Output,
        0b100 => Function::Alt0,
        0b101 => Function::Alt1,
        0b110 => Function::Alt2,
        0b111 => Function::Alt3,
        0b011 => Function::Alt4,
        _ => Function::Alt5,
    }
}

/// Sets the pull resistor of pin `pin`, using the BCM2837 `GPPUD` sequence.
///
/// # Panics
///
/// If `pin` is not below [`PIN_COUNT`].
pub fn set_pull(pin: u8, pull: Pull) {
    assert!(pin < PIN_COUNT);
    let clk = GPPUDCLK0 + 4 * usize::from(pin / 32);
    mmio::write(GPPUD, pull as u32);
    wait_cycles(150);
    mmio::write(clk, 1 << (pin % 32));
    wait_cycles(150);
    mmio::write(GPPUD, 0);
    mmio::write(clk, 0);
}

fn wait_cycles(n: u32) {
    for _ in 0..n {
        core::hint::spin_loop();
    }
}

/// A pin driven as a push-pull output.
#[derive(Debug)]
pub struct Output {
    pin: u8,
}

impl Output {
    /// Switches pin `pin` to output, driving it low.
    ///
    /// # Panics
    ///
    /// If `pin` is not below [`PIN_COUNT`].
    #[must_use]
    pub fn new(pin: u8) -> Self {
        let out = Self { pin };
        out.write(false);
        set_function(pin, Function::Output);
        out
    }

    /// The pin number.
    #[must_use]
    pub fn pin(&self) -> u8 {
        self.pin
    }

    fn write(&self, high: bool) {
        let reg = if high { GPSET0 } else { GPCLR0 };
        mmio::write(reg + 4 * usize::from(self.pin / 32), 1 << (self.pin % 32));
    }

    fn is_high(&self) -> bool {
        mmio::read(GPLEV0 + 4 * usize::from(self.pin / 32)) & 1 << (self.pin % 32) != 0
    }
}

impl embedded_hal::digital::ErrorType for Output {
    type Error = Infallible;
}

impl embedded_hal::digital::OutputPin for Output {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.write(false);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.write(true);
        Ok(())
    }
}

impl embedded_hal::digital::StatefulOutputPin for Output {
    fn is_set_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.is_high())
    }

    fn is_set_low(&mut self) -> Result<bool, Infallible> {
        Ok(!self.is_high())
    }
}
