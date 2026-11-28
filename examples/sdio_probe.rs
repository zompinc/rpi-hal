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
use sdio::{MmcError, sdio::SdioCard};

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
    let mut card = SdioCard::new(bus, timer::Delay, 25_000_000).await?;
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
    if id & 0xFFFF == 0xA9A6 {
        Ok(())
    } else {
        Err(MmcError::Other)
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
    loop {
        led.set_low().ok();
        delay.delay_ms(50);
        led.set_high().ok();
        delay.delay_ms(50);
    }
}
