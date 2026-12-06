//! Custom OLED pages: items from `[oled.custom.NAME]`, text templates over
//! the readings, user variables and PBM images.

use super::icons;
use super::pages::{self, View};
use super::Frame;
use crate::config::{CustomPage, OledItem, TempUnit, OLED_FONTS};
use embedded_graphics::mono_font::iso_8859_1::{FONT_10X20, FONT_4X6, FONT_6X10, FONT_7X13_BOLD};
use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::Alignment;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Variable name to value.
pub type Vars = BTreeMap<String, Value>;

/// Where `Image` items are read from: `oled/` next to the configuration file.
pub fn image_dir(config: &Path) -> PathBuf {
    config.parent().unwrap_or(Path::new("/etc/casebmc")).join("oled")
}

// ---------------------------------------------------------------------------
// Templates

#[derive(Debug, Clone, PartialEq)]
enum Fmt {
    Plain,
    Decimals(usize),
    Int,
    Pct,
    Temp,
    Bytes,
    Bps,
    Dur,
    Upper,
    If(String),
    Unless(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Lit(String),
    Var(String, Fmt),
}

/// Formats after `:` in `{name:format}`.
pub const FORMATS: &str = ".N (N decimals), int, pct, temp, bytes, bps, dur, upper, ?TEXT (TEXT if set), !TEXT (TEXT if not)";

fn parse_fmt(s: &str) -> Result<Fmt, String> {
    Ok(match s {
        "" => Fmt::Plain,
        "int" => Fmt::Int,
        "pct" => Fmt::Pct,
        "temp" => Fmt::Temp,
        "bytes" => Fmt::Bytes,
        "bps" => Fmt::Bps,
        "dur" => Fmt::Dur,
        "upper" => Fmt::Upper,
        _ => {
            if let Some(t) = s.strip_prefix('?') {
                Fmt::If(t.into())
            } else if let Some(t) = s.strip_prefix('!') {
                Fmt::Unless(t.into())
            } else if let Some(n) = s.strip_prefix('.').and_then(|n| n.parse::<usize>().ok()).filter(|n| *n <= 6) {
                Fmt::Decimals(n)
            } else {
                return Err(format!("unknown format `{}` ({})", s, FORMATS));
            }
        }
    })
}

fn is_var_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Splits a template into text and `{name:format}` parts; `{{` and `}}` are
/// literal braces.
fn parse(t: &str) -> Result<Vec<Part>, String> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut it = t.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '{' if it.peek() == Some(&'{') => {
                it.next();
                lit.push('{');
            }
            '}' if it.peek() == Some(&'}') => {
                it.next();
                lit.push('}');
            }
            '}' => return Err("`}` without `{` (write `}}` for a brace)".into()),
            '{' => {
                let mut inner = String::new();
                loop {
                    match it.next() {
                        Some('}') => break,
                        Some(c) => inner.push(c),
                        None => return Err("`{` without `}` (write `{{` for a brace)".into()),
                    }
                }
                let (name, fmt) = inner.split_once(':').unwrap_or((&inner, ""));
                if !is_var_name(name) {
                    return Err(format!("bad variable name `{}`", name));
                }
                if !lit.is_empty() {
                    out.push(Part::Lit(std::mem::take(&mut lit)));
                }
                out.push(Part::Var(name.into(), parse_fmt(fmt)?));
            }
            c => lit.push(c),
        }
    }
    if !lit.is_empty() {
        out.push(Part::Lit(lit));
    }
    Ok(out)
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !matches!(s.as_str(), "" | "0" | "false" | "no" | "off"),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(_)) => true,
    }
}

/// What `{name}` shows.
pub fn plain(v: &Value) -> String {
    match v {
        Value::Null | Value::Object(_) => "--".into(),
        Value::Bool(b) => (if *b { "yes" } else { "no" }).into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
            Some(f) => format!("{:.1}", f),
            None => n.to_string(),
        },
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(plain).collect::<Vec<_>>().join(" "),
    }
}

fn duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 86400 {
        format!("{}d {:02}:{:02}", s / 86400, (s % 86400) / 3600, (s % 3600) / 60)
    } else {
        format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    }
}

fn format(v: Option<&Value>, fmt: &Fmt, unit: TempUnit) -> String {
    match fmt {
        Fmt::If(t) => return if truthy(v) { t.clone() } else { String::new() },
        Fmt::Unless(t) => return if truthy(v) { String::new() } else { t.clone() },
        _ => {}
    }
    let Some(v) = v.filter(|v| !v.is_null()) else { return "--".into() };
    let n = number(v);
    match (fmt, n) {
        (Fmt::Plain, _) => plain(v),
        (Fmt::Upper, _) => plain(v).to_uppercase(),
        (Fmt::Decimals(d), Some(n)) => format!("{:.*}", *d, n),
        (Fmt::Int, Some(n)) => format!("{:.0}", n),
        (Fmt::Pct, Some(n)) => format!("{:.0}%", n),
        (Fmt::Temp, Some(n)) => pages::fmt_temp(Some(n), unit),
        (Fmt::Bytes, Some(n)) => crate::util::format_bytes(n.max(0.0) as u64),
        (Fmt::Bps, Some(n)) => format!("{}/s", crate::util::format_bytes(n.max(0.0) as u64)),
        (Fmt::Dur, Some(n)) => duration(n),
        _ => plain(v),
    }
}

fn expand(parts: &[Part], vars: &Vars, unit: TempUnit) -> String {
    parts
        .iter()
        .map(|p| match p {
            Part::Lit(s) => s.clone(),
            Part::Var(name, fmt) => format(vars.get(name), fmt, unit),
        })
        .collect()
}

/// Fills in a template; a template that does not parse is shown as is.
pub fn fill(template: &str, vars: &Vars, unit: TempUnit) -> String {
    match parse(template) {
        Ok(parts) => expand(&parts, vars, unit),
        Err(_) => template.into(),
    }
}

// ---------------------------------------------------------------------------
// Variables

fn flatten(prefix: &str, v: &Value, out: &mut Vars) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                let key = format!("{}.{}", prefix, k);
                if !v.is_object() {
                    out.insert(key.clone(), v.clone());
                }
                flatten(&key, v, out);
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                let key = format!("{}.{}", prefix, i);
                if !v.is_object() {
                    out.insert(key.clone(), v.clone());
                }
                flatten(&key, v, out);
                // Interfaces and disks also by name: system.net.eth0.ipv4.0
                if let Some(name) = v.get("name").and_then(|n| n.as_str()).filter(|n| is_var_name(n)) {
                    flatten(&format!("{}.{}", prefix, name), v, out);
                }
            }
        }
        _ => {}
    }
}

struct LocalTime {
    hour: i32,
    min: i32,
    sec: i32,
    year: i32,
    mon: i32,
    mday: i32,
    wday: usize,
}

fn local_time() -> LocalTime {
    let t = crate::util::unix_secs() as libc::time_t;
    // SAFETY: zeroed tm is a valid out-parameter for localtime_r.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: t and tm are valid for the call.
    unsafe { libc::localtime_r(&t, &mut tm) };
    LocalTime {
        hour: tm.tm_hour,
        min: tm.tm_min,
        sec: tm.tm_sec,
        year: tm.tm_year + 1900,
        mon: tm.tm_mon + 1,
        mday: tm.tm_mday,
        wday: tm.tm_wday.clamp(0, 6) as usize,
    }
}

/// Everything a template can use. `user` holds the values set with
/// `casebmc oled var set`.
pub fn variables(v: &View, user: &BTreeMap<String, String>, blink: bool) -> Vars {
    let mut out = Vars::new();
    let tree = json!({ "system": v.snap, "fan": v.fan, "ups": v.ups, "services": v.services });
    if let Value::Object(m) = &tree {
        for (k, v) in m {
            flatten(k, v, &mut out);
        }
    }
    let t = local_time();
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let ip = v.snap.net.iter().find_map(|n| n.ipv4.first().cloned());
    let temp = v.fan.temperature.or(v.snap.cpu_temperature);
    for (k, val) in [
        ("hostname", json!(v.hostname)),
        ("time", json!(format!("{:02}:{:02}", t.hour, t.min))),
        ("time_s", json!(format!("{:02}:{:02}:{:02}", t.hour, t.min, t.sec))),
        ("date", json!(format!("{:04}-{:02}-{:02}", t.year, t.mon, t.mday))),
        ("weekday", json!(DAYS[t.wday])),
        ("ip", json!(ip)),
        ("temp", json!(temp)),
        (
            "temp_unit",
            json!(match v.unit {
                TempUnit::C => "C",
                TempUnit::F => "F",
            }),
        ),
        ("blink", json!(blink)),
    ] {
        out.insert(k.into(), val);
    }
    for (k, val) in user {
        out.insert(format!("user.{}", k), json!(val));
    }
    out
}

// ---------------------------------------------------------------------------
// Images

/// A 1-bit image.
#[derive(Debug, Clone, PartialEq)]
pub struct Bitmap {
    pub w: u32,
    pub h: u32,
    bits: Vec<bool>,
}

/// Reads a PBM image (P1 text or P4 binary) of at most 128x64.
pub fn parse_pbm(d: &[u8]) -> Result<Bitmap, String> {
    let mut i = 0;
    let skip = |i: &mut usize| loop {
        while *i < d.len() && d[*i].is_ascii_whitespace() {
            *i += 1;
        }
        if *i < d.len() && d[*i] == b'#' {
            while *i < d.len() && d[*i] != b'\n' {
                *i += 1;
            }
        } else {
            break;
        }
    };
    let token = |i: &mut usize| {
        skip(i);
        let start = *i;
        while *i < d.len() && !d[*i].is_ascii_whitespace() && d[*i] != b'#' {
            *i += 1;
        }
        String::from_utf8_lossy(&d[start..*i]).into_owned()
    };
    let magic = token(&mut i);
    let w: u32 = token(&mut i).parse().map_err(|_| "bad width")?;
    let h: u32 = token(&mut i).parse().map_err(|_| "bad height")?;
    if !(1..=super::WIDTH).contains(&w) || !(1..=super::HEIGHT).contains(&h) {
        return Err(format!("{}x{} does not fit 128x64", w, h));
    }
    let n = (w * h) as usize;
    let mut bits = Vec::with_capacity(n);
    match magic.as_str() {
        "P1" => {
            while bits.len() < n {
                skip(&mut i);
                match d.get(i) {
                    Some(b'0') => bits.push(false),
                    Some(b'1') => bits.push(true),
                    _ => return Err("not enough pixels".into()),
                }
                i += 1;
            }
        }
        "P4" => {
            i += 1; // one whitespace byte after the height
            let stride = w.div_ceil(8) as usize;
            let data = d.get(i..i + stride * h as usize).ok_or("not enough pixels")?;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    bits.push(data[y * stride + x / 8] & (0x80 >> (x % 8)) != 0);
                }
            }
        }
        _ => return Err("not a PBM image (P1 or P4)".into()),
    }
    Ok(Bitmap { w, h, bits })
}

/// Images by file name, read again when the file changes.
pub struct Images {
    dir: PathBuf,
    cache: HashMap<String, (Option<SystemTime>, Option<Bitmap>)>,
}

const MAX_IMAGE_BYTES: u64 = 64 * 1024;

/// Reads an image file: never a link or a device or pipe (which could block
/// the display), never more than the limit even if it grew meanwhile.
fn read_image(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f =
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|e| e.to_string())?;
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    let mut data = Vec::new();
    f.take(MAX_IMAGE_BYTES + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_IMAGE_BYTES {
        return Err("larger than 64 KiB".into());
    }
    Ok(data)
}

impl Images {
    pub fn new(dir: PathBuf) -> Images {
        Images { dir, cache: HashMap::new() }
    }

    fn get(&mut self, file: &str) -> Option<&Bitmap> {
        let path = self.dir.join(file);
        let meta = std::fs::metadata(&path).ok();
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let fresh = self.cache.get(file).is_some_and(|(m, _)| *m == mtime);
        if !fresh {
            let image = match meta {
                None => {
                    log::warn!("OLED image {}: not found", path.display());
                    None
                }
                Some(m) if !m.is_file() => {
                    log::warn!("OLED image {}: not a regular file", path.display());
                    None
                }
                Some(m) if m.len() > MAX_IMAGE_BYTES => {
                    log::warn!("OLED image {}: larger than 64 KiB", path.display());
                    None
                }
                Some(_) => match read_image(&path).and_then(|d| parse_pbm(&d)) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        log::warn!("OLED image {}: {}", path.display(), e);
                        None
                    }
                },
            };
            self.cache.insert(file.into(), (mtime, image));
        }
        self.cache.get(file).and_then(|(_, b)| b.as_ref())
    }
}

// ---------------------------------------------------------------------------
// Items

fn font(name: &str) -> &'static MonoFont<'static> {
    match name {
        "tiny" => &FONT_4X6,
        "medium" => &FONT_7X13_BOLD,
        "large" => &FONT_10X20,
        _ => &FONT_6X10,
    }
}

fn align(name: &str) -> Alignment {
    match name {
        "center" => Alignment::Center,
        "right" => Alignment::Right,
        _ => Alignment::Left,
    }
}

/// Checks one item of a custom page (used by `casebmc config check`).
pub fn check_item(item: &OledItem) -> Result<(), String> {
    let coord = |v: i32| if (-256..=512).contains(&v) { Ok(()) } else { Err(format!("coordinate {} is outside -256..512", v)) };
    let size = |v: u32| if (1..=256).contains(&v) { Ok(()) } else { Err(format!("size {} is outside 1..256", v)) };
    match item {
        OledItem::Text { x, y, text, font, align } => {
            coord(*x)?;
            coord(*y)?;
            if text.len() > 256 {
                return Err("text longer than 256 bytes".into());
            }
            parse(text)?;
            if !OLED_FONTS.contains(&font.as_str()) {
                return Err(format!("unknown font `{}` ({})", font, OLED_FONTS.join(", ")));
            }
            if !matches!(align.as_str(), "left" | "center" | "right") {
                return Err(format!("unknown align `{}` (left, center, right)", align));
            }
        }
        OledItem::Bar { x, y, w, h, value, min, max } => {
            coord(*x)?;
            coord(*y)?;
            size(*w)?;
            size(*h)?;
            if !is_var_name(value) {
                return Err(format!("bad variable name `{}`", value));
            }
            if !(min.is_finite() && max.is_finite() && max > min) {
                return Err("max must be above min".into());
            }
        }
        OledItem::Icon { x, y, name } => {
            coord(*x)?;
            coord(*y)?;
            if icons::by_name(name).is_none() {
                let names: Vec<&str> = icons::NAMES.iter().map(|(n, _)| *n).collect();
                return Err(format!("unknown icon `{}` ({})", name, names.join(", ")));
            }
        }
        OledItem::Line { x1, y1, x2, y2 } => {
            for v in [x1, y1, x2, y2] {
                coord(*v)?;
            }
        }
        OledItem::Rect { x, y, w, h, .. } => {
            coord(*x)?;
            coord(*y)?;
            size(*w)?;
            size(*h)?;
        }
        OledItem::Image { x, y, file } => {
            coord(*x)?;
            coord(*y)?;
            let ok = !file.is_empty()
                && file.len() <= 64
                && !file.starts_with('.')
                && file.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
            if !ok {
                return Err(format!("bad image file name `{}` (a name in /etc/casebmc/oled/, no directories)", file));
            }
        }
    }
    Ok(())
}

/// Draws a custom page.
pub fn render(f: &mut Frame, page: &CustomPage, vars: &Vars, unit: TempUnit, images: &mut Images) {
    let on = BinaryColor::On;
    for item in &page.items {
        match item {
            OledItem::Text { x, y, text, font: fname, align: a } => {
                let s = fill(text, vars, unit);
                if !s.is_empty() {
                    pages::text(f, &s, *x, *y, font(fname), align(a));
                }
            }
            OledItem::Bar { x, y, w, h, value, min, max } => {
                let v = vars.get(value).and_then(number).unwrap_or(*min);
                let pct = (v - min) / (max - min) * 100.0;
                if *h >= 5 {
                    pages::bar(f, *x, *y, *w, *h, pct);
                } else {
                    let fill = (*w as f64 * pct.clamp(0.0, 100.0) / 100.0).round() as u32;
                    if fill > 0 {
                        let _ = Rectangle::new(Point::new(*x, *y), Size::new(fill, *h)).into_styled(PrimitiveStyle::with_fill(on)).draw(f);
                    }
                }
            }
            OledItem::Icon { x, y, name } => {
                if let Some(i) = icons::by_name(name) {
                    icons::draw(f, i, *x, *y);
                }
            }
            OledItem::Line { x1, y1, x2, y2 } => {
                let _ = Line::new(Point::new(*x1, *y1), Point::new(*x2, *y2)).into_styled(PrimitiveStyle::with_stroke(on, 1)).draw(f);
            }
            OledItem::Rect { x, y, w, h, fill } => {
                let style = if *fill { PrimitiveStyle::with_fill(on) } else { PrimitiveStyle::with_stroke(on, 1) };
                let _ = Rectangle::new(Point::new(*x, *y), Size::new(*w, *h)).into_styled(style).draw(f);
            }
            OledItem::Image { x, y, file } => {
                if let Some(b) = images.get(file) {
                    for (i, &px) in b.bits.iter().enumerate() {
                        if px {
                            f.set(x + (i as u32 % b.w) as i32, y + (i as u32 / b.w) as i32, true);
                        }
                    }
                }
            }
        }
    }
}

/// What a page needs besides the readings.
pub struct Extra<'a> {
    pub custom: &'a BTreeMap<String, CustomPage>,
    pub user: &'a BTreeMap<String, String>,
    pub images: &'a mut Images,
}

/// Draws a built-in or custom page.
pub fn draw_page(f: &mut Frame, page: &str, v: &View, scroll: usize, blink: bool, extra: &mut Extra) {
    match extra.custom.get(page) {
        Some(p) => {
            f.clear();
            let vars = variables(v, extra.user, blink);
            render(f, p, &vars, v.unit, extra.images);
        }
        None => pages::render(f, page, v, scroll, blink),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        let mut v = Vars::new();
        v.insert("a".into(), json!(37.26));
        v.insert("n".into(), json!(3));
        v.insert("b".into(), json!(1536));
        v.insert("t".into(), json!(true));
        v.insert("s".into(), json!("eth0"));
        v.insert("l".into(), json!([0.5, 0.75]));
        v
    }

    #[test]
    fn templates() {
        let v = vars();
        let f = |t: &str| fill(t, &v, TempUnit::C);
        assert_eq!(f("CPU {a:int}% {a:.2} {a}"), "CPU 37% 37.26 37.3");
        assert_eq!(f("{n} {b:bytes} {b:bps} {s:upper}"), "3 1.50K 1.50K/s ETH0");
        assert_eq!(f("{a:temp} {missing} {{x}}"), "37°C -- {x}");
        assert_eq!(f("{t:?ON}{t:!OFF}|{missing:?yes}{missing:!no}"), "ON|no");
        assert_eq!(f("{l} {n:dur}"), "0.5 0.8 00:00:03");
        assert!(parse("{a:nope}").is_err());
        assert!(parse("{a").is_err());
        assert!(parse("a}").is_err());
        assert!(parse("{}").is_err());
    }

    #[test]
    fn flatten_by_index_and_name() {
        let mut out = Vars::new();
        flatten("system", &json!({ "cpu": 5, "net": [{ "name": "eth0", "ipv4": ["10.0.0.2"] }], "fan": { "rpm": 9 } }), &mut out);
        assert_eq!(out["system.cpu"], json!(5));
        assert_eq!(out["system.net.0.ipv4.0"], json!("10.0.0.2"));
        assert_eq!(out["system.net.eth0.ipv4.0"], json!("10.0.0.2"));
        assert_eq!(out["system.fan.rpm"], json!(9));
        assert!(!out.contains_key("system.fan"));
    }

    #[test]
    fn service_values_are_variables() {
        let svc = crate::services::parse(
            "dns",
            "f",
            Ok(br#"{"state":"up","checked":10,"values":{"queries":1234,"ip":"100.64.0.1"}}"#),
            None,
            10,
            60,
        );
        let services = crate::services::Services::from_list(vec![svc]);
        let (snap, fan) = (crate::sensors::Snapshot::default(), crate::fan::FanStatus::default());
        let view = View { snap: &snap, fan: &fan, ups: None, unit: TempUnit::C, show_ipv6: false, hostname: "pi", services: &services };
        let v = variables(&view, &BTreeMap::new(), false);
        assert_eq!(v["services.list.dns.values.queries"], json!(1234));
        assert_eq!(v["services.list.dns.values.ip"], json!("100.64.0.1"));
        assert_eq!(v["services.list.dns.state"], json!("up"));
        assert_eq!(fill("{services.list.dns.values.queries} q", &v, TempUnit::C), "1234 q");
    }

    #[test]
    fn pbm_images() {
        let p1 = parse_pbm(b"P1\n# comment\n3 2\n1 0 1\n010\n").unwrap();
        assert_eq!((p1.w, p1.h), (3, 2));
        assert_eq!(p1.bits, vec![true, false, true, false, true, false]);
        let p4 = parse_pbm(b"P4 9 1 \x80\x80").unwrap();
        assert_eq!(p4.bits.iter().filter(|b| **b).count(), 2);
        assert!(p4.bits[0] && p4.bits[8]);
        assert!(parse_pbm(b"P1 200 10 0").is_err());
        assert!(parse_pbm(b"P4 8 2 \x00").is_err());
        assert!(parse_pbm(b"P2 1 1 0").is_err());
    }

    #[test]
    fn custom_page_draws() {
        let page: CustomPage = toml::from_str(
            r#"items = [
                { kind = "text", x = 64, y = 0, text = "{hostname}", align = "center", font = "medium" },
                { kind = "bar", x = 0, y = 20, w = 128, h = 8, value = "system.cpu_percent" },
                { kind = "icon", x = 0, y = 40, name = "cpu" },
                { kind = "line", x1 = 0, y1 = 63, x2 = 127, y2 = 63 },
                { kind = "rect", x = 100, y = 40, w = 10, h = 10, fill = true },
                { kind = "image", x = 0, y = 0, file = "missing.pbm" },
            ]"#,
        )
        .unwrap();
        for item in &page.items {
            check_item(item).unwrap();
        }
        let snap = crate::sensors::Snapshot { cpu_percent: 50.0, ..Default::default() };
        let fan = crate::fan::FanStatus::default();
        let v =
            View { snap: &snap, fan: &fan, ups: None, unit: TempUnit::C, show_ipv6: false, hostname: "pi", services: &Default::default() };
        let custom = BTreeMap::from([("home".to_string(), page)]);
        let user = BTreeMap::new();
        let mut images = Images::new(PathBuf::from("/nonexistent"));
        let mut f = Frame::default();
        draw_page(&mut f, "home", &v, 0, true, &mut Extra { custom: &custom, user: &user, images: &mut images });
        assert!(f.get(0, 63) && f.get(127, 63) && f.get(105, 45));
        // Half of the bar's inner width (124) is filled.
        assert!(f.get(2 + 61, 23) && !f.get(2 + 63, 23));
    }

    #[test]
    fn bad_items_are_rejected() {
        let bad = |s: &str| {
            let p: CustomPage = toml::from_str(s).unwrap();
            check_item(&p.items[0]).is_err()
        };
        assert!(bad(r#"items = [{ kind = "icon", x = 0, y = 0, name = "nope" }]"#));
        assert!(bad(r#"items = [{ kind = "text", x = 0, y = 0, text = "{a:zz}" }]"#));
        assert!(bad(r#"items = [{ kind = "text", x = 0, y = 0, text = "a", font = "huge" }]"#));
        assert!(bad(r#"items = [{ kind = "rect", x = 0, y = 0, w = 100000, h = 1 }]"#));
        assert!(bad(r#"items = [{ kind = "image", x = 0, y = 0, file = "../etc/shadow" }]"#));
        assert!(bad(r#"items = [{ kind = "bar", x = 0, y = 0, w = 9, h = 9, value = "a", min = 5, max = 5 }]"#));
        assert!(toml::from_str::<CustomPage>(r#"items = [{ kind = "text", x = 0, y = 0, text = "a", colour = 1 }]"#).is_err());
    }
}
