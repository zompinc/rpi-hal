//! Serial chainloader: receives a program over the mini UART, copies it to
//! 0x80000 and jumps to it. Runs at 0x2000000 (`kernel_address` in
//! config.txt), out of the way of the program it loads.
//!
//! Protocol, at [`BAUD`]; `scripts/load.py` is the host side:
//!
//! 1. The loader sends `\x03\x03\x03` every 500 ms while it waits.
//! 1. The host sends `LOAD`, then the size as a little-endian u32.
//! 1. The loader answers `OK`, or `SZ` if the program does not fit.
//! 1. The host sends the program, then its CRC-32 (IEEE) as a little-endian
//!    u32.
//! 1. The loader answers `GO` and jumps, or `CR` on a CRC mismatch and waits
//!    again.

#![no_std]
#![no_main]

use core::fmt::Write;
use rpi_hal::{mini_uart::MiniUart, timer};

/// The console rate, so the host keeps one port open from load to output.
const BAUD: u32 = 115_200;
const PROGRAM_ADDR: usize = 0x8_0000;
/// The loader's own load address; the program must end below it.
const LOADER_ADDR: usize = 0x200_0000;
const MAX_SIZE: usize = LOADER_ADDR - PROGRAM_ADDR;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(BAUD);
    writeln!(uart, "\nrpi-hal chainloader {}", env!("CARGO_PKG_VERSION")).ok();

    loop {
        wait_for_sync(&mut uart);
        let size = u32::from_le_bytes(read_array(&mut uart)) as usize;
        if size == 0 || size > MAX_SIZE {
            uart.write_str("SZ").ok();
            continue;
        }
        uart.write_str("OK").ok();

        let mut crc = !0u32;
        for i in 0..size {
            let byte = read_byte(&mut uart);
            crc = crc32_update(crc, byte);
            // SAFETY: PROGRAM_ADDR..PROGRAM_ADDR + MAX_SIZE is free RAM below
            // this loader's image, and size <= MAX_SIZE.
            unsafe { ((PROGRAM_ADDR + i) as *mut u8).write_volatile(byte) };
        }
        let expected = u32::from_le_bytes(read_array(&mut uart));
        if !crc != expected {
            uart.write_str("CR").ok();
            continue;
        }

        uart.write_str("GO").ok();
        uart.flush();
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

fn read_byte(uart: &mut MiniUart) -> u8 {
    loop {
        if let Some(byte) = uart.read_byte() {
            return byte;
        }
    }
}

fn read_array(uart: &mut MiniUart) -> [u8; 4] {
    core::array::from_fn(|_| read_byte(uart))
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
