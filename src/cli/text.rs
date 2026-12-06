//! The text `casebmc` prints (without --json).

use serde_json::Value;

fn f(v: &Value, ptr: &str) -> Option<f64> {
    v.pointer(ptr).and_then(|x| x.as_f64())
}

fn temp(v: Option<f64>, unit: &str) -> String {
    match v {
        None => "--".into(),
        Some(c) if unit == "F" => format!("{:.0}°F", crate::util::c_to_f(c)),
        Some(c) => format!("{:.1}°C", c),
    }
}

pub(super) fn fan_text(v: &Value, unit: &str) -> String {
    let level = |x: &Value| x.as_u64().and_then(|l| crate::fan::LEVEL_NAMES.get(l as usize)).copied().unwrap_or("?");
    let temps = |k: &str| {
        let t: Vec<String> = v[k].as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(|c| temp(Some(c), unit)).collect();
        t.join(" / ")
    };
    let num = |x: &Value| x.as_u64().map(|s| s.to_string()).unwrap_or_else(|| "?".into());
    let mut o = format!(
        "Level        {} (by {}){}\n",
        v["level_name"].as_str().unwrap_or("?"),
        v["controller"].as_str().unwrap_or("?"),
        if v["stalled"].as_bool() == Some(true) { "  STALLED" } else { "" }
    );
    o += &format!("Temperature  {}\n", temp(v["temperature"].as_f64(), unit));
    if v["pwm_present"].as_bool() == Some(true) {
        o += &format!(
            "Pi 5 fan     state {}/{}{}, minimum {}\n",
            num(&v["pwm_state"]),
            num(&v["pwm_max_state"]),
            v["rpm"].as_u64().map(|r| format!(", {} RPM", r)).unwrap_or_default(),
            level(&v["min_level"])
        );
    }
    if let Some(on) = v["gpio_fan_on"].as_bool() {
        o += &format!("Case fans    {}\n", if on { "on" } else { "off" });
    }
    if let Some(on) = v["led_on"].as_bool() {
        o += &format!("Fan LED      {}\n", if on { "on" } else { "off" });
    }
    o += &format!(
        "Rising at    {}\nFalling at   {}  (thresholds from {})\n",
        temps("up"),
        temps("down"),
        v["curve"].as_str().unwrap_or("?")
    );
    o
}

pub(super) fn status_text(v: &Value) -> String {
    let unit = v["temperature_unit"].as_str().unwrap_or("C");
    let s = &v["system"];
    let mut o = String::new();
    o += &format!(
        "{} - {} (casebmc {}{})\n",
        v["hostname"].as_str().unwrap_or(""),
        v["model"]["name"].as_str().unwrap_or(""),
        v["version"].as_str().unwrap_or(""),
        if v["simulate"].as_bool() == Some(true) { ", simulation" } else { "" }
    );
    if let Some(n) = v["model_note"].as_str() {
        o += &format!("  note: {}\n", n);
    }
    o += &format!(
        "CPU      {:.0}%  {}  load {:.2} {:.2} {:.2}\n",
        f(s, "/cpu_percent").unwrap_or(0.0),
        temp(f(s, "/cpu_temperature"), unit),
        f(s, "/load/0").unwrap_or(0.0),
        f(s, "/load/1").unwrap_or(0.0),
        f(s, "/load/2").unwrap_or(0.0)
    );
    o += &format!(
        "Memory   {:.0}% of {}   swap {}\n",
        f(s, "/memory_percent").unwrap_or(0.0),
        crate::util::format_bytes(s["memory_total"].as_u64().unwrap_or(0)),
        crate::util::format_bytes(s["swap_used"].as_u64().unwrap_or(0))
    );
    let fan = &v["fan"];
    o += &format!(
        "Fan      {} ({}){}{}{}\n",
        fan["level_name"].as_str().unwrap_or("?"),
        fan["controller"].as_str().unwrap_or("?"),
        fan["rpm"].as_u64().map(|r| format!(", {} RPM", r)).unwrap_or_default(),
        fan["gpio_fan_on"].as_bool().map(|b| format!(", case fans {}", if b { "on" } else { "off" })).unwrap_or_default(),
        if fan["stalled"].as_bool() == Some(true) { "  STALLED" } else { "" }
    );
    if let Some(t) = s.get("throttle").filter(|t| !t.is_null()) {
        let now: Vec<&str> = [("undervoltage", "undervoltage"), ("throttled", "throttled"), ("freq_capped", "capped")]
            .iter()
            .filter(|(k, _)| t[*k].as_bool() == Some(true))
            .map(|(_, n)| *n)
            .collect();
        let seen: Vec<&str> = [("undervoltage_occurred", "undervoltage"), ("throttled_occurred", "throttled")]
            .iter()
            .filter(|(k, _)| t[*k].as_bool() == Some(true))
            .map(|(_, n)| *n)
            .collect();
        o += &format!(
            "Power    {}{}\n",
            if now.is_empty() { "ok".to_string() } else { now.join(", ").to_uppercase() },
            if seen.is_empty() { String::new() } else { format!(" (since boot: {})", seen.join(", ")) }
        );
    }
    for n in s["net"].as_array().into_iter().flatten().filter(|n| n["up"].as_bool() == Some(true)) {
        let addrs: Vec<&str> = n["ipv4"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(n["ipv6"].as_array().into_iter().flatten())
            .filter_map(|a| a.as_str())
            .collect();
        o += &format!("Net      {:<10} {}\n", n["name"].as_str().unwrap_or(""), addrs.join(" "));
    }
    for d in s["disks"].as_array().into_iter().flatten() {
        o += &format!(
            "Disk     {:<10} {:<5} {}{}{}\n",
            d["name"].as_str().unwrap_or(""),
            d["kind"].as_str().unwrap_or(""),
            crate::util::format_bytes(d["size"].as_u64().unwrap_or(0)),
            if d["mounted"].as_bool() == Some(true) {
                format!("  {:.0}% used", d["percent"].as_f64().unwrap_or(0.0))
            } else {
                String::new()
            },
            d["temperature"].as_f64().map(|t| format!("  {}", temp(Some(t), unit))).unwrap_or_default()
        );
    }
    if let Some(u) = v.get("ups").filter(|u| !u.is_null()) {
        o += &format!(
            "UPS      {}% {:.2} V {} {}{}\n",
            u["percent"].as_u64().unwrap_or(0),
            u["battery_mv"].as_f64().unwrap_or(0.0) / 1000.0,
            if u["on_battery"].as_bool() == Some(true) { "ON BATTERY" } else { "external power" },
            if u["charging"].as_bool() == Some(true) { "charging" } else { "" },
            u["runtime_secs"].as_u64().map(|r| format!(", about {} min left", r / 60)).unwrap_or_default()
        );
    }
    for s in v["services"]["list"].as_array().into_iter().flatten() {
        let why = s["error"].as_str().or(s["detail"].as_str()).unwrap_or("");
        o += &format!(
            "Service  {:<16} {}{}\n",
            s["name"].as_str().unwrap_or(""),
            s["state"].as_str().unwrap_or("?").to_uppercase(),
            if why.is_empty() { String::new() } else { format!("  {}", why) }
        );
    }
    let ol = &v["oled"];
    if ol["present"].as_bool() == Some(true) {
        o += &format!(
            "OLED     {} ({})\n",
            if ol["awake"].as_bool() == Some(true) { "on" } else { "off" },
            ol["page"].as_str().unwrap_or("")
        );
    }
    let rgb = &v["rgb"];
    if rgb["style"].is_string() {
        let sent: Vec<&str> = rgb["sent"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        o += &format!(
            "LEDs     {}{} {} at {}%{}\n",
            if rgb["enabled"].as_bool() == Some(true) { "" } else { "off; " },
            rgb["style"].as_str().unwrap_or(""),
            rgb["color"].as_str().unwrap_or(""),
            rgb["brightness"].as_u64().map_or("?".to_string(), |b| b.to_string()),
            if sent.is_empty() { String::new() } else { format!("  (sent {})", sent.join(" ")) }
        );
    }
    o
}

/// `config get KEY --origin`.
pub(super) fn origin_text(v: &Value) -> String {
    let value = &v["value"];
    let shown = if value.is_object() || value.is_array() {
        serde_json::to_string_pretty(value).unwrap_or_default()
    } else {
        value.as_str().map(String::from).unwrap_or_else(|| value.to_string())
    };
    let set_in: Vec<&str> = v["set_in"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).collect();
    if set_in.is_empty() {
        format!("{}\nset in: built-in default\n", shown)
    } else {
        format!("{}\nset in (the last wins):\n  {}\n", shown, set_in.join("\n  "))
    }
}

pub(super) fn events_text(v: &Value) -> String {
    let mut o = String::new();
    for e in v.as_array().into_iter().flatten() {
        let t = crate::util::local_datetime(e["time"].as_u64().unwrap_or(0));
        o += &format!("{}  {:<28} {}\n", t, e["name"].as_str().unwrap_or(""), e["detail"].as_str().unwrap_or(""));
    }
    if o.is_empty() {
        o = "no events\n".into();
    }
    o
}

/// The history as a table, columns separated by `sep`.
pub(super) fn history_text(v: &Value, sep: &str) -> String {
    const COLUMNS: [(&str, &str); 9] = [
        ("time", "t"),
        ("cpu_percent", "cpu_percent"),
        ("cpu_temperature", "cpu_temperature"),
        ("memory_percent", "memory_percent"),
        ("net_rx_bps", "net_rx_bps"),
        ("net_tx_bps", "net_tx_bps"),
        ("fan_level", "fan_level"),
        ("fan_rpm", "fan_rpm"),
        ("battery_percent", "battery_percent"),
    ];
    let mut o = COLUMNS.iter().map(|(h, _)| *h).collect::<Vec<_>>().join(sep) + "\n";
    for s in v.as_array().into_iter().flatten() {
        let cell = |k: &str| match &s[k] {
            Value::Null => String::new(),
            Value::Number(n) => {
                n.as_f64().map(|x| if x.fract() == 0.0 { format!("{}", x) } else { format!("{:.1}", x) }).unwrap_or_default()
            }
            x => x.to_string(),
        };
        o += &COLUMNS.iter().map(|(_, k)| cell(k)).collect::<Vec<_>>().join(sep);
        o.push('\n');
    }
    o
}

/// `oled vars`: name and value, aligned.
pub(super) fn vars_text(v: &Value) -> String {
    let m = v.as_object().cloned().unwrap_or_default();
    let w = m.keys().map(|k| k.len()).max().unwrap_or(0);
    m.iter().map(|(k, v)| format!("{:w$}  {}\n", k, v.as_str().unwrap_or(""), w = w)).collect()
}

pub(super) fn model_text(v: &Value) -> String {
    format!(
        "configured: {}\ndetected:   {} ({}){}\n",
        v["configured"].as_str().unwrap_or(""),
        v["detected"].as_str().unwrap_or(""),
        v["name"].as_str().unwrap_or(""),
        v["note"].as_str().map(|n| format!("\nnote:       {}", n)).unwrap_or_default()
    )
}

pub(super) fn doctor_text(checks: &[crate::doctor::Check]) -> String {
    use crate::doctor::Level;
    let mut o = String::new();
    for c in checks {
        let tag = match c.level {
            Level::Ok => "ok  ",
            Level::Info => "info",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        };
        o += &format!("[{}] {:<22} {}\n", tag, c.name, c.detail);
        if let Some(f) = &c.fix {
            o += &format!("       fix: {}\n", f);
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_table() {
        let v = serde_json::json!([{ "t": 1700000000, "cpu_percent": 12.34, "fan_level": 2, "battery_percent": null }]);
        let t = history_text(&v, ",");
        let mut lines = t.lines();
        assert!(lines.next().unwrap().starts_with("time,cpu_percent,cpu_temperature,"));
        assert_eq!(lines.next().unwrap(), "1700000000,12.3,,,,,2,,");
    }
}
