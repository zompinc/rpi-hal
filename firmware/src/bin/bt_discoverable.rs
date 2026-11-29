//! bt-classic on the Zero 2 W: brings the Bluetooth controller up
//! (`common/bt.rs`), then runs the bt-classic host stack over H4 on the
//! PL011. Discoverable and connectable as `rpi-hal`, it pairs (Just Works),
//! serves wireless Android Auto's RFCOMM record (channel 8) and echoes what
//! arrives on it, as bt-classic's ESP32 firmware does. Link keys live in RAM,
//! so a reset forgets bonds.

#![no_std]
#![no_main]

use core::fmt::Write as _;

use bt_classic::gap::{self, ClassOfDevice, ControllerInfo, audio_video, major, service};
use bt_classic::host::{self, Handler, Requests, RfcommTx, Stack};
use bt_classic::l2cap::ChannelEvent;
use bt_classic::rfcomm::Dlc;
use bt_classic::rfcomm_service_record;
use bt_classic::sdp::{DataElement, ServiceRecord};
use bt_classic::security::{MemoryKeyStore, Notice, SecurityConfig};
use bt_classic::transport::SplitAcl;
use bt_hci::controller::ExternalController;
use bt_hci_serial::SerialTransport;
use embassy_executor::Spawner;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_time::Timer;
use log::{info, warn};
use rpi_hal::mini_uart::MiniUart;
use rpi_hal::pl011::{Pl011Rx, Pl011Tx};

#[path = "common/bt.rs"]
mod bt;

/// Wireless Android Auto's RFCOMM service.
const ANDROID_AUTO: u128 = 0x4de1_7a00_52cb_11e6_bdf4_0800_200c_9a66;
/// The channel Android Auto's record names.
const AA_CHANNEL: u8 = 8;

static AA_WIRELESS: ServiceRecord<'static> = rfcomm_service_record!(
    handle: 0x0001_0001,
    classes: [DataElement::Uuid128(ANDROID_AUTO)],
    channel: AA_CHANNEL,
    name: "AA Wireless",
);

static RECORDS: [ServiceRecord<'static>; 1] = [AA_WIRELESS];

/// HCI over H4 on the PL011, with ACL packets kept within bt-hci's read
/// buffer (a BR/EDR ACL packet is up to 1021 bytes plus headers).
type Hci = ExternalController<SplitAcl<SerialTransport<NoopRawMutex, Pl011Rx, Pl011Tx>, 1028>, 4>;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(
        uart,
        "\nrpi-hal {} bt_discoverable",
        env!("FIRMWARE_VERSION")
    )
    .ok();
    log::set_logger(&LOGGER).ok();
    log::set_max_level(match option_env!("AA_LOG") {
        Some("debug") => log::LevelFilter::Debug,
        Some("trace") => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    });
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
        info!("idle {}.{}%", permille / 10, permille % 10);
        last = now;
    }
}

#[embassy_executor::task]
async fn app() {
    let mut uart = MiniUart::steal();
    // Blocking, for about 0.64 s: nothing else needs the executor yet.
    let hci_uart = match bt::bring_up(&mut uart) {
        Ok(hci_uart) => hci_uart,
        Err(failure) => {
            writeln!(uart, "FAIL: {failure}").ok();
            return;
        }
    };
    let (rx, tx) = hci_uart.split();
    let hci: Hci = ExternalController::new(SplitAcl::new(SerialTransport::new(rx, tx)));

    let config = gap::Config {
        name: "rpi-hal",
        class_of_device: ClassOfDevice::new(
            service::AUDIO,
            major::AUDIO_VIDEO,
            audio_video::WEARABLE_HEADSET,
        ),
        uuid16: &[],
        uuid128: &[ANDROID_AUTO],
        discoverable: true,
        connectable: true,
        secure_connections: true,
    };
    let mut stack = Stack::new(
        SecurityConfig::default(),
        &RECORDS,
        MemoryKeyStore::<4>::new(),
    );
    stack.rfcomm.register(AA_CHANNEL);

    let mut handler = Echo;
    let requests = Requests::new();
    let error = host::run(&hci, &mut stack, &config, &mut handler, &requests).await;
    writeln!(uart, "FAIL: controller stopped: {error:?}").ok();
}

/// Logs progress and echoes RFCOMM data.
struct Echo;

impl Handler for Echo {
    fn ready(&mut self, info: &ControllerInfo) {
        info!(
            "ready at {:02X?}, ACL buffers {} x {} bytes",
            info.bd_addr.raw(),
            info.total_num_acl_data_packets,
            info.acl_data_packet_length
        );
    }

    fn channel(&mut self, event: ChannelEvent) {
        info!("L2CAP {event:?}");
    }

    fn events_dropped(&mut self, count: u32) {
        warn!("{count} event(s) dropped");
    }

    fn notice(&mut self, notice: Notice) {
        info!("{notice:?}");
    }

    fn rfcomm_opened(&mut self, dlc: Dlc, _tx: &mut RfcommTx<'_>) {
        info!("RFCOMM channel {} opened", dlc.channel());
    }

    fn rfcomm_data(&mut self, dlc: Dlc, data: &[u8], tx: &mut RfcommTx<'_>) {
        info!("RFCOMM channel {}: {} byte(s)", dlc.channel(), data.len());
        if let Err(e) = tx.send(dlc, data) {
            warn!("echo dropped: {e:?}");
        }
    }

    fn rfcomm_closed(&mut self, dlc: Dlc) {
        info!("RFCOMM channel {} closed", dlc.channel());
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
