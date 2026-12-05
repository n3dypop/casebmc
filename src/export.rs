//! Outbound HTTP (webhooks, InfluxDB line protocol push).

use crate::sensors::Snapshot;
use crate::ups::UpsStatus;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// POSTs `body` and fails on non-2xx answers. Always with a timeout.
#[cfg(feature = "notify")]
pub fn http_post(url: &str, headers: &BTreeMap<String, String>, content_type: &str, body: &[u8], timeout_secs: u64) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(timeout_secs.max(1))).build();
    let mut req = agent.post(url).set("Content-Type", content_type).set("User-Agent", concat!("casebmc/", env!("CARGO_PKG_VERSION")));
    for (k, v) in headers {
        req = req.set(k, v);
    }
    match req.send_bytes(body) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, r)) => {
            Err(format!("HTTP {}: {}", code, r.into_string().unwrap_or_default().chars().take(200).collect::<String>()))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Plain-HTTP fallback when built without TLS support.
#[cfg(not(feature = "notify"))]
pub fn http_post(url: &str, headers: &BTreeMap<String, String>, content_type: &str, body: &[u8], timeout_secs: u64) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;
    let rest = url.strip_prefix("http://").ok_or("only http:// URLs without the `notify` feature")?;
    let (hostport, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{}", p))).unwrap_or((rest, "/".into()));
    let hp = if hostport.contains(':') { hostport.to_string() } else { format!("{}:80", hostport) };
    let addr = hp.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("cannot resolve host")?;
    let t = Duration::from_secs(timeout_secs.max(1));
    let mut s = TcpStream::connect_timeout(&addr, t).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(t)).ok();
    s.set_write_timeout(Some(t)).ok();
    let mut req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        path,
        hostport,
        content_type,
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{}: {}\r\n", k, v));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).and_then(|_| s.write_all(body)).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    let _ = s.take(512).read_to_string(&mut resp);
    let code: u16 = resp.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    if (200..300).contains(&code) {
        Ok(())
    } else {
        Err(format!("HTTP {}", code))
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
