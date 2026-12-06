//! Front panel OLED: SSD1306 128x64 on I2C.

pub mod custom;
pub mod icons;
pub mod pages;

use crate::hw::i2c::I2c;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use std::io;
use std::time::{Duration, Instant};

pub const WIDTH: u32 = 128;
pub const HEIGHT: u32 = 64;

/// 1-bit frame buffer in SSD1306 page layout (8 rows per byte).
#[derive(Clone, PartialEq, Eq)]
pub struct Frame(pub [u8; 1024]);

impl Default for Frame {
    fn default() -> Self {
        Frame([0; 1024])
    }
}

impl Frame {
    pub fn clear(&mut self) {
        self.0 = [0; 1024];
    }

    pub fn set(&mut self, x: i32, y: i32, on: bool) {
        if !(0..WIDTH as i32).contains(&x) || !(0..HEIGHT as i32).contains(&y) {
            return;
        }
        let i = (y as usize / 8) * WIDTH as usize + x as usize;
        let bit = 1u8 << (y % 8);
        if on {
            self.0[i] |= bit;
        } else {
            self.0[i] &= !bit;
        }
    }

    pub fn get(&self, x: i32, y: i32) -> bool {
        if !(0..WIDTH as i32).contains(&x) || !(0..HEIGHT as i32).contains(&y) {
            return false;
        }
        self.0[(y as usize / 8) * WIDTH as usize + x as usize] & (1 << (y % 8)) != 0
    }

    /// The frame moved right by `dx` and down by `dy` (pixels pushed off the
    /// edge are lost).
    pub fn shifted(&self, dx: i32, dy: i32) -> Frame {
        let mut out = Frame::default();
        for y in 0..HEIGHT as i32 {
            for x in 0..WIDTH as i32 {
                if self.get(x, y) {
                    out.set(x + dx, y + dy, true);
                }
            }
        }
        out
    }

    /// ASCII art of the frame, for tests and `casebmc oled --dump`.
    pub fn to_ascii(&self) -> String {
        let mut s = String::new();
        for y in 0..HEIGHT as i32 {
            for x in 0..WIDTH as i32 {
                s.push(if self.get(x, y) { '#' } else { '.' });
            }
            s.push('\n');
        }
        s
    }
}

/// Offset of the picture at `now` (Unix seconds) when it moves every
/// `interval` seconds: a square of one pixel, (0,0) (1,0) (1,1) (0,1).
pub fn pixel_shift(interval: u64, now: u64) -> (i32, i32) {
    if interval == 0 {
        return (0, 0);
    }
    [(0, 0), (1, 0), (1, 1), (0, 1)][((now / interval) % 4) as usize]
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Frame {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            self.set(p.x, p.y, c.is_on());
        }
        Ok(())
    }
}

/// SSD1306 driver. Rotation by 180° is done by the controller (segment
/// remap and COM scan direction), so drawing code never rotates.
pub struct Ssd1306 {
    dev: I2c,
    on: bool,
    pub address: u16,
}

impl Ssd1306 {
    pub fn find(bus: u32, address: &str) -> io::Result<Ssd1306> {
        let candidates: Vec<u16> =
            if address == "auto" { vec![0x3C, 0x3D] } else { vec![crate::util::parse_u64_any(address).unwrap_or(0x3C) as u16] };
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no SSD1306 at 0x3C/0x3D");
        for a in candidates {
            match I2c::open(bus, a) {
                Ok(d) if d.probe() => return Ok(Ssd1306 { dev: d, on: false, address: a }),
                Ok(_) => {}
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn cmd(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut buf = Vec::with_capacity(bytes.len() + 1);
        buf.push(0x00); // Co=0, D/C#=0: command stream
        buf.extend_from_slice(bytes);
        self.dev.write(&buf)
    }

    pub fn init(&mut self, rotation: u32, contrast: u8) -> io::Result<()> {
        self.cmd(&[0xAE])?; // display off
        self.cmd(&[0xD5, 0x80])?; // clock divide / oscillator
        self.cmd(&[0xA8, 0x3F])?; // multiplex 64
        self.cmd(&[0xD3, 0x00])?; // display offset
        self.cmd(&[0x40])?; // start line 0
        self.cmd(&[0x8D, 0x14])?; // charge pump on
        self.cmd(&[0x20, 0x00])?; // horizontal addressing
        self.set_rotation(rotation)?;
        self.cmd(&[0xDA, 0x12])?; // COM pins: alternative, no remap
        self.cmd(&[0x81, contrast])?;
        self.cmd(&[0xD9, 0xF1])?; // pre-charge
        self.cmd(&[0xDB, 0x40])?; // VCOMH deselect
        self.cmd(&[0xA4])?; // follow RAM
        self.cmd(&[0xA6])?; // normal (not inverted)
        self.on = false;
        Ok(())
    }

    pub fn set_rotation(&mut self, rotation: u32) -> io::Result<()> {
        if rotation == 180 {
            self.cmd(&[0xA0, 0xC0])
        } else {
            self.cmd(&[0xA1, 0xC8])
        }
    }

    pub fn set_contrast(&mut self, c: u8) -> io::Result<()> {
        self.cmd(&[0x81, c])
    }

    pub fn power(&mut self, on: bool) -> io::Result<()> {
        if on != self.on {
            self.cmd(&[if on { 0xAF } else { 0xAE }])?;
            self.on = on;
        }
        Ok(())
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Sends the frame. With `prev`, what the panel shows now, only the
    /// changed columns of each changed page go over the bus (a full frame is
    /// about 90 ms at 100 kHz; a readings update is a few ms).
    pub fn flush(&mut self, f: &Frame, prev: Option<&Frame>) -> io::Result<()> {
        let spans = match prev {
            Some(p) => dirty_spans(p, f),
            None => (0..8).map(|page| (page, 0, 127)).collect(),
        };
        let mut buf = Vec::with_capacity(129);
        for (page, first, last) in spans {
            self.cmd(&[0x21, first, last, 0x22, page, page])?;
            buf.clear();
            buf.push(0x40); // data stream
            let row = page as usize * 128;
            buf.extend_from_slice(&f.0[row + first as usize..=row + last as usize]);
            self.dev.write(&buf)?;
        }
        Ok(())
    }
}

/// `(page, first column, last column)` of each page that differs.
pub fn dirty_spans(old: &Frame, new: &Frame) -> Vec<(u8, u8, u8)> {
    let mut out = Vec::new();
    for page in 0..8u8 {
        let r = page as usize * 128..page as usize * 128 + 128;
        let (a, b) = (&old.0[r.clone()], &new.0[r]);
        if let Some(first) = (0..128).find(|&i| a[i] != b[i]) {
            let last = (0..128).rev().find(|&i| a[i] != b[i]).unwrap_or(first);
            out.push((page, first as u8, last as u8));
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCmd {
    Wake,
    WakeNext,
    Next,
    Prev,
    ShowShutdown,
    /// Leave the shutdown screen (the shutdown was refused or was a dry run).
    CancelShutdown,
    Off,
    Toggle,
    /// Wake and show the page at this index (of the visible pages).
    Goto(usize),
    /// Draw again without counting as input (settings changed, stopping).
    Refresh,
}

/// Page selection, sleep and the shutdown screen. Pure state; the daemon
/// owns the display and calls [`Ui::render`].
pub struct Ui {
    pub page: usize,
    pub awake: bool,
    pub last_input: Instant,
    pub page_shown_at: Instant,
    pub shutdown_since: Option<Instant>,
    pub started: Instant,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Ui {
        let now = Instant::now();
        Ui { page: 0, awake: true, last_input: now, page_shown_at: now, shutdown_since: None, started: now }
    }

    pub fn handle(&mut self, cmd: UiCmd, n_pages: usize) {
        let now = Instant::now();
        let n = n_pages.max(1);
        if matches!(cmd, UiCmd::Refresh) {
            return;
        }
        match cmd {
            UiCmd::Wake => self.awake = true,
            UiCmd::WakeNext => {
                if self.awake {
                    self.page = (self.page + 1) % n;
                    self.page_shown_at = now;
                }
                self.awake = true;
            }
            UiCmd::Next => {
                self.page = (self.page + 1) % n;
                self.page_shown_at = now;
                self.awake = true;
            }
            UiCmd::Prev => {
                if self.awake {
                    self.page = (self.page + n - 1) % n;
                    self.page_shown_at = now;
                }
                self.awake = true;
            }
            UiCmd::ShowShutdown => {
                self.shutdown_since = Some(now);
                self.awake = true;
            }
            UiCmd::CancelShutdown => {
                self.shutdown_since = None;
                self.awake = true;
            }
            UiCmd::Off => self.awake = false,
            UiCmd::Toggle => self.awake = !self.awake,
            UiCmd::Goto(i) => {
                if i < n {
                    self.page = i;
                    self.page_shown_at = now;
                }
                self.awake = true;
            }
            UiCmd::Refresh => {}
        }
        self.last_input = now;
    }

    /// Applies the sleep timeout and automatic page changes.
    pub fn update(&mut self, sleep_timeout: u64, page_interval: u64, n_pages: usize) {
        let now = Instant::now();
        if self.shutdown_since.is_some() {
            return;
        }
        if sleep_timeout > 0 && self.awake && now.duration_since(self.last_input) >= Duration::from_secs(sleep_timeout) {
            self.awake = false;
        }
        if page_interval > 0 && n_pages > 1 && now.duration_since(self.page_shown_at) >= Duration::from_secs(page_interval) {
            self.page = (self.page + 1) % n_pages;
            self.page_shown_at = now;
        }
        if self.page >= n_pages.max(1) {
            self.page = 0;
        }
    }

    /// Entry index for pages that rotate through items (IPs, disks).
    pub fn scroll_index(&self, scroll_interval: u64) -> usize {
        (self.page_shown_at.elapsed().as_secs() / scroll_interval.max(1)) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_shift_moves_in_a_small_square() {
        assert_eq!(pixel_shift(0, 12345), (0, 0));
        let seen: Vec<(i32, i32)> = (0..4).map(|i| pixel_shift(300, i * 300 + 7)).collect();
        assert_eq!(seen, vec![(0, 0), (1, 0), (1, 1), (0, 1)]);
        let mut f = Frame::default();
        f.set(0, 0, true);
        f.set(127, 63, true);
        let s = f.shifted(1, 1);
        assert!(s.get(1, 1) && !s.get(0, 0));
        assert_eq!(s.0.iter().map(|b| b.count_ones()).sum::<u32>(), 1);
    }

    #[test]
    fn frame_layout() {
        let mut f = Frame::default();
        f.set(0, 0, true);
        f.set(127, 63, true);
        f.set(5, 9, true);
        assert_eq!(f.0[0], 1);
        assert_eq!(f.0[1023], 0x80);
        assert_eq!(f.0[128 + 5], 0x02);
        assert!(f.get(5, 9) && !f.get(5, 8));
    }

    #[test]
    fn ui_navigation() {
        let mut ui = Ui::new();
        ui.awake = false;
        ui.handle(UiCmd::WakeNext, 3);
        assert!(ui.awake);
        assert_eq!(ui.page, 0, "a sleeping display only wakes");
        ui.handle(UiCmd::WakeNext, 3);
        assert_eq!(ui.page, 1);
        ui.handle(UiCmd::Prev, 3);
        ui.handle(UiCmd::Prev, 3);
        assert_eq!(ui.page, 2);
        ui.handle(UiCmd::Off, 3);
        assert!(!ui.awake);
        ui.handle(UiCmd::Goto(1), 3);
        assert!(ui.awake);
        assert_eq!(ui.page, 1);
        ui.handle(UiCmd::Goto(7), 3);
        assert_eq!(ui.page, 1, "an index past the pages only wakes");
    }

    #[test]
    fn sleep_zero_means_never() {
        let mut ui = Ui::new();
        ui.last_input = Instant::now() - Duration::from_secs(10_000);
        ui.update(0, 0, 3);
        assert!(ui.awake);
        ui.update(10, 0, 3);
        assert!(!ui.awake);
    }

    #[test]
    fn dirty_spans_cover_changes_only() {
        let a = Frame::default();
        let mut b = Frame::default();
        assert!(dirty_spans(&a, &b).is_empty());
        b.0[5] = 1; // page 0, column 5
        b.0[3 * 128 + 10] = 1;
        b.0[3 * 128 + 100] = 1;
        assert_eq!(dirty_spans(&a, &b), vec![(0, 5, 5), (3, 10, 100)]);
    }
}
