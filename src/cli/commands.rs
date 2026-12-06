//! One function per subcommand.

use super::text;
use super::*;
use std::path::Path;

pub(super) fn status(ctx: &Ctx) -> Result<(), String> {
    let v = ctx.call(Request::Status)?;
    ctx.print(&v, text::status_text);
    Ok(())
}

pub(super) fn config(ctx: &Ctx, c: ConfigCmd) -> Result<(), String> {
    match c {
        ConfigCmd::Get { key, origin: true } => {
            let v = ctx.call(Request::ConfigGet { key, origin: true })?;
            ctx.print(&v, text::origin_text);
        }
        ConfigCmd::Get { key, origin: false } => {
            let v = ctx.call(Request::ConfigGet { key, origin: false })?;
            if v.is_object() || v.is_array() || ctx.json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                println!("{}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()));
            }
        }
        ConfigCmd::Set { key, value } => {
            let v = ctx.call(Request::ConfigSet { key: key.clone(), value })?;
            restart_note(&v, &key);
        }
        ConfigCmd::Unset { key } => {
            let v = ctx.call(Request::ConfigUnset { key: key.clone() })?;
            restart_note(&v, &key);
        }
        ConfigCmd::Reload => {
            let v = ctx.call(Request::ConfigReload)?;
            let keys: Vec<&str> = v["restart_needed"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
            if !keys.is_empty() {
                eprintln!("reloaded; {} take effect after `sudo systemctl restart casebmcd`", keys.join(", "));
            }
        }
        ConfigCmd::Check { model } => {
            let layers = Layers::load(&ctx.paths)?;
            let id = model.unwrap_or_else(|| layers.requested_model());
            let m = if id == "auto" {
                &crate::model::GENERIC
            } else {
                crate::model::find(&id).ok_or_else(|| format!("unknown model `{}`", id))?
            };
            layers.build(m.defaults)?;
            let n = layers.dropin_names(&ctx.paths).len();
            println!("{}: valid, with {} drop-in(s) (checked with the {} defaults)", ctx.paths.config.display(), n, m.id);
        }
    }
    Ok(())
}

fn restart_note(v: &Value, key: &str) {
    if v["restart_needed"].as_bool() == Some(true) {
        eprintln!("saved; `{}` takes effect after `sudo systemctl restart casebmcd`", key);
    }
}

pub(super) fn action(ctx: &Ctx, action: &str) -> Result<(), String> {
    ctx.call(Request::Action { action: action.into() })?;
    Ok(())
}

pub(super) fn events(ctx: &Ctx, n: usize) -> Result<(), String> {
    let v = ctx.call(Request::Events { n: Some(n) })?;
    ctx.print(&v, text::events_text);
    Ok(())
}

pub(super) fn history(ctx: &Ctx, seconds: u64, points: usize, csv: bool, clear: bool) -> Result<(), String> {
    if clear {
        ctx.call(Request::HistoryClear)?;
        return Ok(());
    }
    let v = ctx.call(Request::History { seconds: Some(seconds), points: Some(points) })?;
    if ctx.json {
        ctx.print(&v, |_| String::new());
    } else {
        print!("{}", text::history_text(&v, if csv { "," } else { "  " }));
    }
    Ok(())
}

pub(super) fn oled(ctx: &Ctx, c: OledCmd) -> Result<(), String> {
    let action = match c {
        OledCmd::Show => {
            let v = ctx.call(Request::OledFrame)?;
            ctx.print(&v, |v| {
                format!(
                    "page: {} ({})\n{}",
                    v["page"].as_str().unwrap_or(""),
                    if v["awake"].as_bool() == Some(true) { "on" } else { "off" },
                    v["ascii"].as_str().unwrap_or("")
                )
            });
            return Ok(());
        }
        OledCmd::Preview { page } => {
            let v = ctx.call(Request::OledPreview { page })?;
            ctx.print(&v, |v| format!("page: {}\n{}", v["page"].as_str().unwrap_or(""), v["ascii"].as_str().unwrap_or("")));
            return Ok(());
        }
        OledCmd::Vars { filter } => {
            let v = ctx.call(Request::OledVars)?;
            let f = filter.unwrap_or_default();
            let shown: serde_json::Map<String, Value> = v
                .as_object()
                .map(|m| m.iter().filter(|(k, _)| k.contains(&f)).map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            ctx.print(&Value::Object(shown), text::vars_text);
            return Ok(());
        }
        OledCmd::Var { c } => {
            let req = match c {
                OledVarCmd::Set { name, value } => Request::OledVar { name, value: Some(value) },
                OledVarCmd::Unset { name } => Request::OledVar { name, value: None },
            };
            ctx.call(req)?;
            return Ok(());
        }
        OledCmd::Next => "oled_next",
        OledCmd::Prev => "oled_prev",
        OledCmd::Wake => "oled_wake",
        OledCmd::Off => "oled_off",
    };
    self::action(ctx, action)
}

pub(super) fn fan(ctx: &Ctx) -> Result<(), String> {
    let v = ctx.call(Request::Status)?;
    let unit = v["temperature_unit"].as_str().unwrap_or("C").to_string();
    ctx.print(&v["fan"], |f| text::fan_text(f, &unit));
    Ok(())
}

pub(super) fn ups(ctx: &Ctx, c: UpsCmd) -> Result<(), String> {
    match c {
        UpsCmd::Status => {
            let v = ctx.call(Request::Status)?;
            if v["ups"].is_null() {
                return Err("no UPS reading (no board, or not a UPS model)".into());
            }
            ctx.print(&v["ups"], |u| serde_json::to_string_pretty(u).unwrap_or_default() + "\n");
        }
        UpsCmd::Buzz { sound } => {
            ctx.call(Request::UpsBuzz { event: sound })?;
        }
        UpsCmd::Test { seconds } => {
            ctx.call(Request::UpsTest { seconds })?;
            eprintln!(
                "test running for {} s; external power is restored automatically. Follow it with `casebmc ups test-status`.",
                seconds
            );
        }
        UpsCmd::TestStatus => {
            let v = ctx.call(Request::UpsTestStatus)?;
            ctx.print(&v, |v| {
                if v.is_null() {
                    "no test has run\n".into()
                } else if let Some(r) = v["result"].as_str() {
                    format!("{}\n", r)
                } else {
                    format!("running: {} samples so far\n", v["samples"])
                }
            });
        }
    }
    Ok(())
}

pub(super) fn notify_test(ctx: &Ctx) -> Result<(), String> {
    let v = ctx.call(Request::NotifyTest)?;
    ctx.print(&v, |v| v.as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|s| format!("{}\n", s)).collect());
    Ok(())
}

pub(super) fn model(ctx: &Ctx, list: bool) -> Result<(), String> {
    if list {
        for m in crate::model::MODELS {
            println!("{:<9} {}", m.id, m.name);
        }
        return Ok(());
    }
    let layers = Layers::load(&ctx.paths).unwrap_or_else(|_| Layers::empty());
    let bus = layers.build(crate::model::GENERIC.defaults).map(|c| c.hardware.i2c_bus).unwrap_or(1);
    let p = crate::model::probe(bus);
    let (m, note) = crate::model::detect(&p);
    let v = serde_json::json!({ "configured": layers.requested_model(), "detected": m.id, "name": m.name, "note": note, "probe": p });
    ctx.print(&v, text::model_text);
    Ok(())
}

pub(super) fn doctor(ctx: &Ctx, socket: Option<&str>) -> Result<(), String> {
    let checks = crate::doctor::run(&ctx.paths, socket);
    let v = serde_json::to_value(&checks).unwrap_or_default();
    ctx.print(&v, |_| text::doctor_text(&checks));
    if checks.iter().any(|c| c.level == crate::doctor::Level::Fail) {
        return Err("some checks failed".into());
    }
    Ok(())
}

pub(super) fn bootcfg(ctx: &Ctx, b: BootArgs) -> Result<(), String> {
    let root = Path::new("/");
    let model = match b.model {
        Some(m) => crate::model::find(&m).ok_or_else(|| format!("unknown model `{}`", m))?,
        None => {
            let layers = Layers::load(&ctx.paths).unwrap_or_else(|_| Layers::empty());
            let id = layers.requested_model();
            if id == "auto" {
                let bus = layers.build(crate::model::GENERIC.defaults).map(|c| c.hardware.i2c_bus).unwrap_or(1);
                crate::model::detect(&crate::model::probe(bus)).0
            } else {
                crate::model::find(&id).ok_or_else(|| format!("unknown model `{}`", id))?
            }
        }
    };
    let file = b.file.or_else(|| crate::bootcfg::find_config(root)).ok_or("config.txt not found (use --file)")?;
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {}", file.display(), e))?;
    match b.c {
        BootCmd::Check => {
            println!("{} for {} ({}):", file.display(), model.name, model.id);
            for l in model.boot_config {
                let ok = crate::bootcfg::missing(&text, &[l]).is_empty();
                println!("  [{}] {}", if ok { "ok" } else { "missing" }, l);
            }
            for l in crate::bootcfg::upstream_lines(&text) {
                println!("  [pironman5] {}  (remove with `casebmc pironman5 purge --apply`)", l);
            }
            if !crate::bootcfg::missing(&text, model.boot_config).is_empty() {
                return Err("lines missing; run `sudo casebmc bootcfg apply`".into());
            }
        }
        BootCmd::Apply { dry_run } => {
            for o in crate::bootcfg::own_overlays(model.boot_config) {
                for n in crate::bootcfg::install_overlay(root, &file, &text, &o, dry_run)? {
                    println!("{}{}", if dry_run { "would " } else { "" }, n);
                }
            }
            match crate::bootcfg::apply(&text, model.boot_config) {
                None => println!("{}: nothing to change", file.display()),
                Some(new) if dry_run => print!("--- {} would become:\n{}", file.display(), new),
                Some(new) => {
                    let bak = crate::bootcfg::write_with_backup(root, &file, &new)?;
                    println!("updated {} (backup {}). Reboot to apply.", file.display(), bak.display());
                }
            }
        }
        BootCmd::Remove { dry_run } => {
            let new = crate::bootcfg::remove_block(&text);
            if new.trim_end() == text.trim_end() {
                println!("{}: no casebmc block", file.display());
            } else if dry_run {
                print!("--- {} would become:\n{}", file.display(), new);
            } else {
                let bak = crate::bootcfg::write_with_backup(root, &file, &new)?;
                println!("removed the casebmc block from {} (backup {})", file.display(), bak.display());
            }
        }
        BootCmd::SyncOverlays => {
            for o in crate::bootcfg::own_overlays(model.boot_config) {
                crate::bootcfg::install_overlay(root, &file, &text, &o, false)?;
            }
        }
    }
    Ok(())
}

pub(super) fn migrate(from: &Path, write: Option<PathBuf>, force: bool) -> Result<(), String> {
    use crate::pironman5::migrate;
    let text = std::fs::read_to_string(from).map_err(|e| format!("{}: {}", from.display(), e))?;
    let json: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {}", from.display(), e))?;
    let variant = std::fs::read_to_string(from.with_file_name(".variant")).ok().map(|s| s.trim().to_string());
    let m = migrate::convert(&json, variant.as_deref());
    let toml_text = migrate::render(&m, &from.display().to_string());
    for s in &m.skipped {
        eprintln!("skipped: {}", s);
    }
    for u in &m.unknown {
        eprintln!("unknown key, not imported: {}", u);
    }
    let checked = migrate::check(&toml_text);
    match write {
        None => {
            print!("{}", toml_text);
            if let Err(e) = &checked {
                eprintln!("warning: casebmcd would not accept this file: {}", e);
            }
        }
        Some(p) => {
            checked.map_err(|e| format!("not written: casebmcd would not accept the converted file: {}", e))?;
            if p.exists() && !force {
                return Err(format!("{} exists (use --force to overwrite)", p.display()));
            }
            if p.exists() {
                // Keep what is replaced (often the commented example).
                let mut bak = p.clone().into_os_string();
                bak.push(".bak");
                std::fs::copy(&p, &bak).map_err(|e| format!("cannot back up {}: {}", p.display(), e))?;
                eprintln!("previous file kept as {}", Path::new(&bak).display());
            }
            crate::util::atomic_write(&p, toml_text.as_bytes(), 0o644).map_err(|e| format!("{}: {}", p.display(), e))?;
            eprintln!("wrote {}", p.display());
        }
    }
    if let Some(pw) = &m.smtp_password {
        let dst = Path::new("/etc/casebmc/smtp-password");
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 && (force || !dst.exists()) {
            crate::util::atomic_write(dst, format!("{}\n", pw).as_bytes(), 0o640).map_err(|e| format!("{}: {}", dst.display(), e))?;
            chgrp(dst, "casebmc");
            eprintln!("SMTP password written to {} (0640, group casebmc)", dst.display());
        } else {
            eprintln!("the old config holds an SMTP password: store it in {} (0640, group casebmc), not in the TOML", dst.display());
        }
    }
    Ok(())
}

fn chgrp(path: &Path, group: &str) {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(g), Ok(p)) = (std::ffi::CString::new(group), std::ffi::CString::new(path.as_os_str().as_bytes())) else { return };
    // SAFETY: valid C strings; getgrnam returns null or static storage.
    unsafe {
        let gr = libc::getgrnam(g.as_ptr());
        if !gr.is_null() {
            libc::chown(p.as_ptr(), 0, (*gr).gr_gid);
        }
    }
}

pub(super) fn purge(a: PurgeArgs) -> Result<(), String> {
    use crate::pironman5::purge::{self, Influx};
    let mut o = purge::Options {
        apply: a.apply,
        root: a.root,
        user: a.user,
        pipower5: a.pipower5,
        influx: match a.influxdb.as_str() {
            "drop-db" => Influx::DropDb,
            "purge" => Influx::Purge,
            _ => Influx::Keep,
        },
        hdmi_edid: a.hdmi_edid,
        i2c_dev: a.i2c_dev,
        trixie_source: a.trixie_source,
        lgpio_source: a.lgpio_source,
        autologin: a.autologin,
        apt_packages: a.apt_packages,
    };
    if a.all {
        o.all();
    }
    let r = purge::run(&o)?;
    print!("{}", r.text);
    Ok(())
}

pub(super) fn log(n: usize, follow: bool, level: Option<&str>, grep: Option<&str>, since: Option<&str>) -> Result<(), String> {
    let args = log_args(n, follow, level, grep, since)?;
    let st = std::process::Command::new("journalctl").args(&args).status().map_err(|e| format!("journalctl: {}", e))?;
    if !st.success() {
        return Err("journalctl failed (reading the journal may need the adm or systemd-journal group, or sudo)".into());
    }
    Ok(())
}

/// journalctl arguments for `casebmc log`.
fn log_args(n: usize, follow: bool, level: Option<&str>, grep: Option<&str>, since: Option<&str>) -> Result<Vec<String>, String> {
    let mut a: Vec<String> =
        vec!["-u".into(), "casebmcd.service".into(), "-n".into(), n.to_string(), "--no-pager".into(), "-o".into(), "short-iso".into()];
    if follow {
        a.push("-f".into());
    }
    if let Some(l) = level {
        let p = match l.to_ascii_lowercase().as_str() {
            "error" | "err" => "err",
            "warn" | "warning" => "warning",
            "info" => "info",
            "debug" | "trace" => "debug",
            _ => return Err(format!("unknown level `{}` (error, warn, info, debug)", l)),
        };
        a.extend(["-p".into(), p.into()]);
    }
    if let Some(g) = grep {
        a.extend(["-g".into(), g.into(), "--case-sensitive=false".into()]);
    }
    if let Some(s) = since {
        a.extend(["-S".into(), s.into()]);
    }
    Ok(a)
}

pub(super) fn kiosk(ctx: &Ctx, c: KioskCmd) -> Result<(), String> {
    let listen = Layers::load(&ctx.paths)
        .ok()
        .and_then(|l| l.build(crate::model::GENERIC.defaults).ok())
        .map(|c| c.http.listen)
        .unwrap_or_else(|| "127.0.0.1:8371".into());
    let def = crate::kiosk::default_url(&listen);
    match c {
        KioskCmd::Enable { url } => {
            let p = crate::kiosk::enable(url.as_deref().unwrap_or(&def))?;
            println!("wrote {}. The status page needs `http.enable = true` and `http.status_page = true`.", p.display());
        }
        KioskCmd::Disable => match crate::kiosk::disable()? {
            Some(p) => println!("removed {}", p.display()),
            None => println!("kiosk was not enabled"),
        },
        KioskCmd::Launch { url } => crate::kiosk::launch(url.as_deref().unwrap_or(&def))?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_arguments() {
        let a = log_args(50, true, Some("WARN"), Some("fan"), Some("today")).unwrap();
        let s = a.join(" ");
        assert!(s.starts_with("-u casebmcd.service -n 50 "));
        assert!(s.contains(" -f"));
        assert!(s.contains("-p warning"));
        assert!(s.contains("-g fan --case-sensitive=false"));
        assert!(s.ends_with("-S today"));
        assert!(log_args(10, false, Some("loud"), None, None).is_err());
    }
}
