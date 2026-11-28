//! Brings up the WiFi chip with embassy's `cyw43` over [`Sdhci`] and lists
//! the access points it can see.
//!
//! Needs the chip's firmware (`scripts/fetch-wifi-firmware.sh`) and a `cyw43`
//! with BCM43430 support (see `.cargo/local-embassy.toml.example`):
//!
//! ```text
//! cargo --config .cargo/local-embassy.toml run --release --features embassy --example wifi_scan
//! ```

#![no_std]
#![no_main]

use core::fmt::Write;
use cyw43::{A4, Aligned};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_hal::{delay::DelayNs, digital::OutputPin};
use rpi_hal::{gpio, mini_uart::MiniUart, sdhci::Sdhci, timer};
use static_cell::StaticCell;

const WL_ON: u8 = 41;
const WIFI_LPO_CLK: u8 = 43;
const SDIO_HZ: u32 = 25_000_000;

static FIRMWARE: &Aligned<A4, [u8]> =
    &Aligned(*include_bytes!("../artifacts/wifi/brcmfmac43436-sdio.bin"));
static CLM: &[u8] = include_bytes!("../artifacts/wifi/brcmfmac43436-sdio.clm_blob");
static NVRAM: &Aligned<A4, [u8]> = &Aligned(*include_bytes!("../artifacts/wifi/nvram.bin"));

type Runner = cyw43::Runner<'static, cyw43::SdioBus<Sdhci>, cyw43::Cyw43430>;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal wifi_scan").ok();
    log::set_logger(&LOGGER).ok();
    log::set_max_level(log::LevelFilter::Info);
    rpi_hal::embassy::run(|spawner| spawner.spawn(app(spawner).unwrap()));
}

#[embassy_executor::task]
async fn app(spawner: Spawner) {
    let mut uart = MiniUart::steal();
    match scan(spawner).await {
        Ok(n) => writeln!(uart, "PASS: {n} access points").ok(),
        Err(e) => writeln!(uart, "FAIL: {e}").ok(),
    };
    loop {
        uart.poll_reset_request();
        Timer::after_millis(100).await;
    }
}

async fn scan(spawner: Spawner) -> Result<usize, &'static str> {
    let mut uart = MiniUart::steal();

    // Sleep clock and power, as in sdio_probe.
    gpio::set_pull(WIFI_LPO_CLK, gpio::Pull::None);
    gpio::set_function(WIFI_LPO_CLK, gpio::Function::Alt0);
    let mut wl_on = gpio::Output::new(WL_ON);
    wl_on.set_low().ok();
    timer::Delay.delay_ms(20);
    wl_on.set_high().ok();
    Timer::after_millis(250).await;

    let bus = Sdhci::new().map_err(|_| "no SDHCI base clock")?;
    static STATE: StaticCell<cyw43::State> = StaticCell::new();
    let state = STATE.init(cyw43::State::new());

    let start = timer::now_us();
    let (_net, mut control, runner) = cyw43::new_43430_sdio(state, bus, FIRMWARE, NVRAM, SDIO_HZ)
        .await
        .map_err(|_| "cyw43 init failed")?;
    writeln!(
        uart,
        "firmware up in {} ms",
        (timer::now_us() - start) / 1000
    )
    .ok();
    spawner.spawn(wifi_runner(runner).map_err(|_| "spawn failed")?);

    // Raspberry Pi's CLM for this chip has no worldwide "XX" (its NVRAM says
    // ccode=ALL), so the default country fails with BCME_BADARG: name one.
    let mut config = cyw43::Config::default();
    config.country = cyw43::countries::CANADA;
    control.init(CLM, config).await;
    let mac = control.address().await;
    writeln!(
        uart,
        "MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, ready in {} ms",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        (timer::now_us() - start) / 1000
    )
    .ok();

    let mut scanner = control.scan(cyw43::ScanOptions::default()).await;
    let mut count = 0;
    let deadline = embassy_time::Instant::now() + Duration::from_secs(15);
    while let Some(bss) = scanner.next().await {
        let ssid =
            core::str::from_utf8(&bss.ssid[..usize::from(bss.ssid_len).min(32)]).unwrap_or("?");
        writeln!(uart, "  {:>4} dBm  ch {:>3}  {ssid}", bss.rssi, bss.ctl_ch).ok();
        count += 1;
        if embassy_time::Instant::now() > deadline {
            break;
        }
    }
    Ok(count)
}

#[embassy_executor::task]
async fn wifi_runner(runner: Runner) -> ! {
    runner.run().await
}

/// Sends `log` records to the console.
struct ConsoleLogger;
static LOGGER: ConsoleLogger = ConsoleLogger;

impl log::Log for ConsoleLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        writeln!(
            MiniUart::steal(),
            "[{:>5}] {}",
            record.level(),
            record.args()
        )
        .ok();
    }

    fn flush(&self) {}
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = MiniUart::steal();
    writeln!(uart, "PANIC: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
