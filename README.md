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
| WiFi chip support in `cyw43`             | Next, upstream in [embassy](https://github.com/embassy-rs/embassy)                     |
| PL011 UART for the Bluetooth HCI         | Planned, for [bt-classic](https://github.com/zompinc/bt-classic)                       |
| DWC2 USB device                          | Planned                                                                                |

Code runs at EL2 as the firmware hands it over, on core 0, with the MMU and caches off.

## Hardware notes

Read from a Zero 2 W (board revision `902120`) running Linux:

- WiFi and Bluetooth: **BCM43430B0** (brcmfmac `BCM43430/2`, SDIO ID `02d0:a9a6`). Other Zero 2 W revisions carry a CYW43436 instead. Linux loads `brcmfmac43430b0-sdio` and the Bluetooth patch `BCM43430B0.hcd`.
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

Then `cargo run` builds an example and runs it on the Pi:

```sh
cargo run --release --example blink
cargo run --release --example sdio_probe -- --until "PASS|FAIL"
```

`rpi-run` (cargo's runner for the Pi target) resets the running program back into the loader, sends the new one and prints the console with timestamps. It uses the only USB serial port present, or the one in `RPI_PORT` or `--port`. With `--until`, it exits 0 on the first line containing one of the `|`-separated texts and 1 after `--timeout` seconds (default 30).

A program can only be reset from the host if its main loop calls `MiniUart::poll_reset_request()`; otherwise power-cycle the Pi.

## Boot from the SD card

```sh
scripts/build-image.sh blink    # or another example
```

This builds the example as `kernel8.img` and puts it in `artifacts/sd/`, with `boot/config.txt` and the GPU firmware (`bootcode.bin`, `start.elf`, `fixup.dat`) from a pinned [raspberrypi/firmware](https://github.com/raspberrypi/firmware) release, checked against `boot/firmware.sha256`. In VS Code, the default build task does the same. Booting `blink` this way prints how many milliseconds after power-on it reached Rust (about 1.5 s with the stock firmware).

## License

MIT, see [LICENSE](LICENSE).
