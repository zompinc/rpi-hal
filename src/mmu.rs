//! Identity-mapped MMU set-up at EL2, run by `_start` before `main`.
//!
//! RAM is mapped as Normal write-back memory, which the Cortex-A53 needs for
//! exclusive loads and stores (Rust atomics): with the MMU off all memory is
//! Device memory, where `STXR` never succeeds. The peripherals are Device
//! memory.
//!
//! | Range                     | Mapping                    |
//! | ------------------------- | -------------------------- |
//! | 0x0000_0000 - 0x3EFF_FFFF | Normal, write-back, cached |
//! | 0x3F00_0000 - 0x3FFF_FFFF | Device-nGnRnE (peripherals)|
//! | 0x4000_0000 - 0x7FFF_FFFF | Device-nGnRnE (ARM local)  |

use core::arch::asm;

const ENTRIES: usize = 512;
const BLOCK: u64 = 0b01;
const TABLE: u64 = 0b11;
const AF: u64 = 1 << 10;
const SH_INNER: u64 = 0b11 << 8;
const ATTR_NORMAL: u64 = 0 << 2;
const ATTR_DEVICE: u64 = 1 << 2;
/// Execute-never in the EL2 translation regime.
const XN: u64 = 1 << 54;

/// MAIR: attribute 0 Normal write-back read/write-allocate, attribute 1
/// Device-nGnRnE.
const MAIR: u64 = 0xFF;
/// `TCR_EL2`: 4 GiB of VA (T0SZ = 32, so walks start at level 1), 4 KiB
/// granule, write-back cacheable inner-shareable walks, 32-bit PA. Bits 31
/// and 23 are RES1.
const TCR: u64 = (1 << 31) | (1 << 23) | (0b11 << 12) | (0b01 << 10) | (0b01 << 8) | 32;

const SCTLR_M: u64 = 1 << 0;
const SCTLR_C: u64 = 1 << 2;
const SCTLR_I: u64 = 1 << 12;

const PERIPHERALS: u64 = 0x3F00_0000;
const ARM_LOCAL: u64 = 0x4000_0000;

#[repr(C, align(4096))]
struct Table([u64; ENTRIES]);

static mut L1: Table = Table([0; ENTRIES]);
static mut L2: Table = Table([0; ENTRIES]);

/// Builds the tables and turns on the MMU and caches. Called once from
/// `_start`, on core 0, before any Rust code that relies on atomics.
// SAFETY (no_mangle): `_start` calls this symbol, and nothing else defines it.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn __rpi_hal_mmu_init() {
    let el: u64;
    // SAFETY: reading CurrentEL has no side effects.
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
    if el >> 2 & 3 != 2 {
        // Only EL2, as the Pi firmware hands over, is supported.
        loop {
            core::hint::spin_loop();
        }
    }

    let (l1, l2) = (&raw mut L1, &raw mut L2);
    // SAFETY: only this function touches the tables, once, before anything
    // else runs, so these are the only references.
    let (l1, l2) = unsafe { (&mut *l1, &mut *l2) };
    for (i, entry) in l2.0.iter_mut().enumerate() {
        let addr = (i as u64) << 21;
        *entry = if addr >= PERIPHERALS {
            addr | BLOCK | AF | ATTR_DEVICE | XN
        } else {
            addr | BLOCK | AF | SH_INNER | ATTR_NORMAL
        };
    }
    l1.0[0] = l2.0.as_ptr() as u64 | TABLE;
    l1.0[1] = ARM_LOCAL | BLOCK | AF | ATTR_DEVICE | XN;

    // SAFETY: the tables identity-map everything this program touches, so
    // turning the MMU on (or switching tables, if a chainloader left it on)
    // does not move code or data.
    unsafe {
        asm!(
            "dsb sy",
            "msr mair_el2, {mair}",
            "msr tcr_el2, {tcr}",
            "msr ttbr0_el2, {ttbr}",
            "isb",
            "tlbi alle2",
            "dsb sy",
            "isb",
            "mrs {tmp}, sctlr_el2",
            "orr {tmp}, {tmp}, {bits}",
            "msr sctlr_el2, {tmp}",
            "isb",
            mair = in(reg) MAIR,
            tcr = in(reg) TCR,
            ttbr = in(reg) l1.0.as_ptr() as u64,
            bits = in(reg) SCTLR_M | SCTLR_C | SCTLR_I,
            tmp = out(reg) _,
            options(nostack),
        );
    }
}

const LINE: usize = 64;

/// Cleans and invalidates the data cache over `start..start + len`, so a
/// bus master that bypasses the cache (the GPU, DMA) sees what the CPU
/// wrote, and the CPU then sees what the master writes.
#[allow(unsafe_code)]
pub fn clean_invalidate(start: usize, len: usize) {
    let mut addr = start & !(LINE - 1);
    while addr < start + len {
        // SAFETY: cache maintenance by address has no effect on program
        // state beyond the cache.
        unsafe { asm!("dc civac, {}", in(reg) addr, options(nostack, preserves_flags)) };
        addr += LINE;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// Makes freshly written code at `start..start + len` visible to
/// instruction fetch: cleans the data cache to the point of unification and
/// invalidates the instruction cache.
#[allow(unsafe_code)]
pub fn sync_instructions(start: usize, len: usize) {
    let mut addr = start & !(LINE - 1);
    while addr < start + len {
        // SAFETY: as for `clean_invalidate`.
        unsafe { asm!("dc cvau, {}", in(reg) addr, options(nostack, preserves_flags)) };
        addr += LINE;
    }
    // SAFETY: barriers and an instruction cache invalidate.
    unsafe {
        asm!(
            "dsb ish",
            "ic iallu",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        );
    }
}
