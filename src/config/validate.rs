//! Checks of a built configuration, and which settings are special: those
//! read only at start, those only the files may change, and secrets.

use super::*;

/// Checks ranges and names. Returns human-readable problems.
pub fn validate(c: &Config) -> Vec<String> {
    let mut e = Vec::new();
    if crate::logger::parse_level(&c.log_level).is_none() {
        e.push(format!("log_level `{}` is not one of error, warn, info, debug, trace", c.log_level));
    }
    if !(0.2..=3600.0).contains(&c.data_interval) {
        e.push("data_interval must be 0.2-3600 seconds".into());
    }
    if c.model != "auto" && crate::model::find(&c.model).is_none() {
        e.push(format!("unknown model `{}` (see `casebmc model --list`)", c.model));
    }
    let f = &c.fan;
    if f.pwm_min_level > 4 {
        e.push("fan.pwm_min_level must be 0-4 (off, low, medium, high, full)".into());
    }
    if f.up.is_empty() && f.down.is_empty() {
        // The kernel's trip points.
    } else if f.up.len() != 4 || f.down.len() != 4 {
        e.push("fan.up and fan.down need 4 thresholds each (or neither, for the kernel's)".into());
    } else if !f.up.iter().chain(&f.down).all(|v| v.is_finite()) {
        e.push("fan thresholds must be numbers".into());
    } else {
        for i in 0..4 {
            if f.down[i] >= f.up[i] {
                e.push(format!("fan.down[{}] must be below fan.up[{}]", i, i));
            }
            if i > 0 && (f.up[i] <= f.up[i - 1] || f.down[i] <= f.down[i - 1]) {
                e.push("fan thresholds must increase".into());
            }
        }
    }
    for pin in [f.gpio_pin, f.led_pin, c.vibration.pin] {
        if pin > 27 {
            e.push(format!("GPIO {} is not on the 40-pin header (0-27)", pin));
        }
    }
    if c.vibration.enable && c.vibration.pin < 0 {
        e.push("vibration.pin must be set when vibration.enable is true".into());
    }
    if c.vibration.debounce_ms > 1000 {
        e.push("vibration.debounce_ms must be 0-1000".into());
    }
    let o = &c.oled;
    if o.rotation != 0 && o.rotation != 180 {
        e.push("oled.rotation must be 0 or 180".into());
    }
    if o.sleep_timeout > 3600 {
        e.push("oled.sleep_timeout must be 0-3600".into());
    }
    if o.pixel_shift != 0 && !(10..=86400).contains(&o.pixel_shift) {
        e.push("oled.pixel_shift must be 0 or 10-86400".into());
    }
    if o.scroll_interval == 0 {
        e.push("oled.scroll_interval must be at least 1".into());
    }
    for p in &o.pages {
        if !OLED_PAGES.contains(&p.as_str()) && !o.custom.contains_key(p) {
            e.push(format!("unknown OLED page `{}` ({} or a page in [oled.custom])", p, OLED_PAGES.join(", ")));
        }
    }
    for (name, page) in &o.custom {
        if !is_simple_name(name) {
            e.push(format!("oled.custom.{}: page names are 1-32 of a-z, 0-9 and _", name));
        }
        if OLED_PAGES.contains(&name.as_str()) {
            e.push(format!("oled.custom.{}: a built-in page has this name", name));
        }
        if page.items.len() > 64 {
            e.push(format!("oled.custom.{}: at most 64 items", name));
        }
        for (i, item) in page.items.iter().enumerate() {
            if let Err(m) = crate::oled::custom::check_item(item) {
                e.push(format!("oled.custom.{}.items[{}]: {}", name, i, m));
            }
        }
    }
    if o.address != "auto" && crate::util::parse_u64_any(&o.address).is_none() {
        e.push("oled.address must be `auto` or a number like 0x3c".into());
    }
    let r = &c.rgb;
    if crate::util::parse_color(&r.color).is_none() {
        e.push("rgb.color must be #rrggbb".into());
    }
    if r.brightness > 100 || r.speed > 100 {
        e.push("rgb.brightness and rgb.speed are 0-100".into());
    }
    if !(2_000_000..=3_200_000).contains(&r.spi_hz) {
        // Each LED bit is 3 SPI bits, so about 2.4 MHz matches WS2812 timing.
        e.push("rgb.spi_hz must be 2000000-3200000".into());
    }
    if r.led_count == 0 || r.led_count > 256 {
        e.push("rgb.led_count must be 1-256".into());
    }
    if !r.position.is_empty() {
        let mut seen = vec![false; r.led_count as usize];
        for &p in &r.position {
            if p as usize >= seen.len() || std::mem::replace(&mut seen[p as usize], true) {
                e.push("rgb.position must list each LED index (0..led_count) at most once".into());
                break;
            }
        }
    }
    let b = &c.button;
    if b.long_press_ms <= b.double_click_ms || b.very_long_press_ms <= b.long_press_ms {
        e.push("button timings must satisfy double_click_ms < long_press_ms < very_long_press_ms".into());
    }
    for ev in c.events.keys() {
        if !crate::events::is_known_event(ev) {
            e.push(format!("unknown event `{}`", ev));
        }
    }
    let u = &c.ups;
    if !(5..=95).contains(&u.shutdown_percentage) {
        e.push("ups.shutdown_percentage must be 5-95".into());
    }
    if !(0x03..=0x77).contains(&u.i2c_address) {
        e.push("ups.i2c_address must be a 7-bit address (0x03-0x77)".into());
    }
    if u.buzzer_volume > 10 {
        e.push("ups.buzzer_volume must be 0-10".into());
    }
    if !(500..=20000).contains(&u.capacity_mah) {
        e.push("ups.capacity_mah must be 500-20000".into());
    }
    if u.confirm_samples == 0 || u.confirm_samples > 30 {
        e.push("ups.confirm_samples must be 1-30".into());
    }
    for ev in &u.buzz_on {
        if !UPS_BUZZ_EVENTS.contains(&ev.as_str()) {
            e.push(format!("unknown ups.buzz_on event `{}`", ev));
        }
    }
    for (ev, seq) in &u.buzz_sequences {
        if !UPS_BUZZ_EVENTS.contains(&ev.as_str()) {
            e.push(format!("unknown ups.buzz_sequences event `{}`", ev));
        }
        if crate::ups::parse_sequence(seq).is_none() {
            e.push(format!("ups.buzz_sequences.{}: expected `freq,ms;freq,ms;...`", ev));
        }
    }
    for ev in &c.notify.events {
        if !NOTIFY_EVENTS.contains(&ev.as_str()) {
            e.push(format!("unknown notify event `{}` ({})", ev, NOTIFY_EVENTS.join(", ")));
        }
    }
    let em = &c.notify.email;
    if em.enable && (em.server.is_empty() || em.to.is_empty()) {
        e.push("notify.email needs server and at least one address in `to`".into());
    }
    if em.timeout_secs == 0 || em.timeout_secs > 120 {
        e.push("notify.email.timeout_secs must be 1-120".into());
    }
    let wh = &c.notify.webhook;
    if wh.enable && !(wh.url.starts_with("http://") || wh.url.starts_with("https://")) {
        e.push("notify.webhook.url must start with http:// or https://".into());
    }
    if wh.timeout_secs == 0 || wh.timeout_secs > 120 {
        e.push("notify.webhook.timeout_secs must be 1-120".into());
    }
    if c.http.enable && c.http.listen.parse::<std::net::SocketAddr>().is_err() {
        e.push("http.listen must be address:port".into());
    }
    if c.nut.enable && c.nut.listen.parse::<std::net::SocketAddr>().is_err() {
        e.push("nut.listen must be address:port".into());
    }
    if c.history.interval == 0 || c.history.retention < c.history.interval {
        e.push("history.interval must be >= 1 and history.retention >= interval".into());
    }
    if c.history.retention / c.history.interval.max(1) > 200_000 {
        e.push("history keeps at most 200000 samples; raise interval or lower retention".into());
    }
    if c.influxdb.enable && !(c.influxdb.url.starts_with("http://") || c.influxdb.url.starts_with("https://")) {
        e.push("influxdb.url must start with http:// or https://".into());
    }
    if !(1..=3600).contains(&c.influxdb.interval) {
        e.push("influxdb.interval must be 1-3600".into());
    }
    if c.mqtt.enable && c.mqtt.host.is_empty() {
        e.push("mqtt.host must be set".into());
    }
    if !(1..=3600).contains(&c.mqtt.interval) {
        e.push("mqtt.interval must be 1-3600".into());
    }
    if !c.alerts.temperature_critical.is_finite() {
        e.push("alerts.temperature_critical must be a number".into());
    }
    if !(0.0..=100.0).contains(&c.alerts.disk_full_percent) {
        e.push("alerts.disk_full_percent must be 0-100".into());
    }
    let sv = &c.services;
    if sv.dirs.len() > 8 {
        e.push("services.dirs: at most 8 directories".into());
    }
    for d in &sv.dirs {
        if !d.starts_with('/') || d.contains('\0') || d.split('/').any(|p| p == "..") {
            e.push(format!("services.dirs: `{}` must be an absolute path without `..`", d));
        }
    }
    if !(1..=3600).contains(&sv.interval) {
        e.push("services.interval must be 1-3600".into());
    }
    if sv.stale_after != 0 && !(sv.interval..=604_800).contains(&sv.stale_after) {
        e.push("services.stale_after must be 0 or between services.interval and 604800".into());
    }
    if c.disks.interval == 0 {
        e.push("disks.interval must be at least 1".into());
    }
    e
}

/// Settings read only when the daemon starts (or when the device they name
/// is opened): a change takes effect after a restart.
pub const RESTART_KEYS: &[&str] =
    &["model", "hardware", "api", "http", "nut", "button.grab", "button.device_name", "oled.address", "rgb.spi_hz"];

/// Whether a change of `key` (or of a table holding such keys) needs a restart.
pub fn restart_needed(key: &str) -> bool {
    RESTART_KEYS.iter().any(|p| key == *p || key.starts_with(&format!("{}.", p)) || p.starts_with(&format!("{}.", key)))
}

/// The [`RESTART_KEYS`] whose values differ between `old` and `new`.
pub fn restart_changes(old: &Config, new: &Config) -> Vec<String> {
    let (Ok(a), Ok(b)) = (serde_json::to_value(old), serde_json::to_value(new)) else { return Vec::new() };
    RESTART_KEYS
        .iter()
        .filter(|k| {
            let ptr = format!("/{}", k.replace('.', "/"));
            a.pointer(&ptr) != b.pointer(&ptr)
        })
        .map(|k| k.to_string())
        .collect()
}

/// The config as JSON with secrets hidden (header values, URLs with credentials).
pub fn redacted_json(c: &Config) -> serde_json::Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    if let Some(h) = v.pointer_mut("/notify/webhook/headers").and_then(|h| h.as_object_mut()) {
        for val in h.values_mut() {
            *val = serde_json::Value::String("******".into());
        }
    }
    // An InfluxDB 1.x URL may carry `u=` and `p=` in its query.
    for ptr in ["/notify/webhook/url", "/influxdb/url"] {
        if let Some(u) = v.pointer_mut(ptr) {
            if let Some(s) = u.as_str() {
                *u = serde_json::Value::String(redact_url(s));
            }
        }
    }
    v
}

pub(super) fn redact_url(s: &str) -> String {
    // Keep only the scheme and host: credentials, paths (Slack, Discord and
    // many others put the token there) and queries are hidden.
    let Some(scheme_end) = s.find("://") else {
        return if s.is_empty() { String::new() } else { "******".into() };
    };
    let rest = &s[scheme_end + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (user, host) = match rest[..end].rsplit_once('@') {
        Some((_, h)) => ("******@", h),
        None => ("", &rest[..end]),
    };
    let tail = if matches!(&rest[end..], "" | "/") { "" } else { "/******" };
    format!("{}://{}{}{}", &s[..scheme_end], user, host, tail)
}

/// Settings that only the config file may change: the socket, files that
/// hold secrets, the places those secrets are sent to and paths the daemon
/// reads or opens. A control client changing them could read a secret, have
/// it sent elsewhere or point the daemon at other files.
pub fn file_only_key(key: &str) -> bool {
    const KEYS: &[&str] = &[
        "api",
        "notify.email.server",
        "notify.email.port",
        "notify.email.security",
        "notify.email.username",
        "notify.webhook.url",
        "notify.webhook.headers",
        "mqtt.host",
        "mqtt.port",
        "mqtt.username",
        "influxdb.url",
        // Paths the daemon reads or opens.
        "services.dirs",
        "hardware.spi_device",
    ];
    let last = key.rsplit('.').next().unwrap_or(key);
    last.ends_with("_file") || KEYS.iter().any(|k| key == *k || key.starts_with(&format!("{}.", k)) || k.starts_with(&format!("{}.", key)))
}
