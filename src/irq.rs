//! Interrupts and exceptions at EL2, where the firmware leaves the core.
//!
//! [`init`] installs the exception vectors, routes physical IRQs to EL2 and
//! unmasks them. Peripheral interrupts come through the BCM2835's interrupt
//! controller (which the firmware routes to core 0); [`set_handler`] and
//! [`enable`] connect one to a function, which runs with interrupts masked
//! and must clear or mask its source before returning.
//!
//! Any other exception (a data abort, an undefined instruction) prints what
//! happened on the console, and the board stays resettable from the host,
//! instead of hanging silently.

// The vectors are assembly, and the registers are reached through raw
// pointers and system-register instructions.
#![allow(unsafe_code)]

use core::fmt::Write;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use crate::{PERIPHERAL_BASE, mini_uart::MiniUart, mmio};

/// The BCM2835 interrupt controller.
const IC_BASE: usize = PERIPHERAL_BASE + 0xB200;
const IRQ_PENDING_1: usize = IC_BASE + 0x04;
const IRQ_PENDING_2: usize = IC_BASE + 0x08;
const ENABLE_IRQS_1: usize = IC_BASE + 0x10;
const ENABLE_IRQS_2: usize = IC_BASE + 0x14;
const DISABLE_IRQS_1: usize = IC_BASE + 0x1C;
const DISABLE_IRQS_2: usize = IC_BASE + 0x20;

/// `HCR_EL2.IMO`: take physical IRQs to EL2. Without it an IRQ at EL2 is
/// aimed at EL1, which is lower, so it is never taken.
const HCR_IMO: u64 = 1 << 4;

/// A peripheral interrupt, numbered as the BCM2835 peripherals manual does
/// (0-31 in the first bank, 32-63 in the second).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[non_exhaustive]
pub enum Interrupt {
    /// System timer compare channel 1. Channels 0 and 2 belong to the GPU.
    SystemTimer1 = 1,
    /// System timer compare channel 3.
    SystemTimer3 = 3,
    /// The USB controller (DWC2).
    Usb = 9,
    /// The auxiliary peripherals, including the mini UART.
    Aux = 29,
    /// The PL011 UART.
    Pl011 = 57,
    /// The Arasan SDHCI, which the WiFi chip is on.
    Arasan = 62,
}

/// Handlers by interrupt number.
static HANDLERS: [AtomicPtr<()>; 64] = [const { AtomicPtr::new(core::ptr::null_mut()) }; 64];
/// The interrupts [`enable`] has enabled, so dispatch only answers those.
static ENABLED: AtomicU64 = AtomicU64::new(0);

/// Connects `interrupt` to `handler`, which runs with interrupts masked and
/// must clear or mask its source. Takes effect once [`enable`]d.
pub fn set_handler(interrupt: Interrupt, handler: fn()) {
    HANDLERS[interrupt as usize].store(handler as *mut (), Ordering::Release);
}

/// Lets `interrupt` through the interrupt controller.
pub fn enable(interrupt: Interrupt) {
    let n = interrupt as u32;
    ENABLED.fetch_or(1 << n, Ordering::AcqRel);
    if n < 32 {
        mmio::write(ENABLE_IRQS_1, 1 << n);
    } else {
        mmio::write(ENABLE_IRQS_2, 1 << (n - 32));
    }
}

/// Stops `interrupt` at the interrupt controller.
pub fn disable(interrupt: Interrupt) {
    let n = interrupt as u32;
    if n < 32 {
        mmio::write(DISABLE_IRQS_1, 1 << n);
    } else {
        mmio::write(DISABLE_IRQS_2, 1 << (n - 32));
    }
    ENABLED.fetch_and(!(1 << n), Ordering::AcqRel);
}

/// Installs the exception vectors, routes IRQs to EL2 and unmasks them.
/// Call once, before enabling any interrupt.
pub fn init() {
    // SAFETY: points VBAR_EL2 at the vector table below, which stays in place
    // for the whole program, then sets HCR_EL2.IMO and clears PSTATE.I. Each
    // instruction synchronises with an ISB before interrupts can arrive.
    unsafe {
        core::arch::asm!(
            "adrp {t}, __rpi_hal_vectors",
            "add {t}, {t}, :lo12:__rpi_hal_vectors",
            "msr vbar_el2, {t}",
            "mrs {t}, hcr_el2",
            "orr {t}, {t}, {imo}",
            "msr hcr_el2, {t}",
            "isb",
            "msr daifclr, #2",
            t = out(reg) _,
            imo = const HCR_IMO,
            options(nostack),
        );
    }
}

/// Called from the IRQ vector: runs the handler of each enabled, pending
/// interrupt.
#[unsafe(no_mangle)]
extern "C" fn __rpi_hal_irq() {
    let enabled = ENABLED.load(Ordering::Acquire);
    let pending = (u64::from(mmio::read(IRQ_PENDING_2)) << 32
        | u64::from(mmio::read(IRQ_PENDING_1)))
        & enabled;
    let mut rest = pending;
    while rest != 0 {
        let n = rest.trailing_zeros() as usize;
        rest &= rest - 1;
        let handler = HANDLERS[n].load(Ordering::Acquire);
        if handler.is_null() {
            // Enabled without a handler: stop it, or it fires forever.
            let bit = 1u32 << (n % 32);
            mmio::write(
                if n < 32 {
                    DISABLE_IRQS_1
                } else {
                    DISABLE_IRQS_2
                },
                bit,
            );
            ENABLED.fetch_and(!(1 << n), Ordering::AcqRel);
        } else {
            // SAFETY: only `set_handler` stores here, and it stores a `fn()`.
            let handler: fn() = unsafe { core::mem::transmute::<*mut (), fn()>(handler) };
            handler();
        }
    }
}

/// Called from every vector but the IRQ one: reports the exception and waits
/// to be reset.
#[unsafe(no_mangle)]
extern "C" fn __rpi_hal_exception(kind: u64, esr: u64, elr: u64, far: u64) -> ! {
    let mut uart = MiniUart::steal();
    let what = match kind {
        0 => "synchronous exception",
        1 => "FIQ",
        2 => "SError",
        _ => "exception from a lower EL",
    };
    writeln!(
        uart,
        "EXCEPTION: {what}, ESR_EL2 {esr:#010x} (class {:#04x}), ELR_EL2 {elr:#x}, FAR_EL2 {far:#x}",
        esr >> 26
    )
    .ok();
    loop {
        uart.poll_reset_request();
    }
}

// The vector table: 16 entries of 128 bytes, 2 KiB aligned. Only "current
// EL with SPx" IRQs are expected; the rest report and stop. The IRQ entry
// saves the registers a Rust call may clobber (x0-x18, the frame pointer and
// the link register) and ELR/SPSR, calls `__rpi_hal_irq`, and returns. This
// target is soft-float, so there are no FP/SIMD registers to save.
//
// SAFETY: the table only runs as exception entry; the IRQ path restores every
// register it touches before `eret`.
core::arch::global_asm!(
    r#"
.section .text.__rpi_hal_vectors, "ax"
.balign 2048
.global __rpi_hal_vectors
__rpi_hal_vectors:
    // Current EL with SP0: not used.
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    // Current EL with SPx.
    .balign 0x80
    mov x0, #0
    b   __rpi_hal_report
    .balign 0x80
    b   __rpi_hal_irq_entry
    .balign 0x80
    mov x0, #1
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #2
    b   __rpi_hal_report
    // Lower EL, AArch64 and AArch32: not used.
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report
    .balign 0x80
    mov x0, #3
    b   __rpi_hal_report

__rpi_hal_report:
    mrs x1, esr_el2
    mrs x2, elr_el2
    mrs x3, far_el2
    b   __rpi_hal_exception

__rpi_hal_irq_entry:
    sub sp, sp, #192
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x29, [sp, #144]
    mrs x0, elr_el2
    mrs x1, spsr_el2
    stp x30, x0, [sp, #160]
    str x1, [sp, #176]
    bl  __rpi_hal_irq
    ldr x1, [sp, #176]
    ldp x30, x0, [sp, #160]
    msr elr_el2, x0
    msr spsr_el2, x1
    ldp x18, x29, [sp, #144]
    ldp x16, x17, [sp, #128]
    ldp x14, x15, [sp, #112]
    ldp x12, x13, [sp, #96]
    ldp x10, x11, [sp, #80]
    ldp x8, x9, [sp, #64]
    ldp x6, x7, [sp, #48]
    ldp x4, x5, [sp, #32]
    ldp x2, x3, [sp, #16]
    ldp x0, x1, [sp, #0]
    add sp, sp, #192
    eret
"#
);
