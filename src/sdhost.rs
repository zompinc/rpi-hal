//! The SD card slot, through the BCM2835's own SD host controller
//! ("sdhost" at `0x3F20_2000`) on GPIO 48-53. The Arasan controller
//! ([`crate::sdhci`]) stays with the WiFi chip.
//!
//! [`Sd::new`] takes the card through identification and leaves it selected
//! at 4 bits and 50 MHz (25 MHz if the card has no high speed); then
//! [`Sd::read`] and [`Sd::write`] move 512-byte blocks. Transfers are PIO,
//! with the controller's status polled, so a call returns once the card has
//! the data: [`Sd::write`] waits until the card has finished programming, so
//! a write that returned survives a power cut.
//!
//! With the `fat` feature, [`SdBlockDevice`] is `embedded-sdmmc`'s
//! `BlockDevice`, for FAT file access.
//!
//! Register names and the reset sequence follow Linux's `bcm2835` MMC
//! driver, the only documentation of this controller.

use crate::{PERIPHERAL_BASE, gpio, mailbox, mmio, timer};

const BASE: usize = PERIPHERAL_BASE + 0x20_2000;
const SDCMD: usize = BASE;
const SDARG: usize = BASE + 0x04;
const SDTOUT: usize = BASE + 0x08;
const SDCDIV: usize = BASE + 0x0C;
const SDRSP0: usize = BASE + 0x10;
const SDHSTS: usize = BASE + 0x20;
const SDVDD: usize = BASE + 0x30;
const SDEDM: usize = BASE + 0x34;
const SDHCFG: usize = BASE + 0x38;
const SDHBCT: usize = BASE + 0x3C;
const SDDATA: usize = BASE + 0x40;
const SDHBLC: usize = BASE + 0x50;

// SDCMD
const CMD_NEW: u32 = 1 << 15;
const CMD_FAIL: u32 = 1 << 14;
const CMD_NO_RESPONSE: u32 = 1 << 10;
const CMD_LONG_RESPONSE: u32 = 1 << 9;
const CMD_WRITE: u32 = 1 << 7;
const CMD_READ: u32 = 1 << 6;

// SDHSTS
const HSTS_REW_TIME_OUT: u32 = 1 << 7;
const HSTS_CMD_TIME_OUT: u32 = 1 << 6;
const HSTS_CRC16_ERROR: u32 = 1 << 5;
const HSTS_CRC7_ERROR: u32 = 1 << 4;
const HSTS_FIFO_ERROR: u32 = 1 << 3;
/// Every status bit that writing 1 clears.
const HSTS_CLEAR: u32 = 0x7F8;
const HSTS_DATA_ERRORS: u32 = HSTS_REW_TIME_OUT | HSTS_CRC16_ERROR | HSTS_FIFO_ERROR;

// SDEDM
const EDM_FSM_MASK: u32 = 0xF;
const EDM_FSM_IDENTMODE: u32 = 0x0;
const EDM_FSM_DATAMODE: u32 = 0x1;
const EDM_FSM_READDATA: u32 = 0x2;
const EDM_FSM_READWAIT: u32 = 0x4;
const EDM_FSM_WRITESTART1: u32 = 0xA;
const EDM_FIFO_FILL_SHIFT: u32 = 4;
const EDM_FIFO_FILL_MASK: u32 = 0x1F;
const EDM_FORCE_DATA_MODE: u32 = 1 << 19;
const EDM_WRITE_THRESHOLD_SHIFT: u32 = 9;
const EDM_READ_THRESHOLD_SHIFT: u32 = 14;
const EDM_THRESHOLD_MASK: u32 = 0x1F;
const FIFO_THRESHOLD: u32 = 4;
/// The data FIFO, in 32-bit words.
const FIFO_WORDS: u32 = 16;

// SDHCFG
const HCFG_BUSY_IRPT_EN: u32 = 1 << 10;
const HCFG_SLOW_CARD: u32 = 1 << 3;
const HCFG_WIDE_EXT_BUS: u32 = 1 << 2;
const HCFG_WIDE_INT_BUS: u32 = 1 << 1;

/// The largest clock divisor: SD clock = core clock / (divisor + 2).
const CDIV_MAX: u32 = 0x7FF;

/// The card's clock during identification.
const IDENT_HZ: u32 = 400_000;
/// Default-speed and high-speed bus clocks.
const DEFAULT_SPEED_HZ: u32 = 25_000_000;
const HIGH_SPEED_HZ: u32 = 50_000_000;

/// A data block, as cards address them.
pub const BLOCK_SIZE: usize = 512;
/// [`BLOCK_SIZE`] for the controller's registers.
const BLOCK_SIZE_REG: u32 = 512;
/// One block of data.
pub type Block = [u8; BLOCK_SIZE];

/// Card status (R1): ready for data, and the current state.
const R1_READY_FOR_DATA: u32 = 1 << 8;
const R1_STATE_SHIFT: u32 = 9;
const R1_STATE_TRAN: u32 = 4;
/// Card status bits that report an error with the previous command.
const R1_ERRORS: u32 = 0xFDF9_8008;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// No card answered: the slot is empty, or the card is not an SD card.
    NoCard,
    /// The controller reported an error for command `cmd`.
    Command {
        /// The command's index.
        cmd: u8,
        /// The controller's status register (`SDHSTS`).
        status: u32,
    },
    /// A data transfer failed: a CRC error, a timeout or a FIFO error.
    Data {
        /// The controller's status register (`SDHSTS`).
        status: u32,
    },
    /// The card reported an error in its status (R1).
    Card {
        /// The card's status word.
        status: u32,
    },
    /// The card answered in a way the driver does not support.
    Unsupported(&'static str),
    /// A step took longer than it may.
    Timeout(&'static str),
    /// The blocks asked for lie past the end of the card, or there are none.
    OutOfRange,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NoCard => f.write_str("no SD card answered"),
            Self::Command { cmd, status } => write!(f, "SD CMD{cmd} failed (SDHSTS {status:#x})"),
            Self::Data { status } => write!(f, "SD data transfer failed (SDHSTS {status:#x})"),
            Self::Card { status } => write!(f, "SD card reported an error (status {status:#010x})"),
            Self::Unsupported(what) => write!(f, "unsupported SD card: {what}"),
            Self::Timeout(step) => write!(f, "SD card timed out: {step}"),
            Self::OutOfRange => f.write_str("block past the end of the SD card"),
        }
    }
}

impl core::error::Error for Error {}

/// What a command expects back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resp {
    None,
    /// A 48-bit response (R1, R3, R6, R7). R1b's busy is waited for with
    /// CMD13 instead.
    Short,
    /// A 136-bit response (R2).
    Long,
}

/// The SD card, selected and ready for block transfers.
pub struct Sd {
    rca: u32,
    /// SDHC and SDXC cards are addressed in blocks, SDSC ones in bytes.
    block_addressed: bool,
    blocks: u64,
    clock_hz: u32,
    core_hz: u32,
}

impl Sd {
    /// Routes GPIO 48-53 to the controller, resets it and initializes the
    /// card in the slot.
    ///
    /// # Errors
    ///
    /// [`Error::NoCard`] if nothing answers, or another [`Error`] if the
    /// card fails a step.
    pub fn new() -> Result<Self, Error> {
        // CLK, CMD, DAT0-3 on ALT0; the command and data lines pulled up.
        for pin in 48..=53 {
            gpio::set_function(pin, gpio::Function::Alt0);
            gpio::set_pull(
                pin,
                if pin == 48 {
                    gpio::Pull::None
                } else {
                    gpio::Pull::Up
                },
            );
        }
        let core_hz = mailbox::measured_clock_rate(mailbox::Clock::Core).unwrap_or(400_000_000);
        let mut sd = Self {
            rca: 0,
            block_addressed: true,
            blocks: 0,
            clock_hz: 0,
            core_hz,
        };
        reset();
        sd.set_clock(IDENT_HZ);
        // The card needs 74 clocks after power-up before the first command.
        delay_ms(1);
        sd.identify()?;
        Ok(sd)
    }

    /// The card's size in blocks.
    #[must_use]
    pub fn num_blocks(&self) -> u64 {
        self.blocks
    }

    /// The bus clock in use, in Hz.
    #[must_use]
    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Reads `buf.len()` blocks starting at block `start`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end of the card (or for no blocks),
    /// or the [`Error`] of a failed transfer.
    pub fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), Error> {
        let (addr, count) = self.transfer(start, buf.len())?;
        let multi = count > 1;
        self.command_r1(if multi { 18 } else { 17 }, addr, CMD_READ)?;
        let result = buf.iter_mut().try_for_each(|block| read_fifo(block));
        let done = wait_transfer_done();
        if multi {
            self.command_r1(12, 0, 0)?;
        }
        result?;
        done
    }

    /// Writes `buf` to the card starting at block `start`, and returns once
    /// the card has finished programming it.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end of the card (or for no blocks),
    /// or the [`Error`] of a failed transfer.
    pub fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), Error> {
        let (addr, count) = self.transfer(start, buf.len())?;
        let multi = count > 1;
        self.command_r1(if multi { 25 } else { 24 }, addr, CMD_WRITE)?;
        let result = buf.iter().try_for_each(|block| write_fifo(block));
        let done = wait_transfer_done();
        if multi {
            self.command_r1(12, 0, 0)?;
        }
        result?;
        done?;
        self.wait_ready("write (programming)")
    }

    /// Checks a transfer of `count` blocks from `start` and sets the
    /// controller's block size and count for it; returns the card address
    /// and the count.
    fn transfer(&self, start: u64, count: usize) -> Result<(u32, u32), Error> {
        let count = u32::try_from(count).map_err(|_| Error::OutOfRange)?;
        if count == 0 || start.saturating_add(u64::from(count)) > self.blocks {
            return Err(Error::OutOfRange);
        }
        let addr = if self.block_addressed {
            start
        } else {
            start * BLOCK_SIZE as u64
        };
        let addr = u32::try_from(addr).map_err(|_| Error::OutOfRange)?;
        mmio::write(SDHBCT, BLOCK_SIZE_REG);
        mmio::write(SDHBLC, count);
        Ok((addr, count))
    }

    /// Sets the bus clock to at most `hz`.
    fn set_clock(&mut self, hz: u32) {
        let mut div = (self.core_hz / hz).max(2);
        if self.core_hz / div > hz {
            div += 1;
        }
        let cdiv = (div - 2).min(CDIV_MAX);
        self.clock_hz = self.core_hz / (cdiv + 2);
        mmio::write(SDCDIV, cdiv);
        // Data timeout: 500 ms of clocks.
        mmio::write(SDTOUT, self.clock_hz / 2);
    }

    /// Sends a command and returns `SDRSP0`: the card status for R1, the
    /// response's 32 payload bits for the other short responses.
    #[allow(clippy::unused_self, reason = "commands go to the card `self` owns")]
    fn command(&mut self, cmd: u8, arg: u32, resp: Resp, data: u32) -> Result<u32, Error> {
        wait("controller busy", 100, || mmio::read(SDCMD) & CMD_NEW == 0)?;
        mmio::write(SDHSTS, HSTS_CLEAR);
        mmio::write(SDARG, arg);
        let flags = match resp {
            Resp::None => CMD_NO_RESPONSE,
            Resp::Short => 0,
            Resp::Long => CMD_LONG_RESPONSE,
        };
        mmio::write(SDCMD, u32::from(cmd) | flags | data | CMD_NEW);
        let mut sdcmd = 0;
        wait("command", 500, || {
            sdcmd = mmio::read(SDCMD);
            sdcmd & CMD_NEW == 0
        })?;
        if sdcmd & CMD_FAIL != 0 {
            let status = mmio::read(SDHSTS);
            mmio::write(SDHSTS, HSTS_CLEAR);
            // R3 (the OCR, for ACMD41) carries no CRC, so the controller
            // flags a CRC error on every one.
            let r3 = cmd == 41 && status & (HSTS_CMD_TIME_OUT | HSTS_CRC7_ERROR) == HSTS_CRC7_ERROR;
            if !r3 {
                return Err(Error::Command { cmd, status });
            }
        }
        Ok(mmio::read(SDRSP0))
    }

    /// An R1 command: checks the card status for errors.
    fn command_r1(&mut self, cmd: u8, arg: u32, data: u32) -> Result<u32, Error> {
        let status = self.command(cmd, arg, Resp::Short, data)?;
        if status & R1_ERRORS != 0 {
            return Err(Error::Card { status });
        }
        Ok(status)
    }

    fn app_command(&mut self, cmd: u8, arg: u32) -> Result<u32, Error> {
        self.command_r1(55, self.rca << 16, 0)?;
        self.command(cmd, arg, Resp::Short, 0)
    }

    fn identify(&mut self) -> Result<(), Error> {
        self.command(0, 0, Resp::None, 0)?;
        // CMD8: only version 2.00 cards answer, echoing the check pattern.
        let v2 = match self.command(8, 0x1AA, Resp::Short, 0) {
            Ok(r7) if r7 & 0xFFF == 0x1AA => true,
            Ok(_) => return Err(Error::Unsupported("bad CMD8 echo")),
            Err(Error::Command { status, .. }) if status & HSTS_CMD_TIME_OUT != 0 => false,
            Err(e) => return Err(e),
        };
        // ACMD41 until the card leaves busy: 3.2-3.4 V, and high capacity
        // if the card has it.
        let arg = 0x0030_0000 | if v2 { 1 << 30 } else { 0 };
        let deadline = timer::now_us() + 1_000_000;
        let ocr = loop {
            let ocr = match self.app_command(41, arg) {
                Ok(ocr) => ocr,
                Err(Error::Command { status, .. }) if status & HSTS_CMD_TIME_OUT != 0 => {
                    return Err(Error::NoCard);
                }
                Err(e) => return Err(e),
            };
            if ocr & (1 << 31) != 0 {
                break ocr;
            }
            if timer::now_us() > deadline {
                return Err(Error::Timeout("card power-up (ACMD41)"));
            }
            delay_ms(10);
        };
        self.block_addressed = ocr & (1 << 30) != 0;

        self.command(2, 0, Resp::Long, 0)?;
        self.rca = self.command(3, 0, Resp::Short, 0)? >> 16;
        self.command(9, self.rca << 16, Resp::Long, 0)?;
        self.blocks = csd_blocks()?;

        self.command_r1(7, self.rca << 16, 0)?;
        self.wait_ready("select (CMD7)")?;
        self.set_clock(DEFAULT_SPEED_HZ);
        let status = self.app_command(6, 2)?;
        if status & R1_ERRORS != 0 {
            return Err(Error::Card { status });
        }
        set_bus(true);
        if !self.block_addressed {
            self.command_r1(16, BLOCK_SIZE_REG, 0)?;
        }
        if self.switch_high_speed()? {
            self.set_clock(HIGH_SPEED_HZ);
        }
        Ok(())
    }

    /// Asks the card for high speed (CMD6), returning whether it switched.
    fn switch_high_speed(&mut self) -> Result<bool, Error> {
        // The switch status is 64 bytes.
        let mut status = [0u8; 64];
        mmio::write(SDHBCT, 64);
        mmio::write(SDHBLC, 1);
        // Mode 1 (switch), function group 1 to function 1 (high speed).
        self.command_r1(6, 0x80FF_FFF1, CMD_READ)?;
        read_fifo(&mut status)?;
        wait_transfer_done()?;
        // Bits 379:376 of the 512-bit status: function group 1's result.
        Ok(status[16] & 0xF == 1)
    }

    /// Polls CMD13 until the card is in the transfer state and ready for
    /// data: after a write, once it has finished programming.
    fn wait_ready(&mut self, step: &'static str) -> Result<(), Error> {
        let deadline = timer::now_us() + 1_000_000;
        loop {
            let status = self.command_r1(13, self.rca << 16, 0)?;
            if status & R1_READY_FOR_DATA != 0 && (status >> R1_STATE_SHIFT) & 0xF == R1_STATE_TRAN
            {
                return Ok(());
            }
            if timer::now_us() > deadline {
                return Err(Error::Timeout(step));
            }
        }
    }
}

/// Waits up to `ms` for `done`.
fn wait(step: &'static str, ms: u64, mut done: impl FnMut() -> bool) -> Result<(), Error> {
    let deadline = timer::now_us() + ms * 1000;
    while !done() {
        if timer::now_us() > deadline {
            return Err(Error::Timeout(step));
        }
    }
    Ok(())
}

fn delay_ms(ms: u64) {
    let until = timer::now_us() + ms * 1000;
    while timer::now_us() < until {
        core::hint::spin_loop();
    }
}

/// Resets the controller and power-cycles the card, as Linux does.
fn reset() {
    mmio::write(SDVDD, 0);
    mmio::write(SDCMD, 0);
    mmio::write(SDARG, 0);
    mmio::write(SDTOUT, 0x00F0_0000);
    mmio::write(SDCDIV, 0);
    mmio::write(SDHSTS, HSTS_CLEAR);
    mmio::write(SDHCFG, 0);
    mmio::write(SDHBCT, 0);
    mmio::write(SDHBLC, 0);
    let mask = (EDM_THRESHOLD_MASK << EDM_READ_THRESHOLD_SHIFT)
        | (EDM_THRESHOLD_MASK << EDM_WRITE_THRESHOLD_SHIFT);
    let edm = mmio::read(SDEDM) & !mask;
    mmio::write(
        SDEDM,
        edm | (FIFO_THRESHOLD << EDM_READ_THRESHOLD_SHIFT)
            | (FIFO_THRESHOLD << EDM_WRITE_THRESHOLD_SHIFT),
    );
    delay_ms(20);
    mmio::write(SDVDD, 1);
    delay_ms(20);
    set_bus(false);
}

fn set_bus(wide: bool) {
    // Linux sets SLOW_CARD always: it turns off a clock-switching
    // optimization that fails with fast core clocks.
    let mut hcfg = HCFG_BUSY_IRPT_EN | HCFG_WIDE_INT_BUS | HCFG_SLOW_CARD;
    if wide {
        hcfg |= HCFG_WIDE_EXT_BUS;
    }
    mmio::write(SDHCFG, hcfg);
}

/// The card's capacity in blocks, from the CSD that CMD9 left in the
/// response registers (CSD bit `n` in `SDRSP[n / 32]`).
fn csd_blocks() -> Result<u64, Error> {
    let csd = [0, 1, 2, 3].map(|i| mmio::read(SDRSP0 + 4 * i));
    let bits = |hi: u32, lo: u32| -> u32 {
        (lo..=hi).rev().fold(0, |v, bit| {
            (v << 1) | ((csd[(bit / 32) as usize] >> (bit % 32)) & 1)
        })
    };
    match bits(127, 126) {
        // CSD 2.0 (SDHC, SDXC): (C_SIZE + 1) * 512 KiB.
        1 => Ok((u64::from(bits(69, 48)) + 1) * 1024),
        // CSD 1.0 (SDSC).
        0 => {
            let c_size = u64::from(bits(73, 62));
            let mult = bits(49, 47);
            let read_bl_len = bits(83, 80);
            Ok((((c_size + 1) << (mult + 2)) << read_bl_len) >> 9)
        }
        _ => Err(Error::Unsupported("CSD structure")),
    }
}

/// Fails with the data error the controller reports, if any.
fn check_data() -> Result<(), Error> {
    let status = mmio::read(SDHSTS);
    if status & HSTS_DATA_ERRORS != 0 {
        mmio::write(SDHSTS, HSTS_CLEAR);
        return Err(Error::Data { status });
    }
    Ok(())
}

fn fifo_fill() -> u32 {
    (mmio::read(SDEDM) >> EDM_FIFO_FILL_SHIFT) & EDM_FIFO_FILL_MASK
}

fn read_fifo(buf: &mut [u8]) -> Result<(), Error> {
    let (words, _) = buf.as_chunks_mut::<4>();
    let mut available = 0;
    for word in words {
        if available == 0 {
            let deadline = timer::now_us() + 500_000;
            loop {
                check_data()?;
                available = fifo_fill();
                if available > 0 {
                    break;
                }
                if timer::now_us() > deadline {
                    return Err(Error::Timeout("read data"));
                }
            }
        }
        *word = mmio::read(SDDATA).to_le_bytes();
        available -= 1;
    }
    Ok(())
}

fn write_fifo(buf: &[u8]) -> Result<(), Error> {
    let (words, _) = buf.as_chunks::<4>();
    let mut space = 0;
    for word in words {
        if space == 0 {
            let deadline = timer::now_us() + 500_000;
            loop {
                check_data()?;
                space = FIFO_WORDS.saturating_sub(fifo_fill());
                if space > 0 {
                    break;
                }
                if timer::now_us() > deadline {
                    return Err(Error::Timeout("write data"));
                }
            }
        }
        mmio::write(SDDATA, u32::from_le_bytes(*word));
        space -= 1;
    }
    Ok(())
}

/// Waits for the controller to finish the data phase, as Linux does: back
/// in data or identification mode, or forced there from a state it can
/// stall in after the last block.
fn wait_transfer_done() -> Result<(), Error> {
    let deadline = timer::now_us() + 500_000;
    loop {
        let edm = mmio::read(SDEDM);
        match edm & EDM_FSM_MASK {
            EDM_FSM_IDENTMODE | EDM_FSM_DATAMODE => break,
            EDM_FSM_READWAIT | EDM_FSM_WRITESTART1 | EDM_FSM_READDATA => {
                mmio::write(SDEDM, edm | EDM_FORCE_DATA_MODE);
                break;
            }
            _ => {}
        }
        if timer::now_us() > deadline {
            return Err(Error::Timeout("end of data"));
        }
    }
    check_data()
}

/// [`Sd`] as `embedded-sdmmc`'s block device, for FAT file access.
#[cfg(feature = "fat")]
pub struct SdBlockDevice(core::cell::RefCell<Sd>);

#[cfg(feature = "fat")]
impl SdBlockDevice {
    /// Wraps `sd`.
    #[must_use]
    pub fn new(sd: Sd) -> Self {
        Self(core::cell::RefCell::new(sd))
    }

    /// The card, for block access alongside the file system.
    pub fn sd(&self) -> core::cell::RefMut<'_, Sd> {
        self.0.borrow_mut()
    }

    /// The card, unwrapped.
    #[must_use]
    pub fn into_inner(self) -> Sd {
        self.0.into_inner()
    }
}

#[cfg(feature = "fat")]
impl embedded_sdmmc::BlockDevice for SdBlockDevice {
    type Error = Error;

    fn read(
        &self,
        blocks: &mut [embedded_sdmmc::Block],
        start: embedded_sdmmc::BlockIdx,
    ) -> Result<(), Error> {
        // `embedded_sdmmc::Block` is a 512-byte array in a struct.
        let mut sd = self.0.borrow_mut();
        for (i, block) in blocks.iter_mut().enumerate() {
            let mut buf = [[0; BLOCK_SIZE]];
            sd.read(u64::from(start.0) + i as u64, &mut buf)?;
            block.contents = buf[0];
        }
        Ok(())
    }

    fn write(
        &self,
        blocks: &[embedded_sdmmc::Block],
        start: embedded_sdmmc::BlockIdx,
    ) -> Result<(), Error> {
        let mut sd = self.0.borrow_mut();
        for (i, block) in blocks.iter().enumerate() {
            sd.write(u64::from(start.0) + i as u64, &[block.contents])?;
        }
        Ok(())
    }

    fn num_blocks(&self) -> Result<embedded_sdmmc::BlockCount, Error> {
        let blocks = self.0.borrow().num_blocks();
        Ok(embedded_sdmmc::BlockCount(
            u32::try_from(blocks).unwrap_or(u32::MAX),
        ))
    }
}
