//! Exercises the SD card through `rpi_hal::sdhost` and `rpi_hal::sdstore`:
//! the card's size and bus clock, the MBR's partitions, read throughput,
//! the record store, where `kernel8.img` lies, and `config.txt` through
//! `embedded-sdmmc`. By default it only reads.
//!
//! Built with `SD_WRITE=1`, it also writes, but only to a card whose root
//! directory has a file named `SDWRITE.OK` (create it on a PC, on a spare
//! card): the record store several times, a 1 MiB `SDTEST.BIN` through
//! `embedded-sdmmc`, and that file's blocks again in place, timing each.
//!
//! Built with `SD_TRYBOOT=1` (same `SDWRITE.OK` check), it instead writes
//! `tryboot.txt` (`config.txt` plus `boot_delay=4`, `uart_2ndstage=1` and
//! `gpio=26=op,dl`), sets the firmware's tryboot flag and resets. If the
//! firmware reads `tryboot.txt`, the console shows the firmware's boot log,
//! the chainloader comes up about 4 s later than after a normal reset, and
//! `boot_probe` reports GPIO 26 as an output.
//!
//! Ends with `PASS` or `FAIL: <why>`.

#![no_std]
#![no_main]

use core::fmt::Write;
use embedded_sdmmc::{Mode, TimeSource, Timestamp, VolumeIdx, VolumeManager};
use rpi_hal::mini_uart::MiniUart;
use rpi_hal::sdhost::{BLOCK_SIZE, Block, Sd, SdBlockDevice};
use rpi_hal::sdstore::{self, RecordStore};
use rpi_hal::timer::now_us;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} sd_probe", env!("FIRMWARE_VERSION")).ok();
    match probe(&mut uart) {
        Ok(()) => writeln!(uart, "PASS").ok(),
        Err(why) => writeln!(uart, "FAIL: {why}").ok(),
    };
    loop {
        uart.poll_reset_request();
    }
}

/// Errors from any layer, for the console.
struct Fail(heapless_str::Str);

mod heapless_str {
    /// A short fixed-capacity string.
    pub struct Str {
        buf: [u8; 96],
        len: usize,
    }

    impl Str {
        pub fn new() -> Self {
            Self {
                buf: [0; 96],
                len: 0,
            }
        }

        pub fn as_str(&self) -> &str {
            core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
        }
    }

    impl core::fmt::Write for Str {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let n = s.len().min(self.buf.len() - self.len);
            self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }
}

impl core::fmt::Display for Fail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0.as_str())
    }
}

impl<E: core::fmt::Debug> From<E> for Fail {
    fn from(e: E) -> Self {
        let mut s = heapless_str::Str::new();
        write!(s, "{e:?}").ok();
        Self(s)
    }
}

fn fail(why: &str) -> Fail {
    let mut s = heapless_str::Str::new();
    s.write_str(why).ok();
    Fail(s)
}

/// A fixed date: the Pi has no real-time clock.
struct FixedTime;

impl TimeSource for FixedTime {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp {
            year_since_1970: 56,
            zero_indexed_month: 0,
            zero_indexed_day: 0,
            hours: 0,
            minutes: 0,
            seconds: 0,
        }
    }
}

static mut BUF: [Block; 128] = [[0; BLOCK_SIZE]; 128];

const TEST_FILE: &str = "SDTEST.BIN";
const TEST_BYTES: usize = 1024 * 1024;

#[expect(clippy::too_many_lines, reason = "one probe, step by step")]
fn probe(uart: &mut MiniUart) -> Result<(), Fail> {
    let t = now_us();
    let mut sd = Sd::new()?;
    writeln!(
        uart,
        "card: {} blocks ({} MiB), {} kHz, init {} ms",
        sd.num_blocks(),
        sd.num_blocks() / 2048,
        sd.clock_hz() / 1000,
        (now_us() - t) / 1000
    )
    .ok();
    let mut first_start = 0;
    for (i, p) in sdstore::partitions(&mut sd)?.iter().enumerate() {
        if let Some(p) = p {
            writeln!(
                uart,
                "partition {}: type {:#04x}, start {}, {} blocks",
                i + 1,
                p.kind,
                p.start,
                p.blocks
            )
            .ok();
            if first_start == 0 {
                first_start = p.start;
            }
        }
    }

    // SAFETY: the only reference to BUF, in a single-threaded program.
    #[allow(unsafe_code)]
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
    for &n in &[1usize, 8, 128] {
        let total = 4096;
        let t = now_us();
        let mut block = first_start;
        while block < first_start + total {
            sd.read(block, &mut buf[..n])?;
            block += n as u64;
        }
        report(uart, "read", total, n, now_us() - t);
    }

    let mut store = RecordStore::open(
        &mut sd,
        RecordStore::DEFAULT_FIRST_BLOCK,
        RecordStore::DEFAULT_BLOCKS_PER_COPY,
    )?;
    let mut record = [0u8; 64];
    match store.read(&mut sd, &mut record)? {
        Some(n) => writeln!(
            uart,
            "record store: {n}-byte record: {:02x?}",
            &record[..n.min(16)]
        )
        .ok(),
        None => writeln!(
            uart,
            "record store: empty (capacity {} bytes)",
            store.capacity()
        )
        .ok(),
    };
    for name in ["KERNEL8.IMG", "CONFIG.TXT"] {
        match sdstore::file_extent(&mut sd, name) {
            Ok(e) => writeln!(
                uart,
                "{name}: {} bytes in blocks {}..{}",
                e.size,
                e.first_block,
                e.first_block + e.blocks
            )
            .ok(),
            Err(e) => writeln!(uart, "{name}: {e}").ok(),
        };
    }

    let fs = VolumeManager::new(SdBlockDevice::new(sd), FixedTime);
    let write_ok = {
        let volume = fs.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        let file = root.open_file_in_dir("CONFIG.TXT", Mode::ReadOnly)?;
        let mut text = [0u8; 64];
        let n = file.read(&mut text)?;
        let line = text[..n].split(|&b| b == b'\n').next().unwrap_or(&[]);
        writeln!(
            uart,
            "config.txt starts: {:?}",
            core::str::from_utf8(line).unwrap_or("?")
        )
        .ok();
        file.close()?;
        let ok = root.find_directory_entry("SDWRITE.OK").is_ok();
        root.close()?;
        volume.close()?;
        ok
    };
    let (device, _) = fs.free();
    let sd = device.into_inner();

    let tryboot = option_env!("SD_TRYBOOT").is_some();
    if option_env!("SD_WRITE").is_none() && !tryboot {
        return Ok(());
    }
    if !write_ok {
        return Err(fail("no SDWRITE.OK on this card, so nothing written"));
    }
    if tryboot {
        return set_up_tryboot(uart, sd);
    }
    write_tests(uart, sd, &mut store, buf)
}

fn report(uart: &mut MiniUart, what: &str, blocks: u64, per_call: usize, us: u64) {
    let us = us.max(1);
    writeln!(
        uart,
        "{what} {} KiB in {per_call}-block calls: {} ms, {} KiB/s",
        blocks / 2,
        us / 1000,
        blocks / 2 * 1_000_000 / us
    )
    .ok();
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "test patterns wrap a counter into a byte"
)]
#[expect(clippy::too_many_lines, reason = "one test sequence, step by step")]
fn write_tests(
    uart: &mut MiniUart,
    mut sd: Sd,
    store: &mut RecordStore,
    buf: &mut [Block; 128],
) -> Result<(), Fail> {
    // The record store: write records of growing length, reopen and check.
    for round in 0..4u8 {
        let mut data = [0u8; 4000];
        let len = 100 + 1300 * usize::from(round);
        for (i, b) in data[..len].iter_mut().enumerate() {
            *b = (i as u8) ^ round;
        }
        let t = now_us();
        store.write(&mut sd, &data[..len])?;
        let us = now_us() - t;
        let reopened = RecordStore::open(
            &mut sd,
            RecordStore::DEFAULT_FIRST_BLOCK,
            RecordStore::DEFAULT_BLOCKS_PER_COPY,
        )?;
        let mut back = [0u8; 4000];
        let n = reopened
            .read(&mut sd, &mut back)?
            .ok_or_else(|| fail("record store empty after a write"))?;
        if back[..n] != data[..len] {
            return Err(fail("record store read back differs"));
        }
        writeln!(
            uart,
            "record store: wrote and read back {len} bytes ({us} us)"
        )
        .ok();
    }

    // A 1 MiB file through embedded-sdmmc (allocates clusters: test only).
    let fs = VolumeManager::new(SdBlockDevice::new(sd), FixedTime);
    {
        let volume = fs.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        let file = root.open_file_in_dir(TEST_FILE, Mode::ReadWriteCreateOrTruncate)?;
        let mut chunk = [0u8; 4096];
        let t = now_us();
        let mut written = 0;
        while written < TEST_BYTES {
            for (i, b) in chunk.iter_mut().enumerate() {
                *b = ((written + i) / 512) as u8;
            }
            file.write(&chunk)?;
            written += chunk.len();
        }
        file.flush()?;
        let us = now_us() - t;
        writeln!(uart, "FAT write of 1 MiB {TEST_FILE}: {} ms", us / 1000).ok();
        file.close()?;
        root.close()?;
        volume.close()?;
    }
    let (device, _) = fs.free();
    let mut sd = device.into_inner();
    let sd = &mut sd;

    // The same file's blocks, rewritten in place.
    let extent = sdstore::file_extent(sd, TEST_FILE)?;
    writeln!(
        uart,
        "{TEST_FILE}: {} bytes in blocks {}..{}",
        extent.size,
        extent.first_block,
        extent.first_block + extent.blocks
    )
    .ok();
    let blocks = (TEST_BYTES / BLOCK_SIZE) as u64;
    for &n in &[8usize, 128] {
        let t = now_us();
        let mut b = 0;
        while b < blocks {
            for (i, block) in buf[..n].iter_mut().enumerate() {
                block.fill(((b as usize + i) as u8).wrapping_add(n as u8));
            }
            sd.write(extent.first_block + b, &buf[..n])?;
            b += n as u64;
        }
        report(uart, "raw write", blocks, n, now_us() - t);
    }
    // Worst-case stall of a small write (card busy included), as a
    // link-key write would see: many 1- and 2-block writes, spread over the
    // test file.
    for n in [1usize, 2] {
        let (mut max, mut total) = (0, 0);
        let writes = 200u64;
        for w in 0..writes {
            let t = now_us();
            sd.write(extent.first_block + (w * 7) % (blocks - 2), &buf[..n])?;
            let us = now_us() - t;
            max = max.max(us);
            total += us;
        }
        writeln!(
            uart,
            "{writes} {n}-block writes: longest {max} us, average {} us",
            total / writes
        )
        .ok();
    }
    let mut b = 0;
    while b < blocks {
        for (i, block) in buf[..128].iter_mut().enumerate() {
            block.fill(((b as usize + i) as u8).wrapping_add(128));
        }
        sd.write(extent.first_block + b, &buf[..128])?;
        b += 128;
    }

    // Check what the last pass wrote.
    let mut b = 0;
    while b < blocks {
        sd.read(extent.first_block + b, &mut buf[..128])?;
        for (i, block) in buf.iter().enumerate() {
            let want = ((b as usize + i) as u8).wrapping_add(128);
            if block.iter().any(|&x| x != want) {
                return Err(fail("raw write read back differs"));
            }
        }
        b += 128;
    }
    writeln!(uart, "raw write read back: 1 MiB intact").ok();
    Ok(())
}

/// Writes `tryboot.txt`, sets the tryboot flag and
/// resets.
fn set_up_tryboot(uart: &mut MiniUart, sd: Sd) -> Result<(), Fail> {
    let fs = VolumeManager::new(SdBlockDevice::new(sd), FixedTime);
    {
        let volume = fs.open_volume(VolumeIdx(0))?;
        let root = volume.open_root_dir()?;
        let mut config = [0u8; 2048];
        let file = root.open_file_in_dir("CONFIG.TXT", Mode::ReadOnly)?;
        let mut n = 0;
        while n < config.len() {
            let read = file.read(&mut config[n..])?;
            if read == 0 {
                break;
            }
            n += read;
        }
        file.close()?;
        let file = root.open_file_in_dir("TRYBOOT.TXT", Mode::ReadWriteCreateOrTruncate)?;
        file.write(&config[..n])?;
        // Markers of a tryboot boot that need no help from the booted
        // program: the firmware does not pass `cmdline=` through the mailbox
        // without a device tree.
        file.write(
            b"\n# Written by sd_probe: markers of a tryboot boot. A 4 s delay\n\
              # before the kernel and the firmware's own log on the UART show on\n\
              # the console; GPIO 26 as an output is what the booted program\n\
              # can read.\n\
              boot_delay=4\n\
              uart_2ndstage=1\n\
              gpio=26=op,dl\n",
        )?;
        file.close()?;
        root.close()?;
        volume.close()?;
    }
    writeln!(uart, "wrote tryboot.txt").ok();
    rpi_hal::mailbox::set_reboot_flags(1).map_err(|_| fail("set reboot flags failed"))?;
    writeln!(uart, "tryboot flag set; resetting").ok();
    let until = now_us() + 50_000;
    while now_us() < until {}
    rpi_hal::watchdog::reset();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = MiniUart::steal();
    writeln!(uart, "PANIC: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
