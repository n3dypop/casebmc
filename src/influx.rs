//! InfluxDB push: every numeric reading as line protocol, POSTed every
//! `influxdb.interval` seconds.

use crate::daemon::Shared;
use crate::sensors::Snapshot;
use crate::ups::UpsStatus;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

/// The push loop (a daemon thread); waits for a settings change while off.
pub fn run(sh: Arc<Shared>) {
    let mut failures = 0u32;
    while !sh.stopping() {
        let cfg = sh.cfg();
        let ic = &cfg.influxdb;
        if !(ic.enable && !ic.url.is_empty()) {
            crate::sync::sleep_until_change(&sh.stop, Duration::from_secs(300));
            continue;
        }
        let snap = sh.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let line = line_protocol(&ic.measurement, &crate::util::hostname(), &snap, &fan, ups.as_ref());
        let mut headers = std::collections::BTreeMap::new();
        if !ic.token_file.is_empty() {
            if let Some(t) = crate::util::find_secret("influxdb-token", Some(std::path::Path::new(&ic.token_file))) {
                headers.insert("Authorization".to_string(), format!("Token {}", t));
            }
        }
        match crate::outbound::http_post(&ic.url, &headers, "text/plain; charset=utf-8", line.as_bytes(), 10) {
            Ok(()) => failures = 0,
            Err(e) => {
                failures += 1;
                if failures == 1 || failures.is_multiple_of(60) {
                    log::warn!("InfluxDB push: {}", e);
                }
            }
        }
        crate::sync::sleep_unless(&sh.stop, Duration::from_secs(ic.interval.max(1)));
    }
}

fn esc_tag(s: &str) -> String {
    s.replace(' ', "\\ ").replace(',', "\\,").replace('=', "\\=")
}

/// One line of InfluxDB line protocol with every numeric reading.
pub fn line_protocol(measurement: &str, host: &str, s: &Snapshot, fan: &crate::fan::FanStatus, ups: Option<&UpsStatus>) -> String {
    let mut fields: Vec<(String, f64)> = vec![
        ("cpu_percent".into(), s.cpu_percent),
        ("memory_percent".into(), s.memory_percent),
        ("memory_used".into(), s.memory_used as f64),
        ("swap_used".into(), s.swap_used as f64),
        ("load1".into(), s.load[0]),
        ("net_rx_bps".into(), s.net_rx_bps),
        ("net_tx_bps".into(), s.net_tx_bps),
        ("fan_level".into(), fan.level as f64),
    ];
    if let Some(t) = s.cpu_temperature {
        fields.push(("cpu_temperature".into(), t));
    }
    if let Some(t) = s.nvme_temperature {
        fields.push(("nvme_temperature".into(), t));
    }
    if let Some(r) = fan.rpm {
        fields.push(("fan_rpm".into(), r as f64));
    }
    if let Some(u) = ups {
        fields.push(("battery_percent".into(), u.percent as f64));
        fields.push(("battery_voltage".into(), u.battery_mv as f64 / 1000.0));
        fields.push(("battery_current".into(), u.battery_ma as f64 / 1000.0));
        fields.push(("input_voltage".into(), u.input_mv as f64 / 1000.0));
        fields.push(("on_battery".into(), u.on_battery as u8 as f64));
    }
    for d in &s.disks {
        if d.mounted {
            fields.push((format!("disk_{}_percent", d.name), d.percent));
        }
    }
    let mut line = format!("{},host={} ", esc_tag(measurement), esc_tag(host));
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            line.push(',');
        }
        let _ = write!(line, "{}={}", esc_tag(k), v);
    }
    let _ = write!(line, " {}", (s.time * 1e9) as i64);
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line() {
        let s = Snapshot { time: 1.5, cpu_percent: 10.0, cpu_temperature: Some(40.0), ..Default::default() };
        let l = line_protocol("casebmc", "my pi", &s, &Default::default(), None);
        assert!(l.starts_with("casebmc,host=my\\ pi cpu_percent=10,"));
        assert!(l.contains("cpu_temperature=40"));
        assert!(l.ends_with(" 1500000000"));
    }
}
