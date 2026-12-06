//! PiPower 5 / Pironman 5 UPS board.
//!
//! Two backends: the sysfs files of the vendor kernel driver when it is
//! loaded, or the board's I2C registers directly (no kernel module needed).
//! Power events are debounced here and the shutdown decision is made here,
//! with a threshold that is written back to the board at every start.

use crate::config::UpsConfig;
use crate::hw::i2c::I2c;
use crate::util::{read_i64, read_trim, write_sysfs};
use serde::Serialize;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const SYSFS: &str = "/sys/class/pipower5/pipower5";

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct UpsStatus {
    pub backend: &'static str,
    pub input_mv: u32,
    pub input_ma: u32,
    pub output_mv: u32,
    pub output_ma: u32,
    pub battery_mv: u32,
    /// Positive while charging, negative while discharging.
    pub battery_ma: i32,
    pub percent: u8,
    pub on_battery: bool,
    pub input_present: bool,
    pub charging: bool,
    /// Threshold the board currently holds.
    pub board_shutdown_percentage: Option<u8>,
    pub firmware: Option<String>,
    pub board_id: Option<String>,
    pub default_on: Option<bool>,
    pub internal_resistance_mohm: Option<u32>,
    pub charge_current_max_ma: Option<u32>,
    pub driver_version: Option<String>,
    /// Estimated seconds until the shutdown threshold (on battery only).
    pub runtime_secs: Option<u64>,
}

/// `freq,ms;freq,ms;...` (0 Hz is a rest). At most 32 notes of up to 30 s.
pub fn parse_sequence(s: &str) -> Option<Vec<(u32, u32)>> {
    let mut out = Vec::new();
    for note in s.split(';').map(str::trim).filter(|n| !n.is_empty()) {
        let (f, d) = note.split_once(',')?;
        let f: u32 = f.trim().parse().ok()?;
        let d: u32 = d.trim().parse().ok()?;
        if f > 20_000 || d == 0 || d > 30_000 {
            return None;
        }
        out.push((f, d));
    }
    if out.is_empty() || out.len() > 32 {
        None
    } else {
        Some(out)
    }
}

pub fn default_sequence(event: &str) -> &'static str {
    match event {
        "battery_activated" => "440,50;0,100;494,50",
        "low_battery" => "440,50;0,100;440,50",
        "power_disconnected" => "587,50;0,100;392,50",
        "power_restored" => "392,50;0,100;587,50",
        "power_insufficient" => "330,120;0,80;330,120",
        "battery_critical_shutdown" => "880,200;0,100;880,200;0,100;880,400",
        "battery_voltage_critical_shutdown" => "988,200;0,100;988,200;0,100;988,400",
        _ => "1000,100",
    }
}

pub fn sequence_for(cfg: &UpsConfig, event: &str) -> Vec<(u32, u32)> {
    cfg.buzz_sequences.get(event).and_then(|s| parse_sequence(s)).or_else(|| parse_sequence(default_sequence(event))).unwrap_or_default()
}

pub fn buzz_mask(events: &[String]) -> u8 {
    crate::config::UPS_BUZZ_EVENTS.iter().enumerate().filter(|(_, e)| events.iter().any(|x| x == *e)).fold(0u8, |m, (i, _)| m | (1 << i))
}

/// Seconds until the battery reaches `stop_percent` at the current discharge.
pub fn estimate_runtime(percent: u8, stop_percent: u8, capacity_mah: u32, discharge_ma: i32) -> Option<u64> {
    if discharge_ma >= -10 || percent <= stop_percent {
        return None;
    }
    let usable_mah = (percent - stop_percent) as f64 / 100.0 * capacity_mah as f64 * 0.9;
    Some((usable_mah / (-discharge_ma) as f64 * 3600.0) as u64)
}

#[derive(Debug, Default)]
pub struct Sim {
    vbus: bool,
    percent: f64,
    shutdown_percentage: u8,
}

/// Values that rarely change (firmware, board id, settings): read when the
/// board is opened and about once a minute, not with every reading.
#[derive(Debug, Clone, Default)]
pub struct BoardInfo {
    pub shutdown_percentage: Option<u8>,
    pub firmware: Option<String>,
    pub board_id: Option<String>,
    pub default_on: Option<bool>,
    pub internal_resistance_mohm: Option<u32>,
    pub charge_current_max_ma: Option<u32>,
    pub driver_version: Option<String>,
}

pub enum Backend {
    Sysfs(PathBuf),
    I2c { dev: I2c, bus: u32, addr: u16 },
    Sim(Sim),
}

impl Backend {
    /// Opens the board; the error says why it was not found.
    pub fn open(cfg: &UpsConfig, bus: u32, simulate: bool) -> Result<Backend, String> {
        use crate::config::UpsBackend::*;
        if simulate {
            return Ok(Backend::Sim(Sim { vbus: true, percent: 100.0, shutdown_percentage: cfg.shutdown_percentage }));
        }
        let sysfs = PathBuf::from(SYSFS);
        match cfg.backend {
            Off => Err("ups.backend is off".into()),
            Sysfs if sysfs.exists() => Ok(Backend::Sysfs(sysfs)),
            Sysfs => Err(format!("no {} (driver not loaded)", SYSFS)),
            I2c => Self::open_i2c(bus, cfg.i2c_address),
            Auto if sysfs.exists() => Ok(Backend::Sysfs(sysfs)),
            Auto => Self::open_i2c(bus, cfg.i2c_address),
        }
    }

    fn open_i2c(bus: u32, addr: u16) -> Result<Backend, String> {
        let d = I2c::open(bus, addr).map_err(|e| format!("I2C bus {} address 0x{:02x}: {}", bus, addr, e))?;
        match d.read_byte_data(12) {
            Ok(_) => Ok(Backend::I2c { dev: d, bus, addr }),
            Err(e) => Err(format!("no answer at I2C bus {} address 0x{:02x}: {}", bus, addr, e)),
        }
    }

    /// Reads the values that rarely change (see [`BoardInfo`]).
    pub fn board_info(&mut self) -> BoardInfo {
        match self {
            Backend::Sysfs(p) => BoardInfo {
                shutdown_percentage: read_i64(p.join("shutdown_percentage")).map(|v| v as u8),
                firmware: read_trim(p.join("firmware_version")).ok(),
                board_id: read_trim(p.join("board_id")).ok(),
                default_on: read_i64(p.join("default_on")).map(|v| v != 0),
                internal_resistance_mohm: read_i64(p.join("battery_internal_resistor")).map(|v| v as u32),
                charge_current_max_ma: None,
                driver_version: read_trim(p.join("driver_version")).ok(),
            },
            Backend::I2c { dev, .. } => {
                let w = |r: u8| dev.read_word_data(r);
                let b = |r: u8| dev.read_byte_data(r);
                BoardInfo {
                    shutdown_percentage: b(143).ok(),
                    firmware: match (b(128), b(129), b(130)) {
                        (Ok(a), Ok(c), Ok(d)) => Some(format!("{}.{}.{}", a, c, d)),
                        _ => None,
                    },
                    board_id: w(140).ok().map(|v| format!("0x{:04X}", v)),
                    default_on: b(139).ok().map(|v| v != 0),
                    internal_resistance_mohm: w(145).ok().map(|v| v as u32),
                    charge_current_max_ma: b(155).ok().map(|v| v as u32 * 100),
                    driver_version: None,
                }
            }
            Backend::Sim(sim) => {
                BoardInfo { shutdown_percentage: Some(sim.shutdown_percentage), firmware: Some("sim".into()), ..Default::default() }
            }
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Backend::Sysfs(_) => "sysfs",
            Backend::I2c { .. } => "i2c",
            Backend::Sim(_) => "simulated",
        }
    }

    /// One reading; the slow values come from `info` (see [`BoardInfo`]).
    pub fn read(&mut self, cfg: &UpsConfig, info: &BoardInfo) -> io::Result<UpsStatus> {
        let mut s = match self {
            Backend::Sysfs(p) => {
                let n = |a: &str| read_i64(p.join(a)).ok_or_else(|| io::Error::other(format!("cannot read {}", a)));
                let charging = n("is_charging")? != 0;
                let on_battery = n("power_source")? == 1;
                let mag = n("battery_current")?.unsigned_abs() as i32;
                UpsStatus {
                    backend: "sysfs",
                    input_mv: n("input_voltage")? as u32,
                    input_ma: n("input_current")?.max(0) as u32,
                    output_mv: n("output_voltage")? as u32,
                    output_ma: n("output_current")?.max(0) as u32,
                    battery_mv: n("battery_voltage")?.max(0) as u32,
                    battery_ma: if charging {
                        mag
                    } else if on_battery {
                        -mag
                    } else {
                        0
                    },
                    percent: n("battery_percentage")?.clamp(0, 100) as u8,
                    on_battery,
                    input_present: n("is_input_plugged_in")? != 0,
                    charging,
                    ..Default::default()
                }
            }
            Backend::I2c { dev, .. } => {
                let w = |r: u8| dev.read_word_data(r);
                let b = |r: u8| dev.read_byte_data(r);
                UpsStatus {
                    backend: "i2c",
                    input_mv: w(0)? as u32,
                    input_ma: w(2)? as u32,
                    output_mv: w(4)? as u32,
                    output_ma: w(6)? as u32,
                    battery_mv: w(8)? as u32,
                    battery_ma: w(10)? as i16 as i32,
                    percent: b(12)?.min(100),
                    on_battery: b(15)? == 1,
                    input_present: b(16)? != 0,
                    charging: b(18)? != 0,
                    ..Default::default()
                }
            }
            Backend::Sim(sim) => {
                if !sim.vbus {
                    sim.percent = (sim.percent - 0.05).max(0.0);
                } else {
                    sim.percent = (sim.percent + 0.02).min(100.0);
                }
                UpsStatus {
                    backend: "simulated",
                    input_mv: if sim.vbus { 5100 } else { 0 },
                    input_ma: if sim.vbus { 1800 } else { 0 },
                    output_mv: 5080,
                    output_ma: 1200,
                    battery_mv: 7600 + (sim.percent * 8.0) as u32,
                    battery_ma: if sim.vbus { 200 } else { -900 },
                    percent: sim.percent.round() as u8,
                    on_battery: !sim.vbus,
                    input_present: sim.vbus,
                    charging: sim.vbus && sim.percent < 100.0,
                    ..Default::default()
                }
            }
        };
        s.board_shutdown_percentage = info.shutdown_percentage;
        s.firmware = info.firmware.clone();
        s.board_id = info.board_id.clone();
        s.default_on = info.default_on;
        s.internal_resistance_mohm = info.internal_resistance_mohm;
        s.charge_current_max_ma = info.charge_current_max_ma;
        s.driver_version = info.driver_version.clone();
        s.runtime_secs =
            if s.on_battery { estimate_runtime(s.percent, cfg.shutdown_percentage, cfg.capacity_mah, s.battery_ma) } else { None };
        Ok(s)
    }

    /// Returns the pending button code (0 if none) and clears it on the board.
    pub fn take_button(&mut self) -> io::Result<u8> {
        match self {
            Backend::Sysfs(p) => {
                let v = read_i64(p.join("power_button_state")).unwrap_or(0) as u8;
                if v != 0 {
                    write_sysfs(p.join("power_button_state"), "0")?;
                }
                Ok(v)
            }
            Backend::I2c { dev, .. } => {
                let v = dev.read_byte_data(154)?;
                if v != 0 {
                    dev.write_byte_data(12, 0)?;
                }
                Ok(v)
            }
            Backend::Sim(_) => Ok(0),
        }
    }

    pub fn shutdown_request(&mut self) -> io::Result<u8> {
        match self {
            Backend::Sysfs(p) => Ok(read_i64(p.join("shutdown_request")).unwrap_or(0) as u8),
            Backend::I2c { dev, .. } => dev.read_byte_data(20),
            Backend::Sim(_) => Ok(0),
        }
    }

    pub fn set_shutdown_percentage(&mut self, pct: u8) -> io::Result<()> {
        match self {
            Backend::Sysfs(p) => write_sysfs(p.join("shutdown_percentage"), &pct.to_string()),
            Backend::I2c { dev, .. } => dev.write_byte_data(9, pct),
            Backend::Sim(sim) => {
                sim.shutdown_percentage = pct;
                Ok(())
            }
        }
    }

    pub fn set_buzzer(&mut self, volume: u8, mask: u8) -> io::Result<()> {
        match self {
            Backend::Sysfs(p) => {
                write_sysfs(p.join("buzzer_volume"), &volume.min(10).to_string())?;
                // The driver beeps on its own events; casebmc only sets which ones.
                write_sysfs(p.join("buzz_on"), &format!("0x{:02x}", mask))
            }
            Backend::I2c { dev, .. } => dev.write_byte_data(15, volume.min(10) * 10),
            Backend::Sim(_) => Ok(()),
        }
    }

    /// Whether casebmc must play event sounds itself (the driver plays its own).
    pub fn plays_events_itself(&self) -> bool {
        !matches!(self, Backend::Sysfs(_))
    }

    /// Plays a note sequence. Blocks for the length of the sequence on I2C,
    /// so callers run it on a helper thread via [`play_detached`].
    pub fn play(&mut self, seq: &[(u32, u32)]) -> io::Result<()> {
        match self {
            Backend::Sysfs(p) => {
                let s: Vec<String> = seq.iter().map(|(f, d)| format!("{},{}", f, d)).collect();
                write_sysfs(p.join("buzzer_play"), &s.join(";"))
            }
            Backend::I2c { bus, addr, .. } => play_detached(*bus, *addr, seq.to_vec()),
            Backend::Sim(_) => {
                log::info!("(simulated buzzer) {:?}", seq);
                Ok(())
            }
        }
    }

    /// Connects or disconnects the external input (power-failure test).
    pub fn set_vbus(&mut self, on: bool) -> io::Result<()> {
        match self {
            Backend::Sysfs(p) => write_sysfs(p.join("vbus_enable"), if on { "1" } else { "0" }),
            Backend::I2c { dev, .. } => {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let r = dev.write(&[0xAC, 0x01, on as u8, 0xAE]).and_then(|_| {
                        std::thread::sleep(Duration::from_millis(20));
                        let mut ack = [0u8; 1];
                        dev.read(&mut ack)?;
                        if ack[0] == 0xE0 {
                            Ok(())
                        } else {
                            Err(io::Error::other(format!("board answered 0x{:02x}", ack[0])))
                        }
                    });
                    match r {
                        Ok(()) => return Ok(()),
                        Err(e) if Instant::now() >= deadline => return Err(e),
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            }
            Backend::Sim(sim) => {
                sim.vbus = on;
                Ok(())
            }
        }
    }
}

/// One sequence plays at a time; one asked for meanwhile is dropped.
static PLAYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn play_detached(bus: u32, addr: u16, seq: Vec<(u32, u32)>) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    if PLAYING.swap(true, Ordering::SeqCst) {
        log::debug!("buzzer busy; sequence dropped");
        return Ok(());
    }
    let r = I2c::open(bus, addr).and_then(|dev| {
        std::thread::Builder::new().name("buzzer".into()).spawn(move || {
            // Total length bounded: at most 30 s of sound.
            let mut left = Duration::from_secs(30);
            for (f, d) in seq {
                let d = Duration::from_millis(d as u64).min(left);
                if d.is_zero() || dev.write_word_data(13, f.min(65534) as u16).is_err() {
                    break;
                }
                std::thread::sleep(d);
                left -= d;
            }
            let _ = dev.write_word_data(13, 0);
            PLAYING.store(false, Ordering::SeqCst);
        })
    });
    if r.is_err() {
        PLAYING.store(false, Ordering::SeqCst);
    }
    r.map(|_| ())
}

// ---------------------------------------------------------------------------
// Event detection

#[derive(Debug, Default)]
pub struct Monitor {
    input: Option<bool>,
    input_candidate: Option<(bool, u32)>,
    outage_start: Option<Instant>,
    activated_sent: bool,
    low_sent: bool,
    critical_count: u32,
    /// When `ups.critical_battery` was last raised; raised again every
    /// minute while the condition lasts, so a refused shutdown is retried.
    critical_sent: Option<Instant>,
    insufficient_since: Option<Instant>,
    insufficient_sent: bool,
    request: (u8, u32),
    request_sent: bool,
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor::default()
    }

    /// Feeds one reading (about once a second). Returns event names (`ups.*`).
    pub fn update(&mut self, s: &UpsStatus, board_request: u8, cfg: &UpsConfig, now: Instant) -> Vec<&'static str> {
        let mut out = Vec::new();
        let confirm = cfg.confirm_samples.max(1);

        // External input, debounced.
        match self.input {
            None => self.input = Some(s.input_present),
            Some(cur) if cur != s.input_present => {
                let n = match self.input_candidate {
                    Some((v, n)) if v == s.input_present => n + 1,
                    _ => 1,
                };
                self.input_candidate = Some((s.input_present, n));
                if n >= confirm {
                    self.input = Some(s.input_present);
                    self.input_candidate = None;
                    if s.input_present {
                        out.push("ups.power_restored");
                        self.outage_start = None;
                        self.activated_sent = false;
                        self.low_sent = false;
                        self.critical_count = 0;
                        self.critical_sent = None;
                    } else {
                        out.push("ups.power_disconnected");
                        self.outage_start = Some(now);
                    }
                }
            }
            _ => self.input_candidate = None,
        }
        let outage = self.input == Some(false);

        if outage && s.on_battery && !self.activated_sent {
            if let Some(t) = self.outage_start {
                if now.duration_since(t) >= Duration::from_secs(2) {
                    out.push("ups.battery_activated");
                    self.activated_sent = true;
                }
            }
        }

        // Low battery: warn once per outage, 10 points above the threshold.
        // Running on battery counts as an outage even while a weak supply
        // still shows as present.
        let draining = outage || s.on_battery;
        let warn_at = cfg.shutdown_percentage.saturating_add(10);
        if draining && s.percent <= warn_at {
            if !self.low_sent {
                out.push("ups.low_battery");
                self.low_sent = true;
            }
        } else if s.percent >= warn_at.saturating_add(5) || (!draining && s.charging) {
            // Charging again, or well above the warning level: warn again
            // when it next runs low, even without a debounced restore.
            self.low_sent = false;
        }

        // Critical: at or below the threshold while running on battery.
        if s.on_battery && s.percent <= cfg.shutdown_percentage {
            self.critical_count += 1;
            let due = self.critical_sent.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60));
            if self.critical_count >= confirm && due {
                out.push("ups.critical_battery");
                self.critical_sent = Some(now);
            }
        } else {
            self.critical_count = 0;
        }

        // Input present but the battery still discharges.
        if s.input_present && !s.charging && s.battery_ma < -cfg.insufficient_ma {
            let since = *self.insufficient_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_secs(5) && !self.insufficient_sent {
                out.push("ups.power_insufficient");
                self.insufficient_sent = true;
            }
        } else {
            self.insufficient_since = None;
            self.insufficient_sent = false;
        }

        // Shutdown request raised by the board firmware.
        if board_request == 0 {
            self.request = (0, 0);
            self.request_sent = false;
        } else {
            self.request = if self.request.0 == board_request { (board_request, self.request.1 + 1) } else { (board_request, 1) };
            if self.request.1 >= confirm && !self.request_sent && cfg.honor_board_request {
                self.request_sent = true;
                out.push(match board_request {
                    1 => "ups.board_shutdown_low_battery",
                    2 => "ups.board_shutdown_button",
                    _ => "ups.board_shutdown_low_voltage",
                });
            }
        }
        out
    }
}

/// A power-failure test: external input cut for a while, battery measured,
/// input always restored (timer, abort threshold, daemon stop).
#[derive(Debug, Clone, Serialize)]
pub struct PowerTest {
    pub seconds: u64,
    #[serde(skip)]
    pub started: Instant,
    pub start_percent: u8,
    pub samples: u32,
    pub min_battery_mv: u32,
    pub max_discharge_ma: i32,
    pub sum_discharge_ma: i64,
    pub finished: bool,
    pub result: Option<String>,
}

impl PowerTest {
    pub fn check_start(s: &UpsStatus, seconds: u64, cfg: &UpsConfig) -> Result<(), String> {
        if !(10..=600).contains(&seconds) {
            return Err("the test lasts 10-600 seconds".into());
        }
        if !s.input_present {
            return Err("external power is not connected".into());
        }
        if s.percent < 50 || s.percent < cfg.shutdown_percentage.saturating_add(30) {
            return Err(format!("battery at {}%; charge it before testing", s.percent));
        }
        Ok(())
    }

    pub fn new(s: &UpsStatus, seconds: u64) -> PowerTest {
        PowerTest {
            seconds,
            started: Instant::now(),
            start_percent: s.percent,
            samples: 0,
            min_battery_mv: s.battery_mv,
            max_discharge_ma: 0,
            sum_discharge_ma: 0,
            finished: false,
            result: None,
        }
    }

    /// Records a sample; returns true when the test must end.
    pub fn sample(&mut self, s: &UpsStatus, cfg: &UpsConfig) -> bool {
        self.samples += 1;
        self.min_battery_mv = self.min_battery_mv.min(s.battery_mv);
        let d = (-s.battery_ma).max(0);
        self.max_discharge_ma = self.max_discharge_ma.max(d);
        self.sum_discharge_ma += d as i64;
        self.started.elapsed().as_secs() >= self.seconds || s.percent <= cfg.shutdown_percentage.saturating_add(10)
    }

    /// Whether the test time is up (checked without a reading too).
    pub fn overdue(&self) -> bool {
        self.finished || self.started.elapsed().as_secs() >= self.seconds
    }

    /// Ends the test without a final reading.
    pub fn abort(&mut self, note: &str) {
        self.result = Some(format!("{} after {:.0}s", note, self.started.elapsed().as_secs_f64()));
        self.finished = true;
    }

    pub fn finish(&mut self, s: &UpsStatus, cfg: &UpsConfig, note: &str) {
        let elapsed = self.started.elapsed().as_secs_f64();
        let avg = if self.samples > 0 { self.sum_discharge_ma as f64 / self.samples as f64 } else { 0.0 };
        let used_mah = avg * elapsed / 3600.0;
        let runtime = estimate_runtime(s.percent, cfg.shutdown_percentage, cfg.capacity_mah, -(avg as i32));
        self.result = Some(format!(
            "{} after {:.0}s: battery {}% -> {}%, average discharge {:.0} mA (max {} mA), {:.1} mAh used, lowest {:.2} V, estimated runtime {}",
            note,
            elapsed,
            self.start_percent,
            s.percent,
            avg,
            self.max_discharge_ma,
            used_mah,
            self.min_battery_mv as f64 / 1000.0,
            runtime.map(|r| format!("{}h{:02}m", r / 3600, r % 3600 / 60)).unwrap_or_else(|| "n/a".into())
        ));
        self.finished = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(input: bool, pct: u8) -> UpsStatus {
        UpsStatus {
            input_present: input,
            on_battery: !input,
            percent: pct,
            battery_ma: if input { 100 } else { -800 },
            ..Default::default()
        }
    }

    #[test]
    fn sequences() {
        assert_eq!(parse_sequence("440,50;0,100;494,50"), Some(vec![(440, 50), (0, 100), (494, 50)]));
        assert_eq!(parse_sequence("440"), None);
        assert_eq!(parse_sequence(""), None);
        assert_eq!(parse_sequence("440,0"), None);
        for e in crate::config::UPS_BUZZ_EVENTS {
            assert!(parse_sequence(default_sequence(e)).is_some());
        }
    }

    #[test]
    fn mask() {
        assert_eq!(buzz_mask(&["battery_activated".into(), "power_disconnected".into()]), 0x05);
        assert_eq!(buzz_mask(&crate::config::UPS_BUZZ_EVENTS.iter().map(|s| s.to_string()).collect::<Vec<_>>()), 0x7F);
    }

    #[test]
    fn runtime() {
        assert_eq!(estimate_runtime(60, 10, 2000, -900), Some(3600));
        assert_eq!(estimate_runtime(60, 10, 2000, 500), None);
        assert_eq!(estimate_runtime(5, 10, 2000, -900), None);
    }

    #[test]
    fn debounced_outage_and_shutdown() {
        let cfg = UpsConfig::default();
        let mut m = Monitor::new();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(m.update(&st(true, 80), 0, &cfg, at(0)).is_empty());
        // A single bad reading is ignored.
        assert!(m.update(&st(false, 80), 0, &cfg, at(1)).is_empty());
        assert!(m.update(&st(true, 80), 0, &cfg, at(2)).is_empty());
        // A real outage needs 3 readings.
        assert!(m.update(&st(false, 80), 0, &cfg, at(3)).is_empty());
        assert!(m.update(&st(false, 80), 0, &cfg, at(4)).is_empty());
        assert_eq!(m.update(&st(false, 80), 0, &cfg, at(5)), vec!["ups.power_disconnected"]);
        assert_eq!(m.update(&st(false, 79), 0, &cfg, at(7)), vec!["ups.battery_activated"]);
        assert_eq!(m.update(&st(false, 20), 0, &cfg, at(8)), vec!["ups.low_battery"]);
        assert!(m.update(&st(false, 19), 0, &cfg, at(9)).is_empty(), "low battery is sent once");
        assert!(m.update(&st(false, 10), 0, &cfg, at(10)).is_empty());
        assert!(m.update(&st(false, 10), 0, &cfg, at(11)).is_empty());
        assert_eq!(m.update(&st(false, 9), 0, &cfg, at(12)), vec!["ups.critical_battery"]);
        assert!(m.update(&st(false, 9), 0, &cfg, at(13)).is_empty());
    }

    #[test]
    fn weak_supply_still_shuts_down_and_retries() {
        let cfg = UpsConfig::default();
        let mut m = Monitor::new();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // Input still shows as present, but the battery carries the Pi.
        let weak = |pct| UpsStatus { on_battery: true, ..st(true, pct) };
        assert_eq!(m.update(&weak(15), 0, &cfg, at(0)), vec!["ups.low_battery"]);
        assert!(m.update(&weak(9), 0, &cfg, at(1)).is_empty());
        assert!(m.update(&weak(9), 0, &cfg, at(2)).is_empty());
        assert_eq!(m.update(&weak(9), 0, &cfg, at(3)), vec!["ups.critical_battery"]);
        assert!(m.update(&weak(9), 0, &cfg, at(30)).is_empty());
        // Still critical a minute later (the shutdown was refused): again.
        assert_eq!(m.update(&weak(8), 0, &cfg, at(63)), vec!["ups.critical_battery"]);
    }

    #[test]
    fn low_battery_warns_again_after_recovery() {
        let cfg = UpsConfig { shutdown_percentage: 10, confirm_samples: 3, ..Default::default() };
        let mut m = Monitor::new();
        let t = Instant::now();
        // On battery with the input still shown as present (weak supply).
        let weak = |pct: u8| UpsStatus { input_present: true, on_battery: true, percent: pct, battery_ma: -800, ..Default::default() };
        assert!(m.update(&weak(25), 0, &cfg, t).is_empty());
        assert_eq!(m.update(&weak(20), 0, &cfg, t), vec!["ups.low_battery"]);
        assert!(m.update(&weak(19), 0, &cfg, t).is_empty(), "once");
        // Charging again, without a debounced power_restored event.
        let charging = UpsStatus { input_present: true, charging: true, percent: 21, battery_ma: 500, ..Default::default() };
        assert!(m.update(&charging, 0, &cfg, t).is_empty());
        assert_eq!(m.update(&weak(20), 0, &cfg, t), vec!["ups.low_battery"]);
        // Above the warning level by the hysteresis also re-arms.
        assert!(m.update(&weak(25), 0, &cfg, t).is_empty());
        assert_eq!(m.update(&weak(20), 0, &cfg, t), vec!["ups.low_battery"]);
    }

    #[test]
    fn charging_never_warns() {
        let cfg = UpsConfig::default();
        let mut m = Monitor::new();
        let t0 = Instant::now();
        for i in 0..10 {
            assert!(m.update(&st(true, 5), 0, &cfg, t0 + Duration::from_secs(i)).is_empty());
        }
    }

    #[test]
    fn board_request_confirmed() {
        let cfg = UpsConfig::default();
        let mut m = Monitor::new();
        let t0 = Instant::now();
        assert!(m.update(&st(true, 80), 2, &cfg, t0).is_empty());
        assert!(m.update(&st(true, 80), 2, &cfg, t0).is_empty());
        assert_eq!(m.update(&st(true, 80), 2, &cfg, t0), vec!["ups.board_shutdown_button"]);
        assert!(m.update(&st(true, 80), 2, &cfg, t0).is_empty());
    }

    #[test]
    fn insufficient_power() {
        let cfg = UpsConfig::default();
        let mut m = Monitor::new();
        let t0 = Instant::now();
        let s = UpsStatus { input_present: true, charging: false, battery_ma: -400, percent: 70, ..Default::default() };
        assert!(m.update(&s, 0, &cfg, t0).is_empty());
        assert_eq!(m.update(&s, 0, &cfg, t0 + Duration::from_secs(6)), vec!["ups.power_insufficient"]);
        assert!(m.update(&s, 0, &cfg, t0 + Duration::from_secs(7)).is_empty());
    }

    #[test]
    fn power_test_guards() {
        let cfg = UpsConfig::default();
        assert!(PowerTest::check_start(&st(true, 90), 60, &cfg).is_ok());
        assert!(PowerTest::check_start(&st(false, 90), 60, &cfg).is_err());
        assert!(PowerTest::check_start(&st(true, 30), 60, &cfg).is_err());
        assert!(PowerTest::check_start(&st(true, 90), 5, &cfg).is_err());
    }
}
