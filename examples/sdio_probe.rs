//! Brings up the SDIO link to the on-board WiFi chip through [`Sdhci`] and the
//! `sdio` crate, then reads the chip ID from the backplane. Linux reads
//! 0x1542a9a6 (BCM43430 rev 2) at the same address.

#![no_std]
#![no_main]

use aligned::{A4, Aligned};
use core::{
    fmt::Write,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};
use embedded_hal::{delay::DelayNs, digital::OutputPin};
use rpi_hal::{gpio, mini_uart::MiniUart, sdhci::Sdhci, timer};
use sdio::{
    BlockReadCommand, BlockWriteCommand, BusWidth, ByteReadCommand, ByteWriteCommand,
    ControlCommand, MmcBus, MmcError, sdio::SdioCard,
};

const ACT_LED: u8 = 29;
const WL_ON: u8 = 41;
const WIFI_LPO_CLK: u8 = 43;

const CM_GP2CTL: usize = rpi_hal::PERIPHERAL_BASE + 0x10_1080;
const CM_GP2DIV: usize = rpi_hal::PERIPHERAL_BASE + 0x10_1084;

const FUNC_BUS: u8 = 0;
const FUNC_BACKPLANE: u8 = 1;
const CCCR_IO_ENABLE: u32 = 0x02;
const CCCR_IO_READY: u32 = 0x03;
const SBADDR_LOW: u32 = 0x1000A;
const SBADDR_MID: u32 = 0x1000B;
const SBADDR_HIGH: u32 = 0x1000C;
/// Backplane accesses through the 32 KiB window, 4 bytes wide.
const SB_ACCESS_32: u32 = 0x8000;
const CHIPCOMMON_BASE: u32 = 0x1800_0000;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    let mut delay = timer::Delay;
    writeln!(uart, "\nrpi-hal sdio_probe").ok();

    let result = block_on(probe(&mut uart));
    if result.is_err() {
        let [status, c0, c1, irq] = Sdhci::registers();
        writeln!(
            uart,
            "SDHCI status={status:#010x} control0={c0:#010x} control1={c1:#010x} interrupt={irq:#010x}"
        )
        .ok();
        // SAFETY: GPIO function-select and level registers, read only.
        let gpio = |off: usize| unsafe {
            core::ptr::read_volatile((rpi_hal::PERIPHERAL_BASE + 0x20_0000 + off) as *const u32)
        };
        writeln!(
            uart,
            "GPFSEL3={:#010x} GPFSEL4={:#010x} GPFSEL5={:#010x} GPLEV1={:#010x}",
            gpio(0x0C),
            gpio(0x10),
            gpio(0x14),
            gpio(0x38)
        )
        .ok();
    }
    match result {
        Ok(()) => writeln!(uart, "PASS").ok(),
        Err(e) => writeln!(uart, "FAIL: {e:?}").ok(),
    };

    let mut led = gpio::Output::new(ACT_LED);
    let period = if result.is_ok() { 500 } else { 100 };
    loop {
        led.set_low().ok();
        delay.delay_ms(period);
        led.set_high().ok();
        delay.delay_ms(period);
        uart.poll_reset_request();
    }
}

async fn probe(uart: &mut MiniUart) -> Result<(), MmcError> {
    let mut delay = timer::Delay;

    // The 32 kHz sleep clock: route GPCLK2 to the chip as Linux does, and
    // show what the firmware configured.
    gpio::set_pull(WIFI_LPO_CLK, gpio::Pull::None);
    gpio::set_function(WIFI_LPO_CLK, gpio::Function::Alt0);
    // SAFETY: clock manager registers, read only.
    let (ctl, div) = unsafe {
        (
            core::ptr::read_volatile(CM_GP2CTL as *const u32),
            core::ptr::read_volatile(CM_GP2DIV as *const u32),
        )
    };
    writeln!(uart, "GPCLK2 ctl={ctl:#010x} div={div:#010x}").ok();

    // Power-cycle the chip so it starts from reset.
    let mut wl_on = gpio::Output::new(WL_ON);
    wl_on.set_low().ok();
    delay.delay_ms(20);
    wl_on.set_high().ok();
    delay.delay_ms(250);

    let bus = Sdhci::new()?;
    writeln!(
        uart,
        "SDHCI version={:#010x} base clock={} Hz",
        bus.version(),
        bus.base_clock_hz()
    )
    .ok();

    let start = timer::now_us();
    let mut card = SdioCard::new(Trace(bus), timer::Delay, 25_000_000).await?;
    writeln!(uart, "card up in {} us", timer::now_us() - start).ok();

    let cccr_rev = card.cmd52_read(FUNC_BUS, 0x00).await?;
    let caps = card.cmd52_read(FUNC_BUS, 0x08).await?;
    let bus_ctrl = card.cmd52_read(FUNC_BUS, 0x07).await?;
    writeln!(
        uart,
        "CCCR rev={cccr_rev:#04x} caps={caps:#04x} bus_ctrl={bus_ctrl:#04x}"
    )
    .ok();

    card.cmd52_write(FUNC_BUS, CCCR_IO_ENABLE, 1 << FUNC_BACKPLANE)
        .await?;
    let t = timer::now_us();
    while card.cmd52_read(FUNC_BUS, CCCR_IO_READY).await? & (1 << FUNC_BACKPLANE) == 0 {
        if timer::now_us() - t > 500_000 {
            writeln!(uart, "function 1 never became ready").ok();
            return Err(MmcError::Timeout);
        }
    }

    card.cmd52_write(FUNC_BACKPLANE, SBADDR_LOW, (CHIPCOMMON_BASE >> 8) as u8)
        .await?;
    card.cmd52_write(FUNC_BACKPLANE, SBADDR_MID, (CHIPCOMMON_BASE >> 16) as u8)
        .await?;
    card.cmd52_write(FUNC_BACKPLANE, SBADDR_HIGH, (CHIPCOMMON_BASE >> 24) as u8)
        .await?;

    let mut buf: Aligned<A4, [u8; 4]> = Aligned([0; 4]);
    let addr = (CHIPCOMMON_BASE & 0x7FFF) | SB_ACCESS_32;
    card.cmd53_read_bytes(FUNC_BACKPLANE, true, addr, &mut buf)
        .await?;
    let id = u32::from_le_bytes(*buf);
    writeln!(
        uart,
        "chip id register={id:#010x}: chip {:#x} rev {}",
        id & 0xFFFF,
        id >> 16 & 0xF
    )
    .ok();
    if id & 0xFFFF != 0xA9A6 {
        return Err(MmcError::Other);
    }

    dump_erom(&mut card, uart).await?;
    socram_size(&mut card, uart).await?;
    Ok(())
}

type Card = SdioCard<Trace<Sdhci>, timer::Delay>;

/// Reads a backplane word, moving the 32 KiB window when needed.
async fn bp_read32(card: &mut Card, addr: u32) -> Result<u32, MmcError> {
    set_window(card, addr).await?;
    let mut buf: Aligned<A4, [u8; 4]> = Aligned([0; 4]);
    card.cmd53_read_bytes(
        FUNC_BACKPLANE,
        true,
        (addr & 0x7FFF) | SB_ACCESS_32,
        &mut buf,
    )
    .await?;
    Ok(u32::from_le_bytes(*buf))
}

async fn bp_write32(card: &mut Card, addr: u32, value: u32) -> Result<(), MmcError> {
    set_window(card, addr).await?;
    let buf: Aligned<A4, [u8; 4]> = Aligned(value.to_le_bytes());
    card.cmd53_write_bytes(FUNC_BACKPLANE, true, (addr & 0x7FFF) | SB_ACCESS_32, &buf)
        .await
}

async fn set_window(card: &mut Card, addr: u32) -> Result<(), MmcError> {
    card.cmd52_write(FUNC_BACKPLANE, SBADDR_LOW, (addr >> 8) as u8 & 0x80)
        .await?;
    card.cmd52_write(FUNC_BACKPLANE, SBADDR_MID, (addr >> 16) as u8)
        .await?;
    card.cmd52_write(FUNC_BACKPLANE, SBADDR_HIGH, (addr >> 24) as u8)
        .await
}

/// Prints the AI enumeration ROM: component (CI) and address (ADDR) entries.
async fn dump_erom(card: &mut Card, uart: &mut MiniUart) -> Result<(), MmcError> {
    let erom = bp_read32(card, CHIPCOMMON_BASE + 0xFC).await?;
    writeln!(uart, "EROM at {erom:#010x}").ok();
    let mut addr = erom;
    for _ in 0..256 {
        let w = bp_read32(card, addr).await?;
        addr += 4;
        if w == 0x0000_000F {
            writeln!(uart, "EROM end").ok();
            break;
        }
        if w & 1 == 0 {
            continue;
        }
        match w >> 1 & 3 {
            0 => {
                let b = bp_read32(card, addr).await?;
                addr += 4;
                writeln!(
                    uart,
                    "core id={:#05x} mfg={:#05x} rev={} ({w:#010x} {b:#010x})",
                    w >> 8 & 0xFFF,
                    w >> 20 & 0xFFF,
                    b >> 24
                )
                .ok();
            }
            2 => {
                // ADDR entry: type bits 5:4 (0 slave, 1 bridge, 2 swrap,
                // 3 mwrap), port bits 11:8, size type bits 7:6.
                let base = w & 0xFFFF_F000;
                let (kind, port, sz) = (w >> 4 & 3, w >> 8 & 0xF, w >> 6 & 3);
                if w & 0x8 != 0 {
                    addr += 4; // 64-bit address: skip the high word
                }
                if sz == 3 {
                    addr += 4; // explicit size word follows
                }
                writeln!(uart, "  addr {base:#010x} type={kind} port={port}").ok();
            }
            _ => {}
        }
    }
    Ok(())
}

/// Brings the SOCSRAM core out of reset and sums its RAM banks, as Linux's
/// `brcmf_chip_socram_ramsize` does.
async fn socram_size(card: &mut Card, uart: &mut MiniUart) -> Result<(), MmcError> {
    const SOCSRAM: u32 = 0x1800_4000;
    const WRAP: u32 = SOCSRAM + 0x10_0000;
    const IOCTRL: u32 = 0x408;
    const RESETCTRL: u32 = 0x800;
    let mut delay = timer::Delay;

    let io = bp_read32(card, WRAP + IOCTRL).await?;
    let rst = bp_read32(card, WRAP + RESETCTRL).await?;
    writeln!(uart, "SOCSRAM ioctrl={io:#x} resetctrl={rst:#x}").ok();
    if io & 0b11 != 0b01 || rst & 1 != 0 {
        bp_write32(card, WRAP + IOCTRL, 0b11).await?; // clock + force gated clock
        bp_write32(card, WRAP + RESETCTRL, 0).await?;
        delay.delay_ms(1);
        bp_write32(card, WRAP + IOCTRL, 0b01).await?;
        delay.delay_ms(1);
    }

    let coreinfo = bp_read32(card, SOCSRAM).await?;
    let banks = coreinfo >> 4 & 0xF;
    let mut total = 0;
    for bank in 0..banks {
        bp_write32(card, SOCSRAM + 0x10, bank).await?; // bankidx, memtype RAM
        let info = bp_read32(card, SOCSRAM + 0x40).await?;
        total += ((info & 0x7F) + 1) * 8 * 1024;
        writeln!(uart, "  bank {bank}: info={info:#010x}").ok();
    }
    writeln!(
        uart,
        "SOCSRAM coreinfo={coreinfo:#010x} banks={banks} ram={} KiB",
        total / 1024
    )
    .ok();
    Ok(())
}

/// Logs every bus operation and its outcome on the console.
struct Trace<B>(B);

fn log<T>(what: &str, index: u8, arg: u32, r: &Result<T, MmcError>) {
    let mut out = MiniUart::steal();
    match r {
        Ok(_) => writeln!(out, "  {what} CMD{index} arg={arg:#010x} ok").ok(),
        Err(e) => writeln!(out, "  {what} CMD{index} arg={arg:#010x} {e:?}").ok(),
    };
}

impl<B: MmcBus> MmcBus for Trace<B> {
    async fn send_command<'a, C: ControlCommand + 'a>(
        &mut self,
        cmd: C,
    ) -> Result<C::Resp<'a>, MmcError> {
        let (i, a) = (cmd.index(), cmd.arg());
        let r = self.0.send_command(cmd).await;
        log("cmd", i, a, &r);
        r
    }

    async fn read_blocks<'a, C: BlockReadCommand + 'a>(
        &mut self,
        cmd: C,
        auto_stop: bool,
    ) -> Result<C::Resp<'a>, MmcError> {
        let (i, a) = (cmd.index(), cmd.arg());
        let r = self.0.read_blocks(cmd, auto_stop).await;
        log("rdblk", i, a, &r);
        r
    }

    async fn write_blocks<'a, C: BlockWriteCommand + 'a>(
        &mut self,
        cmd: C,
        auto_stop: bool,
    ) -> Result<C::Resp<'a>, MmcError> {
        let (i, a) = (cmd.index(), cmd.arg());
        let r = self.0.write_blocks(cmd, auto_stop).await;
        log("wrblk", i, a, &r);
        r
    }

    async fn read_bytes<'a, C: ByteReadCommand + 'a>(
        &mut self,
        cmd: C,
    ) -> Result<C::Resp<'a>, MmcError> {
        let (i, a) = (cmd.index(), cmd.arg());
        let r = self.0.read_bytes(cmd).await;
        log("rdbyte", i, a, &r);
        r
    }

    async fn write_bytes<'a, C: ByteWriteCommand + 'a>(
        &mut self,
        cmd: C,
    ) -> Result<C::Resp<'a>, MmcError> {
        let (i, a) = (cmd.index(), cmd.arg());
        let r = self.0.write_bytes(cmd).await;
        log("wrbyte", i, a, &r);
        r
    }

    async fn init_idle(&mut self, hz: u32) -> Result<(), MmcError> {
        let r = self.0.init_idle(hz).await;
        writeln!(MiniUart::steal(), "  init_idle {hz} Hz: {r:?}").ok();
        r
    }

    async fn wait_for_event(&mut self) -> Result<(), MmcError> {
        self.0.wait_for_event().await
    }

    fn set_bus(&mut self, width: BusWidth, hz: u32) -> Result<(), MmcError> {
        let r = self.0.set_bus(width, hz);
        writeln!(MiniUart::steal(), "  set_bus {width:?} {hz} Hz: {r:?}").ok();
        r
    }

    fn supports_mmc(&self) -> bool {
        self.0.supports_mmc()
    }

    fn supports_bus_width(&self) -> BusWidth {
        self.0.supports_bus_width()
    }

    fn supports_frequency(&self) -> u32 {
        self.0.supports_frequency()
    }
}

/// Runs a future to completion by polling it in a loop. Fine here: the
/// driver's futures only wait by spinning.
fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    let mut led = gpio::Output::new(ACT_LED);
    let mut delay = timer::Delay;
    let mut uart = MiniUart::steal();
    loop {
        led.set_low().ok();
        delay.delay_ms(50);
        led.set_high().ok();
        delay.delay_ms(50);
        uart.poll_reset_request();
    }
}
