//! Brings up the WiFi chip with embassy's `cyw43` and lists the access
//! points it can see.
//!
//! Needs the chip's firmware (`scripts/fetch-wifi-firmware.sh`) and a `cyw43`
//! with BCM43430 support (see `.cargo/local-embassy.toml.example`):
//!
//! ```text
//! cargo --config .cargo/local-embassy.toml run --release --features rpi-hal-firmware/wifi --bin wifi_scan
//! ```

#![no_std]
#![no_main]

#[path = "common/wifi.rs"]
mod wifi;

use core::fmt::Write;
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant};
use rpi_hal::mini_uart::MiniUart;

rpi_hal::entry!(main);

fn main() -> ! {
    wifi::init_console("wifi_scan");
    rpi_hal::embassy::run(|spawner| spawner.spawn(app(spawner).unwrap()));
}

#[embassy_executor::task]
async fn app(spawner: Spawner) {
    let mut uart = MiniUart::steal();
    match scan(spawner).await {
        Ok(n) => writeln!(uart, "PASS: {n} access points").ok(),
        Err(e) => writeln!(uart, "FAIL: {e}").ok(),
    };
    wifi::idle().await;
}

async fn scan(spawner: Spawner) -> Result<usize, &'static str> {
    let mut uart = MiniUart::steal();
    let (mut control, _net) = wifi::start(spawner).await?;

    let mut scanner = control.scan(cyw43::ScanOptions::default()).await;
    let mut count = 0;
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(bss) = scanner.next().await {
        let ssid =
            core::str::from_utf8(&bss.ssid[..usize::from(bss.ssid_len).min(32)]).unwrap_or("?");
        writeln!(uart, "  {:>4} dBm  ch {:>3}  {ssid}", bss.rssi, bss.ctl_ch).ok();
        count += 1;
        if Instant::now() > deadline {
            break;
        }
    }
    Ok(count)
}
