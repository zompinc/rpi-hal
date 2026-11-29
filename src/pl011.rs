//! The PL011 UART ("UART0") on GPIO 30-33, wired to the WiFi chip's
//! Bluetooth controller as its HCI link: TXD on 32, RXD on 33, and hardware
//! flow control with CTS on 30 and RTS on 31, as Raspberry Pi's device tree
//! sets them up.
//!
//! The baud rate divides the UART's reference clock, which the firmware sets
//! (`init_uart_clock`, 48 MHz by default) and reports through the mailbox.
//! Unlike the mini UART's, it does not follow the VPU core clock.

use core::future::poll_fn;
use core::task::Poll;

use crate::{PERIPHERAL_BASE, gpio, mailbox, mmio};

const BASE: usize = PERIPHERAL_BASE + 0x20_1000;
const DR: usize = BASE;
const FR: usize = BASE + 0x18;
const IBRD: usize = BASE + 0x24;
const FBRD: usize = BASE + 0x28;
const LCRH: usize = BASE + 0x2C;
const CR: usize = BASE + 0x30;
const IMSC: usize = BASE + 0x38;
const ICR: usize = BASE + 0x44;

const FR_BUSY: u32 = 1 << 3;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const FR_TXFE: u32 = 1 << 7;

const LCRH_FEN: u32 = 1 << 4;
const LCRH_WLEN_8: u32 = 0b11 << 5;

const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
const CR_RTSEN: u32 = 1 << 14;
const CR_CTSEN: u32 = 1 << 15;

// Error bits a read of DR returns above the data byte.
const DR_FE: u32 = 1 << 8;
const DR_PE: u32 = 1 << 9;
const DR_BE: u32 = 1 << 10;
const DR_OE: u32 = 1 << 11;

/// Reference clock assumed if the firmware does not report one.
const FALLBACK_CLOCK_HZ: u32 = 48_000_000;

const CTS_PIN: u8 = 30;
const RTS_PIN: u8 = 31;
const TX_PIN: u8 = 32;
const RX_PIN: u8 = 33;

/// A receive error the UART flagged on a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The receive FIFO overflowed and bytes were lost.
    Overrun,
    /// A byte did not end with a valid stop bit.
    Framing,
    /// A byte's parity was wrong.
    Parity,
    /// The line was held low for longer than a byte.
    Break,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Overrun => "UART receive overrun",
            Self::Framing => "UART framing error",
            Self::Parity => "UART parity error",
            Self::Break => "UART break",
        })
    }
}

impl core::error::Error for Error {}

impl embedded_io::Error for Error {
    fn kind(&self) -> embedded_io::ErrorKind {
        embedded_io::ErrorKind::Other
    }
}

/// The PL011, 8N1 with RTS/CTS flow control.
#[derive(Debug)]
pub struct Pl011 {
    clock_hz: u32,
}

impl Pl011 {
    /// Takes GPIO 30-33 and starts the UART at `baud`.
    #[must_use]
    pub fn new(baud: u32) -> Self {
        let clock_hz = mailbox::clock_rate(mailbox::Clock::Uart).unwrap_or(FALLBACK_CLOCK_HZ);
        let mut uart = Self { clock_hz };
        mmio::write(CR, 0);
        mmio::write(IMSC, 0);
        mmio::write(ICR, 0x7FF);
        for pin in [CTS_PIN, RTS_PIN, TX_PIN, RX_PIN] {
            gpio::set_pull(pin, gpio::Pull::None);
            gpio::set_function(pin, gpio::Function::Alt3);
        }
        uart.set_baud(baud);
        uart
    }

    /// The reference clock the baud rate divides, in Hz.
    #[must_use]
    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Changes the baud rate, once everything already queued has been sent.
    pub fn set_baud(&mut self, baud: u32) {
        while mmio::read(FR) & FR_BUSY != 0 {}
        mmio::write(CR, 0);
        let (integer, fraction) = divisor(self.clock_hz, baud);
        mmio::write(IBRD, integer);
        mmio::write(FBRD, fraction);
        // Writing LCRH latches the divisor; it also resets the FIFOs.
        mmio::write(LCRH, LCRH_WLEN_8 | LCRH_FEN);
        mmio::write(CR, CR_UARTEN | CR_TXE | CR_RXE | CR_RTSEN | CR_CTSEN);
    }

    /// Sends one byte, waiting for room in the transmit FIFO.
    pub fn write_byte(&mut self, byte: u8) {
        while mmio::read(FR) & FR_TXFF != 0 {}
        mmio::write(DR, u32::from(byte));
    }

    /// Waits until every queued byte has left the UART.
    pub fn flush(&mut self) {
        while !tx_done() {}
    }

    /// A received byte, if there is one.
    ///
    /// # Errors
    ///
    /// The UART flagged the byte as damaged, or bytes before it as lost.
    pub fn try_read_byte(&mut self) -> Option<Result<u8, Error>> {
        try_read_byte()
    }

    /// Splits the UART into halves that can be used separately, such as from
    /// different tasks: receiving and transmitting use separate FIFOs.
    #[must_use]
    pub fn split(self) -> (Pl011Rx, Pl011Tx) {
        (Pl011Rx { _private: () }, Pl011Tx { _private: () })
    }
}

/// The receiving half of a [`Pl011`], from [`Pl011::split`].
#[derive(Debug)]
pub struct Pl011Rx {
    _private: (),
}

/// The transmitting half of a [`Pl011`], from [`Pl011::split`].
#[derive(Debug)]
pub struct Pl011Tx {
    _private: (),
}

fn try_read_byte() -> Option<Result<u8, Error>> {
    if mmio::read(FR) & FR_RXFE != 0 {
        return None;
    }
    let word = mmio::read(DR);
    Some(if word & DR_OE != 0 {
        Err(Error::Overrun)
    } else if word & DR_BE != 0 {
        Err(Error::Break)
    } else if word & DR_FE != 0 {
        Err(Error::Framing)
    } else if word & DR_PE != 0 {
        Err(Error::Parity)
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the data byte is the low 8 bits"
        )]
        Ok(word as u8)
    })
}

/// Bytes waiting in the receive FIFO, without blocking: fills `buf` with what
/// is there and returns how many.
fn read_available(buf: &mut [u8]) -> Result<usize, Error> {
    let mut n = 0;
    while n < buf.len() {
        match try_read_byte() {
            Some(Ok(byte)) => {
                buf[n] = byte;
                n += 1;
            }
            Some(Err(e)) => return Err(e),
            None => break,
        }
    }
    Ok(n)
}

/// Queues as much of `buf` as the transmit FIFO has room for, and returns
/// how much.
fn write_available(buf: &[u8]) -> usize {
    let mut n = 0;
    while n < buf.len() && mmio::read(FR) & FR_TXFF == 0 {
        mmio::write(DR, u32::from(buf[n]));
        n += 1;
    }
    n
}

/// Whether everything queued has left the UART.
fn tx_done() -> bool {
    mmio::read(FR) & (FR_TXFE | FR_BUSY) == FR_TXFE
}

// The async reads and writes wait for the UART's interrupt when its FIFO is
// empty or full (with the `embassy` feature, which brings the executor that
// sets interrupts up), and otherwise poll it, yielding between polls.

/// Waits for the receive FIFO to have data, or the transmit FIFO room.
#[cfg(feature = "embassy")]
mod wait {
    use core::sync::atomic::{AtomicBool, Ordering};
    use core::task::Context;

    use embassy_sync::waitqueue::AtomicWaker;

    use super::{BASE, IMSC, mmio};
    use crate::irq::{self, Interrupt};

    const MIS: usize = BASE + 0x40;
    /// Receive: the FIFO reached its fill level.
    const IM_RX: u32 = 1 << 4;
    /// Transmit: the FIFO drained to its fill level.
    const IM_TX: u32 = 1 << 5;
    /// Receive timeout: data waits below the fill level, and the line has
    /// been idle for 32 bit times.
    const IM_RT: u32 = 1 << 6;

    static RX: AtomicWaker = AtomicWaker::new();
    static TX: AtomicWaker = AtomicWaker::new();
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// Masks the interrupts that fired and wakes whoever waits for them.
    /// Both kinds stay asserted while their FIFO condition holds, so a task
    /// that unmasks one after data arrived still gets woken.
    fn on_interrupt() {
        let mis = mmio::read(MIS);
        let mut mask = 0;
        if mis & (IM_RX | IM_RT) != 0 {
            mask |= IM_RX | IM_RT;
            RX.wake();
        }
        if mis & IM_TX != 0 {
            mask |= IM_TX;
            TX.wake();
        }
        mmio::write(IMSC, mmio::read(IMSC) & !mask);
    }

    fn unmask(cx: &Context<'_>, waker: &AtomicWaker, bits: u32) {
        waker.register(cx.waker());
        if !INSTALLED.swap(true, Ordering::AcqRel) {
            irq::set_handler(Interrupt::Pl011, on_interrupt);
            irq::enable(Interrupt::Pl011);
        }
        // The handler changes IMSC too: keep it out while this one does.
        critical_section::with(|_| mmio::write(IMSC, mmio::read(IMSC) | bits));
    }

    /// Arranges to be woken when received data is waiting.
    pub(super) fn rx(cx: &Context<'_>) {
        unmask(cx, &RX, IM_RX | IM_RT);
    }

    /// Arranges to be woken when the transmit FIFO has room.
    pub(super) fn tx(cx: &Context<'_>) {
        unmask(cx, &TX, IM_TX);
    }
}

/// Without an executor's interrupts: ask to be polled again.
#[cfg(not(feature = "embassy"))]
mod wait {
    use core::task::Context;

    pub(super) fn rx(cx: &Context<'_>) {
        cx.waker().wake_by_ref();
    }

    pub(super) fn tx(cx: &Context<'_>) {
        cx.waker().wake_by_ref();
    }
}

async fn read_async(buf: &mut [u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    poll_fn(|cx| match read_available(buf) {
        Ok(0) => {
            wait::rx(cx);
            // Data may have come in before the interrupt was unmasked.
            match read_available(buf) {
                Ok(0) => Poll::Pending,
                result => Poll::Ready(result),
            }
        }
        result => Poll::Ready(result),
    })
    .await
}

async fn write_async(buf: &[u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    poll_fn(|cx| match write_available(buf) {
        0 => {
            wait::tx(cx);
            match write_available(buf) {
                0 => Poll::Pending,
                n => Poll::Ready(Ok(n)),
            }
        }
        n => Poll::Ready(Ok(n)),
    })
    .await
}

async fn flush_async() -> Result<(), Error> {
    poll_fn(|cx| {
        if tx_done() {
            Poll::Ready(Ok(()))
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

fn read_blocking(buf: &mut [u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    loop {
        let n = read_available(buf)?;
        if n > 0 {
            return Ok(n);
        }
    }
}

fn write_blocking(buf: &[u8]) -> usize {
    let mut rest = buf;
    while !rest.is_empty() {
        rest = &rest[write_available(rest)..];
    }
    buf.len()
}

/// The integer and 6-bit fractional divisor of `clock_hz / (16 * baud)`,
/// rounded to the nearest 1/64. At 48 MHz: 115200 baud is 26.0417, so 26
/// and 3/64; 921600 is 3 and 16/64; 3 Mbaud is exactly 1.
fn divisor(clock_hz: u32, baud: u32) -> (u32, u32) {
    // In 64ths: clock * 64 / (16 * baud) = clock * 4 / baud, rounded.
    let sixty_fourths = (u64::from(clock_hz) * 4 + u64::from(baud) / 2) / u64::from(baud);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a 16-bit divisor for any real baud rate"
    )]
    let sixty_fourths = sixty_fourths as u32;
    (sixty_fourths >> 6, sixty_fourths & 0x3F)
}

impl embedded_io::ErrorType for Pl011 {
    type Error = Error;
}

impl embedded_io::ErrorType for Pl011Rx {
    type Error = Error;
}

impl embedded_io::ErrorType for Pl011Tx {
    type Error = Error;
}

impl embedded_io::Read for Pl011 {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        read_blocking(buf)
    }
}

impl embedded_io::Read for Pl011Rx {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        read_blocking(buf)
    }
}

impl embedded_io::Write for Pl011 {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        Ok(write_blocking(buf))
    }

    fn flush(&mut self) -> Result<(), Error> {
        Pl011::flush(self);
        Ok(())
    }
}

impl embedded_io::Write for Pl011Tx {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        Ok(write_blocking(buf))
    }

    fn flush(&mut self) -> Result<(), Error> {
        while !tx_done() {}
        Ok(())
    }
}

impl embedded_io_async::Read for Pl011 {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        read_async(buf).await
    }
}

impl embedded_io_async::Read for Pl011Rx {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        read_async(buf).await
    }
}

impl embedded_io_async::Write for Pl011 {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        write_async(buf).await
    }

    async fn flush(&mut self) -> Result<(), Error> {
        flush_async().await
    }
}

impl embedded_io_async::Write for Pl011Tx {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        write_async(buf).await
    }

    async fn flush(&mut self) -> Result<(), Error> {
        flush_async().await
    }
}
