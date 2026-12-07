//! The `casebmc` command: the arguments, then one function per subcommand
//! in `commands` and the text they print in `text`.

mod commands;
mod text;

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
    /// Drop-ins of other packages, read before the configuration file.
    #[arg(long, global = true, default_value = config::DEFAULT_VENDOR_DIR)]
    vendor_dir: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Readings, fan, UPS and display state.
    Status,
    /// Show or change settings (kept in the state file; most apply at once).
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
    /// Secrets (API token, SMTP, MQTT and InfluxDB): list them, or set one
    /// without showing it (asked on the terminal, or read from standard input).
    Secret {
        /// http, smtp, mqtt or influxdb; none: list them.
        name: Option<String>,
        /// Remove its file instead.
        #[arg(long, requires = "name")]
        remove: bool,
    },
    /// Full-screen status page on an attached display (Pro Max screen).
    Kiosk {
        #[command(subcommand)]
        c: KioskCmd,
    },
}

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
        #[arg(long, default_value = crate::pironman5::migrate::UPSTREAM_CONFIG)]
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

fn run(cli: Cli) -> Result<(), String> {
    let paths = Paths { config: cli.config.clone(), vendor: cli.vendor_dir.clone(), ..Paths::default() };
    let socket = cli.socket.clone().unwrap_or_else(|| {
        Layers::load(&paths)
            .ok()
            .and_then(|l| l.build(crate::model::GENERIC.defaults).ok())
            .map(|c| c.api.socket)
            .unwrap_or_else(|| config::DEFAULT_SOCKET_PATH.into())
    });
    let ctx = Ctx { socket, json: cli.json, paths };
    match cli.cmd {
        Cmd::Status => commands::status(&ctx),
        Cmd::Config { c } => commands::config(&ctx, c),
        Cmd::Action { action } => commands::action(&ctx, &action),
        Cmd::Log { n, follow, level, grep, since } => commands::log(n, follow, level.as_deref(), grep.as_deref(), since.as_deref()),
        Cmd::Events { n } => commands::events(&ctx, n),
        Cmd::History { seconds, points, csv, clear } => commands::history(&ctx, seconds, points, csv, clear),
        Cmd::Oled { c } => commands::oled(&ctx, c),
        Cmd::Fan => commands::fan(&ctx),
        Cmd::RgbToggle => commands::action(&ctx, "rgb_toggle"),
        Cmd::Ups { c } => commands::ups(&ctx, c),
        Cmd::Notify { c: NotifyCmd::Test } => commands::notify_test(&ctx),
        Cmd::Model { list } => commands::model(&ctx, list),
        Cmd::Doctor => commands::doctor(&ctx, cli.socket.as_deref()),
        Cmd::Bootcfg(b) => commands::bootcfg(&ctx, b),
        Cmd::Pironman5 { c: P5Cmd::Migrate { from, write, force } } => commands::migrate(&from, write, force),
        Cmd::Pironman5 { c: P5Cmd::Purge(a) } => commands::purge(a),
        Cmd::Secret { name: None, .. } => crate::secret::list(&ctx.paths),
        Cmd::Secret { name: Some(n), remove: false } => crate::secret::set(&ctx.paths, &n),
        Cmd::Secret { name: Some(n), remove: true } => crate::secret::remove(&ctx.paths, &n),
        Cmd::Kiosk { c } => commands::kiosk(&ctx, c),
    }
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
