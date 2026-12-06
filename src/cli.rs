//! The `casebmc` command.

use crate::config::{self, Layers, Paths};
use crate::ipc::{self, Request};
use clap::{Args, Parser, Subcommand};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "casebmc", version, about = "Manage a Raspberry Pi 5 case the way a BMC does: fans, OLED, LEDs, power button, UPS.")]
pub struct Cli {
    /// Control socket of casebmcd.
    #[arg(long, global = true)]
    socket: Option<String>,
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Configuration file.
    #[arg(long, global = true, default_value = config::DEFAULT_CONFIG_PATH)]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Readings, fan, UPS and display state.
    Status,
    /// Show or change settings (changes apply at once and are kept in the state file).
    Config {
        #[command(subcommand)]
        c: ConfigCmd,
    },
    /// Run an action (oled_next, rgb_toggle, shutdown, ...).
    Action { action: String },
    /// casebmcd's log, from the journal.
    Log {
        /// Number of lines.
        #[arg(short, default_value_t = 100)]
        n: usize,
        /// Keep printing new lines.
        #[arg(short, long)]
        follow: bool,
        /// Lowest level shown: error, warn, info or debug.
        #[arg(short, long)]
        level: Option<String>,
        /// Only lines matching this pattern (case-insensitive).
        #[arg(short, long)]
        grep: Option<String>,
        /// Start time: "1 hour ago", "today", "2026-12-05 10:00".
        #[arg(long)]
        since: Option<String>,
    },
    /// Recent events.
    Events {
        #[arg(short, default_value_t = 20)]
        n: usize,
    },
    /// Recent history kept in memory.
    History {
        #[arg(long, default_value_t = 3600)]
        seconds: u64,
        #[arg(long, default_value_t = 60)]
        points: usize,
        /// CSV output.
        #[arg(long)]
        csv: bool,
        /// Forget the history.
        #[arg(long)]
        clear: bool,
    },
    /// Front panel display.
    Oled {
        #[command(subcommand)]
        c: OledCmd,
    },
    /// Fan state.
    Fan,
    /// Turn the RGB LEDs on or off until the next restart.
    RgbToggle,
    /// UPS board (PiPower 5 / Pironman 5 UPS).
    Ups {
        #[command(subcommand)]
        c: UpsCmd,
    },
    /// Notifications.
    Notify {
        #[command(subcommand)]
        c: NotifyCmd,
    },
    /// Supported models, and the one detected here.
    Model {
        #[arg(long)]
        list: bool,
    },
    /// Check devices, configuration and leftovers, with fixes.
    Doctor,
    /// The lines the model needs in config.txt.
    Bootcfg(BootArgs),
    /// Move from SunFounder pironman5: import settings, remove its traces.
    Pironman5 {
        #[command(subcommand)]
        c: P5Cmd,
    },
    /// Full-screen status page on an attached display (Pro Max screen).
    Kiosk {
        #[command(subcommand)]
        c: KioskCmd,
    },
    /// Docker Compose stacks (the casebmc-server package): runs casebmc-stack.
    #[command(disable_help_flag = true)]
    Stack {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// Where casebmc-server installs `casebmc-stack`.
const STACK_TOOL: &str = "/usr/sbin/casebmc-stack";

#[derive(Subcommand)]
enum ConfigCmd {
    /// Effective settings, or one key (`fan.up`).
    Get {
        key: Option<String>,
        /// Also show which files set the key (lowest first; the last wins).
        #[arg(long, requires = "key")]
        origin: bool,
    },
    /// Set a value: `casebmc config set rgb.style rainbow`.
    Set { key: String, value: String },
    /// Remove a runtime value (back to the file / model default).
    Unset { key: String },
    /// Re-read the files (same as SIGHUP).
    Reload,
    /// Validate a configuration file without the daemon.
    Check {
        #[arg(long)]
        model: Option<String>,
    },
}

#[derive(Subcommand)]
enum OledCmd {
    /// Print what the display shows.
    Show,
    Next,
    Prev,
    Wake,
    Off,
    /// Draw any page now, built-in or from [oled.custom], shown or not.
    Preview {
        page: String,
    },
    /// List the variables for custom page templates, with their values.
    Vars {
        /// Only names containing this.
        filter: Option<String>,
    },
    /// Set or clear a `user.NAME` variable (kept until the daemon restarts).
    Var {
        #[command(subcommand)]
        c: OledVarCmd,
    },
}

#[derive(Subcommand)]
enum OledVarCmd {
    Set { name: String, value: String },
    Unset { name: String },
}

#[derive(Subcommand)]
enum UpsCmd {
    Status,
    /// Play an event sound or a sequence `freq,ms;freq,ms`.
    Buzz {
        sound: String,
    },
    /// Power-failure test: disconnect the input for SECONDS (10-600) and measure.
    Test {
        seconds: u64,
    },
    /// Result of the last test.
    TestStatus,
}

#[derive(Subcommand)]
enum NotifyCmd {
    /// Send a test message through every enabled channel.
    Test,
}

#[derive(Args)]
struct BootArgs {
    #[command(subcommand)]
    c: BootCmd,
    /// Model (default: configured or detected).
    #[arg(long, global = true)]
    model: Option<String>,
    /// config.txt path (default: /boot/firmware/config.txt or /boot/config.txt).
    #[arg(long, global = true)]
    file: Option<PathBuf>,
}

#[derive(Subcommand)]
enum BootCmd {
    /// Show what is missing (no changes).
    Check,
    /// Add the missing lines (with a backup) and install casebmc overlays.
    Apply {
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove the casebmc block.
    Remove {
        #[arg(long)]
        dry_run: bool,
    },
    /// Copy casebmc overlays to the boot partition again (kernel hook).
    SyncOverlays,
}

#[derive(Subcommand)]
enum P5Cmd {
    /// Convert /opt/pironman5/config.json to casebmc settings.
    Migrate {
        #[arg(long, default_value = crate::migrate::UPSTREAM_CONFIG)]
        from: PathBuf,
        /// Write the settings to this file instead of printing them.
        #[arg(long)]
        write: Option<PathBuf>,
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Find (and with --apply remove) what the pironman5 installer left behind.
    Purge(PurgeArgs),
}

#[derive(Args)]
struct PurgeArgs {
    /// Make the changes (default: report only).
    #[arg(long)]
    apply: bool,
    /// Also remove the PiPower 5 / UPS driver (DKMS, udev, overlay, settings).
    #[arg(long)]
    pipower5: bool,
    /// InfluxDB: keep, drop-db (pironman5 databases only) or purge (package and data).
    #[arg(long, default_value = "keep", value_parser = ["keep", "drop-db", "purge"])]
    influxdb: String,
    /// Also remove pi-hdmi-edid (Pro Max screen).
    #[arg(long)]
    hdmi_edid: bool,
    /// Remove every i2c-dev line (default: only duplicates).
    #[arg(long)]
    i2c_dev: bool,
    /// Remove the Debian trixie apt source the installer added.
    #[arg(long)]
    trixie_source: bool,
    /// Remove lgpio built from source in /usr/local.
    #[arg(long)]
    lgpio_source: bool,
    /// Restore the GDM3/LightDM files the installer changed for autologin.
    #[arg(long)]
    autologin: bool,
    /// Also purge the apt packages the installer added (from apt history), when nothing else needs them.
    #[arg(long)]
    apt_packages: bool,
    /// Everything above except --i2c-dev, which casebmc needs (InfluxDB: purge).
    #[arg(long)]
    all: bool,
    /// The user who ran the installer (default: SUDO_USER).
    #[arg(long)]
    user: Option<String>,
    /// Test mode: work under this directory and run no commands.
    #[arg(long)]
    root: Option<PathBuf>,
}

#[derive(Subcommand)]
enum KioskCmd {
    /// Start the status page full-screen at desktop login.
    Enable {
        #[arg(long)]
        url: Option<String>,
    },
    Disable,
    /// Open the status page full-screen now.
    Launch {
        #[arg(long)]
        url: Option<String>,
    },
}

struct Ctx {
    socket: String,
    json: bool,
    paths: Paths,
}

impl Ctx {
    fn call(&self, req: Request) -> Result<Value, String> {
        let timeout = match req {
            Request::NotifyTest => Duration::from_secs(120),
            _ => Duration::from_secs(15),
        };
        let r = ipc::call(&self.socket, &req, timeout)?;
        if r.ok {
            Ok(r.data.unwrap_or(Value::Null))
        } else {
            Err(r.error.unwrap_or_else(|| "failed".into()))
        }
    }

    fn print(&self, v: &Value, text: impl FnOnce(&Value) -> String) {
        if self.json {
            println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
        } else {
            print!("{}", text(v));
        }
    }
}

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

fn fan_text(v: &Value, unit: &str) -> String {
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

fn status_text(v: &Value) -> String {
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

fn run(cli: Cli) -> Result<(), String> {
    if let Cmd::Stack { args } = &cli.cmd {
        use std::os::unix::process::CommandExt;
        if !std::path::Path::new(STACK_TOOL).exists() {
            return Err(format!("{} is missing: install the casebmc-server package", STACK_TOOL));
        }
        let err = std::process::Command::new(STACK_TOOL).args(args).exec();
        return Err(format!("{}: {}", STACK_TOOL, err));
    }
    let paths = Paths { config: cli.config.clone(), ..Paths::default() };
    let socket = cli.socket.clone().unwrap_or_else(|| {
        Layers::load(&paths)
            .ok()
            .and_then(|l| l.build(crate::model::GENERIC.defaults).ok())
            .map(|c| c.api.socket)
            .unwrap_or_else(|| config::DEFAULT_SOCKET_PATH.into())
    });
    let ctx = Ctx { socket, json: cli.json, paths };
    match cli.cmd {
        Cmd::Status => {
            let v = ctx.call(Request::Status)?;
            ctx.print(&v, status_text);
        }
        Cmd::Config { c } => match c {
            ConfigCmd::Get { key, origin: true } => {
                let v = ctx.call(Request::ConfigGet { key, origin: true })?;
                ctx.print(&v, |v| {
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
                });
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
                if v["restart_needed"].as_bool() == Some(true) {
                    eprintln!("saved; `{}` takes effect after `sudo systemctl restart casebmcd`", key);
                }
            }
            ConfigCmd::Unset { key } => {
                ctx.call(Request::ConfigUnset { key })?;
            }
            ConfigCmd::Reload => {
                ctx.call(Request::ConfigReload)?;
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
        },
        Cmd::Action { action } => {
            ctx.call(Request::Action { action })?;
        }
        Cmd::Events { n } => {
            let v = ctx.call(Request::Events { n: Some(n) })?;
            ctx.print(&v, |v| {
                let mut o = String::new();
                for e in v.as_array().into_iter().flatten() {
                    let t = crate::util::local_datetime(e["time"].as_u64().unwrap_or(0));
                    o += &format!("{}  {:<28} {}\n", t, e["name"].as_str().unwrap_or(""), e["detail"].as_str().unwrap_or(""));
                }
                if o.is_empty() {
                    o = "no events\n".into();
                }
                o
            });
        }
        Cmd::History { seconds, points, csv, clear } => {
            if clear {
                ctx.call(Request::HistoryClear)?;
                return Ok(());
            }
            let v = ctx.call(Request::History { seconds: Some(seconds), points: Some(points) })?;
            if ctx.json {
                ctx.print(&v, |_| String::new());
            } else {
                let sep = if csv { "," } else { "  " };
                println!(
                    "{}",
                    [
                        "time",
                        "cpu_percent",
                        "cpu_temperature",
                        "memory_percent",
                        "net_rx_bps",
                        "net_tx_bps",
                        "fan_level",
                        "fan_rpm",
                        "battery_percent"
                    ]
                    .join(sep)
                );
                for s in v.as_array().into_iter().flatten() {
                    let cell = |k: &str| match &s[k] {
                        Value::Null => String::new(),
                        Value::Number(n) => {
                            n.as_f64().map(|x| if x.fract() == 0.0 { format!("{}", x) } else { format!("{:.1}", x) }).unwrap_or_default()
                        }
                        x => x.to_string(),
                    };
                    let row: Vec<String> = [
                        "t",
                        "cpu_percent",
                        "cpu_temperature",
                        "memory_percent",
                        "net_rx_bps",
                        "net_tx_bps",
                        "fan_level",
                        "fan_rpm",
                        "battery_percent",
                    ]
                    .iter()
                    .map(|k| cell(k))
                    .collect();
                    println!("{}", row.join(sep));
                }
            }
        }
        Cmd::Oled { c } => {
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
                    ctx.print(&v, |v| {
                        format!(
                            "page: {}
{}",
                            v["page"].as_str().unwrap_or(""),
                            v["ascii"].as_str().unwrap_or("")
                        )
                    });
                    return Ok(());
                }
                OledCmd::Vars { filter } => {
                    let v = ctx.call(Request::OledVars)?;
                    let f = filter.unwrap_or_default();
                    let shown: serde_json::Map<String, serde_json::Value> = v
                        .as_object()
                        .map(|m| m.iter().filter(|(k, _)| k.contains(&f)).map(|(k, v)| (k.clone(), v.clone())).collect())
                        .unwrap_or_default();
                    let shown = serde_json::Value::Object(shown);
                    ctx.print(&shown, |v| {
                        let m = v.as_object().cloned().unwrap_or_default();
                        let w = m.keys().map(|k| k.len()).max().unwrap_or(0);
                        m.iter()
                            .map(|(k, v)| {
                                format!(
                                    "{:w$}  {}
",
                                    k,
                                    v.as_str().unwrap_or(""),
                                    w = w
                                )
                            })
                            .collect()
                    });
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
            ctx.call(Request::Action { action: action.into() })?;
        }
        Cmd::Fan => {
            let v = ctx.call(Request::Status)?;
            let unit = v["temperature_unit"].as_str().unwrap_or("C").to_string();
            ctx.print(&v["fan"], |f| fan_text(f, &unit));
        }
        Cmd::RgbToggle => {
            ctx.call(Request::Action { action: "rgb_toggle".into() })?;
        }
        Cmd::Ups { c } => match c {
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
        },
        Cmd::Notify { c: NotifyCmd::Test } => {
            let v = ctx.call(Request::NotifyTest)?;
            ctx.print(&v, |v| v.as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|s| format!("{}\n", s)).collect());
        }
        Cmd::Model { list } => {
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
            let v =
                serde_json::json!({ "configured": layers.requested_model(), "detected": m.id, "name": m.name, "note": note, "probe": p });
            ctx.print(&v, |v| {
                format!(
                    "configured: {}\ndetected:   {} ({}){}\n",
                    v["configured"].as_str().unwrap_or(""),
                    v["detected"].as_str().unwrap_or(""),
                    v["name"].as_str().unwrap_or(""),
                    v["note"].as_str().map(|n| format!("\nnote:       {}", n)).unwrap_or_default()
                )
            });
        }
        Cmd::Doctor => {
            let checks = crate::doctor::run(&ctx.paths, cli.socket.as_deref());
            let v = serde_json::to_value(&checks).unwrap_or_default();
            ctx.print(&v, |_| {
                let mut o = String::new();
                for c in &checks {
                    let tag = match c.level {
                        crate::doctor::Level::Ok => "ok  ",
                        crate::doctor::Level::Info => "info",
                        crate::doctor::Level::Warn => "WARN",
                        crate::doctor::Level::Fail => "FAIL",
                    };
                    o += &format!("[{}] {:<22} {}\n", tag, c.name, c.detail);
                    if let Some(f) = &c.fix {
                        o += &format!("       fix: {}\n", f);
                    }
                }
                o
            });
            if checks.iter().any(|c| c.level == crate::doctor::Level::Fail) {
                return Err("some checks failed".into());
            }
        }
        Cmd::Bootcfg(b) => bootcfg(&ctx, b)?,
        Cmd::Pironman5 { c } => match c {
            P5Cmd::Migrate { from, write, force } => {
                let text = std::fs::read_to_string(&from).map_err(|e| format!("{}: {}", from.display(), e))?;
                let json: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {}", from.display(), e))?;
                let variant = std::fs::read_to_string(from.with_file_name(".variant")).ok().map(|s| s.trim().to_string());
                let m = crate::migrate::convert(&json, variant.as_deref());
                let toml_text = crate::migrate::render(&m, &from.display().to_string());
                for s in &m.skipped {
                    eprintln!("skipped: {}", s);
                }
                for u in &m.unknown {
                    eprintln!("unknown key, not imported: {}", u);
                }
                match write {
                    None => print!("{}", toml_text),
                    Some(p) => {
                        if p.exists() && !force {
                            return Err(format!("{} exists (use --force to overwrite)", p.display()));
                        }
                        if p.exists() {
                            // Keep what is replaced (often the commented example).
                            let mut bak = p.clone().into_os_string();
                            bak.push(".bak");
                            std::fs::copy(&p, &bak).map_err(|e| format!("cannot back up {}: {}", p.display(), e))?;
                            eprintln!("previous file kept as {}", std::path::Path::new(&bak).display());
                        }
                        crate::util::atomic_write(&p, toml_text.as_bytes(), 0o644).map_err(|e| format!("{}: {}", p.display(), e))?;
                        eprintln!("wrote {}", p.display());
                    }
                }
                if let Some(pw) = &m.smtp_password {
                    let dst = std::path::Path::new("/etc/casebmc/smtp-password");
                    // SAFETY: geteuid has no preconditions.
                    if unsafe { libc::geteuid() } == 0 && (force || !dst.exists()) {
                        crate::util::atomic_write(dst, format!("{}\n", pw).as_bytes(), 0o640)
                            .map_err(|e| format!("{}: {}", dst.display(), e))?;
                        chgrp(dst, "casebmc");
                        eprintln!("SMTP password written to {} (0640, group casebmc)", dst.display());
                    } else {
                        eprintln!(
                            "the old config holds an SMTP password: store it in {} (0640, group casebmc), not in the TOML",
                            dst.display()
                        );
                    }
                }
            }
            P5Cmd::Purge(a) => {
                let mut o = crate::purge::Options {
                    apply: a.apply,
                    root: a.root,
                    user: a.user,
                    pipower5: a.pipower5,
                    influx: match a.influxdb.as_str() {
                        "drop-db" => crate::purge::Influx::DropDb,
                        "purge" => crate::purge::Influx::Purge,
                        _ => crate::purge::Influx::Keep,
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
                let r = crate::purge::run(&o)?;
                print!("{}", r.text);
            }
        },
        Cmd::Log { n, follow, level, grep, since } => {
            let args = log_args(n, follow, level.as_deref(), grep.as_deref(), since.as_deref())?;
            let st = std::process::Command::new("journalctl").args(&args).status().map_err(|e| format!("journalctl: {}", e))?;
            if !st.success() {
                return Err("journalctl failed (reading the journal may need the adm or systemd-journal group, or sudo)".into());
            }
        }
        Cmd::Kiosk { c } => {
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
        }
        Cmd::Stack { .. } => unreachable!("run before the socket is needed"),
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

fn chgrp(path: &std::path::Path, group: &str) {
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

fn bootcfg(ctx: &Ctx, b: BootArgs) -> Result<(), String> {
    let root = std::path::Path::new("/");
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

pub fn main() -> i32 {
    crate::logger::init(log::LevelFilter::Warn);
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("casebmc: {}", e);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_arguments_pass_through() {
        let c = Cli::try_parse_from(["casebmc", "stack", "logs", "dns", "-f", "--help"]).unwrap();
        assert!(matches!(c.cmd, Cmd::Stack { ref args } if args == &["logs", "dns", "-f", "--help"]));
    }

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
