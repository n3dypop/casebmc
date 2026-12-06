//! RGB LEDs: WS2812 strips driven through SPI (effects computed here) and
//! the UPS board's LEDs, whose CH32V003 controller runs the effects itself.

use crate::config::{RgbConfig, RgbQuality, RgbStyle};
use crate::hw::i2c::I2c;
use crate::hw::spi::Spi;
use std::io;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// sRGB (what a color picker on a screen shows) to linear light, 0-255.
fn srgb_to_linear(c: u8) -> u8 {
    static TABLE: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let v = i as f64 / 255.0;
            let l = if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            (l * 255.0).round() as u8
        })
    })[c as usize]
}

impl Rgb {
    /// The LED drive values for a screen color (see `rgb.gamma`).
    pub fn linear(self) -> Rgb {
        Rgb(srgb_to_linear(self.0), srgb_to_linear(self.1), srgb_to_linear(self.2))
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    pub fn scale(self, k: f64) -> Rgb {
        let k = k.clamp(0.0, 1.0);
        Rgb((self.0 as f64 * k).round() as u8, (self.1 as f64 * k).round() as u8, (self.2 as f64 * k).round() as u8)
    }
}

/// HSV (h in degrees, s and v 0..1) to RGB.
pub fn hsv(h: f64, s: f64, v: f64) -> Rgb {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |f: f64| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb(to(r), to(g), to(b))
}

/// Overrides used in status mode.
#[derive(Debug, Clone, Copy, Default)]
pub struct Status {
    pub temperature: Option<f64>,
    pub alert: bool,
}

/// Computes the LED colors at time `t` (seconds since start), in physical order.
pub fn frame(cfg: &RgbConfig, t: f64, status: Option<Status>) -> Vec<Rgb> {
    let n = cfg.led_count.max(1) as usize;
    let bright = cfg.brightness as f64 / 100.0;
    let speed = cfg.speed as f64 / 100.0;
    // Colors are converted before brightness is applied, so that brightness
    // keeps its plain meaning (a share of full power).
    let lin = |c: Rgb| if cfg.gamma { c.linear() } else { c };
    let hsv = |h: f64, s: f64, v: f64| lin(hsv(h, s, 1.0)).scale(v);
    let base = lin(crate::util::parse_color(&cfg.color).map(|(r, g, b)| Rgb(r, g, b)).unwrap_or(Rgb(0, 0, 255)));
    let mut logical = vec![Rgb::default(); n];

    if let Some(st) = status {
        // Temperature as hue: 40 °C blue -> 80 °C red; alerts blink red.
        let color = if st.alert {
            if ((t * 2.0) as u64).is_multiple_of(2) {
                Rgb(255, 0, 0)
            } else {
                Rgb::default()
            }
        } else {
            let temp = st.temperature.unwrap_or(40.0);
            hsv(240.0 * (1.0 - ((temp - 40.0) / 40.0).clamp(0.0, 1.0)), 1.0, 1.0)
        };
        logical.fill(color.scale(bright));
    } else {
        match cfg.style {
            RgbStyle::Solid => logical.fill(base.scale(bright)),
            RgbStyle::Breathing => {
                let period = 6.0 - 5.0 * speed;
                let phase = (t / period).fract();
                let level = if phase < 0.5 { phase * 2.0 } else { 2.0 - phase * 2.0 };
                logical.fill(base.scale(bright * level));
            }
            RgbStyle::Flow | RgbStyle::FlowReverse => {
                let mut i = (t / flow_step(cfg)) as usize % n;
                if cfg.style == RgbStyle::FlowReverse {
                    i = n - 1 - i;
                }
                logical[i] = base.scale(bright);
            }
            RgbStyle::Rainbow | RgbStyle::RainbowReverse => {
                let offset = t * (20.0 + 340.0 * speed);
                for (i, px) in logical.iter_mut().enumerate() {
                    let pos = i as f64 * 360.0 / n as f64;
                    let h = if cfg.style == RgbStyle::Rainbow { pos + offset } else { pos - offset };
                    *px = hsv(h, 1.0, bright);
                }
            }
            RgbStyle::HueCycle => {
                let offset = t * (20.0 + 340.0 * speed);
                logical.fill(hsv(offset, 1.0, bright));
            }
        }
    }

    if cfg.position.is_empty() {
        return logical;
    }
    let mut physical = vec![Rgb::default(); n];
    for (i, px) in logical.into_iter().enumerate() {
        let p = cfg.position.get(i).map(|&p| p as usize).unwrap_or(i);
        if p < n {
            physical[p] = px;
        }
    }
    physical
}

/// How long the frame at `t` (seconds) stays right: None while the output
/// only changes with the settings (solid color), else the time to the next
/// frame. Status mode follows the temperature and blinks at 1 Hz; flow moves
/// one LED per step; the other effects run at the rate `quality` sets.
pub fn frame_wait(cfg: &RgbConfig, t: f64) -> Option<Duration> {
    let until_next = |step: f64| Duration::from_secs_f64((step - t.rem_euclid(step)).max(0.001));
    if cfg.status_mode {
        return Some(until_next(0.5));
    }
    match cfg.style {
        RgbStyle::Solid => None,
        RgbStyle::Flow | RgbStyle::FlowReverse => Some(until_next(flow_step(cfg))),
        _ if cfg.quality == RgbQuality::High => Some(Duration::from_millis(30)),
        _ => Some(Duration::from_millis(66)),
    }
}

/// Seconds per LED for the flow effects.
fn flow_step(cfg: &RgbConfig) -> f64 {
    0.5 - 0.4 * (cfg.speed as f64 / 100.0)
}

/// WS2812 bit stream for SPI: each data bit becomes 3 SPI bits (1 -> 110,
/// 0 -> 100), GRB order, MSB first, followed by a >280 µs low reset.
pub fn ws2812_encode(pixels: &[Rgb]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + pixels.len() * 9 + 100);
    out.push(0); // keep MOSI low before the first bit
    for p in pixels {
        let mut bits: u128 = 0;
        let mut nbits = 0;
        for byte in [p.1, p.0, p.2] {
            for i in (0..8).rev() {
                let pattern = if byte >> i & 1 == 1 { 0b110 } else { 0b100 };
                bits = (bits << 3) | pattern;
                nbits += 3;
            }
        }
        for i in (0..nbits / 8).rev() {
            out.push((bits >> (i * 8)) as u8);
        }
    }
    out.extend(std::iter::repeat_n(0u8, 100));
    out
}

pub struct Ws2812 {
    spi: Spi,
}

impl Ws2812 {
    pub fn open(dev: &str, hz: u32) -> io::Result<Ws2812> {
        Ok(Ws2812 { spi: Spi::open(dev, hz)? })
    }

    pub fn show(&mut self, pixels: &[Rgb]) -> io::Result<()> {
        self.spi.write(&ws2812_encode(pixels))
    }
}

/// The CH32V003 LED controller on the UPS board (I2C 0x6A).
pub struct I2cRgb {
    dev: I2c,
    last: Option<[u8; 7]>,
}

pub const I2C_RGB_ADDR: u16 = 0x6A;
pub const I2C_RGB_MAX_LEDS: u32 = 23;

pub fn i2c_mode(style: RgbStyle, enable: bool) -> u8 {
    if !enable {
        return 0;
    }
    match style {
        RgbStyle::Solid => 1,
        RgbStyle::Breathing => 2,
        RgbStyle::Flow => 3,
        RgbStyle::FlowReverse => 4,
        RgbStyle::Rainbow => 5,
        RgbStyle::RainbowReverse => 6,
        RgbStyle::HueCycle => 7,
    }
}

impl I2cRgb {
    pub fn open(bus: u32) -> io::Result<I2cRgb> {
        Ok(I2cRgb { dev: I2c::open(bus, I2C_RGB_ADDR)?, last: None })
    }

    /// Writes the parameters if they changed. `color` overrides the configured
    /// color (status mode).
    pub fn apply(&mut self, cfg: &RgbConfig, color: Option<Rgb>, force_on: Option<bool>) -> io::Result<()> {
        let (r, g, b) = match color {
            Some(c) => (c.0, c.1, c.2),
            None => crate::util::parse_color(&cfg.color).unwrap_or((0, 0, 255)),
        };
        let enable = force_on.unwrap_or(cfg.enable);
        let style = if color.is_some() { RgbStyle::Solid } else { cfg.style };
        let regs =
            [cfg.led_count.min(I2C_RGB_MAX_LEDS) as u8, r, g, b, cfg.brightness.min(100), cfg.speed.min(100), i2c_mode(style, enable)];
        if self.last == Some(regs) {
            return Ok(());
        }
        let addrs = [0x01u8, 0x10, 0x11, 0x12, 0x13, 0x14, 0x00];
        for (a, v) in addrs.iter().zip(regs) {
            // The controller NAKs while it streams to the LEDs; retry briefly.
            self.dev.retry(4, Duration::from_millis(12), |d| d.write_byte_data(*a, v))?;
            std::thread::sleep(Duration::from_millis(5));
        }
        self.last = Some(regs);
        Ok(())
    }

    pub fn off(&mut self) -> io::Result<()> {
        self.last = None;
        self.dev.retry(4, Duration::from_millis(12), |d| d.write_byte_data(0x00, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(style: RgbStyle) -> RgbConfig {
        RgbConfig { style, color: "#ff0000".into(), led_count: 4, ..Default::default() }
    }

    #[test]
    fn encode_one_led() {
        let out = ws2812_encode(&[Rgb(0, 0xFF, 0)]); // green first on the wire
        assert_eq!(out.len(), 1 + 9 + 100);
        // 0xFF -> 110 x8 = 0b110110110110110110110110 = DB 6D B6
        assert_eq!(&out[1..4], &[0xDB, 0x6D, 0xB6]);
        // 0x00 -> 100 x8 = 0b100100100100100100100100 = 92 49 24
        assert_eq!(&out[4..7], &[0x92, 0x49, 0x24]);
        assert!(out[10..].iter().all(|&b| b == 0));
    }

    #[test]
    fn hsv_primaries() {
        assert_eq!(hsv(0.0, 1.0, 1.0), Rgb(255, 0, 0));
        assert_eq!(hsv(120.0, 1.0, 1.0), Rgb(0, 255, 0));
        assert_eq!(hsv(240.0, 1.0, 1.0), Rgb(0, 0, 255));
        assert_eq!(hsv(360.0, 1.0, 0.0), Rgb(0, 0, 0));
    }

    #[test]
    fn effects() {
        assert_eq!(frame(&cfg(RgbStyle::Solid), 0.0, None), vec![Rgb(255, 0, 0); 4]);
        let f = frame(&cfg(RgbStyle::Flow), 0.0, None);
        assert_eq!(f.iter().filter(|p| **p != Rgb::default()).count(), 1);
        let b0 = frame(&cfg(RgbStyle::Breathing), 0.0, None)[0];
        assert_eq!(b0, Rgb(0, 0, 0));
        let mut c = cfg(RgbStyle::Solid);
        c.brightness = 50;
        assert_eq!(frame(&c, 0.0, None)[0], Rgb(128, 0, 0));
    }

    #[test]
    fn position_map() {
        let mut c = cfg(RgbStyle::Flow);
        c.position = vec![3, 2, 1, 0];
        let f = frame(&c, 0.0, None);
        assert_ne!(f[3], Rgb::default());
    }

    #[test]
    fn status_colors() {
        let hot = frame(&cfg(RgbStyle::Solid), 0.0, Some(Status { temperature: Some(90.0), alert: false }));
        assert_eq!(hot[0], Rgb(255, 0, 0));
        let cool = frame(&cfg(RgbStyle::Solid), 0.0, Some(Status { temperature: Some(30.0), alert: false }));
        assert_eq!(cool[0], Rgb(0, 0, 255));
    }

    #[test]
    fn modes() {
        assert_eq!(i2c_mode(RgbStyle::Rainbow, true), 5);
        assert_eq!(i2c_mode(RgbStyle::Rainbow, false), 0);
    }

    #[test]
    fn each_style_sets_its_wait() {
        use crate::config::RgbQuality;
        let mut c = cfg(RgbStyle::Breathing);
        assert_eq!(frame_wait(&c, 0.0), Some(Duration::from_millis(66)));
        c.quality = RgbQuality::High;
        assert_eq!(frame_wait(&c, 0.0), Some(Duration::from_millis(30)));
        assert_eq!(frame_wait(&cfg(RgbStyle::Solid), 0.0), None, "solid waits for a change");
        let mut f = cfg(RgbStyle::Flow);
        f.speed = 0; // 0.5 s per LED
        let w = frame_wait(&f, 1.2).unwrap();
        assert!((w.as_secs_f64() - 0.3).abs() < 1e-6, "{:?}", w);
        let mut st = cfg(RgbStyle::Solid);
        st.status_mode = true;
        assert!((frame_wait(&st, 0.1).unwrap().as_secs_f64() - 0.4).abs() < 1e-6);
        assert_eq!(crate::config::RgbConfig::default().quality, RgbQuality::Eco);
    }

    #[test]
    fn gamma_keeps_pale_colors_colored() {
        let mut c = cfg(RgbStyle::Solid);
        c.color = "#c8a8ff".into();
        c.brightness = 20;
        // Without the conversion green is 66% of blue and the LEDs look white.
        c.gamma = false;
        assert_eq!(frame(&c, 0.0, None)[0], Rgb(40, 34, 51));
        c.gamma = true;
        let p = frame(&c, 0.0, None)[0];
        assert_eq!(p, Rgb(29, 20, 51));
        assert_eq!(Rgb(255, 0, 0).linear(), Rgb(255, 0, 0));
        assert_eq!(Rgb(0x0a, 0x1a, 0xff).linear().hex(), "#0103ff");
        assert_eq!(Rgb(128, 255, 0).linear(), Rgb(55, 255, 0));
    }
}
