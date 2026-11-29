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
// Registers software HMAC-SHA1 and AES with embassy-crypto, for cyw43's
// host-side WPA2 handshake.
use embassy_crypto_rustcrypto as _;

const WL_ON: u8 = 41;
const WIFI_LPO_CLK: u8 = 43;
/// The SDIO clock (`AA_SDIO_MHZ` at build time); above 25 MHz the card is
/// switched to high speed.
const SDIO_HZ: u32 = match option_env!("AA_SDIO_MHZ") {
    Some(s) if s.len() == 2 => {
        let b = s.as_bytes();
        ((b[0] - b'0') as u32 * 10 + (b[1] - b'0') as u32) * 1_000_000
    }
    _ => 25_000_000,
};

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

/// Packets that can wait between the driver and the IP stack, each way.
/// cyw43's default of 4 drops most of a busy link's traffic (2 Mbit/s). It
/// must hold a full TCP window of segments (about 45 for `wifi_ap`'s 64 KiB),
/// or a burst overflows it. The IP stack's packet pool must hold more than
/// this, or the queue can take every buffer and leave none to answer with.
/// `AA_QUEUE` at build time.
pub const QUEUE: usize = parse_usize(option_env!("AA_QUEUE"), 64);

/// A decimal number from a build-time setting, or `default` when unset or
/// empty.
pub const fn parse_usize(s: Option<&str>, default: usize) -> usize {
    let Some(s) = s else { return default };
    if s.is_empty() {
        return default;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut n = 0;
    while i < bytes.len() {
        assert!(bytes[i].is_ascii_digit(), "not a number");
        n = n * 10 + (bytes[i] - b'0') as usize;
        i += 1;
    }
    n
}

/// Brings the chip up and returns its control handle and network device.
pub async fn start(
    spawner: Spawner,
) -> Result<(cyw43::Control<'static>, cyw43::NetDriver<'static>), &'static str> {
    static STATE: StaticCell<cyw43::State<QUEUE, QUEUE>> = StaticCell::new();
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
        "MAC {}, ready in {} ms",
        Mac(mac),
        (timer::now_us() - start) / 1000
    )
    .ok();
    Ok((control, net))
}

/// A MAC address, printed as `aa:bb:cc:dd:ee:ff`.
pub struct Mac(pub [u8; 6]);

impl core::fmt::Display for Mac {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let m = self.0;
        write!(
            f,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        )
    }
}

#[embassy_executor::task]
async fn wifi_runner(runner: Runner) -> ! {
    runner.run().await
}

/// Starts the console and sends `log` records (from `cyw43`) to it, at Info
/// or at the level `AA_LOG` names at build time (`debug`, `trace`).
pub fn init_console(name: &str) {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} {name}", env!("FIRMWARE_VERSION")).ok();
    log::set_logger(&LOGGER).ok();
    let level = match option_env!("AA_LOG") {
        Some("debug") => log::LevelFilter::Debug,
        Some("trace") => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    };
    log::set_max_level(level);
}

/// Waits forever, keeping whatever the caller holds (such as the control
/// handle) alive.
pub async fn idle() -> ! {
    core::future::pending().await
}

/// Resets the board when the host asks (see `MiniUart::poll_reset_request`).
/// Spawn it first, so a program stuck elsewhere stays resettable. It is the
/// console's only reader.
#[embassy_executor::task]
pub async fn reset_watch() -> ! {
    let mut uart = MiniUart::steal();
    loop {
        uart.poll_reset_request();
        Timer::after_millis(50).await;
    }
}

/// Received packets `cyw43` dropped because the packet pool was empty. It
/// logs a warning for each, and printing those at 115200 baud would cost
/// more time than the drops themselves, so they are counted instead.
pub static RX_DROPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

struct ConsoleLogger;
static LOGGER: ConsoleLogger = ConsoleLogger;

impl log::Log for ConsoleLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if record
            .args()
            .as_str()
            .is_some_and(|m| m.starts_with("packet pool empty"))
        {
            RX_DROPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            return;
        }
        // Only the first line: cyw43's debug records pretty-print whole
        // buffers, which at 115200 baud slows bring-up tenfold.
        let mut out = FirstLine {
            uart: MiniUart::steal(),
            done: false,
        };
        write!(out, "[{:>5}] {}", record.level(), record.args()).ok();
        out.uart.write_str("\n").ok();
    }

    fn flush(&self) {}
}

/// Passes text through to the console up to its first line break.
struct FirstLine {
    uart: MiniUart,
    done: bool,
}

impl Write for FirstLine {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if self.done {
            return Ok(());
        }
        match s.find('\n') {
            Some(i) => {
                self.done = true;
                self.uart.write_str(&s[..i])
            }
            None => self.uart.write_str(s),
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = MiniUart::steal();
    writeln!(uart, "PANIC: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
