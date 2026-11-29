//! The GPU's mailbox property interface (channel 8), for asking its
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

/// The GPU sees ARM RAM through this alias, uncached in its L2.
const BUS_ALIAS: u32 = 0xC000_0000;

const TAG_GET_CLOCK_RATE: u32 = 0x0003_0002;
const TAG_GET_MAX_CLOCK_RATE: u32 = 0x0003_0004;
const TAG_GET_CLOCK_RATE_MEASURED: u32 = 0x0003_0047;

/// Clock IDs for [`clock_rate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Clock {
    /// The Arasan SDHCI ("EMMC") controller's base clock.
    Emmc = 1,
    /// The PL011 UART's reference clock.
    Uart = 2,
    /// The Cortex-A53 cores.
    Arm = 3,
    /// The VPU core clock, which also clocks the mini UART.
    Core = 4,
    /// The second SDHCI controller (Pi 4 only).
    Emmc2 = 12,
}

/// The firmware did not answer the request, or rejected it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error;

/// A property message buffer. The mailbox passes its address in the upper
/// 28 bits, so it must be 16-byte aligned; it is aligned to a whole 64-byte
/// cache line, and padded to one, so that nothing else shares its lines. An
/// interrupt taken while [`call`] waits pushes its registers below the stack
/// pointer: in a shared line, that would bring the request back into the
/// cache, dirty, and the clean after the reply would write it over the
/// firmware's answer.
#[repr(C, align(64))]
struct Message<const N: usize>([u32; N]);

/// Sends `msg` to the firmware and waits for the reply in place.
fn call<const N: usize>(msg: &mut Message<N>) -> Result<(), Error> {
    let ptr = msg.0.as_mut_ptr();
    let addr = u32::try_from(ptr as usize).map_err(|_| Error)?;

    // The GPU reads and writes the buffer in RAM, past the ARM's caches:
    // clean it out before, and invalidate it after. The asm blocks are also
    // compiler barriers, so the writes above are not reordered past them.
    let len = N * 4;
    crate::mmu::clean_invalidate(ptr as usize, len);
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
    crate::mmu::clean_invalidate(ptr as usize, len);

    // SAFETY: `ptr` points into `msg`, which the firmware has just written.
    #[allow(unsafe_code)]
    let code = unsafe { ptr.add(1).read_volatile() };
    if code == RESPONSE_OK {
        Ok(())
    } else {
        Err(Error)
    }
}

/// The rate the firmware has set `clock` to, in Hz.
///
/// # Errors
///
/// [`Error`] if the firmware does not answer or does not know the clock.
pub fn clock_rate(clock: Clock) -> Result<u32, Error> {
    clock_query(TAG_GET_CLOCK_RATE, clock)
}

/// The rate of `clock` as the firmware measures it right now, in Hz.
///
/// # Errors
///
/// [`Error`] if the firmware does not answer or does not know the clock.
pub fn measured_clock_rate(clock: Clock) -> Result<u32, Error> {
    clock_query(TAG_GET_CLOCK_RATE_MEASURED, clock)
}

/// The highest rate the firmware may set `clock` to, in Hz.
///
/// # Errors
///
/// [`Error`] if the firmware does not answer or does not know the clock.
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
    #[allow(unsafe_code)]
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

const TAG_SET_POWER_STATE: u32 = 0x0002_8001;
const POWER_ON: u32 = 1 << 0;
const POWER_WAIT: u32 = 1 << 1;
const POWER_NO_DEVICE: u32 = 1 << 1;

/// Devices whose power the firmware switches, for [`set_power`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Device {
    /// The USB controller (DWC2), which the firmware calls the USB HCD.
    Usb = 3,
}

/// Switches `device` on or off and waits until it is, returning whether it
/// is on.
///
/// # Errors
///
/// [`Error`] if the firmware does not answer or has no such device.
pub fn set_power(device: Device, on: bool) -> Result<bool, Error> {
    let mut msg = Message([
        8 * 4, // buffer size in bytes
        REQUEST,
        TAG_SET_POWER_STATE,
        8, // value buffer size
        0, // request
        device as u32,
        if on {
            POWER_ON | POWER_WAIT
        } else {
            POWER_WAIT
        },
        0, // end tag
    ]);
    call(&mut msg)?;
    // SAFETY: the reply was written in place by the firmware.
    #[allow(unsafe_code)]
    let (id, state) = unsafe {
        let p = msg.0.as_ptr();
        (p.add(5).read_volatile(), p.add(6).read_volatile())
    };
    if id != device as u32 || state & POWER_NO_DEVICE != 0 {
        return Err(Error);
    }
    Ok(state & POWER_ON != 0)
}

const TAG_GET_REBOOT_FLAGS: u32 = 0x0003_0064;
const TAG_SET_REBOOT_FLAGS: u32 = 0x0003_8064;
const TAG_GET_COMMAND_LINE: u32 = 0x0005_0001;
/// The response bit in a tag's request/response word.
const TAG_RESPONSE: u32 = 1 << 31;

/// A one-word property: sends `value` with `tag` and returns the word the
/// firmware wrote back.
fn property_word(tag: u32, value: u32) -> Result<u32, Error> {
    let mut msg = Message([
        7 * 4, // buffer size in bytes
        REQUEST,
        tag,
        4, // value buffer size
        0, // request
        value,
        0, // end tag
    ]);
    call(&mut msg)?;
    // SAFETY: the reply was written in place by the firmware.
    #[allow(unsafe_code)]
    let (code, value) = unsafe {
        let p = msg.0.as_ptr();
        (p.add(4).read_volatile(), p.add(5).read_volatile())
    };
    if code & TAG_RESPONSE == 0 {
        return Err(Error);
    }
    Ok(value)
}

/// The reboot flags the firmware holds for the next boot (bit 0: tryboot).
///
/// # Errors
///
/// [`Error`] if the firmware does not answer or does not know the tag.
pub fn reboot_flags() -> Result<u32, Error> {
    property_word(TAG_GET_REBOOT_FLAGS, 0)
}

/// Sets the reboot flags for the next boot (bit 0: tryboot), which a
/// [`crate::watchdog::reset`] then boots with.
///
/// # Errors
///
/// [`Error`] if the firmware does not answer or does not know the tag.
pub fn set_reboot_flags(flags: u32) -> Result<(), Error> {
    property_word(TAG_SET_REBOOT_FLAGS, flags).map(|_| ())
}

/// The kernel command line the firmware read (`cmdline.txt`, or the file
/// `config.txt`'s `cmdline=` names), copied into `buf`; returns its length.
///
/// # Errors
///
/// [`Error`] if the firmware does not answer.
pub fn command_line(buf: &mut [u8]) -> Result<usize, Error> {
    const WORDS: usize = 64;
    let mut msg = Message([0u32; 6 + WORDS]);
    msg.0[0] = u32::try_from((6 + WORDS) * 4).map_err(|_| Error)?;
    msg.0[1] = REQUEST;
    msg.0[2] = TAG_GET_COMMAND_LINE;
    msg.0[3] = u32::try_from(WORDS * 4).map_err(|_| Error)?;
    call(&mut msg)?;
    let code = msg.0[4];
    if code & TAG_RESPONSE == 0 {
        return Err(Error);
    }
    let len = ((code & !TAG_RESPONSE) as usize).min(WORDS * 4);
    let bytes = msg.0[5..5 + WORDS].iter().flat_map(|w| w.to_le_bytes());
    let mut n = 0;
    for (dst, b) in buf.iter_mut().zip(bytes.take(len)) {
        if b == 0 {
            break;
        }
        *dst = b;
        n += 1;
    }
    Ok(n)
}
