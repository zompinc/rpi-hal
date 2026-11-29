//! The wireless Android Auto dongle's WiFi side: an access point with the
//! dongle's network at `10.0.0.1/24`, a DHCP server for the phone, and a TCP
//! sink on the relay's port (5288) that reports how fast data arrives. It
//! matches aa-dongle's ESP32-S3 stand-in (`firmware/zero-s3/src/net.rs`).
//!
//! Build-time settings: `AA_WIFI_SSID` and `AA_WIFI_PASSWORD` (default
//! `AAWirelessDongle` and `ConnectAAWirelessDongle`), and `AA_WIFI_OPEN` to
//! start an open network instead of WPA2. See `wifi_scan` for what it needs.

#![no_std]
#![no_main]

#[path = "common/wifi.rs"]
mod wifi;

use core::fmt::Write;
use core::sync::atomic::Ordering;
use embassy_executor::Spawner;
use embassy_net::iface::dhcpv4_server::DhcpServerConfig;
use embassy_net::tcp::{TcpListener, TcpSocket};
use embassy_net::wire::{IpCidr, Ipv4Addr};
use embassy_net::{Stack, StackStorage, StaticPool};
use embassy_time::{Duration, Instant, Timer};
use rpi_hal::{mailbox, mini_uart::MiniUart, rng::Rng, timer, watchdog};
use static_cell::{ConstStaticCell, StaticCell};

const SSID: &str = match option_env!("AA_WIFI_SSID") {
    Some(s) => s,
    None => "AAWirelessDongle",
};
const PASSWORD: &str = match option_env!("AA_WIFI_PASSWORD") {
    Some(s) => s,
    None => "ConnectAAWirelessDongle",
};
const OPEN: bool = option_env!("AA_WIFI_OPEN").is_some();
/// Upstream's hostapd channel.
const CHANNEL: u8 = 6;

/// The dongle's address, which the phone is told to connect to.
const ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
/// Phone plus spares, like aa-dongle's ESP32-S3.
const LEASES: (Ipv4Addr, Ipv4Addr) = (Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 5));
/// The relay's port.
const RELAY_PORT: u16 = 5288;
/// Packet buffers shared by the WiFi driver and the IP stack
/// (`AA_PACKET_BUFFERS` at build time): twice the driver's queue. With no
/// more than the queue, the link stalled within seconds.
const PACKET_BUFFERS: usize = wifi::parse_usize(option_env!("AA_PACKET_BUFFERS"), 2 * wifi::QUEUE);
const _: () = assert!(
    PACKET_BUFFERS > wifi::QUEUE,
    "the packet pool must outnumber cyw43's queue, or the queue can starve the stack"
);
/// The relay socket's receive buffer, which is the TCP window the phone
/// sees (`AA_TCP_RX_KIB` at build time, in KiB). An Android tablet sent
/// 16.4 Mbit/s with 16 KiB, 24.6 with 32 and 30 with 64.
const TCP_RX: usize = wifi::parse_usize(option_env!("AA_TCP_RX_KIB"), 64) * 1024;

static STORAGE: StaticCell<StackStorage> = StaticCell::new();
static POOL: ConstStaticCell<
    StaticPool<{ cyw43::RX_BUF_SIZE }, PACKET_BUFFERS, { cyw43::RX_BUF_ALIGN }>,
> = ConstStaticCell::new(StaticPool::new());
static DEVICE: StaticCell<cyw43::NetDriver<'static>> = StaticCell::new();

rpi_hal::entry!(main);

fn main() -> ! {
    wifi::init_console("wifi_ap");
    rpi_hal::embassy::run(|spawner| {
        spawner.spawn(wifi::reset_watch().unwrap());
        // From the start, so a stall in bring-up shows what the bus is doing.
        spawner.spawn(bus_stats().unwrap());
        spawner.spawn(app(spawner).unwrap());
    });
}

#[embassy_executor::task]
async fn app(spawner: Spawner) {
    let mut uart = MiniUart::steal();
    // Bring-up used to hang in a third of boots (cyw43 lost an ioctl reply's
    // interrupt; fixed by embassy-rs/embassy#7681). If the access point is
    // ever not up in 15 s, the hardware watchdog resets the board to try
    // again; it works even if a hang stops timers.
    watchdog::arm(15_000);
    let (mut control, device) = match wifi::start(spawner).await {
        Ok(up) => up,
        Err(e) => {
            writeln!(uart, "FAIL: {e}").ok();
            wifi::idle().await
        }
    };

    let start = timer::now_us();
    if OPEN {
        control.start_ap_open(SSID, CHANNEL).await;
    } else {
        // Raspberry Pi's firmware has no authenticator of its own, so the
        // 4-way handshake runs here. The PMK takes 8192 SHA-1 rounds: derive
        // it once.
        let pmk = cyw43::wpa2_pmk(PASSWORD, SSID);
        writeln!(
            uart,
            "PMK derived in {} ms",
            (timer::now_us() - start) / 1000
        )
        .ok();
        let mut seed = [0u8; 32];
        Rng::new().fill_bytes(&mut seed);
        control
            .start_ap_wpa2_host_auth(SSID, &pmk, seed, CHANNEL)
            .await;
    }
    let bssid = control.address().await;
    watchdog::disarm();
    writeln!(
        uart,
        "AP UP: {SSID:?} ({}) on channel {CHANNEL}, BSSID {}, started in {} ms, {} ms after boot",
        if OPEN { "open" } else { "WPA2" },
        wifi::Mac(bssid),
        (timer::now_us() - start) / 1000,
        timer::now_us() / 1000
    )
    .ok();

    let seed = Rng::new().next_u64();
    let (stack, runner) = Stack::new(STORAGE.init(StackStorage::new()), POOL.take(), seed);
    let iface = stack
        .add_iface_borrowed(DEVICE.init(device))
        .expect("add the WiFi interface");
    iface
        .add_ip_addr(IpCidr::new(ADDRESS.into(), 24))
        .expect("set the address");
    // Leases for 12 hours like upstream's dnsmasq, with no router or DNS: the
    // network has no internet, and the phone reaches the dongle directly.
    let mut dhcp = DhcpServerConfig::new(LEASES.0, LEASES.1);
    dhcp.lease_duration = Duration::from_secs(12 * 3600);
    // The only server on its network: a phone that rejoins after the dongle
    // restarted asks to keep its address (INIT-REBOOT), and must get an
    // answer, or it drops the address after about 20 s and the relay with it.
    dhcp.authoritative = true;
    iface
        .set_dhcpv4_server(Some(dhcp))
        .expect("start the DHCP server");
    spawner.spawn(run_stack(runner).unwrap());
    writeln!(
        uart,
        "network up at {ADDRESS}/24, {PACKET_BUFFERS} packet buffers, queue {}",
        wifi::QUEUE
    )
    .ok();

    spawner.spawn(relay_sink(stack).unwrap());
    // Keeps `control`, and with it the AP, alive.
    wifi::idle().await;
}

#[embassy_executor::task]
async fn run_stack(mut runner: embassy_net::Runner<'static>) -> ! {
    runner.run().await
}

/// Prints the SDIO bus counters once a second: if the network stops while
/// commands still flow, the bus is fine and the stall is above it.
#[embassy_executor::task]
async fn bus_stats() -> ! {
    use rpi_hal::sdhci::STATS;
    let mut uart = MiniUart::steal();
    let mut last = 0;
    let mut last_idle = (timer::now_us(), rpi_hal::embassy::idle_stats().1);
    loop {
        Timer::after_secs(1).await;
        let idle = (timer::now_us(), rpi_hal::embassy::idle_stats().1);
        let idle_permille = (idle.1 - last_idle.1) * 1000 / (idle.0 - last_idle.0).max(1);
        last_idle = idle;
        let commands = STATS.commands.load(Ordering::Relaxed);
        let mhz = |c| mailbox::measured_clock_rate(c).map_or(0, |hz| hz / 1_000_000);
        let (scheduled, next_due) = rpi_hal::embassy::timer_stats();
        let next_in_ms = next_due
            .checked_sub(timer::now_us())
            .map_or(-1, |us| i64::try_from(us / 1000).unwrap_or(i64::MAX));
        writeln!(
            uart,
            "bus: {} cmd/s, {} errors (last irq {:#010x}), {} timeouts, {} rx drops; arm {} MHz, \
             core {} MHz; timers: {scheduled} scheduled, next in {next_in_ms} ms; idle {}.{}%",
            commands.wrapping_sub(last),
            STATS.errors.load(Ordering::Relaxed),
            STATS.last_error_irq.load(Ordering::Relaxed),
            STATS.timeouts.load(Ordering::Relaxed),
            wifi::RX_DROPS.load(Ordering::Relaxed),
            mhz(mailbox::Clock::Arm),
            mhz(mailbox::Clock::Core),
            idle_permille / 10,
            idle_permille % 10
        )
        .ok();
        last = commands;
    }
}

/// Accepts connections on the relay's port and throws the data away,
/// reporting the rate once a second and the totals when the sender closes.
#[embassy_executor::task]
async fn relay_sink(stack: Stack<'static>) -> ! {
    static RX: ConstStaticCell<[u8; TCP_RX]> = ConstStaticCell::new([0; TCP_RX]);
    static TX: ConstStaticCell<[u8; 1024]> = ConstStaticCell::new([0; 1024]);
    let (rx, tx) = (RX.take(), TX.take());
    let mut uart = MiniUart::steal();
    let mut buf = [0u8; 4096];
    let mut listener = TcpListener::new(stack).expect("a TCP listener");
    listener
        .listen(RELAY_PORT)
        .expect("listen on the relay port");
    loop {
        let Ok(token) = listener.accept().await else {
            continue;
        };
        let Ok(mut socket) = TcpSocket::new(stack, &mut rx[..], &mut tx[..]) else {
            continue;
        };
        if socket.accept(token).await.is_err() {
            continue;
        }
        writeln!(uart, "relay: connection from {:?}", socket.remote_addr()).ok();
        wifi::RX_DROPS.store(0, Ordering::Relaxed);
        let start = Instant::now();
        let (mut total, mut window, mut window_start) = (0u64, 0u64, start);
        let (mut min_kbps, mut max_kbps) = (u64::MAX, 0u64);
        loop {
            match socket.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total += n as u64;
                    window += n as u64;
                }
            }
            let elapsed = window_start.elapsed();
            if elapsed >= Duration::from_secs(1) {
                let kbps = window * 8 / elapsed.as_millis().max(1);
                min_kbps = min_kbps.min(kbps);
                max_kbps = max_kbps.max(kbps);
                writeln!(
                    uart,
                    "relay: {kbps} kbit/s, {} drops so far",
                    wifi::RX_DROPS.load(Ordering::Relaxed)
                )
                .ok();
                (window, window_start) = (0, Instant::now());
            }
        }
        let ms = start.elapsed().as_millis().max(1);
        writeln!(
            uart,
            "relay: closed after {} KiB in {}.{:03} s, average {} kbit/s, per-second min {} max {}, \
             {} packets dropped (pool of {PACKET_BUFFERS})",
            total / 1024,
            ms / 1000,
            ms % 1000,
            total * 8 / ms,
            if min_kbps == u64::MAX { 0 } else { min_kbps },
            max_kbps,
            wifi::RX_DROPS.load(Ordering::Relaxed)
        )
        .ok();
    }
}
