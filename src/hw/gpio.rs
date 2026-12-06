//! GPIO character device, uAPI v2 (Linux 5.10+).
//!
//! Lines are requested by offset on the chip that drives the 40-pin header,
//! found by its label, so the gpiochip0 / gpiochip4 renumbering between
//! kernels does not matter.

use super::{errno, ioc, IOC_READ, IOC_WRITE};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::time::Duration;

const GPIO_MAX_NAME_SIZE: usize = 32;
const GPIO_V2_LINES_MAX: usize = 64;
const GPIO_V2_LINE_NUM_ATTRS_MAX: usize = 10;

pub const FLAG_ACTIVE_LOW: u64 = 1 << 1;
pub const FLAG_INPUT: u64 = 1 << 2;
pub const FLAG_OUTPUT: u64 = 1 << 3;
pub const FLAG_EDGE_RISING: u64 = 1 << 4;
pub const FLAG_EDGE_FALLING: u64 = 1 << 5;
pub const FLAG_BIAS_PULL_UP: u64 = 1 << 8;
pub const FLAG_BIAS_PULL_DOWN: u64 = 1 << 9;
pub const FLAG_BIAS_DISABLED: u64 = 1 << 10;

const ATTR_ID_OUTPUT_VALUES: u32 = 2;
const ATTR_ID_DEBOUNCE: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LineAttribute {
    id: u32,
    padding: u32,
    /// flags, values or debounce_period_us depending on `id`.
    value: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LineConfigAttribute {
    attr: LineAttribute,
    mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LineConfig {
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [LineConfigAttribute; GPIO_V2_LINE_NUM_ATTRS_MAX],
}

#[repr(C)]
struct LineRequest {
    offsets: [u32; GPIO_V2_LINES_MAX],
    consumer: [u8; GPIO_MAX_NAME_SIZE],
    config: LineConfig,
    num_lines: u32,
    event_buffer_size: u32,
    padding: [u32; 5],
    fd: i32,
}

#[repr(C)]
#[derive(Default)]
struct LineValues {
    bits: u64,
    mask: u64,
}

#[repr(C)]
#[derive(Default)]
struct LineEvent {
    timestamp_ns: u64,
    id: u32,
    offset: u32,
    seqno: u32,
    line_seqno: u32,
    padding: [u32; 6],
}

#[repr(C)]
struct ChipInfo {
    name: [u8; GPIO_MAX_NAME_SIZE],
    label: [u8; GPIO_MAX_NAME_SIZE],
    lines: u32,
}

const GPIO_MAGIC: u64 = 0xB4;
const GPIO_GET_CHIPINFO_IOCTL: u64 = ioc(IOC_READ, GPIO_MAGIC, 0x01, std::mem::size_of::<ChipInfo>() as u64);
const GPIO_V2_GET_LINE_IOCTL: u64 = ioc(IOC_READ | IOC_WRITE, GPIO_MAGIC, 0x07, std::mem::size_of::<LineRequest>() as u64);
const GPIO_V2_LINE_GET_VALUES_IOCTL: u64 = ioc(IOC_READ | IOC_WRITE, GPIO_MAGIC, 0x0E, std::mem::size_of::<LineValues>() as u64);
const GPIO_V2_LINE_SET_VALUES_IOCTL: u64 = ioc(IOC_READ | IOC_WRITE, GPIO_MAGIC, 0x0F, std::mem::size_of::<LineValues>() as u64);

// Layout checks against the kernel headers.
const _: () = assert!(std::mem::size_of::<LineConfig>() == 272);
const _: () = assert!(std::mem::size_of::<LineRequest>() == 592);
const _: () = assert!(std::mem::size_of::<LineEvent>() == 48);
const _: () = assert!(std::mem::size_of::<ChipInfo>() == 68);

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

#[derive(Debug, Clone)]
pub struct Chip {
    pub path: String,
    pub name: String,
    pub label: String,
    pub lines: u32,
}

pub fn list_chips() -> Vec<Chip> {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/dev") else { return out };
    let mut paths: Vec<_> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("gpiochip")))
        .collect();
    paths.sort();
    for p in paths {
        let Ok(f) = File::open(&p) else { continue };
        let mut info = ChipInfo { name: [0; 32], label: [0; 32], lines: 0 };
        // SAFETY: info has the size encoded in the ioctl number.
        if unsafe { libc::ioctl(f.as_raw_fd(), GPIO_GET_CHIPINFO_IOCTL as libc::Ioctl, &mut info as *mut ChipInfo) } < 0 {
            continue;
        }
        out.push(Chip { path: p.display().to_string(), name: cstr(&info.name), label: cstr(&info.label), lines: info.lines });
    }
    out
}

/// The chip of the 40-pin header: pinctrl-rp1 (Pi 5), pinctrl-bcm2711 (Pi 4),
/// pinctrl-bcm2835 (older); `wanted` may name a path, chip name or label.
pub fn find_header_chip(wanted: &str) -> io::Result<Chip> {
    let chips = list_chips();
    if wanted != "auto" {
        return chips
            .into_iter()
            .find(|c| c.path == wanted || c.name == wanted || c.label == wanted)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("GPIO chip `{}` not found", wanted)));
    }
    for label in ["pinctrl-rp1", "pinctrl-bcm2712", "pinctrl-bcm2711", "pinctrl-bcm2835"] {
        if let Some(c) = chips.iter().find(|c| c.label == label) {
            return Ok(c.clone());
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, "no Raspberry Pi header GPIO chip found"))
}

/// A requested line. Released (and left as is) when dropped.
pub struct Line {
    file: File,
    pub offset: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias {
    PullUp,
    PullDown,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
}

fn request(chip: &str, offset: u32, flags: u64, output: Option<bool>, debounce_us: u32, consumer: &str) -> io::Result<Line> {
    let chip_file = OpenOptions::new().read(true).write(true).open(chip)?;
    let mut req = LineRequest {
        offsets: [0; GPIO_V2_LINES_MAX],
        consumer: [0; GPIO_MAX_NAME_SIZE],
        config: LineConfig::default(),
        num_lines: 1,
        event_buffer_size: 0,
        padding: [0; 5],
        fd: -1,
    };
    req.offsets[0] = offset;
    for (d, s) in req.consumer.iter_mut().zip(consumer.bytes().take(GPIO_MAX_NAME_SIZE - 1)) {
        *d = s;
    }
    req.config.flags = flags;
    let mut n = 0;
    if let Some(v) = output {
        req.config.attrs[n] =
            LineConfigAttribute { attr: LineAttribute { id: ATTR_ID_OUTPUT_VALUES, padding: 0, value: v as u64 }, mask: 1 };
        n += 1;
    }
    if debounce_us > 0 {
        req.config.attrs[n] =
            LineConfigAttribute { attr: LineAttribute { id: ATTR_ID_DEBOUNCE, padding: 0, value: debounce_us as u64 }, mask: 1 };
        n += 1;
    }
    req.config.num_attrs = n as u32;
    // SAFETY: req is a valid gpio_v2_line_request.
    if unsafe { libc::ioctl(chip_file.as_raw_fd(), GPIO_V2_GET_LINE_IOCTL as libc::Ioctl, &mut req as *mut LineRequest) } < 0 {
        return Err(errno());
    }
    // SAFETY: the kernel returned a new fd that we now own.
    let file = unsafe { File::from_raw_fd(req.fd) };
    Ok(Line { file, offset })
}

impl Line {
    pub fn output(chip: &str, offset: u32, initial: bool, active_low: bool, consumer: &str) -> io::Result<Line> {
        let flags = FLAG_OUTPUT | if active_low { FLAG_ACTIVE_LOW } else { 0 };
        request(chip, offset, flags, Some(initial), 0, consumer)
    }

    pub fn input(
        chip: &str,
        offset: u32,
        bias: Bias,
        active_low: bool,
        edges: &[Edge],
        debounce_us: u32,
        consumer: &str,
    ) -> io::Result<Line> {
        let mut flags = FLAG_INPUT;
        flags |= match bias {
            Bias::PullUp => FLAG_BIAS_PULL_UP,
            Bias::PullDown => FLAG_BIAS_PULL_DOWN,
            Bias::Disabled => FLAG_BIAS_DISABLED,
        };
        if active_low {
            flags |= FLAG_ACTIVE_LOW;
        }
        for e in edges {
            flags |= match e {
                Edge::Rising => FLAG_EDGE_RISING,
                Edge::Falling => FLAG_EDGE_FALLING,
            };
        }
        request(chip, offset, flags, None, debounce_us, consumer)
    }

    pub fn set(&self, value: bool) -> io::Result<()> {
        let mut v = LineValues { bits: value as u64, mask: 1 };
        // SAFETY: v matches gpio_v2_line_values.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), GPIO_V2_LINE_SET_VALUES_IOCTL as libc::Ioctl, &mut v as *mut LineValues) } < 0 {
            return Err(errno());
        }
        Ok(())
    }

    pub fn get(&self) -> io::Result<bool> {
        let mut v = LineValues { bits: 0, mask: 1 };
        // SAFETY: v matches gpio_v2_line_values.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), GPIO_V2_LINE_GET_VALUES_IOCTL as libc::Ioctl, &mut v as *mut LineValues) } < 0 {
            return Err(errno());
        }
        Ok(v.bits & 1 == 1)
    }

    /// Waits up to `timeout` for an edge. Returns the edge, or `None` on timeout.
    pub fn wait_edge(&mut self, timeout: Duration) -> io::Result<Option<Edge>> {
        // Returns early at a stop, so the wait can be long.
        if crate::sync::poll_in(self.file.as_raw_fd(), timeout)? == 0 {
            return Ok(None);
        }
        let mut buf = [0u8; std::mem::size_of::<LineEvent>()];
        self.file.read_exact(&mut buf)?;
        let id = u32::from_ne_bytes([buf[8], buf[9], buf[10], buf[11]]);
        Ok(Some(if id == 1 { Edge::Rising } else { Edge::Falling }))
    }
}
