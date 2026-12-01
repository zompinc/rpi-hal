# Bringing up a Raspberry Pi Zero 2 W on bare-metal Rust

This is how rpi-hal got from an empty directory to the Zero 2 W's WiFi chip running an access point, with no Linux, over one day of work on one board. It records what the hardware turned out to need, the problems that cost time, and the evidence that settled each one.

The motivation was boot time. A wireless Android Auto adapter has to be ready soon after the car powers it, and Linux takes several seconds to boot on this board. Bare metal promised well under a second for our code. The GPU firmware's own boot still costs about 1.5 s (see [Numbers](#numbers)).

## The board

The Zero 2 W pairs a BCM2710-class SoC (four Cortex-A53 cores, the VideoCore GPU that boots first) with a combo WiFi and Bluetooth chip on SDIO and UART. Before writing any code, a running Linux image on the same board answered the basic questions:

- **The WiFi chip** reports itself as `BCM43430/2` (SDIO ID `02d0:a9a6`, chip revision 2). Raspberry Pi's firmware files for it, `brcmfmac43430b0-sdio.*`, turn out to be links to the `brcmfmac43436-sdio.*` files: revision B0 of the 43430 is the CYW43436.
- **Its SDIO bus** hangs off the Arasan SDHCI controller (ARM address `0x3F300000`) on GPIO 34-39. The SD card uses the other controller, `sdhost`.
- **Bluetooth** runs over the PL011 UART, so the debug console goes on the mini UART, GPIO 14 and 15.
- **The activity LED** is GPIO 29, active-low.

## Milestone 1: blink and print

The GPU firmware loads `kernel8.img` at `0x80000` and starts core 0 in AArch64 at EL2. The boot code sets the stack, clears `.bss` and calls Rust. The first image blinked the LED but printed garbage.

**The mini UART's baud rate follows the VPU core clock**, and the core clock was not what it seemed:

1. The divisor assumed 250 MHz, the documented rate with `enable_uart=1`. The output was garbage.
1. A probe image printed the same line once for each candidate clock (250, 300, 400 and 500 MHz), switching the divisor between lines. Only the 400 MHz line decoded. In the same probe, the mailbox's get-clock-rate call answered 250 MHz, while its _measured_ clock rate call answered 400 MHz.
1. Programs then ran fine for about a minute, after which the console garbled again. The firmware runs the core at 400 MHz for roughly the first minute after boot, then drops it to `core_freq_min` (250 MHz). That's why the configured rate was 250 while the measured rate was 400.

The fix is `core_freq_min=400` in `config.txt`, with the divisor computed from the measured rate. A run of 80 seconds then stayed clean.

## The SDIO link

`embassy`'s `cyw43` driver talks to the chip through the `sdio` crate's `MmcBus` trait, so rpi-hal implements that trait for the Arasan SDHCI. It uses PIO transfers and a 4-bit bus. The Arasan core on this SoC can drop a register write that follows another within two SD clock cycles (Linux's `sdhci-iproc` works around the same thing), so every register write except the data port waits that long.

The first attempt timed out on CMD5, the first command an SDIO card answers. A dump of the GPIO function registers showed why: **the firmware leaves the SD card's pins (GPIO 48-53) on the same Arasan controller** (alt3) after booting from it. The controller saw two cards on one bus, and the SD card's lines drowned out the WiFi chip. Moving GPIO 48-53 to `sdhost` (alt0), as Linux has them, fixed it. The chip has no card-detect line either, so the driver uses SDHCI's card-detect test mode to report a card present.

The probe then brought the card up in 30 ms at 4-bit, 25 MHz, and read `0x1542a9a6` from ChipCommon's ID register, the same value Linux logs. Walking the chip's enumeration ROM (EROM) gave its core addresses, and reading the SOCSRAM bank registers gave its RAM size:

|                    | BCM43430 rev 2 (read off the chip) | CYW43439 in `cyw43` |
| ------------------ | ---------------------------------- | ------------------- |
| ChipCommon         | `0x18000000`                       | `0x18000000`        |
| SDIO device core   | `0x18002000`                       | `0x18002000`        |
| ARM Cortex-M3 core | `0x18003000`                       | `0x18003000`        |
| SOCSRAM            | `0x18004000`                       | `0x18004000`        |
| RAM                | 4 banks of 128 KiB = 512 KiB       | 512 KiB             |

The layout is identical to the Pico W's chip, so `cyw43` support for it is small: a chip type that reuses the 43439's layout and bring-up, with ChipCommon ID 43430 (merged in embassy-rs/embassy#7673).

## Atomics need the MMU

embassy's executor relies on atomics. With the MMU off, all memory is Device memory, and on the Cortex-A53 an exclusive store (`STXR`) to Device memory never succeeds, so the first `fetch_add` spun forever. A test image showed it directly: it printed its banner, then nothing.

The boot code now turns on the MMU and caches before `main`. It uses an identity map, with RAM as Normal write-back memory and the peripherals as Device memory. Two places then need cache maintenance: the mailbox buffer, which the GPU reads and writes in RAM past the ARM's caches, and the chainloader, which writes a program and then jumps into it.

## WiFi

With an executor, a time driver on the 1 MHz system timer and the new chip type, `cyw43` loads Raspberry Pi's CYW43436 firmware (9.88.4.121) over the SDHCI driver. Scanning works, and so does an access point: a laptop sees it at full signal on the configured channel and joins it at 72 Mbps when it is open.

Two things differ from the Pico W:

- **The CLM has no worldwide `XX` code.** The NVRAM sets `ccode=ALL`, and setting `XX` (what `cyw43::Config::default()` uses) fails with `BCME_BADARG`. Naming a real country works.
- **WPA2 does not work yet.** A laptop associates with a WPA2 access point, then times out in the key exchange. The firmware's version string says why: Raspberry Pi builds it for Linux, where `hostapd` and `wpa_supplicant` run the four-way handshake, so it has no built-in authenticator or supplicant. The Pico W's firmware is built with `idauth` and `idsup`. No published firmware for this chip revision includes them, so the handshake has to run on the Pi. It does now, in `cyw43`'s `host-auth` feature (embassy-rs/embassy#7679); the README's `wifi_ap` section has the details.

## Tooling: no more SD card swaps

Every test at first meant moving the SD card between the Pi and the PC. A serial chainloader replaced that:

- The SD card holds a small loader, linked at `0x2000000` (`kernel_address` in `config.txt`), which receives a program over the mini UART, checks its CRC-32, copies it to `0x80000` and jumps.
- `tools/rpi-run` is cargo's runner for the Pi target, so `cargo run --bin <name>` builds a program from `firmware/`, resets the running one into the loader through the watchdog, sends the new one and prints the console with timestamps.
- Programs go over at 921600 baud and the console stays at 115200.

## Numbers

| What                                                 | Time        |
| ---------------------------------------------------- | ----------- |
| Power-on to Rust's `main`, stock GPU firmware        | 1.49 s      |
| SDIO card up (CMD0 to 4-bit, 25 MHz)                 | 30 ms       |
| WiFi firmware running, from `cyw43` init             | 121 ms      |
| Chip ready (CLM loaded, MAC read), from `cyw43` init | 1.06 s      |
| Access point started, after that                     | 0.17-0.28 s |
| Sending a 550 KB program (with the WiFi firmware)    | 7.8 s       |

The GPU firmware's boot dominates. Trimming it (the cut-down `start_cd.elf`, a smaller `gpu_mem`, skipping display probing) is untried.

## What's next

The chip support, Bluetooth over the PL011, the USB device controller and WPA2 have all landed (see the README). Still open:

- Measure power-on to joinable access point with `wifi_ap` booting from the SD card (estimated at about 2.9 s).
- Test RFCOMM over `bt-classic` with a phone running Android Auto.
- Find why a fast USB transfer within about 1 s of enumeration can lose a packet or two (needs a USBPcap capture).
- Find why `cyw43` init fails with SDIO at 50 MHz.
- Trim the GPU firmware's boot.
