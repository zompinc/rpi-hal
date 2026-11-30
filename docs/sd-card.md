# The SD card: storage and over-the-air updates

The wireless Android Auto dongle needs two things from the boot SD card: Bluetooth link keys that survive a power cycle, so a phone doesn't have to pair again every drive, and a way to install a new firmware image over WiFi. A car cuts power without warning, so every write has to leave the card bootable if it is cut short. This page records how rpi-hal provides that, why it does it that way, and what was measured.

The code is `src/sdhost.rs` (the controller), `src/sdstore.rs` (power-safe storage), `rpi_hal::mailbox::set_reboot_flags` and `rpi_hal::watchdog::reset_into_tryboot` (tryboot). `sd_probe` and `boot_probe` exercise them on the board.

## The controller: sdhost, polled

The SoC has two SD controllers. The Arasan SDHCI is wired to the WiFi chip on GPIO 34-39 ([`sdhci`](../src/sdhci.rs)), so the card slot, on GPIO 48-53, uses the other one: Broadcom's own "sdhost" at `0x3F202000`, with the pins on ALT0. It has no public documentation; the register names, reset sequence and quirks follow Linux's `bcm2835` MMC driver.

**Transfers are PIO with the status polled, and the API blocks.** That keeps the driver small, and PIO into cached RAM needs no cache maintenance, unlike DMA. What blocking costs was measured rather than assumed: a one- or two-block write, card busy included, never took longer than 1.6 ms in 400 tries, well within the 10 ms the dongle's other tasks can wait. Large writes (an image) go in chunks of 64-128 blocks, with the caller yielding between them. If a card turns out to stall for long (the SD specification allows up to 250 ms of busy after a write), the busy wait is the one place to make yield.

**A write returns only once the card has finished programming the data.** After the data phase the driver polls CMD13 until the card is back in the transfer state, so a write that returned has reached flash. Everything below that is about power loss relies on this.

**The card runs at high speed.** After the usual identification, the driver switches to a 4-bit bus and asks for high speed with CMD6, then runs the bus at 50 MHz (25 MHz on a card without high speed). The clock is the VPU core clock (400 MHz, see `config.txt`) divided down.

## Link keys: a record store outside the file system

The keys go into raw blocks before the first partition, not into a FAT file. Two reasons:

- **FAT updates aren't power-safe.** Creating, growing or truncating a file changes the FAT (both copies) and a directory entry in separate writes; a cut between them leaves the file system inconsistent, and on this card the FAT sectors also describe the kernel and the firmware files.
- **embedded-sdmmc can't rename**, so the usual write-to-a-temporary-file-then-rename pattern isn't available.

`RecordStore` keeps one record (up to 8168 bytes at the default size) as two copies, each a header (magic, sequence number, length, CRCs of the header and the data) followed by the data. A write always goes to the copy that does not hold the newest record, with the next sequence number; reading picks the valid copy with the higher one. A write cut short fails its CRC, and the previous record is still there.

The default location is blocks 64-95. Partitioning tools leave at least the first 1 MiB (2048 blocks) before the first partition, and `RecordStore::open` reads the MBR and refuses blocks that overlap the MBR or any partition. Copying files onto the card leaves the area alone; repartitioning or writing a whole-card image may erase it, which only means phones pair again.

## Firmware images: preallocated slots, overwritten in place

An image update must not touch file-system metadata either. So the image slots (say `KERNEL_A.IMG` and `KERNEL_B.IMG`) are files created on a PC, at their full size, on a freshly formatted card. `sdstore::file_extent` finds a file's blocks through the root directory and checks in the FAT that its clusters are contiguous. The new image is then written over the inactive slot's blocks with `Sd::write`. A cut-short write damages only that slot, which nothing boots yet.

Contiguity is not a given: on the card the board was first set up with, `kernel8.img` (2.4 KB) sat in clusters 36 and 1516. `file_extent` reports such a file as `Fragmented` rather than guessing.

## Tryboot

The Raspberry Pi documentation describes tryboot only for the Pi 4 and Pi 5 bootloaders. On the Zero 2 W with firmware 1.20260915, this is what testing on the board showed:

- The flag is set through the mailbox (`SET_REBOOT_FLAGS`, tag `0x00038064`, bit 0) and reads back; a watchdog reset then boots with it.
- On that boot both `bootcode.bin` and `start.elf` read `tryboot.txt` instead of `config.txt` (the firmware's own log, enabled by `uart_2ndstage=1` in `tryboot.txt`, says so, and a `boot_delay=4` in it delayed the kernel by 4 s).
- The flag lasts one boot: the next reset reads `config.txt` again.
- The booted program can't ask whether this is a tryboot boot. The flag reads 0 once booted, and the firmware's get-command-line call returns nothing without a device tree, so a `cmdline=` marker in `tryboot.txt` can't be seen either (a `cmdline.txt` on a normal boot isn't returned).
- A `gpio=` line in `tryboot.txt` can be seen. `gpio=26=op,dl` made GPIO 26 an output on the tryboot boot, and `gpio::function(26)` read `Output`; after a normal reset it read `Input`. Pick a pin nothing is connected to.

`watchdog::reset_into_tryboot()` sets the flag and resets.

## Still open: committing an update

Tryboot gives a fail-safe trial: `tryboot.txt` names the new slot, a new image that fails to come up is reset (by the watchdog) into `config.txt`'s old slot. What's left is the commit, switching `config.txt` to the new slot, and no file rewrite is atomic:

1. **Rewrite `config.txt` in place.** Keep it to one block and the `kernel=` line the same length, and overwrite that one block with `Sd::write`. The exposure is a power cut during a single-block write. A torn `config.txt` could leave the firmware without `arm_64bit=1` and the board unbootable.
1. **A stage-1 loader that is never updated.** `kernel8.img` becomes a small program that reads the record store, which is atomic, to choose a slot, loads it and jumps to it, counting failed boots itself. The commit is then a record-store write. This doesn't need tryboot at all, at the cost of one more program and its load time (50-80 ms for a 1 MB image at the measured read speeds).

Option 2 is the one with no window in which a power cut can leave the card unbootable.

## Numbers

Measured with `sd_probe` on two cards: the 64 GB card the board first used, read-only, and a 256 GB spare for everything that writes.

| What                                       | Result                                |
| ------------------------------------------ | ------------------------------------- |
| Card initialization                        | 66-87 ms                              |
| Reads, 128-block calls                     | 21.4 MB/s (64 GB), 12.8 MB/s (256 GB) |
| Reads, 8-block calls                       | 11.7 MB/s (64 GB), 15.4 MB/s (256 GB) |
| Reads, one block per call                  | 6.3 MB/s (64 GB), 3.9 MB/s (256 GB)   |
| 1-block writes, 200 of them                | longest 1.56 ms, average 0.91 ms      |
| 2-block writes, 200 of them                | longest 1.50 ms, average 0.89 ms      |
| Record store write of 100 B / 4 KB         | 0.85 ms / 6.8 ms                      |
| 1 MiB written in place, 128-block calls    | 63 ms (16 MB/s), read back intact     |
| 1 MiB written in place, 8-block calls      | 222 ms (4.6 MB/s)                     |
| 1 MiB as a new file through embedded-sdmmc | 2.75 s                                |

## Testing writes without risking a card

`sd_probe` only reads unless it was built with `SD_WRITE=1` or `SD_TRYBOOT=1`, and even then it writes only to a card whose root directory has a file named `SDWRITE.OK`. Create that file on a PC, on a spare card; the card in a car never has it.
