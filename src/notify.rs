//! Notifications by e-mail (SMTP) and webhook (JSON POST).
//!
//! Sending happens on its own thread with timeouts, so a dead mail server
//! never blocks anything else. Each event is sent at most once per
//! `min_interval_secs`; certificates are always verified.

use crate::config::NotifyConfig;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub event: String,
    pub host: String,
    pub time: u64,
    pub subject: String,
    pub body: String,
    /// Ignore rate limiting and the event filter (test messages).
    #[serde(skip)]
    pub force: bool,
}

pub fn describe(event: &str) -> &'static str {
    match event {
        "power_disconnected" => "External power was disconnected; running on battery.",
        "power_restored" => "External power is back.",
        "battery_activated" => "The battery is powering the system.",
        "low_battery" => "The battery is low.",
        "power_insufficient" => "External power is connected but cannot supply the load; the battery is discharging.",
        "battery_critical_shutdown" => "The battery reached the shutdown threshold. The system is shutting down.",
        "battery_voltage_critical_shutdown" => "The battery voltage is critically low. The system is shutting down.",
        "shutdown" => "The system is shutting down.",
        "fan_stalled" => "The fan should be spinning but reports 0 RPM.",
        "temperature_critical" => "The CPU temperature is critical.",
        "undervoltage" => "The Raspberry Pi reports undervoltage. Check the power supply.",
        "disk_full" => "A filesystem is almost full.",
        "service_down" => "A watched service is down, or its state is unknown.",
        "service_up" => "A watched service is up again.",
        "daemon_started" => "casebmcd started.",
        "test" => "This is a test message from casebmc.",
        _ => "Event.",
    }
}

/// An empty message that only wakes the sender thread (at stop).
pub fn wake() -> Message {
    Message { event: String::new(), host: String::new(), time: 0, subject: String::new(), body: String::new(), force: false }
}

pub fn build(event: &str, detail: &str) -> Message {
    let host = crate::util::hostname();
    let mut body = format!("{}\n\nHost: {}\nEvent: {}\n", describe(event), host, event);
    if !detail.is_empty() {
        body.push_str(&format!("Details: {}\n", detail));
    }
    Message {
        subject: format!("[casebmc] {}: {}", host, event.replace('_', " ")),
        event: event.into(),
        host,
        time: crate::util::unix_secs(),
        body,
        force: false,
    }
}

/// Events about the power supply: their subject carries the battery level.
pub fn is_power_event(event: &str) -> bool {
    matches!(
        event,
        "power_disconnected"
            | "power_restored"
            | "battery_activated"
            | "low_battery"
            | "power_insufficient"
            | "battery_critical_shutdown"
            | "battery_voltage_critical_shutdown"
    )
}

fn duration_text(secs: u64) -> String {
    let m = secs / 60;
    if m >= 60 {
        format!("{} h {} min", m / 60, m % 60)
    } else {
        format!("{} min", m)
    }
}

/// The readings that go with a notification: time, temperature, fan and,
/// with a UPS, the battery.
pub fn readings(
    snap: &crate::sensors::Snapshot,
    fan: &crate::fan::FanStatus,
    ups: Option<&crate::ups::UpsStatus>,
    unit: crate::config::TempUnit,
    shutdown_percentage: u8,
) -> String {
    let t = |c: f64| match unit {
        crate::config::TempUnit::C => format!("{:.1} °C", c),
        crate::config::TempUnit::F => format!("{:.1} °F", crate::util::c_to_f(c)),
    };
    use std::fmt::Write as _;
    let mut s = format!("\nTime: {}\n", crate::util::local_datetime(crate::util::unix_secs()));
    if let Some(c) = snap.cpu_temperature {
        let _ = writeln!(s, "CPU temperature: {}", t(c));
    }
    let _ = writeln!(s, "Fan: {}{}", fan.level_name, fan.rpm.map(|r| format!(", {} RPM", r)).unwrap_or_default());
    if let Some(u) = ups {
        let state = if u.charging {
            "charging"
        } else if u.on_battery {
            "discharging"
        } else {
            "idle"
        };
        let _ = writeln!(
            s,
            "Battery: {}%, {:.2} V, {:.2} A ({})",
            u.percent,
            u.battery_mv as f64 / 1000.0,
            u.battery_ma as f64 / 1000.0,
            state
        );
        let input = if u.input_present { format!("connected, {:.2} V", u.input_mv as f64 / 1000.0) } else { "disconnected".into() };
        let _ = writeln!(s, "External power: {}", input);
        let _ = writeln!(s, "Shutdown at: {}%", shutdown_percentage);
        if let Some(r) = u.runtime_secs {
            let _ = writeln!(s, "Estimated runtime: {}", duration_text(r));
        }
    }
    s
}

/// Decides whether an event goes out now.
#[derive(Default)]
pub struct Limiter {
    last: HashMap<String, Instant>,
}

impl Limiter {
    /// Whether `m` may go out now. Call [`Limiter::sent`] once it went out,
    /// so that a failed delivery does not hold back the next try.
    pub fn allow(&self, cfg: &NotifyConfig, m: &Message, now: Instant) -> bool {
        if m.force {
            return true;
        }
        if !cfg.events.iter().any(|e| e == &m.event) {
            return false;
        }
        let min = Duration::from_secs(cfg.min_interval_secs);
        // Shutdown notices always go out: there is no later chance.
        let critical = m.event == "shutdown" || m.event.ends_with("_shutdown");
        match self.last.get(&m.event) {
            Some(t) => critical || now.duration_since(*t) >= min,
            None => true,
        }
    }

    pub fn sent(&mut self, m: &Message, now: Instant) {
        self.last.insert(m.event.clone(), now);
    }
}

#[cfg(feature = "notify")]
pub fn send_email(cfg: &crate::config::EmailConfig, m: &Message) -> Result<(), String> {
    use crate::config::SmtpSecurity;
    use lettre::message::header::ContentType;
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{SmtpTransport, Transport};

    let from = if cfg.from.is_empty() { cfg.username.clone() } else { cfg.from.clone() };
    let mut b = lettre::Message::builder()
        .from(from.parse().map_err(|e| format!("bad from address `{}`: {}", from, e))?)
        .subject(m.subject.clone())
        .header(ContentType::TEXT_PLAIN);
    for to in &cfg.to {
        b = b.to(to.parse().map_err(|e| format!("bad address `{}`: {}", to, e))?);
    }
    let email = b.body(m.body.clone()).map_err(|e| e.to_string())?;
    let timeout = Some(Duration::from_secs(cfg.timeout_secs));
    let mut t = match cfg.security {
        SmtpSecurity::Ssl => SmtpTransport::relay(&cfg.server).map_err(|e| e.to_string())?,
        SmtpSecurity::Starttls => SmtpTransport::starttls_relay(&cfg.server).map_err(|e| e.to_string())?,
        SmtpSecurity::None => SmtpTransport::builder_dangerous(&cfg.server),
    }
    .port(cfg.port)
    .timeout(timeout);
    if !cfg.username.is_empty() {
        let pw = crate::util::find_secret("smtp-password", Some(std::path::Path::new(&cfg.password_file)))
            .ok_or("no SMTP password (set notify.email.password_file or the smtp-password credential)")?;
        t = t.credentials(Credentials::new(cfg.username.clone(), pw));
    }
    t.build().send(&email).map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(not(feature = "notify"))]
pub fn send_email(_: &crate::config::EmailConfig, _: &Message) -> Result<(), String> {
    Err("built without the `notify` feature".into())
}

pub fn send_webhook(cfg: &crate::config::WebhookConfig, m: &Message) -> Result<(), String> {
    let body = serde_json::to_string(m).map_err(|e| e.to_string())?;
    crate::outbound::http_post(&cfg.url, &cfg.headers, "application/json", body.as_bytes(), cfg.timeout_secs)
}

/// Sends through every enabled channel; returns one line per channel.
pub fn deliver(cfg: &NotifyConfig, m: &Message) -> Vec<String> {
    let mut out = Vec::new();
    if cfg.email.enable {
        match send_email(&cfg.email, m) {
            Ok(()) => out.push("email: sent".into()),
            Err(e) => out.push(format!("email: {}", e)),
        }
    }
    if cfg.webhook.enable {
        match send_webhook(&cfg.webhook, m) {
            Ok(()) => out.push("webhook: sent".into()),
            Err(e) => out.push(format!("webhook: {}", e)),
        }
    }
    if out.is_empty() {
        out.push("no notification channel is enabled".into());
    }
    out
}

pub type Sender = SyncSender<(Message, Option<std::sync::mpsc::Sender<Vec<String>>>)>;

/// The sender thread body.
pub fn run(
    rx: &Receiver<(Message, Option<std::sync::mpsc::Sender<Vec<String>>>)>,
    config: impl Fn() -> NotifyConfig,
    stop: &std::sync::atomic::AtomicBool,
) {
    let mut limiter = Limiter::default();
    loop {
        // Messages wake it; at stop an empty one does (queued ones go first).
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok((m, _)) if m.event.is_empty() => {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
            }
            Ok((m, reply)) => {
                let cfg = config();
                if !limiter.allow(&cfg, &m, Instant::now()) {
                    log::debug!("notification `{}` suppressed", m.event);
                    if let Some(r) = reply {
                        let _ = r.send(vec!["suppressed".into()]);
                    }
                    continue;
                }
                let res = deliver(&cfg, &m);
                if res.iter().any(|r| r.ends_with("sent")) {
                    limiter.sent(&m, Instant::now());
                }
                for r in &res {
                    if r.ends_with("sent") {
                        log::info!("notification `{}`: {}", m.event, r);
                    } else {
                        log::warn!("notification `{}`: {}", m.event, r);
                    }
                }
                if let Some(r) = reply {
                    let _ = r.send(res);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit() {
        let cfg = NotifyConfig { events: vec!["low_battery".into(), "battery_critical_shutdown".into()], ..Default::default() };
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let m = build("low_battery", "");
        assert!(l.allow(&cfg, &m, t0));
        assert!(l.allow(&cfg, &m, t0 + Duration::from_secs(10)), "nothing was sent yet");
        l.sent(&m, t0);
        assert!(!l.allow(&cfg, &m, t0 + Duration::from_secs(10)));
        assert!(l.allow(&cfg, &m, t0 + Duration::from_secs(601)));
        assert!(!l.allow(&cfg, &build("fan_stalled", ""), t0), "not in the list");
        let c = build("battery_critical_shutdown", "");
        l.sent(&c, t0);
        assert!(l.allow(&cfg, &c, t0));
        let cfg = NotifyConfig { events: vec!["shutdown".into()], ..cfg };
        let s = build("shutdown", "");
        l.sent(&s, t0);
        assert!(l.allow(&cfg, &s, t0), "a shutdown notice always goes out");
        let mut t = build("test", "");
        t.force = true;
        assert!(l.allow(&cfg, &t, t0));
    }

    #[test]
    fn message_text() {
        let m = build("low_battery", "12%");
        assert!(m.subject.contains("low battery"));
        assert!(m.body.contains("12%"));
    }

    #[test]
    fn readings_text() {
        let snap = crate::sensors::Snapshot { cpu_temperature: Some(48.25), ..Default::default() };
        let fan = crate::fan::FanStatus { level_name: "low", rpm: Some(703), ..Default::default() };
        let ups = crate::ups::UpsStatus {
            percent: 42,
            battery_mv: 7400,
            battery_ma: -850,
            on_battery: true,
            runtime_secs: Some(5400),
            ..Default::default()
        };
        let r = readings(&snap, &fan, Some(&ups), crate::config::TempUnit::C, 10);
        assert!(r.contains("CPU temperature: 48.2 °C") || r.contains("CPU temperature: 48.3 °C"), "{}", r);
        assert!(r.contains("Fan: low, 703 RPM"));
        assert!(r.contains("Battery: 42%, 7.40 V, -0.85 A (discharging)"));
        assert!(r.contains("External power: disconnected"));
        assert!(r.contains("Shutdown at: 10%"));
        assert!(r.contains("Estimated runtime: 1 h 30 min"));
        let none = readings(&snap, &fan, None, crate::config::TempUnit::F, 10);
        assert!(!none.contains("Battery"));
        assert!(none.contains("°F"));
        assert!(is_power_event("low_battery") && !is_power_event("fan_stalled"));
    }
}
