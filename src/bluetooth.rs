//! Brings up the Bluetooth controller in the Zero 2 W's WiFi chip (a
//! BCM43430B0) over the PL011, as Linux's `hci_uart` and `btbcm` do: power
//! it on, reset it, switch both ends to 3 Mbaud, download Broadcom's patch
//! and reset it again. [`bring_up`] then hands over the UART, ready for an
//! HCI host stack (split it for `bt-hci-serial`'s H4 transport).
//!
//! The patch is Broadcom's `BCM43430B0.hcd` (Linux loads it as
//! `BCM43430B0.raspberrypi,model-zero-2-w.hcd`), passed in by the caller:
//! it is redistributable but not this crate's to ship.

use core::fmt;
use core::ops::Range;

use embedded_hal::{delay::DelayNs, digital::OutputPin};

use crate::{gpio, pl011, pl011::Pl011, timer};

/// The controller's power, active-high (`shutdown-gpios` in Linux's device
/// tree).
const BT_ON: u8 = 42;
/// The 32 kHz sleep clock the WiFi side shares, on GPCLK2.
const LPO_CLK: u8 = 43;
/// The rate the controller starts at, and returns to after the patch.
const INIT_BAUD: u32 = 115_200;
/// The rate to switch to for the patch and afterwards: Raspberry Pi's device
/// tree's `max-speed` for this controller.
pub const BAUD: u32 = 3_000_000;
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

/// What the controller reported during [`bring_up`].
#[derive(Clone, Debug)]
pub struct Info {
    /// Its version from ROM, before the patch.
    pub rom: Version,
    /// Its name from ROM, such as `BCM43430B0`.
    pub rom_name: Name,
    /// Its version once patched.
    pub patched: Version,
    /// Its name once patched, which names the patch's build.
    pub name: Name,
    /// The Bluetooth address, most significant byte first, as it is written
    /// (`98:fe:...`).
    pub bd_addr: [u8; 6],
    /// The commands the patch held.
    pub patch_commands: u16,
    /// Microseconds from power-on to the end of the first reset.
    pub reset_us: u32,
    /// Microseconds the patch took, including the waits around it.
    pub patch_us: u32,
    /// Microseconds from power-on to a patched controller at [`BAUD`].
    pub ready_us: u32,
}

/// The answer to HCI Read Local Version Information.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    /// The HCI version (8 is Bluetooth 4.2).
    pub hci: u8,
    /// The HCI revision; the patch changes it.
    pub hci_revision: u16,
    /// The LMP version.
    pub lmp: u8,
    /// The LMP subversion.
    pub lmp_subversion: u16,
    /// The manufacturer's company identifier (15 is Broadcom).
    pub manufacturer: u16,
}

/// A controller's local name, up to 248 bytes of UTF-8.
#[derive(Clone)]
pub struct Name {
    bytes: [u8; 248],
    len: u8,
}

impl Name {
    fn new(raw: &[u8]) -> Self {
        let end = raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(raw.len())
            .min(248);
        let mut bytes = [0; 248];
        bytes[..end].copy_from_slice(&raw[..end]);
        #[expect(clippy::cast_possible_truncation, reason = "at most 248")]
        Self {
            bytes,
            len: end as u8,
        }
    }

    /// The name, or `"?"` if it is not UTF-8.
    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("?")
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A step of [`bring_up`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// What [`bring_up`] was doing, such as `"reset after patch"`.
    pub step: &'static str,
    /// How it failed.
    pub cause: Cause,
}

/// How a step of [`bring_up`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    /// The controller did not answer within a second.
    NoReply,
    /// The UART flagged a received byte.
    Uart(pl011::Error),
    /// The controller rejected the command with this HCI status.
    Status(u8),
    /// The patch ends partway through a command.
    PatchTruncated,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.step)?;
        match self.cause {
            Cause::NoReply => f.write_str("no reply"),
            Cause::Uart(e) => write!(f, "{e}"),
            Cause::Status(status) => write!(f, "HCI status {status:#04x}"),
            Cause::PatchTruncated => f.write_str("patch truncated"),
        }
    }
}

impl core::error::Error for Error {}

/// Powers the controller on and patches it with `patch` (the `.hcd` file's
/// contents), leaving it reset and talking at [`BAUD`]. Blocks for about
/// 0.65 s. Returns the HCI UART and what the controller reported.
///
/// Takes GPIO 30-33 (the PL011), 42 (power) and 43 (the sleep clock, which
/// the WiFi side uses too).
///
/// # Errors
///
/// The step that failed, and how.
pub fn bring_up(patch: &[u8]) -> Result<(Pl011, Info), Error> {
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
    let since_start = || {
        #[expect(clippy::cast_possible_truncation, reason = "well under an hour")]
        let us = (timer::now_us() - start) as u32;
        us
    };
    bt_on.set_high().ok();
    delay.delay_ms(100);
    hci.drain();

    hci.command(RESET, &[]).map_err(at("reset"))?;
    let reset_us = since_start();
    let rom = hci.version()?;
    let rom_name = hci.name()?;

    // The patch: a minidriver mode, then the file's commands one by one.
    let patch_start = since_start();
    hci.set_baud(BAUD).map_err(at("switch to 3 Mbaud"))?;
    hci.command(DOWNLOAD_MINIDRIVER, &[])
        .map_err(at("download minidriver"))?;
    delay.delay_ms(50);
    let mut rest = patch;
    let mut patch_commands: u16 = 0;
    while rest.len() >= 3 {
        let opcode = u16::from_le_bytes([rest[0], rest[1]]);
        let len = usize::from(rest[2]);
        let params = rest.get(3..3 + len).ok_or(Error {
            step: "patch",
            cause: Cause::PatchTruncated,
        })?;
        hci.command(opcode, params).map_err(at("patch command"))?;
        rest = &rest[3 + len..];
        patch_commands += 1;
    }
    // The last command launches the patch, which restarts the controller at
    // its initial rate.
    delay.delay_ms(250);
    hci.uart.set_baud(INIT_BAUD);
    hci.drain();
    let patch_us = since_start() - patch_start;

    hci.command(RESET, &[]).map_err(at("reset after patch"))?;
    hci.set_baud(BAUD)
        .map_err(at("switch to 3 Mbaud after patch"))?;
    let patched = hci.version()?;
    let name = hci.name()?;
    let addr = hci.command(READ_BD_ADDR, &[]).map_err(at("read address"))?;
    let mut bd_addr: [u8; 6] = hci.buf[addr][..6].try_into().map_err(|_| Error {
        step: "read address",
        cause: Cause::NoReply,
    })?;
    bd_addr.reverse();

    let info = Info {
        rom,
        rom_name,
        patched,
        name,
        bd_addr,
        patch_commands,
        reset_us,
        patch_us,
        ready_us: since_start(),
    };
    Ok((hci.uart, info))
}

fn at(step: &'static str) -> impl Fn(Cause) -> Error {
    move |cause| Error { step, cause }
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
    fn set_baud(&mut self, baud: u32) -> Result<(), Cause> {
        let mut params = [0u8; 6];
        params[2..].copy_from_slice(&baud.to_le_bytes());
        self.command(UPDATE_BAUD_RATE, &params)?;
        self.uart.set_baud(baud);
        // Give the controller time to switch before the next command.
        timer::Delay.delay_ms(10);
        Ok(())
    }

    fn version(&mut self) -> Result<Version, Error> {
        let v = self
            .command(READ_LOCAL_VERSION, &[])
            .map_err(at("read version"))?;
        let v = &self.buf[v];
        if v.len() < 8 {
            return Err(Error {
                step: "read version",
                cause: Cause::NoReply,
            });
        }
        Ok(Version {
            hci: v[0],
            hci_revision: u16::from_le_bytes([v[1], v[2]]),
            lmp: v[3],
            manufacturer: u16::from_le_bytes([v[4], v[5]]),
            lmp_subversion: u16::from_le_bytes([v[6], v[7]]),
        })
    }

    fn name(&mut self) -> Result<Name, Error> {
        let name = self
            .command(READ_LOCAL_NAME, &[])
            .map_err(at("read name"))?;
        Ok(Name::new(&self.buf[name]))
    }

    fn read_byte(&mut self, deadline: u64) -> Result<u8, Cause> {
        loop {
            match self.uart.try_read_byte() {
                Some(Ok(b)) => return Ok(b),
                Some(Err(e)) => return Err(Cause::Uart(e)),
                None if timer::now_us() > deadline => return Err(Cause::NoReply),
                None => {}
            }
        }
    }

    /// Sends a command and waits for its Command Complete, skipping other
    /// events. Returns where its return parameters (after the status) are
    /// in `self.buf`.
    fn command(&mut self, opcode: u16, params: &[u8]) -> Result<Range<usize>, Cause> {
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
                        return Err(Cause::Status(p[3]));
                    }
                    return Ok(4..len);
                }
                // Status, Num_HCI_Command_Packets, Command_Opcode.
                EVENT_COMMAND_STATUS
                    if len >= 4 && u16::from_le_bytes([p[2], p[3]]) == opcode && p[0] != 0 =>
                {
                    return Err(Cause::Status(p[0]));
                }
                _ => {}
            }
        }
    }
}
