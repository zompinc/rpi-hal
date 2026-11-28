//! WiFi bring-up shared by the WiFi programs: powers the chip, starts
//! `cyw43` over [`Sdhci`] with the CYW43436 firmware, spawns its runner and
//! loads the CLM. Also a `log` backend on the console and a panic handler.

use core::fmt::Write;
use cyw43::{A4, Aligned};
use embassy_executor::Spawner;
use embassy_time::Timer;
use embedded_hal::{delay::DelayNs, digital::OutputPin};
use rpi_hal::{gpio, mini_uart::MiniUart, sdhci::Sdhci, timer};
use static_cell::StaticCell;

const WL_ON: u8 = 41;
const WIFI_LPO_CLK: u8 = 43;
const SDIO_HZ: u32 = 25_000_000;

// From scripts/fetch-wifi-firmware.sh, in the repository's artifacts/.
static FIRMWARE: &Aligned<A4, [u8]> = &Aligned(*include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../artifacts/wifi/brcmfmac43436-sdio.bin"
)));
static CLM: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../artifacts/wifi/brcmfmac43436-sdio.clm_blob"
));
static NVRAM: &Aligned<A4, [u8]> = &Aligned(*include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../artifacts/wifi/nvram.bin"
)));

type Runner = cyw43::Runner<'static, cyw43::SdioBus<Sdhci>, cyw43::Cyw43430>;

/// Brings the chip up and returns its control handle and network device.
pub async fn start(
    spawner: Spawner,
) -> Result<(cyw43::Control<'static>, cyw43::NetDriver<'static>), &'static str> {
    static STATE: StaticCell<cyw43::State> = StaticCell::new();
    let mut uart = MiniUart::steal();

    // The 32 kHz sleep clock on GPCLK2, then a power cycle through WL_ON.
    gpio::set_pull(WIFI_LPO_CLK, gpio::Pull::None);
    gpio::set_function(WIFI_LPO_CLK, gpio::Function::Alt0);
    let mut wl_on = gpio::Output::new(WL_ON);
    wl_on.set_low().ok();
    timer::Delay.delay_ms(20);
    wl_on.set_high().ok();
    Timer::after_millis(250).await;

    let bus = Sdhci::new().map_err(|_| "no SDHCI base clock")?;
    let state = STATE.init(cyw43::State::new());

    let start = timer::now_us();
    let (net, mut control, runner) = cyw43::new_43430_sdio(state, bus, FIRMWARE, NVRAM, SDIO_HZ)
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
    config.country = cyw43::countries::UNITED_STATES;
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
    Ok((control, net))
}

#[embassy_executor::task]
async fn wifi_runner(runner: Runner) -> ! {
    runner.run().await
}

/// Starts the console and sends `log` records (from `cyw43`) to it.
pub fn init_console(name: &str) {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} {name}", env!("FIRMWARE_VERSION")).ok();
    log::set_logger(&LOGGER).ok();
    log::set_max_level(log::LevelFilter::Info);
}

/// Keeps the program resettable from the host once its work is done.
pub async fn idle() -> ! {
    let mut uart = MiniUart::steal();
    loop {
        uart.poll_reset_request();
        Timer::after_millis(100).await;
    }
}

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
