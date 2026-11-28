//! Volatile access to 32-bit peripheral registers.

use core::ptr;

#[inline]
#[allow(unsafe_code)]
pub(crate) fn read(addr: usize) -> u32 {
    // SAFETY: callers pass addresses of BCM2710 peripheral registers, which
    // are always mapped and 4-byte aligned.
    unsafe { ptr::read_volatile(addr as *const u32) }
}

#[inline]
#[allow(unsafe_code)]
pub(crate) fn write(addr: usize, value: u32) {
    // SAFETY: as for `read`.
    unsafe { ptr::write_volatile(addr as *mut u32, value) }
}
