//! Brings up the Bluetooth controller in the WiFi chip over the PL011, as
//! Linux's `hci_uart` and `btbcm` do: power it on, reset it, download
//! Broadcom's patch, reset it again, and print its version and address
//! before and after. Ends with `PASS` or `FAIL: <step>` on the console.
//!
//! The patch comes from scripts/fetch-bt-firmware.sh.

#![no_std]
#![no_main]

use core::fmt::Write;
use embedded_hal::{delay::DelayNs, digital::OutputPin};
use rpi_hal::{gpio, mini_uart::MiniUart, pl011::Pl011, timer};

/// Broadcom's patch for the BCM43430B0: a sequence of HCI commands.
static PATCH: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../artifacts/bt/BCM43430B0.hcd"
));

/// The controller's power, active-high (`shutdown-gpios` in Linux's device
/// tree).
const BT_ON: u8 = 42;
/// The 32 kHz sleep clock the WiFi side shares, on GPCLK2.
const LPO_CLK: u8 = 43;
/// The rate the controller starts at, and returns to after the patch.
const INIT_BAUD: u32 = 115_200;
/// The rate to switch to for the patch and afterwards: Raspberry Pi's device
/// tree's `max-speed` for this controller.
const FAST_BAUD: u32 = 3_000_000;
/// How long a command may take to complete.
const COMMAND_TIMEOUT_US: u64 = 1_000_000;

// HCI opcodes (OGF << 10 | OCF).
const RESET: u16 = 0x0C03;
const READ_LOCAL_NAME: u16 = 0x0C14;
const READ_LOCAL_VERSION: u16 = 0x1001;
const READ_BD_ADDR: u16 = 0x1009;
/// Broadcom vendor command: get ready for a patch.
const DOWNLOAD_MINIDRIVER: u16 = 0xFC2E;
/// Broadcom vendor command: change the UART's baud rate. The controller
/// answers at the old rate, then switches.
const UPDATE_BAUD_RATE: u16 = 0xFC18;

const H4_COMMAND: u8 = 0x01;
const H4_EVENT: u8 = 0x04;
const EVENT_COMMAND_COMPLETE: u8 = 0x0E;
const EVENT_COMMAND_STATUS: u8 = 0x0F;

rpi_hal::entry!(main);

fn main() -> ! {
    let mut uart = MiniUart::new(115_200);
    writeln!(uart, "\nrpi-hal {} bt_probe", env!("FIRMWARE_VERSION")).ok();
    match probe(&mut uart) {
        Ok(()) => writeln!(uart, "PASS").ok(),
        Err(step) => writeln!(uart, "FAIL: {step}").ok(),
    };
    loop {
        uart.poll_reset_request();
    }
}

fn probe(uart: &mut MiniUart) -> Result<(), Failure> {
    let mut delay = timer::Delay;

    gpio::set_pull(LPO_CLK, gpio::Pull::None);
    gpio::set_function(LPO_CLK, gpio::Function::Alt0);
    let mut bt_on = gpio::Output::new(BT_ON);
    bt_on.set_low().ok();
    delay.delay_ms(10);
    let mut hci = Hci {
        uart: Pl011::new(INIT_BAUD),
        buf: [0; 260],
    };
    let start = timer::now_us();
    bt_on.set_high().ok();
    delay.delay_ms(100);
    hci.drain();
    writeln!(uart, "UART clock {} MHz", hci.uart.clock_hz() / 1_000_000).ok();

    hci.command(RESET, &[]).map_err(|e| e.at("reset"))?;
    writeln!(
        uart,
        "reset done {} ms after power-on",
        (timer::now_us() - start) / 1000
    )
    .ok();
    report(uart, &mut hci, "ROM")?;

    // The patch: a minidriver mode, then the file's commands one by one.
    let patch_start = timer::now_us();
    hci.set_baud(FAST_BAUD)
        .map_err(|e| e.at("switch to fast rate"))?;
    hci.command(DOWNLOAD_MINIDRIVER, &[])
        .map_err(|e| e.at("download minidriver"))?;
    delay.delay_ms(50);
    let mut rest = PATCH;
    let mut commands = 0;
    while rest.len() >= 3 {
        let opcode = u16::from_le_bytes([rest[0], rest[1]]);
        let len = usize::from(rest[2]);
        let Some(params) = rest.get(3..3 + len) else {
            return Err(Failure::new("patch file truncated"));
        };
        hci.command(opcode, params)
            .map_err(|e| e.at("patch command"))?;
        rest = &rest[3 + len..];
        commands += 1;
    }
    // The last command launches the patch, which restarts the controller at
    // its initial rate.
    delay.delay_ms(250);
    hci.uart.set_baud(INIT_BAUD);
    hci.drain();
    writeln!(
        uart,
        "patch: {commands} commands, {} bytes, in {} ms",
        PATCH.len(),
        (timer::now_us() - patch_start) / 1000
    )
    .ok();

    hci.command(RESET, &[])
        .map_err(|e| e.at("reset after patch"))?;
    hci.set_baud(FAST_BAUD)
        .map_err(|e| e.at("switch to fast rate after patch"))?;
    report(uart, &mut hci, "patched")?;

    let addr = hci
        .command(READ_BD_ADDR, &[])
        .map_err(|e| e.at("read address"))?;
    let a = &hci.buf[addr];
    writeln!(
        uart,
        "BD_ADDR {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, ready {} ms after power-on",
        a[5],
        a[4],
        a[3],
        a[2],
        a[1],
        a[0],
        (timer::now_us() - start) / 1000
    )
    .ok();
    Ok(())
}

/// Prints the controller's version and name.
fn report(uart: &mut MiniUart, hci: &mut Hci, when: &str) -> Result<(), Failure> {
    let v = hci
        .command(READ_LOCAL_VERSION, &[])
        .map_err(|e| e.at("read version"))?;
    let v = &hci.buf[v];
    writeln!(
        uart,
        "{when}: HCI {} rev {:#06x}, LMP {} subversion {:#06x}, manufacturer {}",
        v[0],
        u16::from_le_bytes([v[1], v[2]]),
        v[3],
        u16::from_le_bytes([v[6], v[7]]),
        u16::from_le_bytes([v[4], v[5]]),
    )
    .ok();
    let name = hci
        .command(READ_LOCAL_NAME, &[])
        .map_err(|e| e.at("read name"))?;
    let name = &hci.buf[name];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    writeln!(
        uart,
        "{when}: name {:?}",
        core::str::from_utf8(&name[..end]).unwrap_or("?")
    )
    .ok();
    Ok(())
}

/// Which step failed, and how.
struct Failure {
    step: &'static str,
    why: &'static str,
    detail: u16,
}

impl Failure {
    fn new(step: &'static str) -> Self {
        Self {
            step,
            why: "",
            detail: 0,
        }
    }
}

impl core::fmt::Display for Failure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.step)?;
        if !self.why.is_empty() {
            write!(f, ": {} ({:#06x})", self.why, self.detail)?;
        }
        Ok(())
    }
}

/// How a command failed.
struct CommandError {
    why: &'static str,
    detail: u16,
}

impl CommandError {
    fn at(self, step: &'static str) -> Failure {
        Failure {
            step,
            why: self.why,
            detail: self.detail,
        }
    }
}

/// HCI over H4 on the PL011, one command at a time.
struct Hci {
    uart: Pl011,
    buf: [u8; 260],
}

impl Hci {
    /// Throws away whatever the controller sent before.
    fn drain(&mut self) {
        while self.uart.try_read_byte().is_some() {}
    }

    /// Switches the controller's UART and ours to `baud`.
    fn set_baud(&mut self, baud: u32) -> Result<(), CommandError> {
        let mut params = [0u8; 6];
        params[2..].copy_from_slice(&baud.to_le_bytes());
        self.command(UPDATE_BAUD_RATE, &params)?;
        self.uart.set_baud(baud);
        // Give the controller time to switch before the next command.
        timer::Delay.delay_ms(10);
        Ok(())
    }

    fn read_byte(&mut self, deadline: u64) -> Result<u8, CommandError> {
        loop {
            match self.uart.try_read_byte() {
                Some(Ok(b)) => return Ok(b),
                Some(Err(_)) => {
                    return Err(CommandError {
                        why: "UART receive error",
                        detail: 0,
                    });
                }
                None if timer::now_us() > deadline => {
                    return Err(CommandError {
                        why: "no reply",
                        detail: 0,
                    });
                }
                None => {}
            }
        }
    }

    /// Sends a command and waits for its Command Complete, skipping other
    /// events. Returns where its return parameters (after the status) are
    /// in `self.buf`.
    fn command(
        &mut self,
        opcode: u16,
        params: &[u8],
    ) -> Result<core::ops::Range<usize>, CommandError> {
        let [lo, hi] = opcode.to_le_bytes();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "HCI parameters are at most 255 bytes"
        )]
        let header = [H4_COMMAND, lo, hi, params.len() as u8];
        for &b in header.iter().chain(params) {
            self.uart.write_byte(b);
        }
        let deadline = timer::now_us() + COMMAND_TIMEOUT_US;
        loop {
            if self.read_byte(deadline)? != H4_EVENT {
                continue;
            }
            let code = self.read_byte(deadline)?;
            let len = usize::from(self.read_byte(deadline)?);
            for i in 0..len {
                self.buf[i] = self.read_byte(deadline)?;
            }
            let p = &self.buf[..len];
            match code {
                // Num_HCI_Command_Packets, Command_Opcode, Status, return parameters.
                EVENT_COMMAND_COMPLETE
                    if len >= 4 && u16::from_le_bytes([p[1], p[2]]) == opcode =>
                {
                    if p[3] != 0 {
                        return Err(CommandError {
                            why: "error status",
                            detail: u16::from(p[3]),
                        });
                    }
                    return Ok(4..len);
                }
                // Status, Num_HCI_Command_Packets, Command_Opcode.
                EVENT_COMMAND_STATUS
                    if len >= 4 && u16::from_le_bytes([p[2], p[3]]) == opcode && p[0] != 0 =>
                {
                    return Err(CommandError {
                        why: "error status",
                        detail: u16::from(p[0]),
                    });
                }
                _ => {}
            }
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = MiniUart::steal();
    writeln!(uart, "PANIC: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
