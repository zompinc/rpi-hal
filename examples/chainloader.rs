//! Serial chainloader: receives a program over the mini UART, copies it to
//! 0x80000 and jumps to it. Runs at 0x2000000 (`kernel_address` in
//! config.txt), out of the way of the program it loads.
//!
//! Protocol; `tools/rpi-run` is the host side. Numbers are little-endian
//! u32s.
//!
//! 1. At [`BAUD`], the loader sends `\x03\x03\x03` every 500 ms while it
//!    waits.
//! 1. The host sends `LOAD`, the program's size and a transfer baud rate.
//! 1. The loader answers `OK`, or `SZ` if the program does not fit or the
//!    rate is not one it offers, then both switch to the transfer rate.
//! 1. The host sends the program, then its CRC-32 (IEEE).
//! 1. The loader answers `GO`, or `CR` on a CRC mismatch, still at the
//!    transfer rate. Both switch back to [`BAUD`]. On `GO` the loader waits
//!    [`HANDOVER_MS`] so the host is listening at the console rate, then
//!    jumps.
//!
//! A pause of a second in the middle of a transfer abandons it.

#![no_std]
#![no_main]

use core::fmt::Write;
use embedded_hal::delay::DelayNs;
use rpi_hal::{mini_uart::MiniUart, timer};

/// The console rate, which programs use too.
const BAUD: u32 = 115_200;
/// Transfer rates the loader accepts.
const TRANSFER_BAUDS: [u32; 3] = [115_200, 460_800, 921_600];
const HANDOVER_MS: u32 = 100;
const IDLE_TIMEOUT_US: u64 = 1_000_000;
const PROGRAM_ADDR: usize = 0x8_0000;
/// The loader's own load address; the program must end below it.
const LOADER_ADDR: usize = 0x200_0000;
const MAX_SIZE: usize = LOADER_ADDR - PROGRAM_ADDR;

rpi_hal::entry!(main);

// The jump into the loaded program is the one unsafe block here.
#[allow(unsafe_code)]
fn main() -> ! {
    let mut uart = MiniUart::new(BAUD);
    writeln!(uart, "\nrpi-hal chainloader {}", env!("CARGO_PKG_VERSION")).ok();

    let mut delay = timer::Delay;
    loop {
        uart.set_baud(BAUD);
        wait_for_sync(&mut uart);
        let (Some(size), Some(rate)) = (read_u32(&mut uart), read_u32(&mut uart)) else {
            continue;
        };
        let size = size as usize;
        if size == 0 || size > MAX_SIZE || !TRANSFER_BAUDS.contains(&rate) {
            uart.write_str("SZ").ok();
            continue;
        }
        uart.write_str("OK").ok();
        uart.flush();
        uart.set_baud(rate);

        let Some(crc) = receive(&mut uart, size) else {
            continue;
        };
        let Some(expected) = read_u32(&mut uart) else {
            continue;
        };
        if crc != expected {
            uart.write_str("CR").ok();
            uart.flush();
            continue;
        }

        uart.write_str("GO").ok();
        uart.flush();
        delay.delay_ms(HANDOVER_MS);
        uart.set_baud(BAUD);
        // The program sits in the data cache; make it visible to instruction
        // fetch. The program's `_start` takes over the MMU with its own
        // identity-mapped tables.
        rpi_hal::mmu::sync_instructions(PROGRAM_ADDR, size);
        // SAFETY: the program was just written to PROGRAM_ADDR, its CRC
        // checked and the caches synced.
        unsafe {
            core::arch::asm!(
                "mov x0, xzr",
                "br {entry}",
                entry = in(reg) PROGRAM_ADDR,
                options(noreturn),
            )
        }
    }
}

/// Announces the loader until the host sends `LOAD`.
fn wait_for_sync(uart: &mut MiniUart) {
    const SYNC: &[u8] = b"LOAD";
    let mut matched = 0;
    let mut last = 0;
    loop {
        let now = timer::now_us();
        if now - last >= 500_000 {
            uart.write_str("\x03\x03\x03").ok();
            last = now;
        }
        if let Some(byte) = uart.read_byte() {
            matched = if byte == SYNC[matched] {
                matched + 1
            } else {
                usize::from(byte == SYNC[0])
            };
            if matched == SYNC.len() {
                return;
            }
        }
    }
}

/// Waits for a byte, giving up after [`IDLE_TIMEOUT_US`] of silence.
fn read_byte(uart: &mut MiniUart) -> Option<u8> {
    let start = timer::now_us();
    loop {
        if let Some(byte) = uart.read_byte() {
            return Some(byte);
        }
        if timer::now_us() - start > IDLE_TIMEOUT_US {
            return None;
        }
    }
}

fn read_u32(uart: &mut MiniUart) -> Option<u32> {
    let mut bytes = [0u8; 4];
    for b in &mut bytes {
        *b = read_byte(uart)?;
    }
    Some(u32::from_le_bytes(bytes))
}

/// Receives `size` bytes to [`PROGRAM_ADDR`], returning their CRC-32.
#[allow(unsafe_code)]
fn receive(uart: &mut MiniUart, size: usize) -> Option<u32> {
    let mut crc = !0u32;
    for i in 0..size {
        let byte = read_byte(uart)?;
        crc = crc32_update(crc, byte);
        // SAFETY: PROGRAM_ADDR..PROGRAM_ADDR + MAX_SIZE is free RAM below
        // this loader's image, and size <= MAX_SIZE.
        unsafe { ((PROGRAM_ADDR + i) as *mut u8).write_volatile(byte) };
    }
    Some(!crc)
}

fn crc32_update(mut crc: u32, byte: u8) -> u32 {
    crc ^= u32::from(byte);
    for _ in 0..8 {
        crc = if crc & 1 != 0 {
            crc >> 1 ^ 0xEDB8_8320
        } else {
            crc >> 1
        };
    }
    crc
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    rpi_hal::watchdog::reset()
}
