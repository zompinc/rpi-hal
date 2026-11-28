# rpi-hal

Bare-metal Rust drivers for the Raspberry Pi Zero 2 W (BCM2710, Cortex-A53), no Linux. The goal is a board that boots in well under a second and runs the WiFi, Bluetooth Classic and USB device sides of a wireless Android Auto dongle.

## Status

| Piece                                    | State                                                            |
| ---------------------------------------- | ---------------------------------------------------------------- |
| Boot (`_start`, linker script, `entry!`) | Done, not yet run on hardware                                    |
| GPIO, system timer, mini UART console    | Done, not yet run on hardware                                    |
| SDHCI `MmcBus` for embassy's `cyw43`     | Next                                                             |
| WiFi chip support in `cyw43`             | Upstream in [embassy](https://github.com/embassy-rs/embassy)     |
| PL011 UART for the Bluetooth HCI         | Planned, for [bt-classic](https://github.com/zompinc/bt-classic) |
| DWC2 USB device                          | Planned                                                          |

Code runs at EL2 as the firmware hands it over, on core 0, with the MMU and caches off.

## Hardware notes

Read from a Zero 2 W (board revision `902120`) running Linux:

- WiFi and Bluetooth: **BCM43430B0** (brcmfmac `BCM43430/2`, SDIO ID `02d0:a9a6`). Other Zero 2 W revisions carry a CYW43436 instead. Linux loads `brcmfmac43430b0-sdio` and the Bluetooth patch `BCM43430B0.hcd`.
- The WiFi chip's SDIO bus is on the Arasan SDHCI at `0x3F300000`; the SD card uses `sdhost` at `0x3F202000`.
- Bluetooth HCI runs over the PL011 (`0x3F201000`). The debug console therefore uses the mini UART on GPIO 14 (TX) and 15 (RX).
- ACT LED: GPIO 29, active-low.

## Build

Needs Rust with the bare-metal target and `cargo-binutils`:

```sh
rustup target add aarch64-unknown-none-softfloat
rustup component add llvm-tools
cargo install cargo-binutils
pnpm install   # pre-commit hook
```

Then:

```sh
scripts/build-image.sh          # or: scripts/build-image.sh <example>
```

This builds the example, turns it into `kernel8.img` and puts it in `artifacts/sd/`, with `boot/config.txt` and the GPU firmware (`bootcode.bin`, `start.elf`, `fixup.dat`) from a pinned [raspberrypi/firmware](https://github.com/raspberrypi/firmware) release, checked against `boot/firmware.sha256`. In VS Code, the default build task does the same.

## Run

1. Format an SD card as FAT32 and copy the contents of `artifacts/sd/` to its root.
1. Connect a 3.3 V USB-UART adapter: its RX to GPIO 14 (pin 8), TX to GPIO 15 (pin 10), GND to pin 6. Open it at 115200 8N1.
1. Power the Pi. The `blink` example prints how many milliseconds after power-on it reached Rust, blinks the ACT LED at 2 Hz and prints a tick per blink. A fast flicker means it panicked.

## License

MIT, see [LICENSE](LICENSE).
