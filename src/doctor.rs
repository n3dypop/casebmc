//! `casebmc doctor`: checks the things casebmc depends on and says how to fix them.

use crate::config::{Layers, Paths};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

fn c(name: &str, level: Level, detail: impl Into<String>, fix: Option<&str>) -> Check {
    Check { name: name.into(), level, detail: detail.into(), fix: fix.map(String::from) }
}

fn dev_info(path: &str) -> Option<String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let m = std::fs::metadata(path).ok()?;
    // SAFETY: getgrgid returns a pointer into static storage or null.
    let group = unsafe {
        let g = libc::getgrgid(m.gid());
        if g.is_null() {
            m.gid().to_string()
        } else {
            std::ffi::CStr::from_ptr((*g).gr_name).to_string_lossy().to_string()
        }
    };
    Some(format!("group {}, mode {:o}", group, m.permissions().mode() & 0o777))
}

fn device(name: &str, path: &str, needed: bool, fix: &str) -> Check {
    match dev_info(path) {
        Some(i) => c(name, Level::Ok, format!("{} ({})", path, i), None),
        None if needed => c(name, Level::Fail, format!("{} is missing", path), Some(fix)),
        None => c(name, Level::Info, format!("{} is missing (not needed by this model)", path), None),
    }
}

/// `HandlePowerKey=` as logind will see it (drop-ins override the main file).
pub fn logind_power_key(root: &Path) -> Option<String> {
    let mut files = vec![root.join("etc/systemd/logind.conf")];
    for d in ["usr/lib/systemd/logind.conf.d", "lib/systemd/logind.conf.d", "etc/systemd/logind.conf.d", "run/systemd/logind.conf.d"] {
        if let Ok(rd) = std::fs::read_dir(root.join(d)) {
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "conf")).collect();
            v.sort();
            files.extend(v);
        }
    }
    let mut value = None;
    for f in files {
        if let Ok(t) = std::fs::read_to_string(&f) {
            for l in t.lines() {
                if let Some(v) = l.trim().strip_prefix("HandlePowerKey=") {
                    value = Some(v.trim().to_string());
                }
            }
        }
    }
    value
}

fn secret_file(name: &str, path: &str) -> Check {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) if m.permissions().mode() & 0o007 != 0 => {
            c(name, Level::Fail, format!("{} is readable by others", path), Some(&format!("sudo chmod 0640 {}", path)))
        }
        Ok(_) => c(name, Level::Ok, format!("{} ({})", path, dev_info(path).unwrap_or_default()), None),
        Err(e) => c(name, Level::Fail, format!("{}: {}", path, e), Some(&format!("create {} (mode 0640, group casebmc)", path))),
    }
}

pub fn run(paths: &Paths, socket: Option<&str>) -> Vec<Check> {
    let mut out = Vec::new();
    let root = Path::new("/");

    let board = std::fs::read_to_string("/proc/device-tree/model").map(|s| s.trim_end_matches('\0').to_string()).unwrap_or_default();
    out.push(if board.contains("Raspberry Pi 5") {
        c("board", Level::Ok, board, None)
    } else if board.is_empty() {
        c("board", Level::Warn, "not a Raspberry Pi (no /proc/device-tree/model)", None)
    } else {
        c("board", Level::Warn, format!("{} (casebmc targets the Raspberry Pi 5)", board), None)
    });

    // Configuration and model.
    let layers = match Layers::load(paths) {
        Ok(l) => {
            out.push(c("config file", Level::Ok, paths.config.display().to_string(), None));
            l
        }
        Err(e) => {
            out.push(c("config file", Level::Fail, e, Some("fix the syntax; `casebmc config check` shows the problem")));
            Layers::empty()
        }
    };
    let bus = layers.build(crate::model::GENERIC.defaults).map(|c| c.hardware.i2c_bus).unwrap_or(1);
    let probe = crate::model::probe(bus);
    let (detected, note) = crate::model::detect(&probe);
    let requested = layers.requested_model();
    let model = if requested == "auto" { detected } else { crate::model::find(&requested).unwrap_or(detected) };
    out.push(c(
        "model",
        if note.is_some() && requested == "auto" { Level::Warn } else { Level::Ok },
        format!(
            "{} ({}){}; bus shows: OLED={} UPS={} MCU 0x6A={} UPS driver={}",
            model.name,
            if requested == "auto" { "detected" } else { "configured" },
            note.map(|n| format!(" - {}", n)).unwrap_or_default(),
            probe.oled,
            probe.ups,
            probe.mcu_0x6a,
            probe.ups_driver
        ),
        if requested == "auto" { Some("set `model = \"...\"` in /etc/casebmc/casebmc.toml if the guess is wrong") } else { None },
    ));
    let dropins = layers.dropin_names(paths);
    let runtime = crate::config::leaf_keys(&layers.state);
    let mut parts = Vec::new();
    if !dropins.is_empty() {
        parts.push(format!("drop-ins: {}", dropins.join(", ")));
    }
    if !runtime.is_empty() {
        parts.push(format!("{} runtime value(s) in {}: {}", runtime.len(), paths.state.display(), runtime.join(", ")));
    }
    out.push(if parts.is_empty() {
        c("config layers", Level::Ok, "the config file only", None)
    } else {
        c(
            "config layers",
            Level::Info,
            parts.join("; "),
            (!runtime.is_empty()).then_some("runtime values override the files; `casebmc config get KEY --origin` shows where a value comes from, `casebmc config unset KEY` drops one"),
        )
    });
    let cfg = match layers.build(model.defaults) {
        Ok(cfg) => {
            out.push(c("settings", Level::Ok, "valid", None));
            cfg
        }
        Err(e) => {
            out.push(c("settings", Level::Fail, e, Some("casebmcd runs with model defaults until this is fixed")));
            crate::config::Config::default()
        }
    };

    // Daemon.
    let sock = socket.map(String::from).unwrap_or_else(|| cfg.api.socket.clone());
    match crate::ipc::call(&sock, &crate::ipc::Request::Ping, Duration::from_secs(3)) {
        Ok(r) if r.ok => out.push(c("casebmcd", Level::Ok, format!("answering on {}", sock), None)),
        Ok(r) => out.push(c("casebmcd", Level::Warn, r.error.unwrap_or_default(), None)),
        Err(e) => out.push(c("casebmcd", Level::Fail, e, Some("sudo systemctl enable --now casebmcd; journalctl -u casebmcd"))),
    }

    // pironman5 leftovers.
    let procs = crate::daemon::pironman5_processes();
    if !procs.is_empty() {
        out.push(c(
            "pironman5",
            Level::Fail,
            format!("running: {}", procs.join("; ")),
            Some("sudo systemctl disable --now pironman5; sudo casebmc pironman5 purge"),
        ));
    } else if Path::new("/opt/pironman5").exists() || Path::new("/etc/systemd/system/pironman5.service").exists() {
        out.push(c("pironman5", Level::Warn, "installed but not running", Some("sudo casebmc pironman5 purge (report), then --apply")));
    } else {
        out.push(c("pironman5", Level::Ok, "not installed", None));
    }

    // Boot configuration.
    match crate::bootcfg::find_config(root) {
        Some(p) => {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let missing = crate::bootcfg::missing(&text, model.boot_config);
            let upstream = crate::bootcfg::upstream_lines(&text);
            if !missing.is_empty() {
                out.push(c(
                    "config.txt",
                    Level::Warn,
                    format!("{}: missing {}", p.display(), missing.join(", ")),
                    Some("sudo casebmc bootcfg apply, then reboot"),
                ));
            } else {
                out.push(c("config.txt", Level::Ok, format!("{}: all lines for {} present", p.display(), model.id), None));
            }
            if !upstream.is_empty() {
                out.push(c("config.txt (pironman5)", Level::Warn, upstream.join(", "), Some("sudo casebmc pironman5 purge --apply")));
            }
        }
        None => out.push(c("config.txt", Level::Info, "not found (not Raspberry Pi OS / Ubuntu for Pi?)", None)),
    }

    // Devices.
    let f = model.features;
    out.push(device(
        "i2c",
        &format!("/dev/i2c-{}", cfg.hardware.i2c_bus),
        f.oled || f.ups || f.i2c_rgb || f.nas_mcu,
        "dtparam=i2c_arm=on in config.txt and the i2c-dev module",
    ));
    out.push(device("spi", &cfg.hardware.spi_device, f.ws2812, "dtparam=spi=on in config.txt"));
    match crate::hw::gpio::find_header_chip(&cfg.hardware.gpio_chip) {
        Ok(chip) => {
            out.push(c("gpio", Level::Ok, format!("{} ({}, {})", chip.path, chip.label, dev_info(&chip.path).unwrap_or_default()), None))
        }
        Err(e) => out.push(c("gpio", if f.gpio_fan || f.fan_led { Level::Fail } else { Level::Info }, e.to_string(), None)),
    }
    if f.pi5_button {
        match crate::hw::input::find_device(&cfg.button.device_name) {
            Some(p) => out.push(c("power key", Level::Ok, format!("{} ({})", p, dev_info(&p).unwrap_or_default()), None)),
            None => out.push(c("power key", Level::Warn, format!("no input device `{}`", cfg.button.device_name), None)),
        }
        let key = logind_power_key(root);
        if !cfg.button.grab && key.as_deref() != Some("ignore") {
            out.push(c(
                "logind power key",
                Level::Warn,
                format!("HandlePowerKey={} (a short press is also handled by logind)", key.as_deref().unwrap_or("default")),
                Some("sudo install -Dm644 /usr/share/casebmc/examples/50-casebmc-powerkey.conf /etc/systemd/logind.conf.d/; then reboot (or restart systemd-logind outside a desktop session)"),
            ));
        }
    }
    if f.pwm_fan {
        match crate::fan::PwmFan::find() {
            Some(p) => out.push(c(
                "pi 5 fan",
                Level::Ok,
                format!(
                    "{} (max state {}){}",
                    p.cooling.display(),
                    p.max_state,
                    p.rpm().map(|r| format!(", {} RPM", r)).unwrap_or_default()
                ),
                None,
            )),
            None => out.push(c("pi 5 fan", Level::Info, "no pwm-fan cooling device (no fan on the fan header?)", None)),
        }
    }
    if f.ups {
        let sysfs = Path::new(crate::ups::SYSFS).exists();
        out.push(c(
            "ups",
            if sysfs || probe.ups { Level::Ok } else { Level::Fail },
            format!("driver sysfs: {}, I2C 0x5C answers: {}", sysfs, probe.ups),
            if sysfs || probe.ups { None } else { Some("check the board seating and dtparam=i2c_arm=on") },
        ));
    }

    // Secrets and exposure.
    if cfg.http.enable {
        out.push(secret_file("api token", &cfg.http.token_file));
        if !(cfg.http.listen.starts_with("127.") || cfg.http.listen.starts_with("[::1]")) {
            out.push(c(
                "http",
                Level::Warn,
                format!("listens on {} (beyond localhost)", cfg.http.listen),
                Some("use 127.0.0.1 and a TLS reverse proxy"),
            ));
        }
    }
    if cfg.notify.email.enable && !cfg.notify.email.username.is_empty() {
        out.push(secret_file("smtp password", &cfg.notify.email.password_file));
    }
    if cfg.mqtt.enable && !cfg.mqtt.username.is_empty() {
        out.push(secret_file("mqtt password", &cfg.mqtt.password_file));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logind_dropins_win() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        std::fs::create_dir_all(r.join("etc/systemd/logind.conf.d")).unwrap();
        std::fs::write(r.join("etc/systemd/logind.conf"), "[Login]\n#HandlePowerKey=poweroff\nHandlePowerKey=poweroff\n").unwrap();
        assert_eq!(logind_power_key(r).as_deref(), Some("poweroff"));
        std::fs::write(r.join("etc/systemd/logind.conf.d/50-casebmc-powerkey.conf"), "[Login]\nHandlePowerKey=ignore\n").unwrap();
        assert_eq!(logind_power_key(r).as_deref(), Some("ignore"));
    }
}
