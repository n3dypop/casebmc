//! A read-only subset of the NUT network protocol (upsd), so that `upsmon`
//! and `upsc` on this or other machines can watch the UPS board.
//!
//! Supported: VER, NETVER, HELP, LIST UPS, LIST VAR, LIST CMD, LIST RW,
//! GET VAR, GET UPSDESC, GET NUMLOGINS, USERNAME, PASSWORD, LOGIN, LOGOUT.
//! Anything that changes state (SET, INSTCMD, FSD) is refused.

use crate::daemon::Shared;
use crate::ups::UpsStatus;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::Duration;

pub fn run(sh: Arc<Shared>) {
    let cfg = sh.cfg();
    if !cfg.nut.enable {
        return;
    }
    if !sh.model.features.ups {
        log::warn!("NUT server enabled, but this model has no UPS");
        return;
    }
    let listener = match TcpListener::bind(&cfg.nut.listen) {
        Ok(l) => l,
        Err(e) => {
            log::error!("NUT: cannot listen on {}: {}", cfg.nut.listen, e);
            return;
        }
    };
    log::info!("NUT server on {} (UPS `{}`)", cfg.nut.listen, cfg.nut.ups_name);
    let _ = listener.set_nonblocking(true);
    let slots = crate::sync::Slots::new(16);
    while !sh.stopping() {
        match listener.accept() {
            Ok((s, peer)) => {
                let Some(slot) = slots.take() else {
                    log::debug!("NUT client {} refused: too many clients", peer);
                    continue;
                };
                log::debug!("NUT client {}", peer);
                let sh = sh.clone();
                let _ = std::thread::Builder::new().name("nut-client".into()).spawn(move || {
                    let _slot = slot;
                    client(&sh, s)
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Blocks until a client connects or the daemon stops.
                let _ = crate::sync::poll_in(listener.as_raw_fd(), Duration::from_secs(300));
            }
            Err(e) => {
                log::warn!("NUT: {}", e);
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

fn client(sh: &Shared, s: TcpStream) {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(mut w) = s.try_clone() else { return };
    let mut r = BufReader::new(s);
    let mut line = String::new();
    // NUT commands are short; a client sending longer lines is dropped.
    while !sh.stopping() && matches!(crate::util::read_line_bounded(&mut r, &mut line, 4096), Ok(true)) {
        let cfg = sh.cfg();
        let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let (out, close) = respond(line.trim(), &cfg.nut.ups_name, sh.model.name, ups.as_ref(), cfg.ups.shutdown_percentage);
        if w.write_all(out.as_bytes()).is_err() || close {
            return;
        }
    }
}

/// Splits a NUT command line, honouring double quotes and backslash escapes.
pub fn tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut have = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    have = true;
                }
            }
            '"' => {
                quoted = !quoted;
                have = true;
            }
            c if c.is_whitespace() && !quoted => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            c => {
                cur.push(c);
                have = true;
            }
        }
    }
    if have {
        out.push(cur);
    }
    out
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// NUT variables for a reading.
pub fn variables(model_name: &str, u: &UpsStatus, low: u8) -> Vec<(&'static str, String)> {
    let mut status = vec![if u.on_battery { "OB" } else { "OL" }];
    if u.on_battery && u.percent <= low {
        status.push("LB");
    }
    if u.charging {
        status.push("CHRG");
    } else if u.on_battery {
        status.push("DISCHRG");
    }
    let mut v = vec![
        ("battery.charge", u.percent.to_string()),
        ("battery.charge.low", low.to_string()),
        ("battery.voltage", format!("{:.2}", u.battery_mv as f64 / 1000.0)),
        ("battery.current", format!("{:.2}", u.battery_ma as f64 / 1000.0)),
        ("device.mfr", "casebmc".into()),
        ("device.model", model_name.into()),
        ("device.type", "ups".into()),
        ("driver.name", "casebmc".into()),
        ("driver.version", crate::VERSION.into()),
        ("input.voltage", format!("{:.2}", u.input_mv as f64 / 1000.0)),
        ("input.current", format!("{:.2}", u.input_ma as f64 / 1000.0)),
        ("output.voltage", format!("{:.2}", u.output_mv as f64 / 1000.0)),
        ("output.current", format!("{:.2}", u.output_ma as f64 / 1000.0)),
        ("ups.mfr", "casebmc".into()),
        ("ups.model", model_name.into()),
        ("ups.status", status.join(" ")),
    ];
    if let Some(r) = u.runtime_secs {
        v.push(("battery.runtime", r.to_string()));
    }
    if let Some(f) = &u.firmware {
        v.push(("ups.firmware", f.clone()));
    }
    v.sort_by_key(|(k, _)| *k);
    v
}

/// Answers one line. Returns the text to send and whether to close.
pub fn respond(line: &str, name: &str, model_name: &str, ups: Option<&UpsStatus>, low: u8) -> (String, bool) {
    let t = tokens(line);
    let a: Vec<&str> = t.iter().map(|s| s.as_str()).collect();
    let upper: Vec<String> = a.iter().take(2).map(|s| s.to_ascii_uppercase()).collect();
    let u = |s: &str| s == name;
    let stale = "ERR DATA-STALE\n".to_string();
    let r = match (upper.first().map(|s| s.as_str()), upper.get(1).map(|s| s.as_str())) {
        (None, _) => return (String::new(), false),
        (Some("VER"), _) => format!("casebmc {} (NUT protocol subset)\n", crate::VERSION),
        (Some("NETVER"), _) => "1.3\n".into(),
        (Some("HELP"), _) => "Commands: HELP VER NETVER GET LIST USERNAME PASSWORD LOGIN LOGOUT\n".into(),
        (Some("USERNAME"), _) | (Some("PASSWORD"), _) => "OK\n".into(),
        (Some("LOGIN"), _) => {
            if a.get(1).is_some_and(|n| u(n)) {
                "OK\n".into()
            } else {
                "ERR UNKNOWN-UPS\n".into()
            }
        }
        (Some("LOGOUT"), _) => return ("OK Goodbye\n".into(), true),
        (Some("STARTTLS"), _) => "ERR FEATURE-NOT-CONFIGURED\n".into(),
        (Some("LIST"), Some("UPS")) => format!("BEGIN LIST UPS\nUPS {} \"{}\"\nEND LIST UPS\n", name, esc(model_name)),
        (Some("LIST"), Some(kind @ ("VAR" | "CMD" | "RW" | "ENUM" | "RANGE" | "CLIENT"))) => match a.get(2) {
            Some(n) if u(n) => {
                let mut s = format!("BEGIN LIST {} {}\n", kind, name);
                if kind == "VAR" {
                    let Some(st) = ups else { return (stale, false) };
                    for (k, v) in variables(model_name, st, low) {
                        s.push_str(&format!("VAR {} {} \"{}\"\n", name, k, esc(&v)));
                    }
                }
                s.push_str(&format!("END LIST {} {}\n", kind, name));
                s
            }
            _ => "ERR UNKNOWN-UPS\n".into(),
        },
        (Some("GET"), Some("VAR")) => match (a.get(2), a.get(3)) {
            (Some(n), Some(var)) if u(n) => {
                let Some(st) = ups else { return (stale, false) };
                match variables(model_name, st, low).into_iter().find(|(k, _)| k == var) {
                    Some((k, v)) => format!("VAR {} {} \"{}\"\n", name, k, esc(&v)),
                    None => "ERR VAR-NOT-SUPPORTED\n".into(),
                }
            }
            (Some(n), _) if !u(n) => "ERR UNKNOWN-UPS\n".into(),
            _ => "ERR INVALID-ARGUMENT\n".into(),
        },
        (Some("GET"), Some("UPSDESC")) => match a.get(2) {
            Some(n) if u(n) => format!("UPSDESC {} \"{}\"\n", name, esc(model_name)),
            _ => "ERR UNKNOWN-UPS\n".into(),
        },
        (Some("GET"), Some("NUMLOGINS")) => match a.get(2) {
            Some(n) if u(n) => format!("NUMLOGINS {} 0\n", name),
            _ => "ERR UNKNOWN-UPS\n".into(),
        },
        (Some("SET" | "INSTCMD" | "FSD" | "PRIMARY" | "MASTER"), _) => "ERR ACCESS-DENIED\n".into(),
        _ => "ERR UNKNOWN-COMMAND\n".into(),
    };
    (r, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer() {
        assert_eq!(tokens(r#"SET VAR ups x "a \"b\" c""#), vec!["SET", "VAR", "ups", "x", "a \"b\" c"]);
        assert_eq!(tokens("  LIST   UPS "), vec!["LIST", "UPS"]);
        assert_eq!(tokens(r#"X """#), vec!["X", ""]);
    }

    #[test]
    fn protocol() {
        let s = UpsStatus { percent: 8, on_battery: true, battery_mv: 7400, runtime_secs: Some(300), ..Default::default() };
        let (r, _) = respond("GET VAR casebmc ups.status", "casebmc", "UPS", Some(&s), 10);
        assert_eq!(r, "VAR casebmc ups.status \"OB LB DISCHRG\"\n");
        let (r, _) = respond("GET VAR casebmc battery.runtime", "casebmc", "UPS", Some(&s), 10);
        assert_eq!(r, "VAR casebmc battery.runtime \"300\"\n");
        let (r, _) = respond("LIST VAR casebmc", "casebmc", "UPS", Some(&s), 10);
        assert!(r.starts_with("BEGIN LIST VAR casebmc\n") && r.ends_with("END LIST VAR casebmc\n"));
        assert!(r.contains("VAR casebmc battery.charge \"8\""));
        assert_eq!(respond("GET VAR other ups.status", "casebmc", "UPS", Some(&s), 10).0, "ERR UNKNOWN-UPS\n");
        assert_eq!(respond("GET VAR casebmc ups.status", "casebmc", "UPS", None, 10).0, "ERR DATA-STALE\n");
        assert_eq!(respond("INSTCMD casebmc load.off", "casebmc", "UPS", Some(&s), 10).0, "ERR ACCESS-DENIED\n");
        assert!(respond("LOGOUT", "casebmc", "UPS", None, 10).1);
        let ok = UpsStatus { percent: 90, charging: true, ..Default::default() };
        assert_eq!(respond("GET VAR casebmc ups.status", "casebmc", "UPS", Some(&ok), 10).0, "VAR casebmc ups.status \"OL CHRG\"\n");
    }
}
