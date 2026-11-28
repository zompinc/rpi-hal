//! Brings up the WiFi chip with embassy's `cyw43` and starts a WPA2 access
//! point, `rpi-hal-test` on channel 6, which stays up until reset. See
//! `wifi_scan` for what it needs.

#![no_std]
#![no_main]

#[path = "common/wifi.rs"]
mod wifi;

use core::fmt::Write;
use embassy_executor::Spawner;
use rpi_hal::{mini_uart::MiniUart, timer};

const SSID: &str = "rpi-hal-test";
const PASSPHRASE: &str = "rpi-hal-test-pass";
const CHANNEL: u8 = 6;

rpi_hal::entry!(main);

fn main() -> ! {
    wifi::init_console("wifi_ap");
    rpi_hal::embassy::run(|spawner| spawner.spawn(app(spawner).unwrap()));
}

#[embassy_executor::task]
async fn app(spawner: Spawner) {
    let mut uart = MiniUart::steal();
    match wifi::start(spawner).await {
        Ok((mut control, _net)) => {
            let start = timer::now_us();
            control.start_ap_wpa2(SSID, PASSPHRASE, CHANNEL).await;
            writeln!(
                uart,
                "AP UP: {SSID} on channel {CHANNEL}, started in {} ms, {} ms after power-on",
                (timer::now_us() - start) / 1000,
                timer::now_us() / 1000
            )
            .ok();
            // Keeps `control`, and with it the AP, alive.
            wifi::idle().await;
        }
        Err(e) => {
            writeln!(uart, "FAIL: {e}").ok();
            wifi::idle().await;
        }
    }
}
