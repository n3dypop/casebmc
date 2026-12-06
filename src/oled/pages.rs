//! OLED page layouts (128x64).

use super::icons::{self, Icon};
use super::Frame;
use crate::config::TempUnit;
use crate::fan::FanStatus;
use crate::sensors::Snapshot;
use crate::services::Services;
use crate::ups::UpsStatus;
use crate::util::format_bytes;
use embedded_graphics::mono_font::iso_8859_1::{FONT_10X20, FONT_6X10, FONT_7X13_BOLD};
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

pub struct View<'a> {
    pub snap: &'a Snapshot,
    pub fan: &'a FanStatus,
    pub ups: Option<&'a UpsStatus>,
    pub unit: TempUnit,
    pub show_ipv6: bool,
    pub hostname: &'a str,
    pub services: &'a Services,
}

pub(crate) fn text(f: &mut Frame, s: &str, x: i32, y: i32, font: &MonoFont, align: Alignment) {
    let style = MonoTextStyle::new(font, BinaryColor::On);
    let ts = TextStyleBuilder::new().alignment(align).baseline(Baseline::Top).build();
    let _ = Text::with_text_style(s, Point::new(x, y), style, ts).draw(f);
}

fn small(f: &mut Frame, s: &str, x: i32, y: i32) {
    text(f, s, x, y, &FONT_6X10, Alignment::Left);
}

fn small_right(f: &mut Frame, s: &str, y: i32) {
    text(f, s, 127, y, &FONT_6X10, Alignment::Right);
}

pub(crate) fn bar(f: &mut Frame, x: i32, y: i32, w: u32, h: u32, percent: f64) {
    let _ = Rectangle::new(Point::new(x, y), Size::new(w, h)).into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1)).draw(f);
    let inner = ((w.saturating_sub(4)) as f64 * percent.clamp(0.0, 100.0) / 100.0).round() as u32;
    if inner > 0 {
        let _ = Rectangle::new(Point::new(x + 2, y + 2), Size::new(inner, h.saturating_sub(4)))
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(f);
    }
}

fn hline(f: &mut Frame, y: i32) {
    let _ = Line::new(Point::new(0, y), Point::new(127, y)).into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1)).draw(f);
}

pub fn fmt_temp(c: Option<f64>, unit: TempUnit) -> String {
    match c {
        None => "--".into(),
        Some(c) => match unit {
            TempUnit::C => format!("{:.0}°C", c),
            TempUnit::F => format!("{:.0}°F", crate::util::c_to_f(c)),
        },
    }
}

fn row(f: &mut Frame, y: i32, icon: &Icon, value: &str, percent: Option<f64>) {
    icons::draw(f, icon, 0, y);
    if let Some(p) = percent {
        bar(f, 14, y + 1, 70, 9, p);
    }
    small_right(f, value, y + 1);
}

/// Addresses to show: one entry per (interface, address).
fn ip_entries(v: &View) -> Vec<(String, &'static str, String)> {
    let mut out = Vec::new();
    for n in &v.snap.net {
        for ip in &n.ipv4 {
            out.push((n.name.clone(), n.kind, ip.clone()));
        }
        if v.show_ipv6 {
            for ip in n.ipv6.iter().filter(|ip| !ip.starts_with("fe80")) {
                out.push((n.name.clone(), n.kind, ip.clone()));
            }
        }
    }
    out
}

pub fn mix(f: &mut Frame, v: &View, scroll: usize) {
    let ips = ip_entries(v);
    if ips.is_empty() {
        icons::draw(f, &icons::LAN, 0, 1);
        small(f, "no network", 14, 1);
    } else {
        let (_, kind, ip) = &ips[scroll % ips.len()];
        icons::draw(f, icons::for_net(kind), 0, 1);
        small(f, ip, 14, 1);
    }
    hline(f, 13);
    let s = v.snap;
    row(f, 17, &icons::CPU, &format!("{:.0}%", s.cpu_percent), Some(s.cpu_percent));
    let t = v.fan.temperature.or(s.cpu_temperature);
    row(f, 33, &icons::TEMP, &fmt_temp(t, v.unit), t.map(|c| (c - 20.0) / 65.0 * 100.0));
    row(f, 49, &icons::RAM, &format!("{:.0}%", s.memory_percent), Some(s.memory_percent));
}

pub fn performance(f: &mut Frame, v: &View) {
    let s = v.snap;
    icons::draw(f, &icons::CPU, 0, 0);
    small(f, &format!("CPU {:.0}%", s.cpu_percent), 14, 1);
    if let Some(mhz) = s.cpu_freq_mhz {
        small_right(f, &format!("{:.0}MHz", mhz), 1);
    }
    bar(f, 14, 12, 113, 6, s.cpu_percent);
    icons::draw(f, &icons::RAM, 0, 21);
    small(f, &format!("{}/{}", format_bytes(s.memory_used), format_bytes(s.memory_total)), 14, 22);
    bar(f, 14, 33, 113, 6, s.memory_percent);
    icons::draw(f, &icons::TEMP, 0, 43);
    small(f, &fmt_temp(v.fan.temperature.or(s.cpu_temperature), v.unit), 14, 44);
    icons::draw(f, &icons::FAN, 64, 43);
    let fan = match (v.fan.rpm, v.fan.gpio_fan_on) {
        (Some(r), _) => format!("{}rpm", r),
        (None, Some(on)) => (if on { "on" } else { "off" }).into(),
        _ => v.fan.level_name.to_string(),
    };
    small_right(f, &fan, 44);
    small(f, &format!("load {:.2}", s.load[0]), 14, 54);
}

pub fn ips(f: &mut Frame, v: &View, scroll: usize) {
    let ips = ip_entries(v);
    if ips.is_empty() {
        text(f, "NO NETWORK", 64, 26, &FONT_7X13_BOLD, Alignment::Center);
        return;
    }
    let pages = ips.len().div_ceil(3);
    let start = (scroll % pages) * 3;
    for (i, (name, kind, ip)) in ips.iter().skip(start).take(3).enumerate() {
        let y = i as i32 * 21;
        icons::draw(f, icons::for_net(kind), 0, y);
        small(f, name, 14, y);
        small(f, ip, 0, y + 10);
    }
}

pub fn disk(f: &mut Frame, v: &View, scroll: usize) {
    let disks = &v.snap.disks;
    if disks.is_empty() {
        text(f, "NO DISKS", 64, 26, &FONT_7X13_BOLD, Alignment::Center);
        return;
    }
    let pages = disks.len().div_ceil(3);
    let start = (scroll % pages) * 3;
    for (i, d) in disks.iter().skip(start).take(3).enumerate() {
        let y = i as i32 * 21;
        icons::draw(f, icons::for_disk(d.kind), 0, y);
        let label = match d.temperature {
            Some(t) => format!("{} {}", d.name, fmt_temp(Some(t), v.unit)),
            None => d.name.clone(),
        };
        small(f, &label, 14, y);
        if d.mounted {
            small_right(f, &format_bytes(d.fs_total), y);
            bar(f, 14, y + 11, 113, 6, d.percent);
        } else {
            small_right(f, &format!("{} -", format_bytes(d.size)), y);
        }
    }
}

fn volts(mv: u32) -> String {
    format!("{:.2}V", mv as f64 / 1000.0)
}

fn amps(ma: i32) -> String {
    format!("{:.2}A", ma as f64 / 1000.0)
}

fn watts(mv: u32, ma: i32) -> String {
    format!("{:.1}W", mv as f64 * ma.unsigned_abs() as f64 / 1_000_000.0)
}

fn no_ups(f: &mut Frame) {
    text(f, "NO UPS DATA", 64, 26, &FONT_7X13_BOLD, Alignment::Center);
}

pub fn battery(f: &mut Frame, v: &View, blink: bool) {
    let Some(u) = v.ups else { return no_ups(f) };
    // Battery outline with fill.
    let _ = Rectangle::new(Point::new(0, 2), Size::new(44, 22)).into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1)).draw(f);
    let _ = Rectangle::new(Point::new(44, 8), Size::new(3, 10)).into_styled(PrimitiveStyle::with_fill(BinaryColor::On)).draw(f);
    let fill = (40.0 * u.percent as f64 / 100.0).round() as u32;
    if fill > 0 {
        let _ = Rectangle::new(Point::new(2, 4), Size::new(fill, 18)).into_styled(PrimitiveStyle::with_fill(BinaryColor::On)).draw(f);
    }
    text(f, &format!("{}%", u.percent), 127, 3, &FONT_10X20, Alignment::Right);
    if u.charging {
        icons::draw(f, &icons::BOLT, 52, 8);
    }
    hline(f, 27);
    small(f, &volts(u.battery_mv), 0, 31);
    small_right(f, &amps(u.battery_ma), 31);
    small(f, &watts(u.battery_mv, u.battery_ma), 0, 42);
    if let Some(r) = u.runtime_secs {
        small_right(f, &format!("{}h{:02}m", r / 3600, (r % 3600) / 60), 42);
    }
    let state = if u.on_battery {
        if blink {
            "ON BATTERY"
        } else {
            ""
        }
    } else if u.charging {
        "charging"
    } else {
        "external power"
    };
    small(f, state, 0, 53);
}

pub fn input(f: &mut Frame, v: &View) {
    let Some(u) = v.ups else { return no_ups(f) };
    icons::draw(f, &icons::PLUG, 0, 0);
    small(f, "INPUT", 14, 1);
    small_right(f, if u.input_present { "connected" } else { "unplugged" }, 1);
    hline(f, 13);
    text(f, &volts(u.input_mv), 0, 18, &FONT_10X20, Alignment::Left);
    small_right(f, &amps(u.input_ma as i32), 24);
    small(f, &watts(u.input_mv, u.input_ma as i32), 0, 46);
}

pub fn rpi_power(f: &mut Frame, v: &View) {
    let Some(u) = v.ups else { return no_ups(f) };
    small(f, "RASPBERRY PI", 0, 1);
    hline(f, 13);
    text(f, &volts(u.output_mv), 0, 18, &FONT_10X20, Alignment::Left);
    small_right(f, &amps(u.output_ma as i32), 24);
    small(f, &watts(u.output_mv, u.output_ma as i32), 0, 46);
}

pub fn local_time() -> (String, String) {
    let t = crate::util::unix_secs() as libc::time_t;
    // SAFETY: zeroed tm is a valid out-parameter for localtime_r.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: t and tm are valid for the call.
    unsafe { libc::localtime_r(&t, &mut tm) };
    (
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
    )
}

pub fn clock(f: &mut Frame, v: &View) {
    let (time, date) = local_time();
    text(f, &time, 64, 8, &FONT_10X20, Alignment::Center);
    text(f, &date, 64, 32, &FONT_6X10, Alignment::Center);
    text(f, v.hostname, 64, 50, &FONT_6X10, Alignment::Center);
}

pub fn system(f: &mut Frame, v: &View) {
    let s = v.snap;
    small(f, v.hostname, 0, 0);
    hline(f, 11);
    let up = s.uptime as u64;
    small(f, &format!("up {}d {:02}:{:02}", up / 86400, (up % 86400) / 3600, (up % 3600) / 60), 0, 14);
    small(f, &format!("load {:.2} {:.2} {:.2}", s.load[0], s.load[1], s.load[2]), 0, 26);
    small(f, &format!("swap {}/{}", format_bytes(s.swap_used), format_bytes(s.swap_total)), 0, 38);
    let warn = match s.throttle {
        Some(t) if t.undervoltage => "UNDERVOLTAGE",
        Some(t) if t.throttled || t.soft_temp_limit => "THROTTLED",
        Some(t) if t.undervoltage_occurred => "undervoltage seen",
        _ => "",
    };
    small(f, &format!("procs {}  {}", s.processes, warn), 0, 50);
}

/// Rows of services per screen (below the header line).
pub const SERVICE_ROWS: usize = 5;
/// Characters of a service label that fit beside the state.
const SERVICE_LABEL_CHARS: usize = 16;

/// Watched services: problems first, drawn inverted; `scroll` turns the
/// screens when there are more than [`SERVICE_ROWS`].
pub fn services(f: &mut Frame, v: &View, scroll: usize) {
    let s = v.services;
    if s.list.is_empty() {
        text(f, "NO SERVICES", 64, 26, &FONT_7X13_BOLD, Alignment::Center);
        return;
    }
    let list = s.display_order();
    let screens = list.len().div_ceil(SERVICE_ROWS);
    let screen = scroll % screens;
    let head = if screens > 1 { format!("SERVICES {}/{}", screen + 1, screens) } else { "SERVICES".into() };
    small(f, &head, 0, 0);
    small_right(f, &format!("{}/{} UP", s.up, s.watched()), 0);
    hline(f, 11);
    for (i, svc) in list.iter().skip(screen * SERVICE_ROWS).take(SERVICE_ROWS).enumerate() {
        let y = 13 + i as i32 * 10;
        let label: String = svc.label.chars().take(SERVICE_LABEL_CHARS).collect();
        small(f, &label, 0, y);
        let word = svc.state.short();
        if svc.state.is_problem() {
            let w = word.len() as u32 * 6 + 3;
            let _ = Rectangle::new(Point::new(128 - w as i32, y), Size::new(w, 10))
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                .draw(f);
            let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::Off);
            let ts = TextStyleBuilder::new().alignment(Alignment::Right).baseline(Baseline::Top).build();
            let _ = Text::with_text_style(word, Point::new(126, y), style, ts).draw(f);
        } else {
            small_right(f, word, y);
        }
    }
}

pub fn power_off(f: &mut Frame) {
    text(f, "POWER OFF", 64, 22, &FONT_10X20, Alignment::Center);
}

pub fn message(f: &mut Frame, msg: &str) {
    text(f, msg, 64, 26, &FONT_6X10, Alignment::Center);
}

/// Draws `page` into `f`.
pub fn render(f: &mut Frame, page: &str, v: &View, scroll: usize, blink: bool) {
    f.clear();
    match page {
        "mix" => mix(f, v, scroll),
        "performance" => performance(f, v),
        "ips" => ips(f, v, scroll),
        "disk" => disk(f, v, scroll),
        "battery" => battery(f, v, blink),
        "input" => input(f, v),
        "rpi_power" => rpi_power(f, v),
        "clock" => clock(f, v),
        "system" => system(f, v),
        "services" => services(f, v, scroll),
        _ => message(f, "unknown page"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensors::{Disk, NetIf};

    fn sample() -> (Snapshot, FanStatus, UpsStatus) {
        let snap = Snapshot {
            cpu_percent: 37.0,
            cpu_temperature: Some(48.2),
            memory_total: 8 << 30,
            memory_used: 2 << 30,
            memory_percent: 25.0,
            net: vec![NetIf {
                name: "eth0".into(),
                kind: "wired",
                up: true,
                mac: None,
                ipv4: vec!["192.168.100.123".into()],
                ipv6: vec![],
                rx_bytes: 0,
                tx_bytes: 0,
                rx_bps: 0.0,
                tx_bps: 0.0,
            }],
            disks: vec![Disk {
                name: "nvme0n1".into(),
                kind: "nvme",
                size: 500 << 30,
                mounted: true,
                mountpoints: vec!["/".into()],
                fs_total: 480 << 30,
                fs_used: 120 << 30,
                fs_avail: 360 << 30,
                percent: 25.0,
                temperature: Some(40.0),
            }],
            ..Default::default()
        };
        let fan = FanStatus { rpm: Some(3100), level_name: "low", ..Default::default() };
        let ups = UpsStatus { percent: 76, battery_mv: 7800, battery_ma: -500, on_battery: true, ..Default::default() };
        (snap, fan, ups)
    }

    #[test]
    fn every_page_draws_something() {
        let (snap, fan, ups) = sample();
        let v = View {
            snap: &snap,
            fan: &fan,
            ups: Some(&ups),
            unit: TempUnit::C,
            show_ipv6: false,
            hostname: "pi",
            services: &Default::default(),
        };
        for p in crate::config::OLED_PAGES {
            let mut f = Frame::default();
            render(&mut f, p, &v, 0, true);
            assert!(f.0.iter().any(|&b| b != 0), "page {} is empty", p);
        }
    }

    #[test]
    fn services_page() {
        use crate::services::{Service, Services, State};
        let svc = |name: &str, state| Service {
            name: name.into(),
            label: name.into(),
            state,
            reported: None,
            detail: String::new(),
            error: None,
            since: None,
            checked: None,
            file: String::new(),
            values: Default::default(),
        };
        let (snap, fan, _) = sample();
        let mut list = vec![svc("alpha", State::Up), svc("proxy", State::Down), svc("old", State::Stopped)];
        let services = Services::from_list(list.clone());
        let v = View { snap: &snap, fan: &fan, ups: None, unit: TempUnit::C, show_ipv6: false, hostname: "pi", services: &services };
        let mut f = Frame::default();
        render(&mut f, "services", &v, 0, true);
        let ascii = f.to_ascii();
        let rows: Vec<&str> = ascii.lines().collect();
        // The header line, and the problem row (first) drawn inverted at the right edge.
        assert!(rows[11].chars().all(|c| c == '#'));
        assert!(f.get(127, 13) && f.get(127, 22));
        assert!(!f.get(127, 23 + 2), "the second row (alpha, up) is not inverted");
        // More than five: screens turn with `scroll`.
        for i in 0..6 {
            list.push(svc(&format!("s{}", i), State::Up));
        }
        let services = Services::from_list(list);
        let v = View { services: &services, ..v };
        let mut a = Frame::default();
        let mut b = Frame::default();
        render(&mut a, "services", &v, 0, true);
        render(&mut b, "services", &v, 1, true);
        assert!(a != b);
    }

    #[test]
    fn temperature_units() {
        assert_eq!(fmt_temp(Some(50.0), TempUnit::C), "50°C");
        assert_eq!(fmt_temp(Some(50.0), TempUnit::F), "122°F");
        assert_eq!(fmt_temp(None, TempUnit::C), "--");
    }
}
