//! Boot code: the image's entry point and the `entry!` macro.
//!
//! `_start` keeps core 0, sets the stack, zeroes `.bss`, turns on the MMU
//! and caches ([`crate::mmu`]) and calls the function named in `entry!`.
//! Any other core that arrives here waits forever; the stock armstub
//! normally keeps them in its spin table.

// `global_asm!` takes no attributes of its own, so the module opts in.
#![allow(unsafe_code)]

// SAFETY: the firmware jumps here with the MMU off and nothing else
// running; the code only touches the stack and `.bss` the linker script
// reserves, then hands over to Rust.
core::arch::global_asm!(
    r#"
.section .text._start, "ax"
.global _start
_start:
    mrs     x0, mpidr_el1
    and     x0, x0, #3
    cbnz    x0, 3f

    adrp    x0, __stack_top
    add     x0, x0, :lo12:__stack_top
    mov     sp, x0

    adrp    x0, __bss_start
    add     x0, x0, :lo12:__bss_start
    adrp    x1, __bss_end
    add     x1, x1, :lo12:__bss_end
1:  cmp     x0, x1
    b.hs    2f
    stp     xzr, xzr, [x0], #16
    b       1b

2:  bl      __rpi_hal_mmu_init
    bl      __rpi_hal_main

3:  wfe
    b       3b
"#
);

/// Names the program's entry function, of type `fn() -> !`.
///
/// ```ignore
/// rpi_hal::entry!(main);
///
/// fn main() -> ! {
///     loop {}
/// }
/// ```
#[macro_export]
macro_rules! entry {
    ($path:path) => {
        // SAFETY: `_start` calls this symbol, and only this crate's macro
        // defines it, once per program.
        #[allow(unsafe_code)]
        #[doc(hidden)]
        #[unsafe(export_name = "__rpi_hal_main")]
        pub extern "C" fn __rpi_hal_main() -> ! {
            let f: fn() -> ! = $path;
            f()
        }
    };
}
