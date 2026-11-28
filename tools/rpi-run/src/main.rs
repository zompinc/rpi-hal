//! Cargo runner for rpi-hal programs: turns the ELF cargo built into a raw
//! image, resets the Pi into the chainloader, sends the image, then shows the
//! console with timestamps.
//!
//! ```text
//! rpi-run <elf> [--port PORT] [--until TEXT[|TEXT...]] [--timeout SECONDS] [--baud RATE]
//! rpi-run --version
//! ```
//!
//! The port comes from `--port`, else `RPI_PORT`, else the only USB serial
//! port present. Without `--until` the console runs until Ctrl-C; with it,
//! the runner exits 0 on the first line containing one of the texts and 1 if
//! `--timeout` (default 30 s) passes first. `--baud` sets the rate the
//! program is sent at (default 921600; the console stays at 115200).
//!
//! The protocol is described in `examples/chainloader.rs`.

use object::{Object, ObjectSegment};
use std::{
    env, io,
    process::ExitCode,
    time::{Duration, Instant},
};

/// The console rate, which the chainloader also starts at.
const BAUD: u32 = 115_200;
/// The default rate for sending the program (`--baud`).
const TRANSFER_BAUD: u32 = 921_600;
const RESET_REQUEST: &[u8] = &[0x04; 3];
const LOADER_HELLO: &[u8] = &[0x03; 3];
const LOADER_WAIT: Duration = Duration::from_secs(10);

type Result<T> = std::result::Result<T, String>;

struct Args {
    elf: String,
    port: Option<String>,
    until: Vec<String>,
    timeout: Duration,
    baud: u32,
}

fn parse_args() -> Result<Args> {
    let mut args = env::args().skip(1);
    let mut elf = None;
    let mut port = None;
    let mut until = Vec::new();
    let mut timeout = Duration::from_secs(30);
    let mut baud = TRANSFER_BAUD;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--version" => {
                println!("rpi-run {}", env!("RPI_RUN_VERSION"));
                std::process::exit(0);
            }
            "--port" => port = Some(value("--port")?),
            "--until" => until = value("--until")?.split('|').map(String::from).collect(),
            "--timeout" => {
                let s = value("--timeout")?;
                let secs: f64 = s.parse().map_err(|_| format!("bad --timeout {s}"))?;
                timeout = Duration::from_secs_f64(secs);
            }
            "--baud" => {
                let s = value("--baud")?;
                baud = s.parse().map_err(|_| format!("bad --baud {s}"))?;
            }
            _ if arg.starts_with("--") => return Err(format!("unknown option {arg}")),
            _ if elf.is_none() => elf = Some(arg),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    Ok(Args {
        elf: elf
            .ok_or("usage: rpi-run <elf> [--port PORT] [--until TEXT] [--timeout S] [--baud B]")?,
        port,
        until,
        timeout,
        baud,
    })
}

/// The ELF's loadable segments laid out from the lowest physical address,
/// as `objcopy -O binary` makes them.
fn elf_to_image(path: &str) -> Result<Vec<u8>> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let file = object::File::parse(&*data).map_err(|e| format!("{path}: {e}"))?;
    let segments: Vec<_> = file
        .segments()
        .filter_map(|s| {
            let bytes = s.data().ok()?;
            (!bytes.is_empty()).then_some((s.address(), bytes))
        })
        .collect();
    let base = segments
        .iter()
        .map(|s| s.0)
        .min()
        .ok_or("no loadable segments")?;
    if base != 0x8_0000 {
        return Err(format!("image starts at {base:#x}, not 0x80000"));
    }
    let end = segments
        .iter()
        .map(|(a, b)| a + b.len() as u64)
        .max()
        .unwrap_or(base);
    let too_big = |_| format!("{path}: image too large");
    let mut image = vec![0u8; usize::try_from(end - base).map_err(too_big)?];
    for (addr, bytes) in segments {
        let off = usize::try_from(addr - base).map_err(too_big)?;
        image[off..off + bytes.len()].copy_from_slice(bytes);
    }
    Ok(image)
}

fn pick_port(explicit: Option<String>) -> Result<String> {
    if let Some(p) = explicit.or_else(|| env::var("RPI_PORT").ok()) {
        return Ok(p);
    }
    let ports = serialport::available_ports().map_err(|e| e.to_string())?;
    let usb: Vec<_> = ports
        .into_iter()
        .filter(|p| matches!(p.port_type, serialport::SerialPortType::UsbPort(_)))
        .map(|p| p.port_name)
        .collect();
    match usb.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err("no USB serial port found; set RPI_PORT or pass --port".into()),
        many => Err(format!(
            "several USB serial ports ({}); set RPI_PORT",
            many.join(", ")
        )),
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                crc >> 1 ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Reads until `token` arrives or `limit` passes.
fn wait_for(port: &mut dyn serialport::SerialPort, token: &[u8], limit: Duration) -> bool {
    let start = Instant::now();
    let mut seen = Vec::new();
    let mut buf = [0u8; 64];
    while start.elapsed() < limit {
        if let Ok(n) = port.read(&mut buf) {
            seen.extend_from_slice(&buf[..n]);
            if seen.windows(token.len()).any(|w| w == token) {
                return true;
            }
            let keep = seen.len().saturating_sub(token.len());
            seen.drain(..keep);
        }
    }
    false
}

/// Reads exactly two reply bytes, skipping the loader's announcements.
fn read_reply(port: &mut dyn serialport::SerialPort, limit: Duration) -> Result<[u8; 2]> {
    let start = Instant::now();
    let mut reply = Vec::new();
    let mut byte = [0u8; 1];
    while reply.len() < 2 {
        if start.elapsed() > limit {
            return Err(format!("no reply from the loader (got {reply:?})"));
        }
        if let Ok(1) = port.read(&mut byte)
            && !(reply.is_empty() && byte[0] == LOADER_HELLO[0])
        {
            reply.push(byte[0]);
        }
    }
    Ok([reply[0], reply[1]])
}

fn load(port: &mut dyn serialport::SerialPort, image: &[u8], rate: u32) -> Result<()> {
    let io = |e: io::Error| e.to_string();
    let set_rate = |port: &mut dyn serialport::SerialPort, baud| {
        port.set_baud_rate(baud).map_err(|e| e.to_string())
    };
    port.write_all(RESET_REQUEST).map_err(io)?;
    eprintln!("rpi-run: waiting for the chainloader...");
    if !wait_for(port, LOADER_HELLO, LOADER_WAIT) {
        return Err("no chainloader: reset or power-cycle the Pi".into());
    }
    port.clear(serialport::ClearBuffer::Input)
        .map_err(|e| e.to_string())?;

    let size = u32::try_from(image.len()).map_err(|_| "image too large for the loader")?;
    let mut header = b"LOAD".to_vec();
    header.extend_from_slice(&size.to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    port.write_all(&header).map_err(io)?;
    match &read_reply(port, Duration::from_secs(2))? {
        b"OK" => {}
        other => return Err(format!("loader refused the size or rate: {other:?}")),
    }

    // The loader switches right after its `OK` has left; give it a moment.
    set_rate(port, rate)?;
    std::thread::sleep(Duration::from_millis(20));
    let start = Instant::now();
    port.write_all(image).map_err(io)?;
    port.write_all(&crc32(image).to_le_bytes()).map_err(io)?;
    port.flush().map_err(io)?;
    // Ten bits a byte on the wire (start, eight data, stop).
    let send_time = Duration::from_secs_f64(f64::from(size) * 10.0 / f64::from(rate));
    let reply = read_reply(port, send_time + Duration::from_secs(2));
    // Back to the console rate before the loader's hand-over pause ends.
    set_rate(port, BAUD)?;
    match &reply? {
        b"GO" => {}
        other => return Err(format!("load failed: {other:?}")),
    }
    eprintln!(
        "rpi-run: loaded {} bytes at {rate} baud in {:.2} s",
        image.len(),
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Prints console lines; returns whether a line matched `until`.
fn console(port: &mut dyn serialport::SerialPort, until: &[String], timeout: Duration) -> bool {
    let start = Instant::now();
    let mut line = Vec::new();
    let mut buf = [0u8; 256];
    while until.is_empty() || start.elapsed() < timeout {
        let Ok(n) = port.read(&mut buf) else { continue };
        for &b in &buf[..n] {
            match b {
                b'\n' => {
                    let text = String::from_utf8_lossy(&line);
                    println!("[{:8.3}] {text}", start.elapsed().as_secs_f64());
                    if until.iter().any(|u| text.contains(u.as_str())) {
                        return true;
                    }
                    line.clear();
                }
                b'\r' => {}
                _ => line.push(b),
            }
        }
    }
    false
}

fn run() -> Result<bool> {
    let args = parse_args()?;
    let image = elf_to_image(&args.elf)?;
    let name = pick_port(args.port)?;
    let mut port = serialport::new(&name, BAUD)
        .timeout(Duration::from_millis(50))
        .open()
        .map_err(|e| format!("{name}: {e}"))?;
    eprintln!("rpi-run: {} on {name}", args.elf);
    load(&mut *port, &image, args.baud)?;
    Ok(console(&mut *port, &args.until, args.timeout))
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("rpi-run: timed out");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("rpi-run: {e}");
            ExitCode::from(2)
        }
    }
}
