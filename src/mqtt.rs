//! MQTT publisher (MQTT 3.1.1, QoS 0, plain TCP) with Home Assistant
//! discovery. Publishes only; it accepts no commands from the broker.
//!
//! Topics: `<topic_prefix>/<node>/state` (JSON), `<topic_prefix>/<node>/availability`
//! (`online`/`offline`, retained, with a last will).

use crate::config::MqttConfig;
use crate::daemon::Shared;
use serde_json::json;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn run(sh: Arc<Shared>) {
    while !sh.stopping() {
        let cfg = sh.cfg();
        if !cfg.mqtt.enable {
            crate::sync::sleep_until_change(&sh.stop, Duration::from_secs(300));
            continue;
        }
        match session(&sh, &cfg.mqtt) {
            Ok(()) => {}
            Err(e) => {
                log::warn!("MQTT {}:{}: {}; retrying in 30 s", cfg.mqtt.host, cfg.mqtt.port, e);
                crate::sync::sleep_unless(&sh.stop, Duration::from_secs(30));
            }
        }
    }
}

pub fn node_id(host: &str) -> String {
    let s: String = host.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if s.is_empty() {
        "casebmc".into()
    } else {
        s
    }
}

fn put_str(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len().min(65535) as u16).to_be_bytes());
    out.extend_from_slice(&s[..s.len().min(65535)]);
}

fn put_len(out: &mut Vec<u8>, mut n: usize) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut p = vec![kind];
    put_len(&mut p, body.len());
    p.extend_from_slice(body);
    p
}

pub fn connect_packet(client_id: &str, will_topic: &str, user: &str, pass: Option<&str>, keepalive: u16) -> Vec<u8> {
    let mut flags = 0x02 | 0x04 | 0x20; // clean session, will, will retain (QoS 0)
    if !user.is_empty() {
        flags |= 0x80;
        if pass.is_some() {
            flags |= 0x40;
        }
    }
    let mut b = Vec::new();
    put_str(&mut b, b"MQTT");
    b.push(4);
    b.push(flags);
    b.extend_from_slice(&keepalive.to_be_bytes());
    put_str(&mut b, client_id.as_bytes());
    put_str(&mut b, will_topic.as_bytes());
    put_str(&mut b, b"offline");
    if !user.is_empty() {
        put_str(&mut b, user.as_bytes());
        if let Some(p) = pass {
            put_str(&mut b, p.as_bytes());
        }
    }
    packet(0x10, &b)
}

pub fn publish_packet(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut b = Vec::new();
    put_str(&mut b, topic.as_bytes());
    b.extend_from_slice(payload);
    packet(0x30 | retain as u8, &b)
}

struct Conn {
    s: TcpStream,
    last_send: Instant,
}

impl Conn {
    fn send(&mut self, p: &[u8]) -> io::Result<()> {
        self.s.write_all(p)?;
        self.last_send = Instant::now();
        Ok(())
    }

    fn publish(&mut self, topic: &str, payload: &str, retain: bool) -> io::Result<()> {
        self.send(&publish_packet(topic, payload.as_bytes(), retain))
    }

    /// Waits up to `timeout` for the broker; reads and discards what it
    /// sent (PINGRESP) and detects a closed connection. Returns at once when
    /// the daemon stops.
    fn wait(&mut self, timeout: Duration) -> io::Result<()> {
        if crate::sync::poll_in(self.s.as_raw_fd(), timeout)? == 0 {
            return Ok(());
        }
        let mut buf = [0u8; 256];
        match self.s.read(&mut buf) {
            Ok(0) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, "broker closed the connection")),
            Ok(_) => Ok(()),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn session(sh: &Shared, m: &MqttConfig) -> io::Result<()> {
    let addr = (m.host.as_str(), m.port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cannot resolve host"))?;
    let s = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let host = crate::util::hostname();
    let node = node_id(&host);
    let base = format!("{}/{}", m.topic_prefix.trim_end_matches('/'), node);
    let avail = format!("{}/availability", base);
    let state = format!("{}/state", base);
    let client_id = if m.client_id.is_empty() { format!("casebmc-{}", node) } else { m.client_id.clone() };
    let pass =
        if m.username.is_empty() { None } else { crate::util::find_secret("mqtt-password", Some(std::path::Path::new(&m.password_file))) };
    let mut c = Conn { s, last_send: Instant::now() };
    c.send(&connect_packet(&client_id, &avail, &m.username, pass.as_deref(), 60))?;
    let mut ack = [0u8; 4];
    c.s.read_exact(&mut ack)?;
    if ack[0] != 0x20 || ack[3] != 0 {
        return Err(io::Error::other(format!("broker refused the connection (code {})", ack[3])));
    }
    log::info!("MQTT connected to {}:{} as {}", m.host, m.port, client_id);
    c.publish(&avail, "online", true)?;
    if m.discovery {
        for (topic, body) in discovery(sh, m, &node, &host, &state, &avail) {
            c.publish(&topic, &body, true)?;
        }
    }
    const KEEPALIVE: Duration = Duration::from_secs(30);
    let mut next = Instant::now();
    loop {
        if sh.stopping() {
            let _ = c.publish(&avail, "offline", true);
            let _ = c.send(&[0xE0, 0x00]);
            return Ok(());
        }
        let cur = sh.cfg();
        // Any setting but the interval (read below) takes a new session.
        let mut same = cur.mqtt.clone();
        same.interval = m.interval;
        if !cur.mqtt.enable || serde_json::to_value(&same).ok() != serde_json::to_value(m).ok() {
            let _ = c.publish(&avail, "offline", true);
            let _ = c.send(&[0xE0, 0x00]);
            return Ok(());
        }
        if Instant::now() >= next {
            c.publish(&state, &state_json(sh).to_string(), false)?;
            next = Instant::now() + Duration::from_secs(cur.mqtt.interval.max(1));
        }
        if c.last_send.elapsed() >= KEEPALIVE {
            c.send(&[0xC0, 0x00])?;
        }
        // Until the next message, waking for the broker or a stop, and at
        // least every 5 s to notice changed settings.
        let due = next.min(c.last_send + KEEPALIVE).saturating_duration_since(Instant::now());
        c.wait(due.min(Duration::from_secs(5)))?;
    }
}

fn state_json(sh: &Shared) -> serde_json::Value {
    let snap = sh.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
    let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
    let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
    let mut v = json!({
        "cpu_percent": (snap.cpu_percent * 10.0).round() / 10.0,
        "cpu_temperature": snap.cpu_temperature,
        "memory_percent": (snap.memory_percent * 10.0).round() / 10.0,
        "load1": snap.load[0],
        "fan_level": fan.level,
        "fan_rpm": fan.rpm,
        "undervoltage": snap.throttle.map(|t| t.undervoltage),
        "uptime": snap.uptime as u64,
    });
    if let Some(u) = ups {
        v["battery_percent"] = json!(u.percent);
        v["battery_voltage"] = json!(u.battery_mv as f64 / 1000.0);
        v["input_voltage"] = json!(u.input_mv as f64 / 1000.0);
        v["on_battery"] = json!(u.on_battery);
        v["battery_runtime"] = json!(u.runtime_secs.map(|r| r / 60));
    }
    for d in snap.disks.iter().filter(|d| d.mounted) {
        v[format!("disk_{}_percent", d.name)] = json!((d.percent * 10.0).round() / 10.0);
    }
    let services = sh.services.read().unwrap_or_else(|e| e.into_inner()).clone();
    if !services.list.is_empty() {
        v["services_problems"] = json!(services.problems);
        for s in &services.list {
            v[format!("service_{}", s.name)] = json!(s.state.name());
        }
    }
    v
}

fn discovery(sh: &Shared, m: &MqttConfig, node: &str, host: &str, state: &str, avail: &str) -> Vec<(String, String)> {
    let mut sensors: Vec<(&str, &str, Option<&str>, Option<&str>)> = vec![
        ("cpu_percent", "CPU", Some("%"), None),
        ("cpu_temperature", "CPU temperature", Some("°C"), Some("temperature")),
        ("memory_percent", "Memory", Some("%"), None),
        ("load1", "Load", None, None),
        ("fan_level", "Fan level", None, None),
        ("uptime", "Uptime", Some("s"), Some("duration")),
    ];
    let fan_rpm = sh.fan.read().unwrap_or_else(|e| e.into_inner()).pwm_present;
    if fan_rpm {
        sensors.push(("fan_rpm", "Fan speed", Some("RPM"), None));
    }
    if sh.model.features.ups {
        sensors.push(("battery_percent", "Battery", Some("%"), Some("battery")));
        sensors.push(("battery_voltage", "Battery voltage", Some("V"), Some("voltage")));
        sensors.push(("input_voltage", "Input voltage", Some("V"), Some("voltage")));
        sensors.push(("battery_runtime", "Battery runtime", Some("min"), Some("duration")));
    }
    let device = json!({
        "identifiers": [format!("casebmc_{}", node)],
        "name": host,
        "model": sh.model.name,
        "sw_version": crate::VERSION,
    });
    let mut out = Vec::new();
    for (key, name, unit, class) in sensors {
        let mut c = json!({
            "name": name,
            "unique_id": format!("casebmc_{}_{}", node, key),
            "state_topic": state,
            "value_template": format!("{{{{ value_json.{} }}}}", key),
            "availability_topic": avail,
            "device": device,
            "state_class": "measurement",
        });
        if let Some(u) = unit {
            c["unit_of_measurement"] = json!(u);
        }
        if let Some(d) = class {
            c["device_class"] = json!(d);
        }
        out.push((format!("{}/sensor/casebmc_{}/{}/config", m.discovery_prefix, node, key), c.to_string()));
    }
    let mut bins = vec![("undervoltage", "Undervoltage", "problem")];
    if sh.model.features.ups {
        bins.push(("on_battery", "On battery", "battery"));
    }
    for (key, name, class) in bins {
        let c = json!({
            "name": name,
            "unique_id": format!("casebmc_{}_{}", node, key),
            "state_topic": state,
            "value_template": format!("{{{{ 'ON' if value_json.{} else 'OFF' }}}}", key),
            "availability_topic": avail,
            "device_class": class,
            "device": device,
        });
        out.push((format!("{}/binary_sensor/casebmc_{}/{}/config", m.discovery_prefix, node, key), c.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_length() {
        let mut v = Vec::new();
        put_len(&mut v, 0);
        put_len(&mut v, 127);
        put_len(&mut v, 128);
        put_len(&mut v, 16383);
        assert_eq!(v, vec![0x00, 0x7F, 0x80, 0x01, 0xFF, 0x7F]);
    }

    #[test]
    fn packets() {
        let p = publish_packet("a/b", b"x", true);
        assert_eq!(p, vec![0x31, 6, 0, 3, b'a', b'/', b'b', b'x']);
        let c = connect_packet("id", "t", "u", Some("p"), 60);
        assert_eq!(c[0], 0x10);
        assert_eq!(&c[2..8], &[0, 4, b'M', b'Q', b'T', b'T']);
        assert_eq!(c[8], 4);
        assert_eq!(c[9], 0x02 | 0x04 | 0x20 | 0x80 | 0x40);
        assert_eq!(node_id("My-Pi.local"), "my_pi_local");
    }
}
