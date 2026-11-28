/* Linker script for a 64-bit kernel8.img on the BCM2710 (Pi Zero 2 W).
 * The GPU firmware loads the image at 0x80000 and jumps to it on core 0;
 * the stock armstub parks cores 1-3 in its spin table. */

ENTRY(_start)

/* The address the firmware loads the image at: 0x80000 by default, or what
 * `--defsym=__load_address=...` sets (the chainloader runs at 0x2000000, set
 * with `kernel_address` in config.txt). */
PROVIDE(__load_address = 0x80000);

/* The stack grows down from the load address. Below 0x80000 sit only the
 * armstub and its spin table, in the first page. */
__stack_top = __load_address;

SECTIONS
{
  . = __load_address;

  .text : {
    KEEP(*(.text._start))
    *(.text .text.*)
  }

  .rodata : ALIGN(8) {
    *(.rodata .rodata.*)
  }

  .data : ALIGN(8) {
    *(.data .data.*)
  }

  .bss (NOLOAD) : ALIGN(16) {
    __bss_start = .;
    *(.bss .bss.*)
    *(COMMON)
    . = ALIGN(16);
    __bss_end = .;
  }

  /DISCARD/ : {
    *(.comment)
    *(.ARM.exidx .ARM.exidx.*)
  }
}
