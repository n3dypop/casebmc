//! Thermal control. Runs on its own thread and touches nothing but the
//! temperature sensors, the fan outputs and the Pi 5 fan's cooling device,
//! so a stuck display or network call can never stop it. Every failure path
//! ends with the fans on.

use crate::config::{FanConfig, FanMode, LedMode, PwmControl, TempSource};
use crate::hw::gpio::Line;
use crate::util::{read_i64, read_trim, write_sysfs};
use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const LEVEL_NAMES: [&str; 5] = ["off", "low", "medium", "high", "full"];
pub const MAX_LEVEL: u8 = 4;

/// Moves at most one level per call, with hysteresis: up to level k when
/// `temp >= up[k-1]`, down from level k when `temp < down[k-1]`.
pub fn next_level(current: u8, temp: f64, up: &[f64], down: &[f64]) -> u8 {
    let cur = current.min(MAX_LEVEL);
    if cur < MAX_LEVEL && temp >= up[cur as usize] {
        cur + 1
    } else if cur > 0 && temp < down[cur as usize - 1] {
        cur - 1
    } else {
        cur
    }
}

pub fn gpio_on(level: u8, mode: FanMode) -> bool {
    level >= mode as u8
}

pub fn led_on(mode: LedMode, fan_on: bool) -> bool {
    match mode {
        LedMode::Follow => fan_on,
        LedMode::On => true,
        LedMode::Off => false,
    }
}

/// Maps a cooling device state (0..=max) onto the five levels.
pub fn state_to_level(state: u32, max: u32) -> u8 {
    if max == 0 {
        return 0;
    }
    ((state.min(max) as f64 / max as f64) * MAX_LEVEL as f64).round() as u8
}

pub fn level_to_state(level: u8, max: u32) -> u32 {
    ((level.min(MAX_LEVEL) as f64 / MAX_LEVEL as f64) * max as f64).round() as u32
}

/// The Raspberry Pi 5 kernel's trip points, used when the thermal zone
/// cannot be read.
pub const PI5_UP: [f64; 4] = [50.0, 60.0, 67.5, 75.0];
pub const PI5_DOWN: [f64; 4] = [45.0, 55.0, 62.5, 70.0];

/// Four thresholds up and four down (°C).
pub type Curve = ([f64; 4], [f64; 4]);

/// Thresholds from the kernel's trips `(type, temperature °C, hysteresis °C)`:
/// the four lowest `active` trips. None when there are fewer than four.
pub fn curve_from_trips(trips: &[(String, f64, f64)]) -> Option<Curve> {
    let mut active: Vec<(f64, f64)> = trips.iter().filter(|(t, _, _)| t == "active").map(|(_, c, h)| (*c, *h)).collect();
    if active.len() < 4 {
        return None;
    }
    active.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some((std::array::from_fn(|i| active[i].0), std::array::from_fn(|i| active[i].0 - active[i].1.max(0.0))))
}

/// The configured thresholds, when both lists have four values.
fn config_curve(cfg: &FanConfig) -> Option<Curve> {
    Some((cfg.up.as_slice().try_into().ok()?, cfg.down.as_slice().try_into().ok()?))
}

/// The trips of thermal_zone0 (the CPU zone the Pi 5 fan is bound to).
fn kernel_curve() -> Option<Curve> {
    let zone = PathBuf::from("/sys/class/thermal/thermal_zone0");
    let mut trips = Vec::new();
    for i in 0..16 {
        let Ok(kind) = read_trim(zone.join(format!("trip_point_{}_type", i))) else { break };
        let temp = read_i64(zone.join(format!("trip_point_{}_temp", i))).unwrap_or(0) as f64 / 1000.0;
        let hyst = read_i64(zone.join(format!("trip_point_{}_hyst", i))).unwrap_or(0) as f64 / 1000.0;
        trips.push((kind, temp, hyst));
    }
    curve_from_trips(&trips)
}

/// The level the kernel's step_wise governor holds the fan at: the number of
/// trips crossed, counting a trip crossed earlier until the temperature falls
/// below it by its hysteresis.
pub fn kernel_level(prev: u8, temp: f64, up: &[f64], down: &[f64]) -> u8 {
    (0..up.len().min(MAX_LEVEL as usize)).filter(|&i| temp >= up[i] || (prev as usize > i && temp >= down[i])).count() as u8
}

/// How casebmc adds to the kernel's choice when it cannot take the fan from
/// it. `k` is the fan's level now, `want` the level casebmc asks for,
/// `kmodel` the level the kernel itself would hold and `held` whether the
/// current level was set by casebmc. Returns the level to set (equal to `k`
/// for no change) and whether casebmc now holds it. Never goes below the
/// kernel's own level.
pub fn overlay(k: u8, want: u8, kmodel: u8, held: bool) -> (u8, bool) {
    if held {
        // Our raise is in force (the kernel has not written since): follow
        // `want` down, but no lower than where the kernel would be.
        let l = want.max(kmodel);
        (l, l > kmodel)
    } else if want > k {
        (want, true)
    } else {
        (k, false)
    }
}

/// The Pi 5 fan connector, seen through the kernel's pwm-fan cooling device.
#[derive(Debug, Clone)]
pub struct PwmFan {
    pub cooling: PathBuf,
    pub hwmon: Option<PathBuf>,
    pub max_state: u32,
}

impl PwmFan {
    pub fn find() -> Option<PwmFan> {
        let dir = fs::read_dir("/sys/class/thermal").ok()?;
        let mut cooling = None;
        for e in dir.flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with("cooling_device")
                && read_trim(p.join("type")).map(|t| t == "pwm-fan").unwrap_or(false)
            {
                cooling = Some(p);
                break;
            }
        }
        let cooling = cooling?;
        let max_state = read_i64(cooling.join("max_state")).unwrap_or(4).max(1) as u32;
        Some(PwmFan { hwmon: find_fan_hwmon(), cooling, max_state })
    }

    pub fn state(&self) -> Option<u32> {
        read_i64(self.cooling.join("cur_state")).map(|v| v.max(0) as u32)
    }

    pub fn set_state(&self, s: u32) -> std::io::Result<()> {
        write_sysfs(self.cooling.join("cur_state"), &s.min(self.max_state).to_string())
    }

    pub fn rpm(&self) -> Option<u32> {
        self.hwmon.as_ref().and_then(|h| read_i64(h.join("fan1_input"))).map(|v| v.max(0) as u32)
    }
}

fn find_fan_hwmon() -> Option<PathBuf> {
    // Pi 5: /sys/devices/platform/cooling_fan/hwmon/hwmonN
    if let Ok(d) = fs::read_dir("/sys/devices/platform/cooling_fan/hwmon") {
        if let Some(e) = d.flatten().next() {
            return Some(e.path());
        }
    }
    let d = fs::read_dir("/sys/class/hwmon").ok()?;
    for e in d.flatten() {
        if read_trim(e.path().join("name")).map(|n| n == "pwmfan").unwrap_or(false) {
            return Some(e.path());
        }
    }
    None
}

/// Switches the kernel thermal zone between its governor and user space
/// (needed when casebmc drives the Pi 5 fan itself).
fn set_zone_policy(policy: &str) -> std::io::Result<()> {
    write_sysfs("/sys/class/thermal/thermal_zone0/policy", policy)
}

fn zone_policy() -> Option<String> {
    read_trim("/sys/class/thermal/thermal_zone0/policy").ok()
}

fn user_space_governor() -> bool {
    read_trim("/sys/class/thermal/thermal_zone0/available_policies")
        .map(|p| p.split_whitespace().any(|x| x == "user_space"))
        .unwrap_or(false)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FanStatus {
    pub level: u8,
    pub level_name: &'static str,
    /// `kernel`, `casebmc` or `failsafe`.
    pub controller: &'static str,
    /// The floor for the Pi 5 fan (`fan.pwm_min_level`).
    pub min_level: u8,
    /// The thresholds in use (°C) and where they come from (`kernel`, `default` or `config`).
    pub up: [f64; 4],
    pub down: [f64; 4],
    pub curve: &'static str,
    pub temperature: Option<f64>,
    pub pwm_present: bool,
    pub pwm_state: Option<u32>,
    pub pwm_max_state: Option<u32>,
    pub rpm: Option<u32>,
    pub gpio_fan_on: Option<bool>,
    pub led_on: Option<bool>,
    pub failsafe: bool,
    pub stalled: bool,
}

/// Alerts the thermal loop raises (turned into events by the daemon).
#[derive(Debug, Clone, PartialEq)]
pub enum Alert {
    Stalled { level: u8 },
    Critical { temp: f64 },
    SensorLost,
}

/// How long to wait before asking again for a GPIO line that could not be
/// had (another program holds it, or the chip went away).
const LINE_RETRY: Duration = Duration::from_secs(30);

/// A GPIO line that could not be requested: retried every [`LINE_RETRY`],
/// logged as an error once per wanted setting.
struct LineFailure<K> {
    failed: Option<(K, Instant)>,
}

impl<K: PartialEq + Copy> LineFailure<K> {
    fn due(&self, key: K) -> bool {
        !matches!(self.failed, Some((k, t)) if k == key && t.elapsed() < LINE_RETRY)
    }

    /// Records a failure; true when it is new (not a retry of the same).
    fn record(&mut self, key: K) -> bool {
        let new = !matches!(self.failed, Some((k, _)) if k == key);
        self.failed = Some((key, Instant::now()));
        new
    }

    /// Clears the record; true when there was one.
    fn clear(&mut self) -> bool {
        self.failed.take().is_some()
    }
}

pub struct Controller {
    chip: Option<String>,
    /// The case fan line: pin, active low, the line and the value last set.
    fan_line: Option<(i32, bool, Line, Option<bool>)>,
    fan_failure: LineFailure<(i32, bool)>,
    /// The fan LED line: pin, the line and the value last set.
    led_line: Option<(i32, Line, Option<bool>)>,
    led_failure: LineFailure<i32>,
    pwm: Option<PwmFan>,
    own_policy: bool,
    /// The zone's governor before casebmc took the fan.
    prev_policy: Option<String>,
    /// The kernel has no user_space governor: casebmc can only raise the fan.
    no_user_space: bool,
    /// The kernel's thresholds and whether they were read from the zone.
    kcurve: Curve,
    kcurve_read: bool,
    level: u8,
    /// casebmc's curve, kept apart from the level actually set.
    curve_level: u8,
    /// The level the kernel would hold the Pi 5 fan at.
    kernel_level: u8,
    /// The Pi 5 fan's level was set by casebmc above the kernel's.
    held: bool,
    read_failures: u32,
    stall_since: Option<Instant>,
    stall_reported: bool,
    critical_reported: bool,
    pub status: FanStatus,
    simulate: bool,
    /// When the GPIO chip and the PWM fan were last looked for.
    last_search: Instant,
}

impl Controller {
    pub fn new(chip: Option<String>, simulate: bool) -> Controller {
        let read = if simulate { None } else { kernel_curve() };
        Controller {
            chip,
            fan_line: None,
            fan_failure: LineFailure { failed: None },
            led_line: None,
            led_failure: LineFailure { failed: None },
            pwm: if simulate { None } else { PwmFan::find() },
            own_policy: false,
            prev_policy: None,
            no_user_space: false,
            kcurve_read: read.is_some(),
            kcurve: read.unwrap_or((PI5_UP, PI5_DOWN)),
            level: MAX_LEVEL, // start at full until the first reading
            curve_level: MAX_LEVEL,
            kernel_level: 0,
            held: false,
            read_failures: 0,
            stall_since: None,
            stall_reported: false,
            critical_reported: false,
            status: FanStatus::default(),
            simulate,
            last_search: Instant::now(),
        }
    }

    /// Whether a GPIO chip is in use.
    pub fn has_chip(&self) -> bool {
        self.chip.is_some()
    }

    /// Looks again, once a minute, for devices that were missing at start
    /// (`find_chip` for the GPIO chip when one is wanted).
    pub fn rediscover(&mut self, find_chip: Option<&dyn Fn() -> Option<String>>) {
        if self.simulate || self.last_search.elapsed() < Duration::from_secs(60) {
            return;
        }
        if self.chip.is_none() || self.pwm.is_none() {
            self.last_search = Instant::now();
        }
        if self.chip.is_none() {
            if let Some(chip) = find_chip.and_then(|f| f()) {
                log::info!("GPIO chip {} found", chip);
                self.chip = Some(chip);
            }
        }
        if self.pwm.is_none() {
            self.pwm = PwmFan::find();
            if self.pwm.is_some() {
                log::info!("Pi 5 PWM fan found");
            }
        }
    }

    fn ensure_lines(&mut self, cfg: &FanConfig, has_gpio_fan: bool, has_led: bool) {
        let Some(chip) = self.chip.clone() else { return };
        let want_fan = if has_gpio_fan && cfg.gpio_pin >= 0 { Some((cfg.gpio_pin, cfg.gpio_active_low)) } else { None };
        if self.fan_line.as_ref().map(|(p, al, _, _)| (*p, *al)) != want_fan {
            self.fan_line = None;
            match want_fan {
                Some(key @ (pin, active_low)) if self.fan_failure.due(key) => {
                    // Requested with the fan on: if anything below fails, it stays on.
                    match Line::output(&chip, pin as u32, true, active_low, "casebmc-fan") {
                        Ok(l) => {
                            let again = if self.fan_failure.clear() { " (available again)" } else { "" };
                            log::info!("case fan: GPIO{}{}{}", pin, if active_low { " (active low)" } else { "" }, again);
                            self.fan_line = Some((pin, active_low, l, Some(true)));
                        }
                        Err(e) if self.fan_failure.record(key) => {
                            log::error!("cannot drive fan GPIO{}: {}; trying again every {} s", pin, e, LINE_RETRY.as_secs())
                        }
                        Err(e) => log::debug!("fan GPIO{}: {}", pin, e),
                    }
                }
                Some(_) => {}
                None => {
                    self.fan_failure.clear();
                }
            }
        }
        let want_led = if has_led && cfg.led_pin >= 0 { Some(cfg.led_pin) } else { None };
        if self.led_line.as_ref().map(|(p, _, _)| *p) != want_led {
            self.led_line = None;
            match want_led {
                Some(pin) if self.led_failure.due(pin) => match Line::output(&chip, pin as u32, true, false, "casebmc-fan-led") {
                    Ok(l) => {
                        if self.led_failure.clear() {
                            log::info!("fan LED: GPIO{} available again", pin);
                        }
                        self.led_line = Some((pin, l, Some(true)));
                    }
                    Err(e) if self.led_failure.record(pin) => {
                        log::error!("cannot drive fan LED GPIO{}: {}; trying again every {} s", pin, e, LINE_RETRY.as_secs())
                    }
                    Err(e) => log::debug!("fan LED GPIO{}: {}", pin, e),
                },
                Some(_) => {}
                None => {
                    self.led_failure.clear();
                }
            }
        }
    }

    fn read_temp(&self, src: TempSource, sim: Option<f64>) -> Option<f64> {
        if self.simulate {
            return sim;
        }
        let cpu = crate::sensors::cpu_temperature();
        match src {
            TempSource::Cpu => cpu,
            TempSource::Nvme => crate::sensors::nvme_temperature().or(cpu),
            TempSource::Max => match (cpu, crate::sensors::nvme_temperature()) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            },
        }
    }

    /// One control step (call every second).
    pub fn tick(&mut self, cfg: &FanConfig, has_gpio_fan: bool, has_led: bool, critical_temp: f64, sim_temp: Option<f64>) -> Vec<Alert> {
        let mut alerts = Vec::new();
        self.ensure_lines(cfg, has_gpio_fan, has_led);
        let temp = self.read_temp(cfg.temperature_source, sim_temp);
        let mut failsafe = false;
        let mut controller = "casebmc";

        if cfg.pwm_control == PwmControl::Casebmc && self.pwm.is_some() && !self.own_policy && !self.no_user_space {
            if user_space_governor() {
                let prev = zone_policy();
                match set_zone_policy("user_space") {
                    Ok(()) => {
                        self.own_policy = true;
                        self.prev_policy = prev;
                        self.held = false;
                    }
                    Err(e) => {
                        log::warn!("cannot take the Pi 5 fan from the kernel ({}); raising it above the kernel's level instead", e);
                        self.no_user_space = true;
                    }
                }
            } else {
                log::info!("the kernel has no user_space thermal governor: casebmc raises the Pi 5 fan above the kernel's level but cannot lower it");
                self.no_user_space = true;
            }
        } else if cfg.pwm_control == PwmControl::Kernel && self.own_policy {
            self.release_policy();
        }

        let floor = cfg.pwm_min_level.min(MAX_LEVEL);
        // The cooling device's state, read once per pass and kept up to
        // date with what is written below.
        let mut pwm_state = self.pwm.as_ref().and_then(|p| p.state());
        match temp {
            Some(t) => {
                self.read_failures = 0;
                let (up, down) = self.curve(cfg);
                let next = next_level(self.curve_level, t, &up, &down);
                self.curve_level = next;
                // The kernel's zone reads the CPU, whatever `temperature_source` is.
                let cpu =
                    if self.simulate || cfg.temperature_source == TempSource::Cpu { Some(t) } else { crate::sensors::cpu_temperature() };
                self.kernel_level = kernel_level(self.kernel_level, cpu.unwrap_or(t), &self.kcurve.0, &self.kcurve.1);
                let own = self.curve_level.max(floor);
                let want = if cfg.pwm_control == PwmControl::Casebmc { own } else { floor };
                let kernel_state = if self.own_policy { None } else { self.pwm.as_ref().zip(pwm_state) };
                match kernel_state {
                    Some((pwm, s)) => {
                        // The kernel governor drives the PWM fan; casebmc may only add to it.
                        let k = state_to_level(s, pwm.max_state);
                        if self.held && level_to_state(self.level, pwm.max_state) != s {
                            self.held = false; // the kernel has written since
                        }
                        let (l, held) = overlay(k, want, self.kernel_level, self.held);
                        if l != k {
                            match pwm.set_state(level_to_state(l, pwm.max_state)) {
                                Ok(()) => pwm_state = Some(level_to_state(l, pwm.max_state)),
                                Err(e) => log::warn!("cannot set the Pi 5 fan: {}", e),
                            }
                        }
                        self.held = held;
                        self.level = l;
                        controller = if held { "casebmc" } else { "kernel" };
                    }
                    None => self.level = own,
                }
                if t >= critical_temp {
                    if !self.critical_reported {
                        alerts.push(Alert::Critical { temp: t });
                        self.critical_reported = true;
                    }
                } else if t < critical_temp - 5.0 {
                    self.critical_reported = false;
                }
            }
            None => {
                self.read_failures += 1;
                if self.read_failures == 3 {
                    log::error!("temperature unreadable; fans to full");
                    alerts.push(Alert::SensorLost);
                }
                if self.read_failures >= 3 {
                    self.level = MAX_LEVEL;
                    failsafe = true;
                }
            }
        }

        if let Some(pwm) = &self.pwm {
            if self.own_policy || failsafe {
                // Written only when it differs, so the kernel's view stays as set.
                let target = level_to_state(self.level, pwm.max_state);
                if pwm_state != Some(target) {
                    match pwm.set_state(target) {
                        Ok(()) => pwm_state = Some(target),
                        Err(e) => log::warn!("cannot set the Pi 5 fan: {}", e),
                    }
                }
                self.held = failsafe && !self.own_policy;
            }
        }

        // The case fans follow casebmc's own curve (`temperature_source`)
        // as well as the Pi 5 fan's level, which in kernel mode only
        // follows the CPU.
        let fan_on = gpio_on(self.level.max(self.curve_level), cfg.gpio_mode) || failsafe;
        let mut gpio_state = None;
        if let Some((pin, _, line, last)) = &mut self.fan_line {
            gpio_state = set_line(*pin, "fan", line, last, fan_on);
        } else if self.simulate && has_gpio_fan {
            gpio_state = Some(fan_on);
        }
        let led = led_on(cfg.led, fan_on);
        let mut led_state = None;
        if let Some((pin, line, last)) = &mut self.led_line {
            led_state = set_line(*pin, "fan LED", line, last, led);
        }

        let (pwm_max, rpm) = match &self.pwm {
            Some(p) => (Some(p.max_state), p.rpm()),
            None => (None, None),
        };
        // Stall: the fan should spin but reports 0 RPM.
        let mut stalled = false;
        if cfg.stall_seconds > 0 && pwm_state.unwrap_or(0) > 0 && rpm == Some(0) {
            let since = *self.stall_since.get_or_insert_with(Instant::now);
            if since.elapsed().as_secs() >= cfg.stall_seconds {
                stalled = true;
                if !self.stall_reported {
                    alerts.push(Alert::Stalled { level: self.level });
                    self.stall_reported = true;
                }
            }
        } else {
            self.stall_since = None;
            self.stall_reported = false;
        }

        let (up, down) = self.curve(cfg);
        self.status = FanStatus {
            level: self.level,
            level_name: LEVEL_NAMES[self.level as usize],
            controller: if failsafe { "failsafe" } else { controller },
            min_level: floor,
            up,
            down,
            curve: if config_curve(cfg).is_some() {
                "config"
            } else if self.kcurve_read {
                "kernel"
            } else {
                "default"
            },
            temperature: temp,
            pwm_present: self.pwm.is_some(),
            pwm_state,
            pwm_max_state: pwm_max,
            rpm,
            gpio_fan_on: gpio_state,
            led_on: led_state,
            failsafe,
            stalled,
        };
        alerts
    }

    /// Fans on (stop, error or panic path).
    pub fn failsafe(&mut self) {
        if let Some((_, _, l, last)) = &mut self.fan_line {
            *last = l.set(true).ok().map(|()| true);
        }
        if let Some((_, l, last)) = &mut self.led_line {
            *last = l.set(true).ok().map(|()| true);
        }
        if self.own_policy {
            if let Some(p) = &self.pwm {
                let _ = p.set_state(p.max_state);
            }
            self.release_policy();
        }
        // A raise above the kernel's level is left in place: the kernel
        // lowers it at its next change.
    }

    /// Gives the Pi 5 fan back to the kernel's governor.
    fn release_policy(&mut self) {
        let p = self.prev_policy.take().filter(|p| p != "user_space").unwrap_or_else(|| "step_wise".into());
        let _ = set_zone_policy(&p);
        self.own_policy = false;
    }

    /// casebmc's thresholds: the configured ones, else the kernel's.
    fn curve(&self, cfg: &FanConfig) -> Curve {
        config_curve(cfg).unwrap_or(self.kcurve)
    }
}

/// Sets a GPIO line when `on` differs from the value `last` set; returns
/// the line's value, or None after an error (set again next time).
fn set_line(pin: i32, what: &str, line: &Line, last: &mut Option<bool>, on: bool) -> Option<bool> {
    if *last != Some(on) {
        *last = match line.set(on) {
            Ok(()) => Some(on),
            Err(e) => {
                log::warn!("{} GPIO{}: {}", what, pin, e);
                None
            }
        };
    }
    *last
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.failsafe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: [f64; 4] = [50.0, 60.0, 67.5, 75.0];
    const DOWN: [f64; 4] = [45.0, 55.0, 62.5, 70.0];

    #[test]
    fn hysteresis() {
        let mut l = 0;
        l = next_level(l, 49.9, &UP, &DOWN);
        assert_eq!(l, 0);
        l = next_level(l, 50.0, &UP, &DOWN);
        assert_eq!(l, 1);
        // Between down[0] and up[1]: stays.
        l = next_level(l, 47.0, &UP, &DOWN);
        assert_eq!(l, 1);
        l = next_level(l, 44.9, &UP, &DOWN);
        assert_eq!(l, 0);
    }

    #[test]
    fn one_step_per_tick() {
        let mut l = 0;
        for expect in 1..=4 {
            l = next_level(l, 90.0, &UP, &DOWN);
            assert_eq!(l, expect);
        }
        assert_eq!(next_level(l, 90.0, &UP, &DOWN), 4);
        assert_eq!(next_level(4, 20.0, &UP, &DOWN), 3);
    }

    #[test]
    fn modes() {
        assert!(gpio_on(0, FanMode::AlwaysOn));
        assert!(!gpio_on(0, FanMode::Performance));
        assert!(gpio_on(1, FanMode::Performance));
        assert!(!gpio_on(3, FanMode::Quiet));
        assert!(gpio_on(4, FanMode::Quiet));
        assert!(led_on(LedMode::Follow, true) && !led_on(LedMode::Follow, false) && led_on(LedMode::On, false));
    }

    #[test]
    fn state_mapping() {
        assert_eq!(state_to_level(0, 4), 0);
        assert_eq!(state_to_level(4, 4), 4);
        assert_eq!(state_to_level(2, 4), 2);
        assert_eq!(state_to_level(1, 2), 2);
        assert_eq!(level_to_state(4, 4), 4);
        assert_eq!(level_to_state(2, 10), 5);
    }

    #[test]
    fn failsafe_on_lost_sensor() {
        let mut c = Controller::new(None, true);
        let cfg = FanConfig { gpio_mode: FanMode::Quiet, ..Default::default() };
        c.tick(&cfg, true, false, 85.0, Some(30.0));
        // Starts at full and walks down while cool.
        for _ in 0..5 {
            c.tick(&cfg, true, false, 85.0, Some(30.0));
        }
        assert_eq!(c.status.gpio_fan_on, Some(false));
        let mut alerts = Vec::new();
        for _ in 0..3 {
            alerts.extend(c.tick(&cfg, true, false, 85.0, None));
        }
        assert!(alerts.contains(&Alert::SensorLost));
        assert!(c.status.failsafe);
        assert_eq!(c.status.gpio_fan_on, Some(true));
    }

    #[test]
    fn kernel_trips() {
        let t = |k: &str, c: f64, h: f64| (k.to_string(), c, h);
        let trips =
            vec![t("critical", 110.0, 0.0), t("active", 60.0, 5.0), t("active", 50.0, 5.0), t("active", 67.5, 5.0), t("active", 75.0, 5.0)];
        let (up, down) = curve_from_trips(&trips).unwrap();
        assert_eq!(up, UP);
        assert_eq!(down, DOWN);
        assert!(curve_from_trips(&trips[..3]).is_none());
    }

    #[test]
    fn kernel_model() {
        assert_eq!(kernel_level(0, 36.0, &UP, &DOWN), 0);
        assert_eq!(kernel_level(0, 61.0, &UP, &DOWN), 2);
        // Falling: a crossed trip holds until below its hysteresis.
        assert_eq!(kernel_level(2, 56.0, &UP, &DOWN), 2);
        assert_eq!(kernel_level(2, 54.0, &UP, &DOWN), 1);
        assert_eq!(kernel_level(1, 44.0, &UP, &DOWN), 0);
    }

    #[test]
    fn overlay_never_below_kernel() {
        // Nothing asked: the kernel's choice stands.
        assert_eq!(overlay(2, 0, 2, false), (2, false));
        // Floor above the kernel: raise and hold.
        assert_eq!(overlay(0, 1, 0, false), (1, true));
        assert_eq!(overlay(1, 1, 0, true), (1, true));
        // The kernel wants more than the floor: the kernel's level.
        assert_eq!(overlay(3, 1, 3, false), (3, false));
        // Floor removed while held: back to where the kernel would be.
        assert_eq!(overlay(1, 0, 0, true), (0, false));
        assert_eq!(overlay(3, 0, 2, true), (2, false));
    }

    #[test]
    fn floor_without_pwm_fan() {
        let mut c = Controller::new(None, true);
        let cfg = FanConfig { gpio_mode: FanMode::Performance, pwm_min_level: 1, ..Default::default() };
        for _ in 0..6 {
            c.tick(&cfg, true, false, 85.0, Some(30.0));
        }
        assert_eq!(c.status.level, 1);
        assert_eq!(c.status.gpio_fan_on, Some(true));
        assert_eq!(c.status.curve, "default");
        assert_eq!(c.status.up, UP);
    }

    #[test]
    fn critical_alert_once() {
        let mut c = Controller::new(None, true);
        let cfg = FanConfig::default();
        let a = c.tick(&cfg, false, false, 85.0, Some(90.0));
        assert_eq!(a, vec![Alert::Critical { temp: 90.0 }]);
        assert!(c.tick(&cfg, false, false, 85.0, Some(90.0)).is_empty());
        c.tick(&cfg, false, false, 85.0, Some(70.0));
        assert_eq!(c.tick(&cfg, false, false, 85.0, Some(86.0)).len(), 1);
    }
}
