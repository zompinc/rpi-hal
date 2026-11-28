//! The auxiliary mini UART on GPIO 14 (TX) and 15 (RX), used as the debug
//! console. The PL011 stays free for the Bluetooth HCI link.
//!
//! The mini UART's baud rate follows the VPU core clock, which the firmware
//! may change: on a Zero 2 W it runs at 400 MHz for the first minute after
//! boot, then drops to `core_freq_min`. `boot/config.txt` pins
//! `core_freq_min=400` so the rate holds. The divisor comes from the
//! firmware's *measured* core clock, since the plain get-rate call reports
//! the configured minimum, not the current rate.

use crate::{PERIPHERAL_BASE, gpio, mailbox, mmio, watchdog};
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
const LSR_TX_IDLE: u32 = 1 << 6;

/// Core clock assumed if the firmware does not report one.
const FALLBACK_CORE_CLOCK_HZ: u32 = 250_000_000;

const TX_PIN: u8 = 14;
const RX_PIN: u8 = 15;

/// The mini UART, 8N1, no flow control.
#[derive(Debug)]
pub struct MiniUart {
    core_clock_hz: u32,
    reset_run: u8,
}

/// Bytes the host sends to reset the board into the chainloader: three
/// Ctrl-D (EOT) in a row. See [`MiniUart::poll_reset_request`].
pub const RESET_REQUEST: [u8; 3] = [0x04; 3];

impl MiniUart {
    /// Takes GPIO 14 and 15 and starts the UART at `baud`.
    #[must_use]
    pub fn new(baud: u32) -> Self {
        mmio::write(AUX_ENABLES, mmio::read(AUX_ENABLES) | 1);
        mmio::write(MU_CNTL, 0);
        mmio::write(MU_IER, 0);
        mmio::write(MU_LCR, 0b11); // 8-bit
        mmio::write(MU_MCR, 0);
        mmio::write(MU_IIR, 0xC6); // clear both FIFOs
        let core_clock_hz =
            mailbox::measured_clock_rate(mailbox::Clock::Core).unwrap_or(FALLBACK_CORE_CLOCK_HZ);
        mmio::write(MU_BAUD, baud_divisor(core_clock_hz, baud));

        for pin in [TX_PIN, RX_PIN] {
            gpio::set_pull(pin, gpio::Pull::None);
            gpio::set_function(pin, gpio::Function::Alt5);
        }

        mmio::write(MU_CNTL, 0b11); // receiver and transmitter on
        Self {
            core_clock_hz,
            reset_run: 0,
        }
    }

    /// A second handle to a UART that [`MiniUart::new`] already started, for
    /// logging from code that cannot borrow the first one.
    #[must_use]
    pub fn steal() -> Self {
        Self {
            core_clock_hz: mailbox::measured_clock_rate(mailbox::Clock::Core)
                .unwrap_or(FALLBACK_CORE_CLOCK_HZ),
            reset_run: 0,
        }
    }

    /// The VPU core clock the baud rate was derived from, in Hz.
    #[must_use]
    pub fn core_clock_hz(&self) -> u32 {
        self.core_clock_hz
    }

    /// Sends one byte, waiting for room in the FIFO.
    pub fn write_byte(&mut self, byte: u8) {
        while mmio::read(MU_LSR) & LSR_TX_EMPTY == 0 {
            core::hint::spin_loop();
        }
        mmio::write(MU_IO, u32::from(byte));
    }

    /// Changes the baud rate. Call [`MiniUart::flush`] first, or bytes still
    /// in the transmitter go out at the new rate.
    pub fn set_baud(&mut self, baud: u32) {
        mmio::write(MU_BAUD, baud_divisor(self.core_clock_hz, baud));
    }

    /// Waits until every byte written so far has left the transmitter.
    pub fn flush(&mut self) {
        while mmio::read(MU_LSR) & LSR_TX_IDLE == 0 {
            core::hint::spin_loop();
        }
    }

    /// Returns a received byte, if one is waiting.
    pub fn read_byte(&mut self) -> Option<u8> {
        // The received byte is the register's low byte.
        (mmio::read(MU_LSR) & LSR_DATA_READY != 0).then(|| mmio::read(MU_IO).to_le_bytes()[0])
    }

    /// Reads waiting bytes and resets the board if they end with
    /// [`RESET_REQUEST`]. Call it from a program's main loop so the host can
    /// load the next program without a power cycle. Other bytes are dropped.
    pub fn poll_reset_request(&mut self) {
        while let Some(byte) = self.read_byte() {
            if byte == RESET_REQUEST[0] {
                self.reset_run += 1;
                if usize::from(self.reset_run) == RESET_REQUEST.len() {
                    watchdog::reset();
                }
            } else {
                self.reset_run = 0;
            }
        }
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

/// The `MU_BAUD` value for `baud`, rounded to the nearest rate:
/// baud = core / (8 * (reg + 1)).
fn baud_divisor(core_clock_hz: u32, baud: u32) -> u32 {
    (core_clock_hz + 4 * baud) / (8 * baud) - 1
}
