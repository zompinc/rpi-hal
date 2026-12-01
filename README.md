# rpi-hal

Bare-metal Rust drivers for the Raspberry Pi Zero 2 W (BCM2710, Cortex-A53), no Linux. The goal is a board that boots in well under a second and runs the WiFi, Bluetooth Classic and USB device sides of a wireless Android Auto dongle.

## Status

| Piece                                    | State                                                                                  |
| ---------------------------------------- | -------------------------------------------------------------------------------------- |
| Boot (`_start`, linker script, `entry!`) | Works on hardware                                                                      |
| GPIO, system timer, mini UART console    | Works on hardware                                                                      |
| Mailbox (firmware clock queries)         | Works on hardware                                                                      |
| SDHCI `MmcBus` for embassy's `cyw43`     | Brings up the WiFi chip over 4-bit SDIO at 25 MHz and reads its chip ID (`sdio_probe`) |
| Serial chainloader and `cargo run`       | Works on hardware                                                                      |
| MMU and caches                           | Identity map, RAM cached; needed for atomics                                           |
| Interrupts and exception reports         | Works on hardware (`rpi_hal::irq`, `irq_probe`)                                        |
| embassy executor and time driver         | Sleeps when idle, woken by interrupts (`embassy` feature, `idle_probe`)                |
| WiFi via `cyw43`                         | Scan, and the dongle's WPA2 access point at 30-35 Mbit/s (`wifi_ap`)                   |
| PL011 UART for the Bluetooth HCI         | bt-classic on the patched controller: discoverable, pairs (`bt_discoverable`)          |
| DWC2 USB device for `embassy-usb`        | CDC-ACM echo at high speed, about 94 Mbit/s each way (`usb` feature, `usb_serial`)     |
| SD card (sdhost) and power-safe storage  | 4-bit 50 MHz, 13-21 MB/s reads; record store, in-place slots, tryboot (`sd_probe`)     |

Code runs at EL2 as the firmware hands it over, on core 0, with the MMU and caches on. `rpi_hal::irq` installs exception vectors there and routes the BCM2835's peripheral interrupts to EL2 (the firmware leaves `HCR_EL2.IMO` clear, which masks them). A fault prints its syndrome, return address and faulting address on the console instead of hanging. The embassy executor sleeps in `wfi` when no task is ready, with system timer channel 1 waking it for the next timer: `idle_probe` measured 99.9% of the time asleep with timer ticks within 1 µs. The PL011 and the SDHCI's wait for the WiFi chip wake on their interrupts too (with the `embassy` feature), so `bt_discoverable` idles at 99.9%, and `wifi_ap` at 98% with no traffic and about 40% while receiving 31 Mbit/s. The SDHCI's card interrupt needs its status enable cleared in the handler and set again on re-arm, as the SD host controller specification says; left set, the controller latches the interrupt and it fires about 650,000 times a second.

## Hardware notes

Read from a Zero 2 W (board revision `902120`) running Linux:

- WiFi and Bluetooth: **BCM43430B0** (brcmfmac `BCM43430/2`, SDIO ID `02d0:a9a6`), which is the CYW43436: Raspberry Pi's `brcmfmac43430b0-sdio` firmware files are links to the 43436 ones. Its cores sit where the CYW43439's do, with 512 KiB of SOCSRAM. Linux loads the Bluetooth patch `BCM43430B0.hcd`.
- The WiFi chip's SDIO bus is on the Arasan SDHCI at `0x3F300000`; the SD card uses `sdhost` at `0x3F202000`.
- Bluetooth HCI runs over the PL011 (`0x3F201000`). The debug console therefore uses the mini UART on GPIO 14 (TX) and 15 (RX).
- ACT LED: GPIO 29, active-low.

## Setup

Needs Rust with the bare-metal target and `cargo-binutils`, plus the `rpi-run` host tool:

```sh
rustup target add aarch64-unknown-none-softfloat
rustup component add llvm-tools
cargo install cargo-binutils
(cd tools/rpi-run && cargo install --path .)
pnpm install   # pre-commit hook
```

Wire a 3.3 V USB-UART adapter to the Pi: its RX to GPIO 14 (pin 8), TX to GPIO 15 (pin 10), GND to pin 6. Leave its power wire unconnected and power the Pi from its own PWR IN port.

## Run programs over serial

Make an SD card with the chainloader once:

```sh
scripts/build-image.sh chainloader
```

Format an SD card as FAT32, copy the contents of `artifacts/sd/` to its root and boot the Pi from it. The loader waits on the serial port, at 115200 baud like the console.

Then `cargo run` builds one of the programs in `firmware/` and runs it on the Pi:

```sh
cargo run --release --bin blink
cargo run --release --bin sdio_probe -- --until "PASS|FAIL"
```

The library is the crate at the root; the programs that boot on the Pi are the `rpi-hal-firmware` package in `firmware/`, which stamps their version from git (`version.json`) and prints it at boot.

`rpi-run` (cargo's runner for the Pi target) resets the running program back into the loader, sends the new one and prints the console with timestamps. It uses the only USB serial port present, or the one in `RPI_PORT` or `--port`. With `--until`, it exits 0 on the first line containing one of the `|`-separated texts and 1 after `--timeout` seconds (default 30).

A program can only be reset from the host if its main loop calls `MiniUart::poll_reset_request()`; otherwise power-cycle the Pi. Programs are sent at 921600 baud (`--baud` changes it), so a 550 KB program with the WiFi firmware loads in about 8 s.

## WiFi

The `embassy` feature adds `rpi_hal::embassy::run`, an executor with a time driver on the system timer. It needs `embassy-executor`'s custom-pender API from embassy's main branch (Rust 1.100, pinned in `rust-toolchain.toml`), and the WiFi programs (the firmware's `wifi` feature) need changes not released yet: BCM43430 support and configurable queue lengths in `cyw43` (embassy-rs/embassy#7673, #7676), and a DHCP server that answers clients it has no record of (embassy-rs/xarxa#53). All of them are merged upstream; `Cargo.toml`'s `[patch]` pins embassy's and xarxa's main branches to those commits, so a plain build works:

```sh
scripts/fetch-wifi-firmware.sh    # firmware, CLM and NVRAM into artifacts/wifi/
cargo run --release --features rpi-hal-firmware/wifi --bin wifi_scan
```

On the Zero 2 W the chip's firmware is up 121 ms after `cyw43` starts, and the chip is ready after about 0.9 s.

`wifi_ap` is the wireless Android Auto dongle's WiFi side: the access point `AAWirelessDongle` on channel 6 (its BSSID logged at start-up), the network `10.0.0.1/24` with a DHCP server leasing `10.0.0.2` to `.5` for 12 hours and no router or DNS, and a TCP sink on the relay's port, 5288, that reports the rate once a second. `AA_WIFI_SSID`, `AA_WIFI_PASSWORD` and `AA_WIFI_OPEN` set the network at build time. Measured over WPA2, sending TCP to the relay port: a Windows laptop 34.9 Mbit/s on average over a minute, an Android tablet 30 Mbit/s with no second below 24.8, both with no packets dropped. Getting there took:

- **A queue in `cyw43` that holds a TCP window** (64 packets instead of 4, `AA_QUEUE`). With 4, the receive queue overflows and the chip's packets are dropped: 2.4 Mbit/s. The relay socket's 64 KiB window (`AA_TCP_RX_KIB`) is about 45 full segments; a 16 KiB window gave the tablet 16.4 Mbit/s and 32 KiB gave 24.6.
- **A packet pool larger than that queue** (128 buffers, `AA_PACKET_BUFFERS`). With no more than the queue, it can take every buffer and leave the IP stack none to send ACKs with; the link stalls within seconds. A compile-time check enforces this.
- **Receive buffers with room for the firmware's headers** (embassy-rs/embassy#7682). Some full-size frames come with 12 bytes of BDC data offset where `cyw43` left room for 4; they didn't fit and were dropped, every maximum-size segment from the tablet.
- **An authoritative DHCP server.** A client that rejoins after the dongle restarted asks to keep its old address; a server that stays silent, as RFC 2131 lets a non-authoritative one, makes Windows drop that address after about 20 s, and every connection with it.
- **Clearing the chip's interrupt status before reading its frames, not after** (embassy-rs/embassy#7681). Clearing after also cleared the indication of a frame that arrived meanwhile, which then sat unread: bring-up of the access point hung in 10 of 30 boots, waiting for an ioctl reply. A hardware watchdog armed for 15 s around bring-up still resets the board if it ever hangs.
- **WiFi/Bluetooth coexistence off** (`btc_mode=0` in the NVRAM, set by `scripts/fetch-wifi-firmware.sh`). With Raspberry Pi's `btc_mode=1`, once a phone's BR/EDR link to the Pi is up, the phone's TCP stream to the access point stays under about 1 Mbit/s; Android Auto dropped within 70 s on every run. With 0, it runs at full rate and Bluetooth still pairs and connects.

Raspberry Pi's firmware for this chip is built for Linux, where `hostapd` and `wpa_supplicant` run the four-way handshake, so it has no built-in authenticator (the Pico W's CYW43439 firmware is built with `idauth`): with `start_ap_wpa2`, a client associates, then times out in the key exchange. So the handshake runs on the Pi, in `cyw43`'s `host-auth` feature (merged in embassy-rs/embassy#7679, not released yet): `wifi_ap` derives the PMK once at start-up (36 ms), seeds the nonces and group key from the hardware RNG and starts the access point with `start_ap_wpa2_host_auth`. CCMP costs nothing measurable: the open network ran at the same rate.

## Bluetooth

The Bluetooth controller in the same chip talks HCI over H4 on the PL011 (`rpi_hal::pl011`): GPIO 32 and 33 with RTS/CTS on 30 and 31, power on GPIO 42, and the 32 kHz sleep clock the WiFi side also uses. `pl011::Pl011` implements `embedded-io` and `embedded-io-async`, and splits into receive and transmit halves for `bt-hci-serial`'s H4 transport, which is what [bt-classic](https://github.com/zompinc/bt-classic) runs on.

```sh
scripts/fetch-bt-firmware.sh    # Broadcom's patch into artifacts/bt/
cargo run --release --features rpi-hal-firmware/bt --bin bt_probe -- --until "PASS|FAIL"
cargo run --release --features rpi-hal-firmware/bt --bin bt_discoverable -- --until "ready at"
```

`bt_probe` brings the controller up as Linux's `btbcm` does, through `rpi_hal::bluetooth::bring_up`: it powers it on, resets it, switches both ends to 3 Mbaud with Broadcom's `0xFC18` command, downloads the patch (`BCM43430B0.hcd`, 174 commands in 472 ms; 4.3 s at the initial 115200), resets it again and prints its version, name and address. The patched controller is ready about 0.62 s after power-on.

`bt_discoverable` does the same, then runs bt-classic over the UART: discoverable and connectable as `rpi-hal`, with wireless Android Auto's SDP record on RFCOMM channel 8, whose data it echoes. The stack is ready 0.8 s after the program starts. An Android 16 tablet found it, paired with Secure Simple Pairing (P-256, Just Works), encrypted the link and read the SDP records. Link keys stay in RAM, so a reset forgets bonds.

## USB

The micro-USB port marked USB (not PWR) is the DWC2 controller, which `rpi_hal::usb` (the `usb` feature) powers on and hands to embassy's `embassy-usb-synopsys-otg` as a USB device, driven by its interrupt. `usb_probe` prints what the controller reports about itself; `usb_serial` is a CDC-ACM serial port that echoes what the host sends.

```sh
cargo run --release --features rpi-hal-firmware/usb --bin usb_serial -- --until "host opened"
```

Windows enumerates it as a USB serial device (`c0de:cafe`, embassy's test IDs) at high speed. A full-duplex echo moved 64 MiB at about 94 Mbit/s each way, intact. Two things matter at high speed:

- `embassy_usb::Config::max_speed` must be `UsbDeviceSpeed::High`. embassy-usb otherwise writes full-speed descriptors, and Windows rejects the device ("Invalid Configuration Descriptor").
- The cable. On two cheap cables, high speed failed: under load on one, at enumeration on the other. Both worked at full speed (`usb::Speed::Full`, or build `usb_serial` with `USB_FULL_SPEED=1`), at about 2.6 Mbit/s each way.

The port's 5 V is wired to PWR IN, so a computer on the other end of a normal cable powers the Pi, and switching its own supply off no longer resets it. Use a cable or adapter that leaves 5 V unconnected, such as a USB power blocker. The controller does not need it: it treats the bus as always powered.

`usb_serial` logs through a RAM buffer that a task writes out (`USB_LOG=trace` shows embassy-usb's records). Printing to the console from the USB interrupt handler takes long enough to wedge the driver.

## SD card

`rpi_hal::sdhost` drives the card slot through the SoC's sdhost controller (the Arasan one stays with WiFi), with blocking, polled block reads and writes; a write returns once the card has programmed the data. With the `fat` feature, `SdBlockDevice` is embedded-sdmmc's block device. `rpi_hal::sdstore` adds what a card in a car needs, since power goes without warning: a record store in raw blocks before the first partition (for Bluetooth link keys), and `file_extent`, to overwrite a preallocated image file in place without changing the FAT. `watchdog::reset_into_tryboot` reboots into the firmware's tryboot mode, which works on the Zero 2 W.

```sh
cargo run --release --features rpi-hal-firmware/fat --bin sd_probe
```

`sd_probe` only reads unless built with `SD_WRITE=1`, and then only writes to a card with a file named `SDWRITE.OK` in its root. [docs/sd-card.md](docs/sd-card.md) explains the design, what was measured, and what is still open for over-the-air updates.

## Using it from another crate

The programs in `firmware/` are examples and tests; the board support they share is in the library, for other crates to build on:

- `rpi_hal::bluetooth::bring_up(patch)` powers and patches the Bluetooth controller and returns the PL011 at 3 Mbaud with what the controller reported.
- `rpi_hal::wifi` (the `wifi` feature): `new` powers the WiFi chip and starts `cyw43`, returning its runner to spawn; `init` then loads the CLM and country.
- `rpi_hal::usb::driver` (the `usb` feature) powers the USB controller on and returns embassy's driver for it, for `embassy_usb::Builder`.
- `rpi_hal::sdhost::Sd::new` initializes the SD card; `rpi_hal::sdstore::RecordStore` keeps a small record safe from power cuts.
- `rpi_hal::embassy::run` (the `embassy` feature) starts the executor; `rpi_hal::entry!` is the program's entry point.

The firmware files are the caller's to include: get them with `scripts/fetch-wifi-firmware.sh` and `scripts/fetch-bt-firmware.sh`. Until embassy releases the `cyw43` changes the `wifi` feature needs, a crate using it has to copy this workspace's `[patch]` sections, since Cargo only applies patches from the top-level workspace.

## Boot from the SD card

```sh
scripts/build-image.sh blink    # or another program in firmware/
```

This builds the program as `kernel8.img` and puts it in `artifacts/sd/`, with `boot/config.txt` and the GPU firmware (`bootcode.bin`, `start.elf`, `fixup.dat`) from a pinned [raspberrypi/firmware](https://github.com/raspberrypi/firmware) release, checked against `boot/firmware.sha256`. In VS Code, the default build task does the same. Booting `blink` this way prints how many milliseconds after power-on it reached Rust (about 1.5 s with the stock firmware).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
