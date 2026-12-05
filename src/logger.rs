//! Logging to stderr. Under systemd each line carries a `<N>` syslog priority
//! prefix, so journald records the level and nothing is written to disk by
//! casebmc itself.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::io::Write;

struct Logger {
    journal: bool,
}

static LOGGER: std::sync::OnceLock<Logger> = std::sync::OnceLock::new();

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= log::max_level()
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let target = r.target().strip_prefix("casebmc::").unwrap_or(r.target());
        let mut err = std::io::stderr().lock();
        if self.journal {
            let prio = match r.level() {
                Level::Error => 3,
                Level::Warn => 4,
                Level::Info => 6,
                Level::Debug | Level::Trace => 7,
            };
            let _ = writeln!(err, "<{}>{}: {}", prio, target, r.args());
        } else {
            let _ = writeln!(err, "{:5} {}: {}", r.level(), target, r.args());
        }
    }

    fn flush(&self) {}
}

/// Installs the logger. Later calls only change the level.
pub fn init(level: LevelFilter) {
    let logger = LOGGER
        .get_or_init(|| Logger { journal: std::env::var_os("JOURNAL_STREAM").is_some() || std::env::var_os("INVOCATION_ID").is_some() });
    let _ = log::set_logger(logger);
    log::set_max_level(level);
}

pub fn parse_level(s: &str) -> Option<LevelFilter> {
    match s.trim().to_ascii_lowercase().as_str() {
        "off" => Some(LevelFilter::Off),
        "error" | "critical" => Some(LevelFilter::Error),
        "warn" | "warning" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        "trace" => Some(LevelFilter::Trace),
        _ => None,
    }
}

pub fn set_level(s: &str) -> bool {
    match parse_level(s) {
        Some(l) => {
            log::set_max_level(l);
            true
        }
        None => false,
    }
}
