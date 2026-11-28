//! The auxiliary mini UART on GPIO 14 (TX) and 15 (RX), used as the debug
//! console. The PL011 stays free for the Bluetooth HCI link.
//!
//! The mini UART's baud rate follows the VPU core clock, so `config.txt`
//! needs `enable_uart=1`, which holds that clock at 250 MHz.

use crate::{PERIPHERAL_BASE, gpio, mmio};
use core::fmt;

const BASE: usize = PERIPHERAL_BASE + 0x21_5000;
const AUX_ENABLES: usize = BASE + 0x04;
const MU_IO: usize = BASE + 0x40;
const MU_IER: usize = BASE + 0x44;
const MU_IIR: usize = BASE + 0x48;
const MU_LCR: usize = BASE + 0x4C;
const MU_MCR: usize = BASE + 0x50;
const MU_LSR: usize = BASE + 0x54;
const MU_CNTL: usize = BASE + 0x60;
const MU_BAUD: usize = BASE + 0x68;

const LSR_DATA_READY: u32 = 1 << 0;
const LSR_TX_EMPTY: u32 = 1 << 5;

/// VPU core clock with `enable_uart=1`.
pub const CORE_CLOCK_HZ: u32 = 250_000_000;

const TX_PIN: u8 = 14;
const RX_PIN: u8 = 15;

/// The mini UART, 8N1, no flow control.
#[derive(Debug)]
pub struct MiniUart(());

impl MiniUart {
    /// Takes GPIO 14 and 15 and starts the UART at `baud`.
    pub fn new(baud: u32) -> Self {
        mmio::write(AUX_ENABLES, mmio::read(AUX_ENABLES) | 1);
        mmio::write(MU_CNTL, 0);
        mmio::write(MU_IER, 0);
        mmio::write(MU_LCR, 0b11); // 8-bit
        mmio::write(MU_MCR, 0);
        mmio::write(MU_IIR, 0xC6); // clear both FIFOs
        mmio::write(MU_BAUD, CORE_CLOCK_HZ / (8 * baud) - 1);

        for pin in [TX_PIN, RX_PIN] {
            gpio::set_pull(pin, gpio::Pull::None);
            gpio::set_function(pin, gpio::Function::Alt5);
        }

        mmio::write(MU_CNTL, 0b11); // receiver and transmitter on
        Self(())
    }

    /// Sends one byte, waiting for room in the FIFO.
    pub fn write_byte(&mut self, byte: u8) {
        while mmio::read(MU_LSR) & LSR_TX_EMPTY == 0 {
            core::hint::spin_loop();
        }
        mmio::write(MU_IO, u32::from(byte));
    }

    /// Returns a received byte, if one is waiting.
    pub fn read_byte(&mut self) -> Option<u8> {
        (mmio::read(MU_LSR) & LSR_DATA_READY != 0).then(|| mmio::read(MU_IO) as u8)
    }
}

impl fmt::Write for MiniUart {
    /// Writes `s`, sending `\n` as `\r\n` for terminals.
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
        Ok(())
    }
}
