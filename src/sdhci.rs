//! The Arasan SDHCI controller ("EMMC" at `0x3F30_0000`) as an
//! [`sdio::MmcBus`], for the on-board WiFi chip on GPIO 34-39.
//!
//! Transfers use PIO with the controller's status bits polled, so the
//! futures never return `Pending` except in [`MmcBus::wait_for_event`].
//!
//! The BCM2835 Arasan core can drop a register write that follows another
//! within two SD clock cycles (Linux `sdhci-iproc`), so every register write
//! except the data port waits that long afterwards.

use crate::{PERIPHERAL_BASE, gpio, mailbox, mmio, timer};
use aligned::{A4, Aligned};
use core::sync::atomic::{AtomicU32, Ordering};
use sdio::{
    BlockReadCommand, BlockWriteCommand, BusWidth, ByteReadCommand, ByteWriteCommand,
    ControlCommand, MmcBus, MmcError, Response, ResponseLen,
};

const BASE: usize = PERIPHERAL_BASE + 0x30_0000;
const BLKSIZECNT: usize = BASE + 0x04;
const ARG1: usize = BASE + 0x08;
const CMDTM: usize = BASE + 0x0C;
const RESP0: usize = BASE + 0x10;
const DATA: usize = BASE + 0x20;
const STATUS: usize = BASE + 0x24;
const CONTROL0: usize = BASE + 0x28;
const CONTROL1: usize = BASE + 0x2C;
const INTERRUPT: usize = BASE + 0x30;
const IRPT_MASK: usize = BASE + 0x34;
const IRPT_EN: usize = BASE + 0x38;
const SLOTISR_VER: usize = BASE + 0xFC;

// CMDTM
const TM_BLKCNT_EN: u32 = 1 << 1;
const TM_DAT_DIR_READ: u32 = 1 << 4;
const TM_MULTI_BLOCK: u32 = 1 << 5;
const CMD_RSPNS_NONE: u32 = 0 << 16;
const CMD_RSPNS_136: u32 = 1 << 16;
const CMD_RSPNS_48: u32 = 2 << 16;
const CMD_RSPNS_48_BUSY: u32 = 3 << 16;
const CMD_CRCCHK_EN: u32 = 1 << 19;
const CMD_IXCHK_EN: u32 = 1 << 20;
const CMD_ISDATA: u32 = 1 << 21;

// STATUS
const STATUS_CMD_INHIBIT: u32 = 1 << 0;
const STATUS_DAT_INHIBIT: u32 = 1 << 1;
const STATUS_DAT1_LEVEL: u32 = 1 << 21;

// CONTROL0
const C0_DWIDTH_4: u32 = 1 << 1;
const C0_HS_EN: u32 = 1 << 2;
/// SDHCI power control: bus power on at 3.3 V.
const C0_POWER_3V3: u32 = 0b1111 << 8;
/// Card-detect test mode, reporting a card as inserted: the WiFi chip is
/// soldered down and there is no card-detect line.
const C0_CD_FORCE_INSERTED: u32 = 0b11 << 6;

// CONTROL1
const C1_CLK_INTLEN: u32 = 1 << 0;
const C1_CLK_STABLE: u32 = 1 << 1;
const C1_CLK_EN: u32 = 1 << 2;
const C1_DATA_TOUNIT_MAX: u32 = 0xE << 16;
const C1_SRST_HC: u32 = 1 << 24;
const C1_SRST_CMD: u32 = 1 << 25;
const C1_SRST_DATA: u32 = 1 << 26;

// INTERRUPT
const INT_CMD_DONE: u32 = 1 << 0;
const INT_DATA_DONE: u32 = 1 << 1;
const INT_WRITE_RDY: u32 = 1 << 4;
const INT_READ_RDY: u32 = 1 << 5;
const INT_ERR: u32 = 1 << 15;
const INT_CTO_ERR: u32 = 1 << 16;
const INT_CCRC_ERR: u32 = 1 << 17;
const INT_DTO_ERR: u32 = 1 << 20;
const INT_DCRC_ERR: u32 = 1 << 21;
const INT_ERROR_MASK: u32 = 0xFFFF_0000 | INT_ERR;

const SDIO_PINS: core::ops::RangeInclusive<u8> = 34..=39;
/// The SD card slot. The boot firmware can leave it on this controller too
/// (alt3), where it fights the WiFi chip for the bus.
const SD_CARD_PINS: core::ops::RangeInclusive<u8> = 48..=53;
const SDIO_CLK_PIN: u8 = 34;

const CMD_TIMEOUT_US: u64 = 100_000;
const DATA_TIMEOUT_US: u64 = 1_000_000;
/// The longest `wait_for_event` waits for the card's interrupt before returning.
const EVENT_POLL_US: u64 = 10_000;

/// The highest SD clock this driver configures.
pub const MAX_FREQUENCY: u32 = 50_000_000;

/// Counters for diagnosing the bus while it runs (see [`STATS`]).
#[derive(Debug)]
pub struct Stats {
    /// Commands issued.
    pub commands: AtomicU32,
    /// Commands or transfers that ended in an error the controller reported.
    pub errors: AtomicU32,
    /// Waits for the controller that ran out of time.
    pub timeouts: AtomicU32,
    /// The interrupt status of the most recent error.
    pub last_error_irq: AtomicU32,
}

impl Stats {
    fn record_error(&self, irq: u32) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        self.last_error_irq.store(irq, Ordering::Relaxed);
    }
}

/// The bus counters, shared by every [`Sdhci`].
pub static STATS: Stats = Stats {
    commands: AtomicU32::new(0),
    errors: AtomicU32::new(0),
    timeouts: AtomicU32::new(0),
    last_error_irq: AtomicU32::new(0),
};

/// The SDHCI controller wired to the WiFi chip.
#[derive(Debug)]
pub struct Sdhci {
    base_clock_hz: u32,
    sd_clock_hz: u32,
}

impl Sdhci {
    /// Routes GPIO 34-39 to the controller, moves the SD card slot (GPIO
    /// 48-53) over to the `sdhost` controller as Linux has it, and reads the
    /// base clock from the firmware. The bus stays off until
    /// [`MmcBus::init_idle`].
    ///
    /// # Errors
    ///
    /// [`MmcError::Other`] if the firmware does not report the base clock.
    pub fn new() -> Result<Self, MmcError> {
        for pin in SD_CARD_PINS {
            gpio::set_function(pin, gpio::Function::Alt0);
        }
        for pin in SDIO_PINS {
            let pull = if pin == SDIO_CLK_PIN {
                gpio::Pull::None
            } else {
                gpio::Pull::Up
            };
            gpio::set_pull(pin, pull);
            gpio::set_function(pin, gpio::Function::Alt3);
        }
        let base_clock_hz =
            mailbox::measured_clock_rate(mailbox::Clock::Emmc).map_err(|_| MmcError::Other)?;
        Ok(Self {
            base_clock_hz,
            sd_clock_hz: 0,
        })
    }

    /// The controller's input clock, in Hz.
    #[must_use]
    pub fn base_clock_hz(&self) -> u32 {
        self.base_clock_hz
    }

    /// The SD clock currently driven on the bus, in Hz (0 when off).
    #[must_use]
    pub fn sd_clock_hz(&self) -> u32 {
        self.sd_clock_hz
    }

    /// The `SLOTISR_VER` register: vendor and SDHCI spec version.
    #[must_use]
    pub fn version(&self) -> u32 {
        mmio::read(SLOTISR_VER)
    }

    /// STATUS, CONTROL0, CONTROL1 and INTERRUPT, for diagnostics.
    pub fn registers() -> [u32; 4] {
        [STATUS, CONTROL0, CONTROL1, INTERRUPT].map(mmio::read)
    }

    fn write(&self, reg: usize, value: u32) {
        mmio::write(reg, value);
        let us = match self.sd_clock_hz {
            0 => 10,
            hz => 2_000_000u32.div_ceil(hz),
        };
        spin_us(u64::from(us));
    }

    fn reset(&mut self, bits: u32) -> Result<(), MmcError> {
        self.write(CONTROL1, mmio::read(CONTROL1) | bits);
        wait_until(CMD_TIMEOUT_US, || mmio::read(CONTROL1) & bits == 0)
    }

    fn set_clock(&mut self, hz: u32) -> Result<(), MmcError> {
        let mut c1 = mmio::read(CONTROL1);
        c1 &= !(C1_CLK_EN | 0xFFC0);
        self.write(CONTROL1, c1);

        // SDHCI v3 10-bit divided clock: sd = base / (2 * div), div 0 = base.
        let div = if hz >= self.base_clock_hz {
            0
        } else {
            self.base_clock_hz.div_ceil(2 * hz).min(0x3FF)
        };
        let actual = if div == 0 {
            self.base_clock_hz
        } else {
            self.base_clock_hz / (2 * div)
        };
        c1 |= (div & 0xFF) << 8 | (div >> 8 & 0x3) << 6 | C1_CLK_INTLEN | C1_DATA_TOUNIT_MAX;
        self.write(CONTROL1, c1);
        wait_until(CMD_TIMEOUT_US, || mmio::read(CONTROL1) & C1_CLK_STABLE != 0)?;
        self.sd_clock_hz = actual;
        self.write(CONTROL1, c1 | C1_CLK_EN);
        spin_us(1000);
        Ok(())
    }

    /// Issues a command and waits for its response. `data` adds the
    /// data-transfer flags of CMDTM; the data phase is the caller's.
    fn command<R: Response>(&mut self, index: u8, arg: u32, data: u32) -> Result<R, MmcError> {
        STATS.commands.fetch_add(1, Ordering::Relaxed);
        let inhibit = if data != 0 || R::BUSY {
            STATUS_CMD_INHIBIT | STATUS_DAT_INHIBIT
        } else {
            STATUS_CMD_INHIBIT
        };
        wait_until(CMD_TIMEOUT_US, || mmio::read(STATUS) & inhibit == 0)?;

        let mut tm = u32::from(index & 0x3F) << 24 | data;
        tm |= match (R::LEN, R::BUSY) {
            (ResponseLen::Zero, _) => CMD_RSPNS_NONE,
            (ResponseLen::R136, _) => CMD_RSPNS_136,
            (ResponseLen::R48, false) => CMD_RSPNS_48,
            (ResponseLen::R48, true) => CMD_RSPNS_48_BUSY,
        };
        if R::CRC {
            tm |= CMD_CRCCHK_EN;
            if matches!(R::LEN, ResponseLen::R48) {
                tm |= CMD_IXCHK_EN;
            }
        }

        self.write(INTERRUPT, 0xFFFF_FFFF);
        self.write(ARG1, arg);
        self.write(CMDTM, tm);

        let irq = Self::wait_irq(INT_CMD_DONE, CMD_TIMEOUT_US)?;
        if irq & INT_ERROR_MASK != 0 {
            STATS.record_error(irq);
            self.write(INTERRUPT, irq);
            self.reset(C1_SRST_CMD)?;
            return Err(if irq & INT_CTO_ERR != 0 {
                MmcError::Timeout
            } else if irq & INT_CCRC_ERR != 0 {
                MmcError::Crc
            } else {
                MmcError::Io
            });
        }
        self.write(INTERRUPT, INT_CMD_DONE);

        let mut raw = [0u32; 4];
        for (i, w) in raw.iter_mut().enumerate() {
            *w = mmio::read(RESP0 + 4 * i);
        }
        let mut words = [0u32; 4];
        match R::LEN {
            ResponseLen::Zero => {}
            ResponseLen::R48 => words[0] = raw[0],
            // SDHCI drops the CRC byte and shifts R2 right by 8; the `sdio`
            // crate wants bits [127:0] with word 0 least significant.
            ResponseLen::R136 => {
                let mut carry = 0;
                for (w, r) in words.iter_mut().zip(raw) {
                    *w = r << 8 | carry;
                    carry = r >> 24;
                }
            }
        }

        if R::BUSY && data == 0 {
            self.wait_data_done()?;
        }
        Ok(R::from_words(&words))
    }

    /// Waits for any of `bits`, or an error, in the interrupt status.
    fn wait_irq(bits: u32, timeout_us: u64) -> Result<u32, MmcError> {
        let start = timer::now_us();
        loop {
            let irq = mmio::read(INTERRUPT);
            if irq & (bits | INT_ERROR_MASK) != 0 {
                return Ok(irq);
            }
            if timer::now_us() - start > timeout_us {
                STATS.timeouts.fetch_add(1, Ordering::Relaxed);
                return Err(MmcError::Timeout);
            }
        }
    }

    fn wait_data_done(&mut self) -> Result<(), MmcError> {
        let irq = Self::wait_irq(INT_DATA_DONE, DATA_TIMEOUT_US);
        self.finish_data(irq)
    }

    fn finish_data(&mut self, irq: Result<u32, MmcError>) -> Result<(), MmcError> {
        let irq = match irq {
            Ok(irq) if irq & INT_ERROR_MASK == 0 => {
                self.write(INTERRUPT, irq);
                return Ok(());
            }
            Ok(irq) => irq,
            Err(e) => {
                self.reset(C1_SRST_CMD | C1_SRST_DATA)?;
                return Err(e);
            }
        };
        STATS.record_error(irq);
        self.write(INTERRUPT, irq);
        self.reset(C1_SRST_CMD | C1_SRST_DATA)?;
        Err(if irq & INT_DTO_ERR != 0 {
            MmcError::Timeout
        } else if irq & INT_DCRC_ERR != 0 {
            MmcError::Crc
        } else {
            MmcError::Io
        })
    }

    fn setup_data(&mut self, block_size: usize, blocks: u32) -> Result<(), MmcError> {
        let size = u32::try_from(block_size).map_err(|_| MmcError::BlockSize)?;
        if size == 0 || size > 1024 || blocks == 0 || blocks > 0xFFFF {
            return Err(MmcError::BlockSize);
        }
        self.write(BLKSIZECNT, blocks << 16 | size);
        Ok(())
    }

    fn data_flags(blocks: u32, read: bool) -> u32 {
        let mut f = CMD_ISDATA | TM_BLKCNT_EN;
        if blocks > 1 {
            f |= TM_MULTI_BLOCK;
        }
        if read {
            f |= TM_DAT_DIR_READ;
        }
        f
    }

    fn read_data<R: Response>(
        &mut self,
        index: u8,
        arg: u32,
        block_size: usize,
        blocks: u32,
        buf: &mut Aligned<A4, [u8]>,
    ) -> Result<R, MmcError> {
        if buf.len() != block_size * blocks as usize {
            return Err(MmcError::BlockSize);
        }
        self.setup_data(block_size, blocks)?;
        let resp = self.command::<R>(index, arg, Self::data_flags(blocks, true))?;
        for block in buf.chunks_mut(block_size) {
            match Self::wait_irq(INT_READ_RDY, DATA_TIMEOUT_US) {
                Ok(irq) if irq & INT_ERROR_MASK == 0 => self.write(INTERRUPT, INT_READ_RDY),
                irq => return self.finish_data(irq).map(|()| resp),
            }
            for chunk in block.chunks_mut(4) {
                let word = mmio::read(DATA).to_le_bytes();
                chunk.copy_from_slice(&word[..chunk.len()]);
            }
        }
        self.wait_data_done()?;
        Ok(resp)
    }

    fn write_data<R: Response>(
        &mut self,
        index: u8,
        arg: u32,
        block_size: usize,
        blocks: u32,
        buf: &Aligned<A4, [u8]>,
    ) -> Result<R, MmcError> {
        if buf.len() != block_size * blocks as usize {
            return Err(MmcError::BlockSize);
        }
        self.setup_data(block_size, blocks)?;
        let resp = self.command::<R>(index, arg, Self::data_flags(blocks, false))?;
        for block in buf.chunks(block_size) {
            match Self::wait_irq(INT_WRITE_RDY, DATA_TIMEOUT_US) {
                Ok(irq) if irq & INT_ERROR_MASK == 0 => self.write(INTERRUPT, INT_WRITE_RDY),
                irq => return self.finish_data(irq).map(|()| resp),
            }
            for chunk in block.chunks(4) {
                let mut word = [0u8; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                mmio::write(DATA, u32::from_le_bytes(word));
            }
        }
        self.wait_data_done()?;
        Ok(resp)
    }
}

impl MmcBus for Sdhci {
    async fn send_command<'a, C>(&mut self, cmd: C) -> Result<C::Resp<'a>, MmcError>
    where
        C: ControlCommand + 'a,
    {
        self.command::<C::Resp<'a>>(cmd.index(), cmd.arg(), 0)
    }

    async fn read_blocks<'a, C>(
        &mut self,
        mut cmd: C,
        auto_stop: bool,
    ) -> Result<C::Resp<'a>, MmcError>
    where
        C: BlockReadCommand + 'a,
    {
        if auto_stop {
            return Err(MmcError::Unsupported);
        }
        let (index, arg) = (cmd.index(), cmd.arg());
        let (size, count) = (cmd.block_size().len(), cmd.block_count());
        self.read_data(index, arg, size, count, cmd.buf())
    }

    async fn write_blocks<'a, C>(
        &mut self,
        cmd: C,
        auto_stop: bool,
    ) -> Result<C::Resp<'a>, MmcError>
    where
        C: BlockWriteCommand + 'a,
    {
        if auto_stop {
            return Err(MmcError::Unsupported);
        }
        let (index, arg) = (cmd.index(), cmd.arg());
        let (size, count) = (cmd.block_size().len(), cmd.block_count());
        self.write_data(index, arg, size, count, cmd.buf())
    }

    async fn read_bytes<'a, C>(&mut self, mut cmd: C) -> Result<C::Resp<'a>, MmcError>
    where
        C: ByteReadCommand + 'a,
    {
        let (index, arg, n) = (cmd.index(), cmd.arg(), cmd.byte_count());
        self.read_data(index, arg, n, 1, cmd.buf())
    }

    async fn write_bytes<'a, C>(&mut self, cmd: C) -> Result<C::Resp<'a>, MmcError>
    where
        C: ByteWriteCommand + 'a,
    {
        let (index, arg, n) = (cmd.index(), cmd.arg(), cmd.byte_count());
        self.write_data(index, arg, n, 1, cmd.buf())
    }

    async fn init_idle(&mut self, hz: u32) -> Result<(), MmcError> {
        self.sd_clock_hz = 0;
        self.reset(C1_SRST_HC)?;
        self.write(CONTROL0, 0);
        self.write(IRPT_EN, 0);
        self.write(IRPT_MASK, 0xFFFF_FFFF);
        self.write(INTERRUPT, 0xFFFF_FFFF);
        self.set_clock(hz)?;
        self.write(CONTROL0, C0_CD_FORCE_INSERTED | C0_POWER_3V3);
        Ok(())
    }

    async fn wait_for_event(&mut self) -> Result<(), MmcError> {
        // The card pulls DAT1 low to signal an interrupt while the bus idles.
        // Return after `EVENT_POLL_US` regardless, so a missed interrupt costs
        // the caller (cyw43's runner) a status check rather than a stall.
        #[cfg(feature = "embassy")]
        {
            embassy_futures::select::select(
                card_irq::wait(),
                embassy_time::Timer::after_micros(EVENT_POLL_US),
            )
            .await;
            Ok(())
        }
        // Without an executor's interrupts, poll DAT1 instead. The
        // controller's card-interrupt status is no use for that: it stays set
        // until the card's source is cleared, so polling it never yields.
        #[cfg(not(feature = "embassy"))]
        {
            let start = timer::now_us();
            core::future::poll_fn(|cx| {
                let dat1_low = mmio::read(STATUS) & STATUS_DAT1_LEVEL == 0;
                if dat1_low || timer::now_us() - start > EVENT_POLL_US {
                    core::task::Poll::Ready(Ok(()))
                } else {
                    cx.waker().wake_by_ref();
                    core::task::Poll::Pending
                }
            })
            .await
        }
    }

    fn set_bus(&mut self, width: BusWidth, hz: u32) -> Result<(), MmcError> {
        let mut c0 = mmio::read(CONTROL0) & !(C0_DWIDTH_4 | C0_HS_EN);
        match width {
            BusWidth::W1 => {}
            BusWidth::W4 => c0 |= C0_DWIDTH_4,
            BusWidth::W8 => return Err(MmcError::BusWidth),
        }
        if hz > 25_000_000 {
            c0 |= C0_HS_EN;
        }
        self.write(CONTROL0, c0);
        self.set_clock(hz.min(MAX_FREQUENCY))
    }

    fn supports_mmc(&self) -> bool {
        true
    }

    fn supports_bus_width(&self) -> BusWidth {
        BusWidth::W4
    }

    fn supports_frequency(&self) -> u32 {
        MAX_FREQUENCY
    }
}

fn spin_us(us: u64) {
    let start = timer::now_us();
    while timer::now_us() - start < us {
        core::hint::spin_loop();
    }
}

fn wait_until(timeout_us: u64, mut done: impl FnMut() -> bool) -> Result<(), MmcError> {
    let start = timer::now_us();
    while !done() {
        if timer::now_us() - start > timeout_us {
            return Err(MmcError::Timeout);
        }
    }
    Ok(())
}

/// Waits for the card's interrupt (DAT1 low while the bus idles) through the
/// controller's interrupt line.
#[cfg(feature = "embassy")]
mod card_irq {
    use core::future::poll_fn;
    use core::sync::atomic::{AtomicBool, Ordering};
    use core::task::Poll;

    use embassy_sync::waitqueue::AtomicWaker;

    use super::{INTERRUPT, IRPT_EN, IRPT_MASK, STATUS, STATUS_DAT1_LEVEL, mmio};
    use crate::irq::{self, Interrupt};

    /// The card-interrupt bit in `INTERRUPT`, its status enable (`IRPT_MASK`)
    /// and its signal enable (`IRPT_EN`).
    const INT_CARD: u32 = 1 << 8;

    static WAKER: AtomicWaker = AtomicWaker::new();
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// The controller latches the card interrupt until its status enable is
    /// cleared: the SD host controller specification has the driver clear
    /// it before servicing the card and set it again afterwards. Left
    /// enabled, the status stays set after the card has let DAT1 go, and the
    /// interrupt fires forever. So clear both enables, and wake the waiter,
    /// which sets them again.
    fn on_interrupt() {
        if mmio::read(INTERRUPT) & INT_CARD != 0 {
            mmio::write(IRPT_EN, mmio::read(IRPT_EN) & !INT_CARD);
            mmio::write(IRPT_MASK, mmio::read(IRPT_MASK) & !INT_CARD);
            WAKER.wake();
        }
    }

    fn dat1_low() -> bool {
        mmio::read(STATUS) & STATUS_DAT1_LEVEL == 0
    }

    /// Returns once the card signals an interrupt.
    pub(super) async fn wait() {
        poll_fn(|cx| {
            if dat1_low() {
                return Poll::Ready(());
            }
            WAKER.register(cx.waker());
            if !INSTALLED.swap(true, Ordering::AcqRel) {
                irq::set_handler(Interrupt::Arasan, on_interrupt);
                irq::enable(Interrupt::Arasan);
            }
            // Re-arm: status enable first, so the controller samples the card
            // afresh, then the signal. The handler clears both: keep it out
            // meanwhile.
            critical_section::with(|_| {
                mmio::write(IRPT_MASK, mmio::read(IRPT_MASK) | INT_CARD);
                mmio::write(IRPT_EN, mmio::read(IRPT_EN) | INT_CARD);
            });
            // The card may have signalled before the line was armed.
            if dat1_low() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}
