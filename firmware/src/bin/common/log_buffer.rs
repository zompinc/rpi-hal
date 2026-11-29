//! A `log` logger that interrupt handlers can call: records go into a RAM
//! ring buffer, and the [`drain`] task writes them to the console. Writing
//! straight to the UART from an interrupt handler waits about 90 us per
//! character, which is enough to wedge a driver that logs on every
//! interrupt (embassy-usb's at trace level).
//!
//! When the buffer is full, the oldest text goes, so after a fault the
//! console still shows what led up to it.

use core::cell::RefCell;
use core::fmt::Write;

use critical_section::Mutex;
use embassy_time::Timer;
use rpi_hal::mini_uart::MiniUart;

const SIZE: usize = 32 * 1024;

struct Ring {
    data: [u8; SIZE],
    head: usize,
    len: usize,
    dropped: u32,
}

impl Write for Ring {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.len == SIZE {
                self.head = (self.head + 1) % SIZE;
                self.len -= 1;
                self.dropped += 1;
            }
            self.data[(self.head + self.len) % SIZE] = b;
            self.len += 1;
        }
        Ok(())
    }
}

static RING: Mutex<RefCell<Ring>> = Mutex::new(RefCell::new(Ring {
    data: [0; SIZE],
    head: 0,
    len: 0,
    dropped: 0,
}));

struct Logger;
static LOGGER: Logger = Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let now = rpi_hal::timer::now_us();
        critical_section::with(|cs| {
            writeln!(
                RING.borrow_ref_mut(cs),
                "{:>4}.{:06} [{:>5}] {}",
                now / 1_000_000,
                now % 1_000_000,
                record.level(),
                record.args()
            )
            .ok();
        });
    }

    fn flush(&self) {}
}

/// Installs the logger at `level`. Spawn [`drain`] to see the records.
pub fn init(level: log::LevelFilter) {
    log::set_logger(&LOGGER).ok();
    log::set_max_level(level);
}

/// Writes buffered records to the console, and says when the buffer
/// overflowed.
#[embassy_executor::task]
pub async fn drain() -> ! {
    let mut uart = MiniUart::steal();
    let mut chunk = [0u8; 256];
    loop {
        let (n, dropped) = critical_section::with(|cs| {
            let mut ring = RING.borrow_ref_mut(cs);
            let n = ring.len.min(chunk.len());
            for (i, c) in chunk[..n].iter_mut().enumerate() {
                *c = ring.data[(ring.head + i) % SIZE];
            }
            ring.head = (ring.head + n) % SIZE;
            ring.len -= n;
            (n, core::mem::take(&mut ring.dropped))
        });
        if dropped > 0 {
            writeln!(uart, "[log: {dropped} older byte(s) dropped]").ok();
        }
        if n == 0 {
            Timer::after_millis(5).await;
            continue;
        }
        for &b in &chunk[..n] {
            uart.write_char(char::from(b)).ok();
        }
    }
}
