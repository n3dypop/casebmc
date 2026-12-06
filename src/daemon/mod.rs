//! casebmcd: shared state, the start and stop of the daemon and the
//! supervision of its threads. The control handlers are in `handle`, the
//! threads in `threads`.
//!
//! Every hardware function runs on its own thread, so a stuck I2C bus or a
//! slow mail server never delays the fan loop. Threads that panic are
//! restarted; the fan thread turns the fans on whenever it stops.

mod handle;
mod power;
mod socket;
mod threads;

use power::run_action;
use socket::{bind_socket, socket_thread};
use threads::*;

// Shared with the submodules, which start with `use super::*` (or
// `use crate::daemon::*` for the threads).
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
use crate::oled::custom;
use crate::oled::{pages, Frame, Ssd1306, Ui, UiCmd};
use crate::rgb::{self, I2cRgb, Rgb, Ws2812};
use crate::sensors::{Collector, Snapshot};
use crate::services::{self, Services};
use crate::sync::sleep_unless;
use crate::ups::{self, Backend, Monitor, PowerTest, UpsStatus};
use crate::util::unix_secs;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::io::{BufReader, Read, Write};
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
    /// False while the runtime state could not be read: `config set` then
    /// refuses to save, so that it does not overwrite `state.toml`.
    state_read: AtomicBool,
    config: RwLock<Arc<Config>>,
    pub stop: AtomicBool,
    pub started: Instant,
    pub snap: RwLock<Arc<Snapshot>>,
    /// Service states read from `services.dirs`.
    pub services: RwLock<Arc<Services>>,
    pub fan: RwLock<FanStatus>,
    /// Milliseconds from `started` to the last fan loop pass (the watchdog
    /// follows it; monotonic, so clock changes do not matter).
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
    /// The HTTP listener while it runs (see `http::stop`).
    pub http_server: Mutex<Option<Arc<tiny_http::Server>>>,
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
        opts: &Options,
        model: &'static Model,
        note: Option<String>,
        layers: Layers,
        state_read: bool,
        cfg: Config,
        socket: String,
    ) -> (Arc<Shared>, Receivers) {
        let (ui_tx, ui) = mpsc::sync_channel(32);
        let (dispatch_tx, dispatch) = mpsc::channel();
        let (ups_tx, ups) = mpsc::channel();
        let (notify_tx, notify) = mpsc::sync_channel(64);
        let history = History::new(cfg.history.retention, cfg.history.interval);
        let sh = Shared {
            paths: opts.paths.clone(),
            simulate: opts.simulate,
            model,
            model_note: note,
            socket,
            layers: Mutex::new(layers),
            state_read: AtomicBool::new(state_read),
            config: RwLock::new(Arc::new(cfg)),
            stop: AtomicBool::new(false),
            started: Instant::now(),
            snap: RwLock::new(Arc::new(Snapshot::default())),
            services: RwLock::new(Arc::new(Services::default())),
            fan: RwLock::new(FanStatus::default()),
            fan_heartbeat: AtomicU64::new(0),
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
            http_server: Mutex::new(None),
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

    /// Milliseconds since the daemon started (monotonic).
    pub fn uptime_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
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
        crate::sync::notify_change();
    }

    /// Applies a change to the layers, validates the result and (if `persist`)
    /// saves the runtime layer. Nothing changes when validation fails.
    pub fn change_config(&self, f: impl FnOnce(&mut Layers) -> Result<(), String>, persist: bool) -> Result<(), String> {
        let mut layers = self.layers.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = layers.clone();
        f(&mut next)?;
        let cfg = next.build(self.model.defaults)?;
        if persist {
            if !self.state_read.load(Ordering::Relaxed) {
                return Err(format!(
                    "{} could not be read at start, so changes are not saved over it; fix it and run `casebmc config reload` first",
                    self.paths.state.display()
                ));
            }
            next.save_state(&self.paths.state).map_err(|e| format!("cannot save {}: {}", self.paths.state.display(), e))?;
        }
        *layers = next;
        self.install(cfg);
        Ok(())
    }

    /// Reads the files again. Returns the changed settings that need a restart.
    pub fn reload(&self) -> Result<Vec<String>, String> {
        let old = self.cfg();
        // Read under the same lock as `config set`, so a change saved just
        // before is not undone by an older read.
        self.change_config(
            |l| {
                *l = Layers::load(&self.paths)?;
                Ok(())
            },
            false,
        )?;
        self.state_read.store(true, Ordering::Relaxed);
        let restart = config::restart_changes(&old, &self.cfg());
        if restart.is_empty() {
            log::info!("configuration reloaded");
        } else {
            log::warn!("configuration reloaded; {} take effect after a restart", restart.join(", "));
        }
        Ok(restart)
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
    let mut state_read = true;
    let layers = match Layers::load(&opts.paths) {
        Ok(l) => l,
        Err(e) => match Layers::load_state(&opts.paths.state) {
            // Keep the runtime changes, so a later `config set` adds to them.
            Ok(state) => {
                log::error!("{}; starting with built-in defaults and the runtime changes", e);
                Layers { state, ..Layers::empty() }
            }
            Err(se) => {
                log::error!(
                    "{}; starting with built-in defaults. Changes are not saved until `casebmc config reload` succeeds.",
                    if se == e { e } else { format!("{}; {}", e, se) }
                );
                state_read = false;
                Layers::empty()
            }
        },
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
        let procs = crate::pironman5::processes();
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
    let (sh, rx) = Shared::new(&opts, model, note, layers, state_read, cfg, socket);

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
            crate::sync::request_stop(&sh.stop);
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
        spawn("influxdb", &sh, {
            let s = sh.clone();
            move || crate::influx::run(s.clone())
        }),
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
        // The receiver stays outside the closure, so a restart after a
        // panic keeps reading the same queue.
        let nrx = rx.notify;
        spawn("notify", &sh, move || {
            let s2 = s.clone();
            notify::run(&nrx, move || s2.cfg().notify.clone(), &s.stop);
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
            if last_ping.elapsed() >= w && sh.uptime_ms().saturating_sub(sh.fan_heartbeat.load(Ordering::Relaxed)) < 10_000 {
                sd_notify("WATCHDOG=1");
                last_ping = Instant::now();
            }
        }
    }
    log::info!("stopping");
    sd_notify("STOPPING=1");
    crate::sync::request_stop(&sh.stop);
    let _ = sh.dispatch_tx.send(Dispatch::Wake);
    let _ = sh.notify_tx.try_send((notify::wake(), None));
    let _ = sh.ups_tx.send(UpsCmd::ApplySettings);
    sh.ui(UiCmd::Refresh);
    crate::http::stop(&sh);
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
