//! The VideoCore mailbox property interface (channel 8), for asking the GPU
//! firmware about clocks, power and the board.

use crate::{PERIPHERAL_BASE, mmio};

const BASE: usize = PERIPHERAL_BASE + 0xB880;
const READ: usize = BASE;
const STATUS: usize = BASE + 0x18;
const WRITE: usize = BASE + 0x20;
const FULL: u32 = 1 << 31;
const EMPTY: u32 = 1 << 30;

const CHANNEL_PROPERTY: u32 = 8;
const REQUEST: u32 = 0;
const RESPONSE_OK: u32 = 0x8000_0000;

/// The VideoCore sees ARM RAM through this alias, uncached in its L2.
const BUS_ALIAS: u32 = 0xC000_0000;

const TAG_GET_CLOCK_RATE: u32 = 0x0003_0002;
const TAG_GET_MAX_CLOCK_RATE: u32 = 0x0003_0004;
const TAG_GET_CLOCK_RATE_MEASURED: u32 = 0x0003_0047;

/// Clock IDs for [`clock_rate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Clock {
    Emmc = 1,
    Uart = 2,
    Arm = 3,
    Core = 4,
    Emmc2 = 12,
}

/// The firmware did not answer the request, or rejected it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error;

/// A property message buffer. The mailbox passes its address in the upper
/// 28 bits, so it must be 16-byte aligned.
#[repr(C, align(16))]
struct Message<const N: usize>([u32; N]);

/// Sends `msg` to the firmware and waits for the reply in place.
fn call<const N: usize>(msg: &mut Message<N>) -> Result<(), Error> {
    let ptr = msg.0.as_mut_ptr();
    let addr = u32::try_from(ptr as usize).map_err(|_| Error)?;

    // The buffer must be in memory before the firmware reads it. With the
    // MMU and caches off a DSB is enough; the asm block is also a compiler
    // barrier, so the writes above are not reordered past it.
    barrier();
    while mmio::read(STATUS) & FULL != 0 {
        core::hint::spin_loop();
    }
    mmio::write(WRITE, (addr | BUS_ALIAS) | CHANNEL_PROPERTY);

    loop {
        while mmio::read(STATUS) & EMPTY != 0 {
            core::hint::spin_loop();
        }
        let reply = mmio::read(READ);
        if reply & 0xF == CHANNEL_PROPERTY && reply & !0xF == (addr | BUS_ALIAS) {
            break;
        }
    }
    barrier();

    // SAFETY: `ptr` points into `msg`, which the firmware has just written.
    let code = unsafe { ptr.add(1).read_volatile() };
    if code == RESPONSE_OK {
        Ok(())
    } else {
        Err(Error)
    }
}

#[inline(always)]
fn barrier() {
    // SAFETY: a data synchronization barrier has no other effect.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// The rate the firmware has set `clock` to, in Hz.
pub fn clock_rate(clock: Clock) -> Result<u32, Error> {
    clock_query(TAG_GET_CLOCK_RATE, clock)
}

/// The rate of `clock` as the firmware measures it right now, in Hz.
pub fn measured_clock_rate(clock: Clock) -> Result<u32, Error> {
    clock_query(TAG_GET_CLOCK_RATE_MEASURED, clock)
}

/// The highest rate the firmware may set `clock` to, in Hz.
pub fn max_clock_rate(clock: Clock) -> Result<u32, Error> {
    clock_query(TAG_GET_MAX_CLOCK_RATE, clock)
}

fn clock_query(tag: u32, clock: Clock) -> Result<u32, Error> {
    let mut msg = Message([
        8 * 4, // buffer size in bytes
        REQUEST,
        tag,
        8, // value buffer size
        0, // request
        clock as u32,
        0, // rate, filled in
        0, // end tag
    ]);
    call(&mut msg)?;
    // SAFETY: the reply was written in place by the firmware.
    let (id, rate) = unsafe {
        let p = msg.0.as_ptr();
        (p.add(5).read_volatile(), p.add(6).read_volatile())
    };
    if id == clock as u32 && rate != 0 {
        Ok(rate)
    } else {
        Err(Error)
    }
}
