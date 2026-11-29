//! A USB serial port (CDC-ACM) on the micro-USB data port, through
//! `rpi_hal::usb` and `embassy-usb`: it echoes what the host sends, and
//! reports on the console when the host opens and closes it. Plug the port
//! marked USB (not PWR) into a computer: it appears as a COM port or
//! `/dev/ttyACM*`. The USB IDs are embassy's test ones (`c0de:cafe`).

#![no_std]
#![no_main]

use core::fmt::Write;

use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_time::Timer;
use embassy_usb::Builder;
use embassy_usb::class::cdc_acm::device::{CdcAcmClass, Config as CdcAcmConfig, State};
use embassy_usb::driver::EndpointError;
use rpi_hal::mini_uart::MiniUart;
use rpi_hal::usb;

static USB_STATE: usb::State = usb::new_state();

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} usb_serial", env!("FIRMWARE_VERSION")).ok();
    rpi_hal::embassy::run(|spawner: Spawner| {
        spawner.spawn(reset_watch().unwrap());
        spawner.spawn(heartbeat().unwrap());
        spawner.spawn(app().unwrap());
    });
}

/// Every 10 s, how much of that time the core spent asleep.
#[embassy_executor::task]
async fn heartbeat() -> ! {
    let mut last = (rpi_hal::timer::now_us(), rpi_hal::embassy::idle_stats().1);
    loop {
        Timer::after_secs(10).await;
        let now = (rpi_hal::timer::now_us(), rpi_hal::embassy::idle_stats().1);
        let permille = (now.1 - last.1) * 1000 / (now.0 - last.0).max(1);
        writeln!(
            MiniUart::steal(),
            "idle {}.{}%",
            permille / 10,
            permille % 10
        )
        .ok();
        last = now;
    }
}

#[embassy_executor::task]
async fn app() {
    let mut uart = MiniUart::steal();
    let mut ep_out_buffer = [0u8; 256];
    let driver = match usb::driver(&USB_STATE, &mut ep_out_buffer, usb::Config::default()) {
        Ok(driver) => driver,
        Err(e) => {
            writeln!(uart, "FAIL: {e}").ok();
            return;
        }
    };

    let mut config = embassy_usb::Config::new(0xc0de, 0xcafe);
    config.manufacturer = Some("Zomp");
    config.product = Some("rpi-hal usb_serial");
    config.serial_number = Some("0001");

    let mut config_descriptor = [0; 256];
    let mut bos_descriptor = [0; 256];
    let mut control_buf = [0; 64];
    let mut state = State::new();
    let mut builder = Builder::new(
        driver,
        config,
        &mut config_descriptor,
        &mut bos_descriptor,
        &mut [],
        &mut control_buf,
    );
    let mut class = CdcAcmClass::new(&mut builder, &mut state, CdcAcmConfig::new());
    let mut device = builder.build();
    writeln!(uart, "USB device started; waiting for a host").ok();

    let echo = async {
        loop {
            class.wait_connection().await;
            writeln!(MiniUart::steal(), "host opened the port").ok();
            let bytes = echo(&mut class).await;
            writeln!(
                MiniUart::steal(),
                "host closed the port after {bytes} byte(s)"
            )
            .ok();
        }
    };
    join(device.run(), echo).await;
}

/// Echoes packets until the host closes the port, and returns the bytes
/// echoed.
async fn echo<'d>(class: &mut CdcAcmClass<'d, usb::Driver<'d>>) -> u64 {
    let mut buf = [0; 64];
    let mut total = 0;
    loop {
        let n = match class.read_packet(&mut buf).await {
            Ok(n) => n,
            Err(EndpointError::BufferOverflow) => continue,
            Err(_) => return total,
        };
        if class.write_packet(&buf[..n]).await.is_err() {
            return total;
        }
        total += n as u64;
    }
}

/// Resets the board when the host asks (see `MiniUart::poll_reset_request`).
#[embassy_executor::task]
async fn reset_watch() -> ! {
    let mut uart = MiniUart::steal();
    loop {
        uart.poll_reset_request();
        Timer::after_millis(50).await;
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
