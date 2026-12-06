//! casebmcd: shared state, the worker threads and the control handlers.
//!
//! Every hardware function runs on its own thread, so a stuck I2C bus or a
//! slow mail server never delays the fan loop. Threads that panic are
//! restarted; the fan thread turns the fans on whenever it stops.

use crate::button::{Gesture, Machine, Timing};
use crate::config::{self, Config, Layers, Paths};
use crate::events::{Action, Event, EventLog};
use crate::fan::{self, FanStatus};
use crate::history::{History, Sample};
use crate::hw::gpio::{self, Bias, Edge, Line};
use crate::hw::input::{self, InputDevice};
use crate::ipc::{Request, Response};
use crate::model::{self, Model};
use crate::notify;
use crate::oled::custom::{self, Images};
use crate::oled::{pages, Frame, Ssd1306, Ui, UiCmd};
use crate::rgb::{self, I2cRgb, Rgb, Ws2812};
use crate::sensors::{Collector, Snapshot};
use crate::services::{self, Services};
use crate::ups::{self, Backend, Monitor, PowerTest, UpsStatus};
use crate::util::{sleep_unless, unix_secs};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub struct Options {
    pub paths: Paths,
    /// Run without hardware: simulated temperature and UPS, nothing written.
    pub simulate: bool,
    /// Model override (`--model`).
    pub model: Option<String>,
    /// Socket override (`--socket`).
    pub socket: Option<String>,
    /// Start even if pironman5 seems to be running.
    pub force: bool,
}

pub enum UpsCmd {
    Play(Vec<(u32, u32)>),
    StartTest(u64, Sender<Result<(), String>>),
    ApplySettings,
}

pub enum Dispatch {
    Event(Event),
    Action(Action, String),
    /// Sent at stop so that the thread need not poll for it.
    Wake,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct OledInfo {
    pub present: bool,
    pub awake: bool,
    pub page: String,
}

pub struct Shared {
    pub paths: Paths,
    pub simulate: bool,
    pub model: &'static Model,
    pub model_note: Option<String>,
    pub socket: String,
    layers: Mutex<Layers>,
    config: RwLock<Arc<Config>>,
    pub stop: AtomicBool,
    pub started: Instant,
    pub snap: RwLock<Arc<Snapshot>>,
    /// Service states read from `services.dirs`.
    pub services: RwLock<Arc<Services>>,
    pub fan: RwLock<FanStatus>,
    /// Unix time of the last fan loop pass (the watchdog follows it).
    pub fan_heartbeat: AtomicU64,
    pub ups: RwLock<Option<UpsStatus>>,
    pub ups_backend: RwLock<Option<&'static str>>,
    pub ups_plays_events: AtomicBool,
    pub power_test: Mutex<Option<PowerTest>>,
    pub events: Mutex<EventLog>,
    pub history: Mutex<History>,
    pub frame: Mutex<Option<Frame>>,
    pub oled: Mutex<OledInfo>,
    /// `user.NAME` variables for custom OLED pages (`casebmc oled var`).
    pub oled_vars: Mutex<BTreeMap<String, String>>,
    /// Toggled by the `rgb_toggle` action.
    pub rgb_on: AtomicBool,
    /// The colors last sent to the LEDs (physical order), for `casebmc status`.
    pub rgb_frame: Mutex<Vec<rgb::Rgb>>,
    pub shutting_down: AtomicBool,
    /// A critical shutdown is under way (it may take over a normal one).
    critical_pending: AtomicBool,
    ui_tx: SyncSender<UiCmd>,
    dispatch_tx: Sender<Dispatch>,
    ups_tx: Sender<UpsCmd>,
    notify_tx: notify::Sender,
}

struct Receivers {
    ui: Receiver<UiCmd>,
    dispatch: Receiver<Dispatch>,
    ups: Receiver<UpsCmd>,
    notify: Receiver<(notify::Message, Option<Sender<Vec<String>>>)>,
}

impl Shared {
    fn new(
        paths: Paths,
        simulate: bool,
        model: &'static Model,
        note: Option<String>,
        layers: Layers,
        cfg: Config,
        socket: String,
    ) -> (Arc<Shared>, Receivers) {
        let (ui_tx, ui) = mpsc::sync_channel(32);
        let (dispatch_tx, dispatch) = mpsc::channel();
        let (ups_tx, ups) = mpsc::channel();
        let (notify_tx, notify) = mpsc::sync_channel(64);
        let history = History::new(cfg.history.retention, cfg.history.interval);
        let sh = Shared {
            paths,
            simulate,
            model,
            model_note: note,
            socket,
            layers: Mutex::new(layers),
            config: RwLock::new(Arc::new(cfg)),
            stop: AtomicBool::new(false),
            started: Instant::now(),
            snap: RwLock::new(Arc::new(Snapshot::default())),
            services: RwLock::new(Arc::new(Services::default())),
            fan: RwLock::new(FanStatus::default()),
            fan_heartbeat: AtomicU64::new(unix_secs()),
            ups: RwLock::new(None),
            ups_backend: RwLock::new(None),
            ups_plays_events: AtomicBool::new(false),
            power_test: Mutex::new(None),
            events: Mutex::new(EventLog::new(500)),
            history: Mutex::new(history),
            frame: Mutex::new(None),
            oled: Mutex::new(OledInfo::default()),
            rgb_on: AtomicBool::new(true),
            rgb_frame: Mutex::new(Vec::new()),
            oled_vars: Mutex::new(BTreeMap::new()),
            shutting_down: AtomicBool::new(false),
            critical_pending: AtomicBool::new(false),
            ui_tx,
            dispatch_tx,
            ups_tx,
            notify_tx,
        };
        (Arc::new(sh), Receivers { ui, dispatch, ups, notify })
    }

    pub fn cfg(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn emit(&self, name: &str, detail: impl Into<String>) {
        let _ = self.dispatch_tx.send(Dispatch::Event(Event::new(name, detail)));
    }

    /// A notification for `event` with the current readings.
    fn message(&self, event: &str, detail: &str) -> notify::Message {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut m = notify::build(event, detail);
        m.body.push_str(&notify::readings(&snap, &fan, ups.as_ref(), cfg.temperature_unit, cfg.ups.shutdown_percentage));
        if let Some(u) = ups.as_ref().filter(|_| notify::is_power_event(event)) {
            m.subject.push_str(&format!(" ({}% battery)", u.percent));
        }
        m
    }

    fn ui(&self, cmd: UiCmd) {
        let _ = self.ui_tx.try_send(cmd);
    }

    fn install(&self, cfg: Config) {
        if let Some(l) = crate::logger::parse_level(&cfg.log_level) {
            log::set_max_level(l);
        }
        self.history.lock().unwrap_or_else(|e| e.into_inner()).resize(cfg.history.retention, cfg.history.interval);
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(cfg);
        let _ = self.ups_tx.send(UpsCmd::ApplySettings);
        self.ui(UiCmd::Refresh);
        crate::util::notify_change();
    }

    /// Applies a change to the layers, validates the result and (if `persist`)
    /// saves the runtime layer. Nothing changes when validation fails.
    pub fn change_config(&self, f: impl FnOnce(&mut Layers) -> Result<(), String>, persist: bool) -> Result<(), String> {
        let mut layers = self.layers.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = layers.clone();
        f(&mut next)?;
        let cfg = next.build(self.model.defaults)?;
        if persist {
            next.save_state(&self.paths.state).map_err(|e| format!("cannot save {}: {}", self.paths.state.display(), e))?;
        }
        *layers = next;
        self.install(cfg);
        Ok(())
    }

    pub fn reload(&self) -> Result<(), String> {
        // Read under the same lock as `config set`, so a change saved just
        // before is not undone by an older read.
        self.change_config(
            |l| {
                *l = Layers::load(&self.paths)?;
                Ok(())
            },
            false,
        )?;
        log::info!("configuration reloaded");
        Ok(())
    }

    pub fn status(&self) -> serde_json::Value {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let oled = self.oled.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let test = self.power_test.lock().unwrap_or_else(|e| e.into_inner()).clone();
        json!({
            "version": crate::VERSION,
            "hostname": crate::util::hostname(),
            "model": { "id": self.model.id, "name": self.model.name, "features": self.model.features },
            "model_note": self.model_note,
            "simulate": self.simulate,
            "daemon_uptime": self.started.elapsed().as_secs(),
            "temperature_unit": cfg.temperature_unit,
            "system": &*snap,
            "fan": fan,
            "ups": ups,
            "ups_backend": *self.ups_backend.read().unwrap_or_else(|e| e.into_inner()),
            "power_test": test,
            "oled": oled,
            "services": &*self.services.read().unwrap_or_else(|e| e.into_inner()).clone(),
            "rgb": {
                "enabled": cfg.rgb.enable && self.rgb_on.load(Ordering::Relaxed),
                "style": cfg.rgb.style,
                "color": cfg.rgb.color,
                "brightness": cfg.rgb.brightness,
                "gamma": cfg.rgb.gamma,
                "sent": self.rgb_frame.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|c| c.hex()).collect::<Vec<_>>(),
            },
            "shutting_down": self.shutting_down.load(Ordering::Relaxed),
        })
    }

    /// Draws an OLED page (built-in or custom) with the current readings.
    fn draw_oled(&self, f: &mut Frame, page: &str, host: &str, scroll: usize, blink: bool, images: &mut Images) {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let services = self.services.read().unwrap_or_else(|e| e.into_inner()).clone();
        let user = self.oled_vars.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let v = pages::View {
            snap: &snap,
            fan: &fan,
            ups: ups.as_ref(),
            unit: cfg.temperature_unit,
            show_ipv6: cfg.oled.show_ipv6,
            hostname: host,
            services: &services,
        };
        let mut extra = custom::Extra { custom: &cfg.oled.custom, user: &user, images };
        custom::draw_page(f, page, &v, scroll, blink, &mut extra);
    }

    /// The variables custom OLED pages can use, as `{name}` shows them.
    fn oled_variables(&self) -> BTreeMap<String, String> {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let user = self.oled_vars.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let services = self.services.read().unwrap_or_else(|e| e.into_inner()).clone();
        let host = crate::util::hostname();
        let v = pages::View {
            snap: &snap,
            fan: &fan,
            ups: ups.as_ref(),
            unit: cfg.temperature_unit,
            show_ipv6: cfg.oled.show_ipv6,
            hostname: &host,
            services: &services,
        };
        custom::variables(&v, &user, true).iter().map(|(k, v)| (k.clone(), custom::plain(v))).collect()
    }

    /// Handles one control request (Unix socket and HTTP API).
    pub fn handle(&self, req: Request) -> Response {
        match req {
            Request::Ping => Response::ok("pong"),
            Request::Status => Response::ok(self.status()),
            Request::ConfigGet { key, origin } => {
                let v = config::redacted_json(&self.cfg());
                match key {
                    None => Response::ok(v),
                    Some(k) => match v.pointer(&format!("/{}", k.replace('.', "/"))) {
                        Some(x) if origin => {
                            let layers = self.layers.lock().unwrap_or_else(|e| e.into_inner());
                            let state = self.paths.state.display().to_string();
                            let set_in = layers.origins(&k, self.model.id, self.model.defaults, &state);
                            Response::ok(serde_json::json!({ "value": x, "set_in": set_in }))
                        }
                        Some(x) => Response::ok(x.clone()),
                        None => Response::err(format!("no setting `{}`", k)),
                    },
                }
            }
            Request::ConfigSet { key, value } => {
                if config::file_only_key(&key) {
                    return Response::err(format!(
                        "`{}` can only be changed in the config file (sockets, secrets and where they are sent)",
                        key
                    ));
                }
                let r = self.change_config(|l| config::set_path(&mut l.state, &key, config::parse_value(&value)), true);
                match r {
                    Ok(()) => {
                        log::info!("config: {} changed", key);
                        let restart = ["model", "hardware", "http", "nut"].iter().any(|p| key == *p || key.starts_with(&format!("{}.", p)));
                        Response::ok(json!({ "restart_needed": restart }))
                    }
                    Err(e) => Response::err(e),
                }
            }
            Request::ConfigUnset { key } => {
                let r = self.change_config(
                    |l| if config::unset_path(&mut l.state, &key) { Ok(()) } else { Err(format!("`{}` has no runtime value", key)) },
                    true,
                );
                match r {
                    Ok(()) => {
                        log::info!("config: {} unset", key);
                        Response::done()
                    }
                    Err(e) => Response::err(e),
                }
            }
            Request::ConfigReload => match self.reload() {
                Ok(()) => Response::done(),
                Err(e) => Response::err(e),
            },
            Request::Action { action } => match Action::parse(&action) {
                Some(a) => {
                    let _ = self.dispatch_tx.send(Dispatch::Action(a, "requested through the API".into()));
                    Response::done()
                }
                None => Response::err(format!("unknown action `{}` ({})", action, Action::NAMES.join(", "))),
            },
            Request::Events { n } => {
                let ev = self.events.lock().unwrap_or_else(|e| e.into_inner()).recent(n.unwrap_or(50).min(500));
                Response::ok(ev)
            }
            Request::History { seconds, points } => {
                let since = unix_secs().saturating_sub(seconds.unwrap_or(3600));
                // Averaged down to at most 20,000 points (0 too): an answer
                // stays within what the clients read (a few MB).
                let max = match points.unwrap_or(0) {
                    0 => 20_000,
                    n => n.min(20_000),
                };
                let h = self.history.lock().unwrap_or_else(|e| e.into_inner()).query(since, max);
                Response::ok(h)
            }
            Request::HistoryClear => {
                self.history.lock().unwrap_or_else(|e| e.into_inner()).clear();
                Response::done()
            }
            Request::OledFrame => {
                let info = self.oled.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let frame = self.frame.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match frame {
                    Some(f) => Response::ok(json!({ "awake": info.awake, "page": info.page, "ascii": f.to_ascii() })),
                    None => Response::err("no OLED frame (no display, or the display is disabled)"),
                }
            }
            Request::OledPreview { page } => {
                let cfg = self.cfg();
                if !config::OLED_PAGES.contains(&page.as_str()) && !cfg.oled.custom.contains_key(&page) {
                    let mut all: Vec<&str> = config::OLED_PAGES.to_vec();
                    all.extend(cfg.oled.custom.keys().map(|k| k.as_str()));
                    return Response::err(format!("unknown page `{}` ({})", page, all.join(", ")));
                }
                let mut f = Frame::default();
                let mut images = Images::new(custom::image_dir(&self.paths.config));
                self.draw_oled(&mut f, &page, &crate::util::hostname(), 0, true, &mut images);
                Response::ok(json!({ "page": page, "ascii": f.to_ascii() }))
            }
            Request::OledVars => Response::ok(self.oled_variables()),
            Request::OledVar { name, value } => {
                if !config::is_simple_name(&name) {
                    return Response::err("variable names are 1-32 of a-z, 0-9 and _");
                }
                let mut vars = self.oled_vars.lock().unwrap_or_else(|e| e.into_inner());
                match value {
                    Some(v) => {
                        if v.chars().count() > 128 {
                            return Response::err("values are at most 128 characters");
                        }
                        if !vars.contains_key(&name) && vars.len() >= 64 {
                            return Response::err("at most 64 variables");
                        }
                        vars.insert(name, v);
                    }
                    None => {
                        vars.remove(&name);
                    }
                }
                drop(vars);
                self.ui(UiCmd::Refresh);
                Response::done()
            }
            Request::UpsBuzz { event } => {
                if self.ups_backend.read().unwrap_or_else(|e| e.into_inner()).is_none() {
                    return Response::err("no UPS board");
                }
                let cfg = self.cfg();
                let seq = if config::UPS_BUZZ_EVENTS.contains(&event.as_str()) {
                    ups::sequence_for(&cfg.ups, &event)
                } else if let Some(s) = ups::parse_sequence(&event) {
                    s
                } else {
                    return Response::err(format!("expected an event ({}) or `freq,ms;freq,ms`", config::UPS_BUZZ_EVENTS.join(", ")));
                };
                let _ = self.ups_tx.send(UpsCmd::Play(seq));
                Response::done()
            }
            Request::UpsTest { seconds } => {
                let (tx, rx) = mpsc::channel();
                if self.ups_tx.send(UpsCmd::StartTest(seconds, tx)).is_err() {
                    return Response::err("no UPS board");
                }
                match rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(Ok(())) => Response::ok(json!({ "started": true, "seconds": seconds })),
                    Ok(Err(e)) => Response::err(e),
                    Err(_) => Response::err("no UPS board, or the UPS thread did not answer"),
                }
            }
            Request::UpsTestStatus => Response::ok(self.power_test.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            Request::NotifyTest => {
                let cfg = self.cfg();
                let mut m = self.message("test", "sent by `casebmc notify test`");
                m.force = true;
                let (tx, rx) = mpsc::channel();
                if self.notify_tx.try_send((m, Some(tx))).is_err() {
                    return Response::err("the notification queue is full");
                }
                let wait = cfg.notify.email.timeout_secs + cfg.notify.webhook.timeout_secs + 10;
                match rx.recv_timeout(Duration::from_secs(wait)) {
                    Ok(r) => Response::ok(r),
                    Err(_) => Response::err("timed out waiting for the notification thread"),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Thread supervision

fn spawn(name: &str, sh: &Arc<Shared>, mut body: impl FnMut() + Send + 'static) -> JoinHandle<()> {
    let sh = sh.clone();
    let n = name.to_string();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || loop {
            let r = catch_unwind(AssertUnwindSafe(&mut body));
            if sh.stopping() {
                return;
            }
            match r {
                Ok(()) => return,
                Err(p) => {
                    let msg =
                        p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
                    log::error!("thread `{}` panicked ({}); restarting in 5 s", n, msg);
                    if !sleep_unless(&sh.stop, Duration::from_secs(5)) {
                        return;
                    }
                }
            }
        })
        .expect("cannot start a thread")
}

/// Opens a device, trying again every 30 s until it works (a device node can
/// appear after the daemon starts). `None` when the daemon stops first.
fn open_retrying<T>(sh: &Shared, what: &str, mut open: impl FnMut(&Config) -> Result<T, String>) -> Option<T> {
    let mut tries = 0u32;
    loop {
        match open(&sh.cfg()) {
            Ok(d) => {
                if tries > 0 {
                    log::info!("{}: available now", what);
                }
                return Some(d);
            }
            Err(e) if tries == 0 => log::warn!("{}: {}; trying again every 30 s", what, e),
            Err(e) => log::debug!("{}: {}", what, e),
        }
        tries += 1;
        if !sleep_unless(&sh.stop, Duration::from_secs(30)) {
            return None;
        }
    }
}

fn gpio_chip(cfg: &Config) -> Option<String> {
    match gpio::find_header_chip(&cfg.hardware.gpio_chip) {
        Ok(c) => Some(c.path),
        Err(e) => {
            log::warn!("GPIO: {}", e);
            None
        }
    }
}

fn simulated_temperature(started: Instant) -> f64 {
    let t = started.elapsed().as_secs_f64();
    55.0 + 18.0 * (t / 120.0 * std::f64::consts::TAU).sin()
}

// ---------------------------------------------------------------------------
// Fans

fn fan_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let cfg = sh.cfg();
        let feats = sh.model.features;
        let wants_chip = !sh.simulate && (feats.gpio_fan || feats.fan_led);
        let chip = if wants_chip { gpio_chip(&cfg) } else { None };
        let mut c = fan::Controller::new(chip, sh.simulate);
        while !sh.stopping() {
            let cfg = sh.cfg();
            let find = || gpio::find_header_chip(&cfg.hardware.gpio_chip).ok().map(|c| c.path);
            c.rediscover(if wants_chip && !c.has_chip() { Some(&find) } else { None });
            let sim = sh.simulate.then(|| simulated_temperature(sh.started));
            let alerts = c.tick(&cfg.fan, feats.gpio_fan, feats.fan_led, cfg.alerts.temperature_critical, sim);
            *sh.fan.write().unwrap_or_else(|e| e.into_inner()) = c.status.clone();
            sh.fan_heartbeat.store(unix_secs(), Ordering::Relaxed);
            for a in alerts {
                match a {
                    fan::Alert::Stalled { level } => {
                        sh.emit("fan_stalled", format!("fan level {} but 0 RPM", fan::LEVEL_NAMES[level as usize]))
                    }
                    fan::Alert::Critical { temp } => sh.emit("temperature_critical", format!("{:.1} °C", temp)),
                    fan::Alert::SensorLost => log::error!("no temperature reading: fans forced on"),
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(1));
        }
        // Dropping the controller turns the fans on (fail-safe).
        drop(c);
        log::info!("fans left on (fail-safe) at exit");
    }
}

// ---------------------------------------------------------------------------
// Sensors and history

fn sensor_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let mut col = Collector::new();
        let mut last_history: Option<Instant> = None;
        let mut undervoltage = false;
        let mut full: HashSet<String> = HashSet::new();
        while !sh.stopping() {
            let cfg = sh.cfg();
            let mut snap = col.collect(&cfg);
            if sh.simulate && snap.cpu_temperature.is_none() {
                snap.cpu_temperature = Some(simulated_temperature(sh.started));
            }
            if let Some(t) = snap.throttle {
                if t.undervoltage && !undervoltage {
                    sh.emit("undervoltage", "the supply voltage dropped below 4.63 V");
                }
                undervoltage = t.undervoltage;
            }
            let limit = cfg.alerts.disk_full_percent;
            if limit > 0.0 {
                for d in snap.disks.iter().filter(|d| d.mounted) {
                    if d.percent >= limit {
                        if full.insert(d.name.clone()) {
                            sh.emit("disk_full", format!("{} {:.0}% used ({})", d.name, d.percent, d.mountpoints.join(", ")));
                        }
                    } else if d.percent < limit - 2.0 {
                        full.remove(&d.name);
                    }
                }
            }
            if cfg.history.enable && last_history.is_none_or(|t| t.elapsed().as_secs() >= cfg.history.interval) {
                last_history = Some(Instant::now());
                let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
                let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                sh.history.lock().unwrap_or_else(|e| e.into_inner()).push(Sample {
                    t: unix_secs(),
                    cpu_percent: snap.cpu_percent as f32,
                    cpu_temperature: snap.cpu_temperature.map(|v| v as f32),
                    memory_percent: snap.memory_percent as f32,
                    net_rx_bps: snap.net_rx_bps as f32,
                    net_tx_bps: snap.net_tx_bps as f32,
                    fan_level: fan.level,
                    fan_rpm: fan.rpm.map(|v| v as f32),
                    battery_percent: ups.map(|u| u.percent as f32),
                });
            }
            *sh.snap.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(snap);
            sleep_unless(&sh.stop, Duration::from_secs_f64(cfg.data_interval));
        }
    }
}

// ---------------------------------------------------------------------------
// Services written by other programs

fn services_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let mut tracker = services::Tracker::default();
        let mut logged: HashSet<String> = HashSet::new();
        while !sh.stopping() {
            let cfg = sh.cfg();
            let sc = &cfg.services;
            let (found, notes) = services::scan(&sc.dirs, unix_secs(), sc.stale_after);
            // Each note once while it lasts.
            let now: HashSet<String> = notes.into_iter().collect();
            for n in now.difference(&logged) {
                log::warn!("{}", n);
            }
            logged = now;
            for (event, detail) in tracker.changes(&found) {
                sh.emit(event, detail);
            }
            *sh.services.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(found);
            sleep_unless(&sh.stop, Duration::from_secs(sc.interval.max(1)));
        }
    }
}

// ---------------------------------------------------------------------------
// OLED

fn visible_pages(cfg: &Config, model: &Model) -> Vec<String> {
    let p: Vec<String> =
        cfg.oled.pages.iter().filter(|p| model.features.ups || !matches!(p.as_str(), "battery" | "input" | "rpi_power")).cloned().collect();
    if p.is_empty() {
        vec!["mix".into()]
    } else {
        p
    }
}

fn oled_thread(sh: Arc<Shared>, rx: Receiver<UiCmd>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.oled {
            return;
        }
        let mut dev: Option<Ssd1306> = None;
        let mut ready = false;
        let mut retry_at = Instant::now();
        let mut ui = Ui::new();
        let mut last: Option<Frame> = None;
        let mut shown_on: Option<bool> = None;
        let mut applied = (u32::MAX, 0u8);
        let mut host = crate::util::hostname();
        let mut host_at = Instant::now();
        let mut images = Images::new(custom::image_dir(&sh.paths.config));
        loop {
            // Frames change at most every half second (readings each second,
            // the clock, blinking): draw on the half seconds of the wall
            // clock, and at once after a command. A dark display only waits
            // for commands (wake, settings, stop) and the next device retry.
            let ms = crate::util::unix_time_ms();
            let wait = if shown_on == Some(true) || ui.shutdown_since.is_some() || (ui.awake && sh.cfg().oled.enable) {
                Duration::from_millis(500 - ms % 500)
            } else if !ready && !sh.simulate {
                retry_at.saturating_duration_since(Instant::now())
            } else {
                Duration::from_secs(300)
            };
            match rx.recv_timeout(wait) {
                Ok(c) => {
                    let n = visible_pages(&sh.cfg(), sh.model).len();
                    ui.handle(c, n);
                    while let Ok(c) = rx.try_recv() {
                        ui.handle(c, n);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if sh.stopping() {
                break;
            }
            let cfg = sh.cfg();
            if !sh.simulate && !ready && Instant::now() >= retry_at {
                let found = match dev.take() {
                    Some(d) => Ok(d),
                    None => Ssd1306::find(cfg.hardware.i2c_bus, &cfg.oled.address),
                };
                match found.and_then(|mut d| d.init(cfg.oled.rotation, cfg.oled.contrast).map(|_| d)) {
                    Ok(d) => {
                        log::info!("OLED: SSD1306 at 0x{:02X} on i2c-{}", d.address, cfg.hardware.i2c_bus);
                        dev = Some(d);
                        ready = true;
                        applied = (cfg.oled.rotation, cfg.oled.contrast);
                        last = None;
                        // init() leaves the panel off: switch it on with the first frame.
                        shown_on = None;
                    }
                    Err(e) => {
                        log::warn!("OLED: {}; retrying in 30 s", e);
                        retry_at = Instant::now() + Duration::from_secs(30);
                    }
                }
            }
            if host_at.elapsed() > Duration::from_secs(60) {
                host = crate::util::hostname();
                host_at = Instant::now();
            }
            let pages_list = visible_pages(&cfg, sh.model);
            ui.update(cfg.oled.sleep_timeout, cfg.oled.page_interval, pages_list.len());
            let mut frame = Frame::default();
            let shutdown = ui.shutdown_since.is_some();
            let on = cfg.oled.enable && (ui.awake || shutdown);
            let page = pages_list.get(ui.page).cloned().unwrap_or_else(|| "mix".into());
            if on {
                if shutdown {
                    pages::power_off(&mut frame);
                } else {
                    let blink = (crate::util::unix_time_ms() / 500).is_multiple_of(2);
                    sh.draw_oled(&mut frame, &page, &host, ui.scroll_index(cfg.oled.scroll_interval), blink, &mut images);
                }
            }
            if let (Some(d), true) = (dev.as_mut(), ready) {
                let mut r: std::io::Result<()> = Ok(());
                if applied != (cfg.oled.rotation, cfg.oled.contrast) {
                    r = d.set_rotation(cfg.oled.rotation).and_then(|_| d.set_contrast(cfg.oled.contrast));
                    applied = (cfg.oled.rotation, cfg.oled.contrast);
                    last = None;
                }
                // Against burn-in: move the whole picture by a pixel now and then.
                let (dx, dy) = crate::oled::pixel_shift(cfg.oled.pixel_shift, unix_secs());
                let out = if (dx, dy) == (0, 0) { frame.clone() } else { frame.shifted(dx, dy) };
                if r.is_ok() && on && last.as_ref() != Some(&out) {
                    r = d.flush(&out, last.as_ref());
                }
                if r.is_ok() && shown_on != Some(on) {
                    r = d.power(on);
                }
                match r {
                    Ok(()) => {
                        shown_on = Some(on);
                        if on {
                            last = Some(out);
                        }
                    }
                    Err(e) => {
                        log::warn!("OLED write failed ({}); re-initialising", e);
                        ready = false;
                        retry_at = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            *sh.oled.lock().unwrap_or_else(|e| e.into_inner()) =
                OledInfo { present: ready || sh.simulate, awake: on, page: if shutdown { "power_off".into() } else { page } };
            *sh.frame.lock().unwrap_or_else(|e| e.into_inner()) = if cfg.oled.enable { Some(frame) } else { None };
        }
        // At exit: keep "POWER OFF" on screen while shutting down, otherwise
        // switch the panel off so that it never shows frozen readings.
        if let (Some(d), true) = (dev.as_mut(), ready) {
            if sh.shutting_down.load(Ordering::Relaxed) {
                let mut f = Frame::default();
                pages::power_off(&mut f);
                let _ = d.flush(&f, last.as_ref()).and_then(|_| d.power(true));
            } else {
                let _ = d.power(false);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// RGB

enum RgbOut {
    Spi(Ws2812),
    I2c(I2cRgb),
    Sim,
}

fn rgb_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let feats = sh.model.features;
        if !feats.ws2812 && !feats.i2c_rgb {
            return;
        }
        let out = if sh.simulate {
            Some(RgbOut::Sim)
        } else if feats.ws2812 {
            open_retrying(&sh, "RGB LEDs", |cfg| {
                let w = Ws2812::open(&cfg.hardware.spi_device, cfg.rgb.spi_hz)
                    .map_err(|e| format!("cannot open {}: {}", cfg.hardware.spi_device, e))?;
                log::info!("RGB LEDs: WS2812 on {} at {} Hz", cfg.hardware.spi_device, cfg.rgb.spi_hz);
                Ok(RgbOut::Spi(w))
            })
        } else {
            open_retrying(&sh, "RGB LEDs", |cfg| I2cRgb::open(cfg.hardware.i2c_bus).map(RgbOut::I2c).map_err(|e| e.to_string()))
        };
        let Some(mut out) = out else { return };
        let t0 = Instant::now();
        let mut dark = false;
        let mut errors = 0u32;
        // The last frame sent: an unchanged frame is not sent again (the
        // LEDs keep it), except now and then in case one was garbled.
        let mut sent: Option<(Vec<Rgb>, Instant)> = None;
        while !sh.stopping() {
            let cfg = sh.cfg();
            let on = cfg.rgb.enable && sh.rgb_on.load(Ordering::Relaxed);
            let status = cfg.rgb.status_mode.then(|| {
                let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
                let on_battery = sh.ups.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|u| u.on_battery);
                rgb::Status {
                    temperature: fan.temperature,
                    alert: fan.stalled
                        || fan.failsafe
                        || on_battery
                        || fan.temperature.is_some_and(|t| t >= cfg.alerts.temperature_critical),
                }
            });
            let t = t0.elapsed().as_secs_f64();
            let r = match &mut out {
                RgbOut::Spi(w) => {
                    if on {
                        dark = false;
                        let f = rgb::frame(&cfg.rgb, t, status);
                        if sent.as_ref().is_some_and(|(p, at)| *p == f && at.elapsed() < Duration::from_secs(10)) {
                            Ok(())
                        } else {
                            let r = w.show(&f);
                            if r.is_ok() {
                                *sh.rgb_frame.lock().unwrap_or_else(|e| e.into_inner()) = f.clone();
                            }
                            sent = r.is_ok().then(|| (f, Instant::now()));
                            r
                        }
                    } else if !dark {
                        sent = None;
                        sh.rgb_frame.lock().unwrap_or_else(|e| e.into_inner()).clear();
                        let r = w.show(&vec![Rgb::default(); cfg.rgb.led_count as usize]);
                        // Dark only once the LEDs took it; otherwise try again.
                        dark = r.is_ok();
                        r
                    } else {
                        Ok(())
                    }
                }
                RgbOut::I2c(d) => {
                    let color = status.map(|_| rgb::frame(&cfg.rgb, t, status).first().copied().unwrap_or_default());
                    d.apply(&cfg.rgb, color, Some(on))
                }
                RgbOut::Sim => Ok(()),
            };
            match r {
                Ok(()) => errors = 0,
                Err(e) => {
                    errors += 1;
                    if errors == 1 || errors.is_multiple_of(100) {
                        log::warn!("RGB LEDs: {}", e);
                    }
                }
            }
            let wait =
                if on { rgb::frame_interval(&cfg.rgb.style, cfg.rgb.status_mode, cfg.rgb.quality) } else { Duration::from_millis(500) };
            // The I2C controller animates by itself: no need to refresh often.
            let wait = if matches!(out, RgbOut::I2c(_)) && status.is_none() { Duration::from_millis(500) } else { wait };
            sleep_unless(&sh.stop, wait);
        }
        match &mut out {
            RgbOut::Spi(w) => {
                let _ = w.show(&vec![Rgb::default(); sh.cfg().rgb.led_count as usize]);
            }
            RgbOut::I2c(d) => {
                let _ = d.off();
            }
            RgbOut::Sim => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Inputs

fn power_key_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.pi5_button || sh.simulate {
            return;
        }
        let origin = Instant::now();
        let mut warned = false;
        while !sh.stopping() {
            let cfg = sh.cfg();
            let Some(path) = input::find_device(&cfg.button.device_name) else {
                if !warned {
                    log::warn!("power key: no input device named `{}`", cfg.button.device_name);
                    warned = true;
                }
                sleep_unless(&sh.stop, Duration::from_secs(10));
                continue;
            };
            let mut dev = match InputDevice::open(&path) {
                Ok(d) => d,
                Err(e) => {
                    if !warned {
                        log::warn!("power key: {}: {}", path, e);
                        warned = true;
                    }
                    sleep_unless(&sh.stop, Duration::from_secs(10));
                    continue;
                }
            };
            if cfg.button.grab {
                if let Err(e) = dev.grab() {
                    log::warn!("power key: cannot grab {}: {}", path, e);
                }
            }
            log::info!("power key: {}{}", path, if cfg.button.grab { " (grabbed)" } else { "" });
            warned = false;
            let mut m = Machine::new();
            while !sh.stopping() {
                let t = Timing::from(&sh.cfg().button);
                // Short waits only while a gesture is being timed.
                let wait = if m.busy() { Duration::from_millis(50) } else { Duration::from_secs(60) };
                let keys = match dev.read_keys(wait) {
                    Ok(k) => k,
                    Err(e) => {
                        log::warn!("power key: {}", e);
                        break;
                    }
                };
                let now = origin.elapsed();
                for k in keys.iter().filter(|k| k.code == input::KEY_POWER) {
                    match k.value {
                        1 => m.press(now),
                        0 => {
                            if let Some(g) = m.release(now, &t) {
                                sh.emit(g.event_name(), "power key");
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(g) = m.tick(now, &t) {
                    sh.emit(g.event_name(), "power key");
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(2));
        }
    }
}

fn vibration_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if sh.simulate {
            return;
        }
        let mut line: Option<(Line, (i32, bool, bool, u32))> = None;
        let mut last = Instant::now() - Duration::from_secs(3600);
        while !sh.stopping() {
            let cfg = sh.cfg();
            let v = &cfg.vibration;
            if !v.enable || v.pin < 0 {
                line = None;
                crate::util::sleep_until_change(&sh.stop, Duration::from_secs(300));
                continue;
            }
            let key = (v.pin, v.pull_up, v.active_low, v.debounce_ms);
            if line.as_ref().map(|(_, k)| *k) != Some(key) {
                line = None;
                let Some(chip) = gpio_chip(&cfg) else {
                    sleep_unless(&sh.stop, Duration::from_secs(30));
                    continue;
                };
                let bias = if v.pull_up { Bias::PullUp } else { Bias::PullDown };
                match Line::input(&chip, v.pin as u32, bias, v.active_low, &[Edge::Rising], v.debounce_ms * 1000, "casebmc-vibration") {
                    Ok(l) => line = Some((l, key)),
                    Err(e) => {
                        log::warn!("vibration sensor on GPIO{}: {}", v.pin, e);
                        sleep_unless(&sh.stop, Duration::from_secs(30));
                        continue;
                    }
                }
            }
            let Some((l, _)) = line.as_mut() else { continue };
            // Settings are looked at again every 5 s.
            match l.wait_edge(Duration::from_secs(5)) {
                Ok(Some(_)) if last.elapsed() >= Duration::from_millis(v.holdoff_ms) => {
                    last = Instant::now();
                    sh.emit("vibration", "");
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!("vibration sensor: {}", e);
                    line = None;
                    sleep_unless(&sh.stop, Duration::from_secs(5));
                }
            }
        }
    }
}

fn ir_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.ir || sh.simulate {
            return;
        }
        while !sh.stopping() {
            let cfg = sh.cfg();
            if !cfg.ir.enable || cfg.ir.keys.is_empty() {
                crate::util::sleep_until_change(&sh.stop, Duration::from_secs(300));
                continue;
            }
            let Some(path) = input::find_device(&cfg.ir.device_name) else {
                sleep_unless(&sh.stop, Duration::from_secs(30));
                continue;
            };
            let mut dev = match InputDevice::open(&path) {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("IR receiver {}: {}", path, e);
                    sleep_unless(&sh.stop, Duration::from_secs(30));
                    continue;
                }
            };
            log::info!("IR receiver: {}", path);
            while !sh.stopping() {
                let keys = match dev.read_keys(Duration::from_secs(5)) {
                    Ok(k) => k,
                    Err(e) => {
                        log::warn!("IR receiver: {}", e);
                        break;
                    }
                };
                let cfg = sh.cfg();
                for k in keys.iter().filter(|k| k.value == 1) {
                    for (name, action) in &cfg.ir.keys {
                        if input::key_code(name) == Some(k.code) {
                            if let Some(a) = Action::parse(action) {
                                let _ = sh.dispatch_tx.send(Dispatch::Action(a, format!("IR key {}", name)));
                            }
                        }
                    }
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(2));
        }
    }
}

/// NAS: the power button is read from the MCU at 0x6A (register 0x02).
/// Not verified on hardware: codes are taken as the shared gesture codes.
fn nas_button_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.nas_mcu || sh.simulate {
            return;
        }
        let Some(dev) =
            open_retrying(&sh, "NAS MCU", |cfg| crate::hw::i2c::I2c::open(cfg.hardware.i2c_bus, 0x6A).map_err(|e| e.to_string()))
        else {
            return;
        };
        let mut last = 0u8;
        let mut errors = 0u32;
        while !sh.stopping() {
            match dev.read_byte_data(0x02) {
                Ok(v) => {
                    errors = 0;
                    if v != last && v != 0 {
                        if let Some(g) = Gesture::from_board_code(v) {
                            sh.emit(g.event_name(), "case button (MCU)");
                        }
                    }
                    last = v;
                }
                Err(e) => {
                    errors += 1;
                    if errors == 10 {
                        log::warn!("NAS MCU: {}", e);
                    }
                }
            }
            sleep_unless(&sh.stop, Duration::from_millis(100));
        }
    }
}

// ---------------------------------------------------------------------------
// UPS

/// Owns the UPS backend; restores external power if a test is running when
/// it is dropped (stop, error or panic).
struct UpsHandle {
    b: Backend,
    testing: bool,
}

impl Drop for UpsHandle {
    fn drop(&mut self) {
        if self.testing {
            for _ in 0..5 {
                if self.b.set_vbus(true).is_ok() {
                    log::warn!("power-failure test interrupted; external power reconnected");
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            log::error!("could not reconnect external power after the test; check the UPS board");
        }
    }
}

/// Reconnects the external input and records the end of a power-failure
/// test. While the input stays disconnected `testing` stays set, so the UPS
/// loop tries again on its next pass (and the drop handler at the end).
fn end_power_test(h: &mut UpsHandle, sh: &Shared, cfg: &crate::config::UpsConfig, s: Option<&UpsStatus>, note: &str) {
    let restored = (0..5).any(|_| h.b.set_vbus(true).is_ok());
    let was_cut = h.testing;
    h.testing = !restored;
    let mut guard = sh.power_test.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_mut() {
        Some(t) if !t.finished => {
            let note = if restored { note.to_string() } else { format!("{}, INPUT NOT RECONNECTED (retrying)", note) };
            match s {
                Some(s) => t.finish(s, cfg, &note),
                None => t.abort(&note),
            }
            log::warn!("{}", t.result.clone().unwrap_or_default());
        }
        _ if restored && was_cut => log::warn!("power-failure test: external power reconnected"),
        _ => {}
    }
}

fn describe_ups(s: &UpsStatus) -> String {
    format!(
        "battery {}% {:.2} V, input {:.2} V{}",
        s.percent,
        s.battery_mv as f64 / 1000.0,
        s.input_mv as f64 / 1000.0,
        s.runtime_secs.map(|r| format!(", about {} min left", r / 60)).unwrap_or_default()
    )
}

fn ups_thread(sh: Arc<Shared>, rx: Receiver<UpsCmd>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.ups {
            // Refuse UPS commands on models without a UPS.
            loop {
                // A stop sends ApplySettings to wake this.
                match rx.recv_timeout(Duration::from_secs(300)) {
                    Ok(UpsCmd::StartTest(_, r)) => {
                        let _ = r.send(Err("this model has no UPS".into()));
                    }
                    Ok(_) | Err(RecvTimeoutError::Timeout) if !sh.stopping() => {}
                    _ => return,
                }
            }
        }
        let mut h = loop {
            let cfg = sh.cfg();
            match Backend::open(&cfg.ups, cfg.hardware.i2c_bus, sh.simulate) {
                Some(b) => break UpsHandle { b, testing: false },
                None => {
                    log::warn!("UPS board not found (backend {:?}); retrying in 30 s", cfg.ups.backend);
                    while let Ok(c) = rx.try_recv() {
                        if let UpsCmd::StartTest(_, r) = c {
                            let _ = r.send(Err("UPS board not found".into()));
                        }
                    }
                    if !sleep_unless(&sh.stop, Duration::from_secs(30)) {
                        return;
                    }
                }
            }
        };
        log::info!("UPS: {} backend", h.b.name());
        *sh.ups_backend.write().unwrap_or_else(|e| e.into_inner()) = Some(h.b.name());
        sh.ups_plays_events.store(h.b.plays_events_itself(), Ordering::Relaxed);
        let mut applied: Option<(u8, u8, u8)> = None;
        let mut mon = Monitor::new();
        let mut errors = 0u32;
        while !sh.stopping() {
            let cfg = sh.cfg();
            while let Ok(c) = rx.try_recv() {
                match c {
                    UpsCmd::Play(seq) => {
                        if let Err(e) = h.b.play(&seq) {
                            log::warn!("buzzer: {}", e);
                        }
                    }
                    UpsCmd::ApplySettings => applied = None,
                    UpsCmd::StartTest(secs, reply) => {
                        let cur = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                        let r = match (&cur, h.testing) {
                            (_, true) => Err("a test is already running".to_string()),
                            (None, _) => Err("no UPS reading yet".to_string()),
                            (Some(s), false) => PowerTest::check_start(s, secs, &cfg.ups).and_then(|_| {
                                // Armed before the cut: a lost acknowledgement can
                                // leave the input off, and the loop must restore it.
                                *sh.power_test.lock().unwrap_or_else(|e| e.into_inner()) = Some(PowerTest::new(s, secs));
                                h.testing = true;
                                if let Err(e) = h.b.set_vbus(false) {
                                    end_power_test(&mut h, &sh, &cfg.ups, Some(s), "test not started");
                                    return Err(format!("cannot disconnect the input: {}", e));
                                }
                                log::warn!("power-failure test started for {} s", secs);
                                Ok(())
                            }),
                        };
                        let _ = reply.send(r);
                    }
                }
            }
            let want = (cfg.ups.shutdown_percentage, cfg.ups.buzzer_volume, ups::buzz_mask(&cfg.ups.buzz_on));
            if applied != Some(want) {
                // Written at every start: the driver resets the threshold on load.
                let r = h.b.set_shutdown_percentage(want.0).and_then(|_| h.b.set_buzzer(want.1, want.2));
                match r {
                    Ok(()) => applied = Some(want),
                    Err(e) => log::warn!("UPS settings: {}", e),
                }
            }
            if h.testing {
                // Ends on time even when readings fail, and stops early
                // without readings rather than run the battery blind.
                let overdue = sh.power_test.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|t| t.overdue());
                if overdue || errors >= 3 {
                    let last = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                    let note = if overdue { "test finished" } else { "test aborted: no UPS readings" };
                    end_power_test(&mut h, &sh, &cfg.ups, last.as_ref(), note);
                }
            }
            match h.b.read(&cfg.ups) {
                Ok(s) => {
                    errors = 0;
                    let request = h.b.shutdown_request().unwrap_or(0);
                    match h.b.take_button() {
                        Ok(0) | Err(_) => {}
                        Ok(code) => {
                            if let Some(g) = Gesture::from_board_code(code) {
                                sh.emit(g.event_name(), "UPS board button");
                            }
                        }
                    }
                    if h.testing {
                        let done = sh
                            .power_test
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_mut()
                            .is_some_and(|t| !t.finished && t.sample(&s, &cfg.ups));
                        if done {
                            end_power_test(&mut h, &sh, &cfg.ups, Some(&s), "test finished");
                        }
                    } else {
                        for e in mon.update(&s, request, &cfg.ups, Instant::now()) {
                            sh.emit(e, describe_ups(&s));
                        }
                    }
                    *sh.ups.write().unwrap_or_else(|e| e.into_inner()) = Some(s);
                }
                Err(e) => {
                    errors += 1;
                    if errors == 5 {
                        log::error!("UPS readings failing: {}", e);
                        *sh.ups.write().unwrap_or_else(|e| e.into_inner()) = None;
                    }
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(1));
        }
    }
}

// ---------------------------------------------------------------------------
// Events -> actions

fn dispatch_thread(sh: Arc<Shared>, rx: Receiver<Dispatch>) -> impl FnMut() + Send {
    move || loop {
        let msg = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Dispatch::Wake) => {
                if sh.stopping() {
                    return;
                }
                continue;
            }
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => {
                if sh.stopping() {
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let cfg = sh.cfg();
        match msg {
            Dispatch::Event(e) => {
                if e.name.starts_with("button.") || e.name == "vibration" {
                    log::debug!("event {} {}", e.name, e.detail);
                } else {
                    log::warn!("event {}{}{}", e.name, if e.detail.is_empty() { "" } else { ": " }, e.detail);
                }
                sh.events.lock().unwrap_or_else(|e| e.into_inner()).push(e.clone());
                let nn = e.notify_name().to_string();
                if e.name.starts_with("ups.") && sh.ups_plays_events.load(Ordering::Relaxed) && cfg.ups.buzz_on.contains(&nn) {
                    let _ = sh.ups_tx.send(UpsCmd::Play(ups::sequence_for(&cfg.ups, &nn)));
                }
                let action = cfg.events.get(&e.name).and_then(|a| Action::parse(a)).unwrap_or(Action::None);
                let reply = if action.is_power() && cfg.notify.events.contains(&nn) {
                    // Wait for this notice before powering off.
                    let (tx, rx) = mpsc::channel();
                    let _ = sh.notify_tx.try_send((sh.message(&nn, &e.detail), Some(tx)));
                    Some(rx)
                } else {
                    let _ = sh.notify_tx.try_send((sh.message(&nn, &e.detail), None));
                    None
                };
                let power = action.is_power();
                run_action(&sh, action, format!("{} {}", e.name, e.detail).trim(), reply);
                // A gesture that ends without a power action takes down the
                // "POWER OFF" screen a long press may have put up.
                if e.name.starts_with("button.") && e.name.ends_with("_released") && !power && !sh.shutting_down.load(Ordering::SeqCst) {
                    sh.ui(UiCmd::CancelShutdown);
                }
            }
            Dispatch::Action(a, why) => run_action(&sh, a, &why, None),
            Dispatch::Wake => {}
        }
    }
}

fn run_action(sh: &Arc<Shared>, a: Action, why: &str, notified: Option<Receiver<Vec<String>>>) {
    match a {
        Action::None => {}
        Action::OledWake => sh.ui(UiCmd::Wake),
        Action::OledWakeNext => sh.ui(UiCmd::WakeNext),
        Action::OledNext => sh.ui(UiCmd::Next),
        Action::OledPrev => sh.ui(UiCmd::Prev),
        Action::OledShowShutdown => sh.ui(UiCmd::ShowShutdown),
        Action::OledOff => sh.ui(UiCmd::Off),
        Action::OledToggle => sh.ui(UiCmd::Toggle),
        Action::OledShowServices => match visible_pages(&sh.cfg(), sh.model).iter().position(|p| p == "services") {
            Some(i) => sh.ui(UiCmd::Goto(i)),
            None => sh.ui(UiCmd::Wake),
        },
        Action::RgbToggle => {
            sh.rgb_on.fetch_xor(true, Ordering::Relaxed);
        }
        Action::Shutdown | Action::ShutdownCritical | Action::Reboot => power_action(sh, a, why, notified),
    }
}

fn power_action(sh: &Arc<Shared>, a: Action, why: &str, notified: Option<Receiver<Vec<String>>>) {
    let critical = a == Action::ShutdownCritical;
    if sh.shutting_down.swap(true, Ordering::SeqCst) {
        // A normal request already pending can still be refused by an
        // inhibitor; a critical one must not be lost behind it.
        if !critical || sh.critical_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        log::warn!("critical shutdown takes over the pending power action");
    } else if critical {
        sh.critical_pending.store(true, Ordering::SeqCst);
    }
    let cfg = sh.cfg();
    sh.ui(UiCmd::ShowShutdown);
    let notified = notified.or_else(|| {
        if a == Action::Reboot || !cfg.notify.events.iter().any(|e| e == "shutdown") {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let _ = sh.notify_tx.try_send((sh.message("shutdown", why), Some(tx)));
        Some(rx)
    });
    let sh = sh.clone();
    let why = why.to_string();
    let _ = std::thread::Builder::new().name("power".into()).spawn(move || {
        let started = Instant::now();
        if let Some(rx) = notified {
            let _ = rx.recv_timeout(Duration::from_secs(if critical { 10 } else { 20 }));
        }
        let delay = Duration::from_secs(cfg.power.shutdown_delay).saturating_sub(started.elapsed());
        std::thread::sleep(delay);
        let kind = if a == Action::Reboot { crate::power::Kind::Reboot } else { crate::power::Kind::PowerOff };
        let ignore = critical || !cfg.power.respect_inhibitors;
        let dry = cfg.power.dry_run || sh.simulate;
        match crate::power::request(kind, ignore, &why, dry) {
            Ok(()) if !dry => {}
            Ok(()) => {
                log::warn!("dry run: not powering off");
                std::thread::sleep(Duration::from_secs(3));
                power_done(&sh, critical);
            }
            Err(e) => {
                log::error!("power off refused: {}", e);
                sh.events.lock().unwrap_or_else(|e| e.into_inner()).push(Event::new("power_refused", e));
                power_done(&sh, critical);
            }
        }
    });
}

/// A power request ended without powering off.
fn power_done(sh: &Shared, critical: bool) {
    if critical {
        sh.critical_pending.store(false, Ordering::SeqCst);
    } else if sh.critical_pending.load(Ordering::SeqCst) {
        // The critical request that took over is still running.
        return;
    }
    sh.shutting_down.store(false, Ordering::SeqCst);
    sh.ui(UiCmd::CancelShutdown);
}

// ---------------------------------------------------------------------------
// Control socket

/// Creates the control socket. Done before the daemon reports ready, so a
/// start that cannot offer the socket fails visibly.
fn bind_socket(socket: &str) -> Result<UnixListener, String> {
    use std::os::unix::fs::FileTypeExt;
    let path = std::path::PathBuf::from(socket);
    if let Ok(m) = std::fs::symlink_metadata(&path) {
        if !m.file_type().is_socket() {
            return Err(format!("{} exists and is not a socket; not removing it", path.display()));
        }
        if UnixStream::connect(&path).is_ok() {
            return Err(format!("{} is in use: is another casebmcd running?", path.display()));
        }
        let _ = std::fs::remove_file(&path);
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = UnixListener::bind(&path).map_err(|e| format!("cannot listen on {}: {}", path.display(), e))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).map_err(|e| format!("{}: {}", path.display(), e))?;
    }
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

fn socket_thread(sh: Arc<Shared>, listener: UnixListener) -> impl FnMut() + Send {
    let slots = crate::util::Slots::new(16);
    move || {
        let path = std::path::PathBuf::from(&sh.socket);
        while !sh.stopping() {
            match listener.accept() {
                Ok((stream, _)) => {
                    let Some(slot) = slots.take() else {
                        let mut s = stream;
                        let _ = s.write_all(b"{\"ok\":false,\"error\":\"busy\"}\n");
                        continue;
                    };
                    let sh = sh.clone();
                    let _ = std::thread::Builder::new().name("client".into()).spawn(move || {
                        let _slot = slot;
                        serve_client(&sh, stream)
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let _ = crate::util::poll_in(listener.as_raw_fd(), Duration::from_secs(300));
                }
                Err(e) => {
                    log::warn!("socket: {}", e);
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

fn serve_client(sh: &Shared, stream: UnixStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(mut w) = stream.try_clone() else { return };
    let mut r = BufReader::new(stream.take(1 << 20));
    let mut line = String::new();
    while matches!(r.read_line(&mut line), Ok(n) if n > 0) {
        let resp = match serde_json::from_str::<Request>(line.trim()) {
            Ok(req) => sh.handle(req),
            Err(e) => Response::err(format!("bad request: {}", e)),
        };
        let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":false}".into());
        out.push('\n');
        if w.write_all(out.as_bytes()).is_err() {
            return;
        }
        line.clear();
    }
}

// ---------------------------------------------------------------------------
// InfluxDB push

fn influx_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let mut failures = 0u32;
        while !sh.stopping() {
            let cfg = sh.cfg();
            let ic = &cfg.influxdb;
            if ic.enable && !ic.url.is_empty() {
                let snap = sh.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
                let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
                let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                let line = crate::export::line_protocol(&ic.measurement, &crate::util::hostname(), &snap, &fan, ups.as_ref());
                let mut headers = std::collections::BTreeMap::new();
                if !ic.token_file.is_empty() {
                    if let Some(t) = crate::util::find_secret("influxdb-token", Some(std::path::Path::new(&ic.token_file))) {
                        headers.insert("Authorization".to_string(), format!("Token {}", t));
                    }
                }
                match crate::export::http_post(&ic.url, &headers, "text/plain; charset=utf-8", line.as_bytes(), 10) {
                    Ok(()) => failures = 0,
                    Err(e) => {
                        failures += 1;
                        if failures == 1 || failures.is_multiple_of(60) {
                            log::warn!("InfluxDB push: {}", e);
                        }
                    }
                }
                sleep_unless(&sh.stop, Duration::from_secs(ic.interval.max(1)));
            } else {
                crate::util::sleep_until_change(&sh.stop, Duration::from_secs(300));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// systemd notification

fn sd_notify(msg: &str) {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() else { return };
    let p = path.to_string_lossy().to_string();
    if let Some(name) = p.strip_prefix('@') {
        use std::os::linux::net::SocketAddrExt;
        if let Ok(addr) = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()) {
            let _ = sock.send_to_addr(msg.as_bytes(), &addr);
        }
    } else {
        let _ = sock.send_to(msg.as_bytes(), &p);
    }
}

/// pironman5 processes that would fight over the same hardware.
pub fn pironman5_processes() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return out };
    for e in dir.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().filter(|s| s.chars().all(|c| c.is_ascii_digit())) else { continue };
        // The vendor service runs as root; anyone else's process (an editor
        // with a vendor file open, say) is not it.
        let root_owned = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(e.path()).is_ok_and(|m| m.uid() == 0)
        };
        if !root_owned {
            continue;
        }
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { continue };
        let cmd = String::from_utf8_lossy(&cmd).to_string();
        if is_pironman5_cmdline(&cmd) {
            out.push(format!("{} {}", pid, cmd.replace('\0', " ").trim()));
        }
    }
    out
}

/// Whether a NUL-separated command line is the pironman5 program: run by
/// name, or as the script given to an interpreter, from its install path.
fn is_pironman5_cmdline(cmd: &str) -> bool {
    let args: Vec<&str> = cmd.split('\0').filter(|a| !a.is_empty()).take(2).collect();
    let is_it = |a: &str| a.starts_with("/opt/pironman5/") || a == "pironman5" || a.ends_with("/pironman5");
    match args.as_slice() {
        [first, ..] if is_it(first) => true,
        [first, second] => first.rsplit('/').next().is_some_and(|n| n.starts_with("python")) && is_it(second),
        _ => false,
    }
}

/// Resolves the model: `--model`, then the config, then detection.
fn resolve_model(opts: &Options, layers: &Layers) -> Result<(&'static Model, Option<String>), String> {
    let requested = opts.model.clone().unwrap_or_else(|| layers.requested_model());
    if requested != "auto" {
        return model::find(&requested).map(|m| (m, None)).ok_or_else(|| format!("unknown model `{}`", requested));
    }
    if opts.simulate {
        return Ok((model::find("ups").expect("ups model"), Some("simulation: UPS model".into())));
    }
    let bus = layers.build(model::GENERIC.defaults).map(|c| c.hardware.i2c_bus).unwrap_or(1);
    let (m, note) = model::detect(&model::probe(bus));
    Ok((m, note))
}

/// Runs the daemon until SIGTERM/SIGINT.
pub fn run(opts: Options) -> Result<(), String> {
    crate::logger::init(log::LevelFilter::Info);
    let layers = match Layers::load(&opts.paths) {
        Ok(l) => l,
        Err(e) => {
            log::error!("{}; starting with built-in defaults", e);
            Layers::empty()
        }
    };
    let (model, note) = resolve_model(&opts, &layers)?;
    let cfg = match layers.build(model.defaults) {
        Ok(c) => c,
        Err(e) => {
            // Never refuse to start over a typo: the fans must be managed.
            log::error!("invalid configuration ({}); using the defaults of the model until it is fixed", e);
            Layers::empty().build(model.defaults)?
        }
    };
    if let Some(l) = crate::logger::parse_level(&cfg.log_level) {
        log::set_max_level(l);
    }
    if !opts.simulate && !opts.force {
        let procs = pironman5_processes();
        if !procs.is_empty() {
            return Err(format!(
                "pironman5 is running ({}). Stop it first: `sudo systemctl disable --now pironman5`, then see `casebmc pironman5 purge`.",
                procs.join("; ")
            ));
        }
    }
    let socket = opts.socket.clone().unwrap_or_else(|| cfg.api.socket.clone());
    log::info!(
        "casebmcd {} starting: {} ({}){}{}",
        crate::VERSION,
        model.name,
        model.id,
        note.as_deref().map(|n| format!(" - {}", n)).unwrap_or_default(),
        if opts.simulate { " [simulation]" } else { "" }
    );
    let (sh, rx) = Shared::new(opts.paths.clone(), opts.simulate, model, note, layers, cfg, socket);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let reload_flag = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, stop_flag.clone()).map_err(|e| e.to_string())?;
    }
    signal_hook::flag::register(signal_hook::consts::SIGHUP, reload_flag.clone()).map_err(|e| e.to_string())?;
    // The signals also write to a pipe, so the main loop blocks instead of polling.
    let (wake_rx, wake_tx) = UnixStream::pair().map_err(|e| e.to_string())?;
    let _ = wake_tx.set_nonblocking(true);
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT, signal_hook::consts::SIGHUP] {
        let tx = wake_tx.try_clone().map_err(|e| e.to_string())?;
        signal_hook::low_level::pipe::register(sig, tx).map_err(|e| e.to_string())?;
    }

    let fan = spawn("fan", &sh, fan_thread(sh.clone()));
    let listener = match bind_socket(&sh.socket) {
        Ok(l) => l,
        Err(e) => {
            // The fan thread has the case fans on; stop it and fail the start.
            crate::util::request_stop(&sh.stop);
            let _ = fan.join();
            return Err(e);
        }
    };
    let mut threads = vec![
        spawn("sensors", &sh, sensor_thread(sh.clone())),
        spawn("services", &sh, services_thread(sh.clone())),
        spawn("oled", &sh, oled_thread(sh.clone(), rx.ui)),
        spawn("rgb", &sh, rgb_thread(sh.clone())),
        spawn("power-key", &sh, power_key_thread(sh.clone())),
        spawn("vibration", &sh, vibration_thread(sh.clone())),
        spawn("ir", &sh, ir_thread(sh.clone())),
        spawn("nas-mcu", &sh, nas_button_thread(sh.clone())),
        spawn("ups", &sh, ups_thread(sh.clone(), rx.ups)),
        spawn("dispatch", &sh, dispatch_thread(sh.clone(), rx.dispatch)),
        spawn("socket", &sh, socket_thread(sh.clone(), listener)),
        spawn("influxdb", &sh, influx_thread(sh.clone())),
        spawn("http", &sh, {
            let s = sh.clone();
            move || crate::http::run(s.clone())
        }),
        spawn("mqtt", &sh, {
            let s = sh.clone();
            move || crate::mqtt::run(s.clone())
        }),
        spawn("nut", &sh, {
            let s = sh.clone();
            move || crate::nut::run(s.clone())
        }),
    ];
    let notifier = {
        let s = sh.clone();
        let mut nrx = Some(rx.notify);
        spawn("notify", &sh, move || {
            if let Some(r) = nrx.take() {
                let s2 = s.clone();
                notify::run(r, move || s2.cfg().notify.clone(), &s.stop);
            }
        })
    };

    let _ = sh.notify_tx.try_send((notify::build("daemon_started", sh.model.name), None));
    sd_notify(&format!("READY=1\nSTATUS={} ({})", model.name, model.id));
    let watchdog = std::env::var("WATCHDOG_USEC").ok().and_then(|v| v.parse::<u64>().ok()).map(|us| Duration::from_micros(us / 2));
    let mut last_ping = Instant::now();
    // Wake a few times per watchdog period; without a watchdog, only at signals.
    let _ = wake_rx.set_read_timeout(watchdog.map(|w| (w / 3).max(Duration::from_millis(100))));
    while !stop_flag.load(Ordering::Relaxed) {
        // Returns at a signal, or in time for the watchdog.
        let _ = (&wake_rx).read(&mut [0u8; 16]);
        if reload_flag.swap(false, Ordering::Relaxed) {
            if let Err(e) = sh.reload() {
                log::error!("reload failed, keeping the current settings: {}", e);
            }
        }
        if let Some(w) = watchdog {
            // Ping only while the fan loop is alive: a hung fan thread makes
            // systemd restart the daemon (and the fail-safe turns fans on).
            if last_ping.elapsed() >= w && unix_secs().saturating_sub(sh.fan_heartbeat.load(Ordering::Relaxed)) < 10 {
                sd_notify("WATCHDOG=1");
                last_ping = Instant::now();
            }
        }
    }
    log::info!("stopping");
    sd_notify("STOPPING=1");
    crate::util::request_stop(&sh.stop);
    let _ = sh.dispatch_tx.send(Dispatch::Wake);
    let _ = sh.notify_tx.try_send((notify::wake(), None));
    let _ = sh.ups_tx.send(UpsCmd::ApplySettings);
    sh.ui(UiCmd::Refresh);
    let _ = fan.join();
    threads.push(notifier);
    let deadline = Instant::now() + Duration::from_secs(5);
    for t in threads {
        while !t.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_command_lines() {
        assert!(is_pironman5_cmdline("/opt/pironman5/venv/bin/python3\0/opt/pironman5/venv/bin/pironman5\0start\0"));
        assert!(is_pironman5_cmdline("pironman5\0start\0"));
        assert!(is_pironman5_cmdline("/usr/bin/python3\0/usr/local/bin/pironman5\0"));
        assert!(!is_pironman5_cmdline("vim\0/opt/pironman5/config.json\0"));
        assert!(!is_pironman5_cmdline("sleep\0infinity\0/opt/pironman5/\0"));
        assert!(!is_pironman5_cmdline(""));
    }
}
