//! Services watched by other programs. Each writes one small JSON file per
//! service into a directory listed in `services.dirs`; casebmcd reads them for
//! the `services` OLED page, the status API, metrics and the `service_down` /
//! `service_up` events. casebmc never checks a service itself.
//!
//! The file `<dir>/<name>.json` (name: 1-32 of a-z, 0-9, `_`, `-`):
//!
//! ```json
//! { "state": "up", "checked": 1767225600, "since": 1767220000,
//!   "label": "dns", "detail": "2 containers running" }
//! ```
//!
//! Only `state` is required: `up`, `down`, `starting`, `stopping` or
//! `stopped` (left on purpose: never stale, not a problem). `checked` is the
//! Unix time of the writer's last check (default: the file's modification
//! time); after `services.stale_after` seconds without a newer one (or the
//! file's own `stale_after`, at most a week, for writers that report less
//! often) the service shows as `unknown`. Writers replace the file in one step (write a
//! temporary file in the same directory, then rename it); names starting with
//! `.` are skipped. Deleting the file removes the service. Symbolic links and
//! anything but a regular file are not read (the service shows as `unknown`).
//!
//! `values` is an object of what the writer wants custom OLED pages to show
//! (`services.list.NAME.values.KEY`): keys 1-32 of a-z, 0-9 and `_`, values
//! numbers, text (at most 64 characters) or true/false; at most 16. Other
//! entries are passed over. Values are kept only while the report is fresh.

use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// At most this many services (the first by name are kept).
pub const MAX_SERVICES: usize = 32;
/// Files larger than this are not read.
pub const MAX_FILE_BYTES: u64 = 8192;
pub const MAX_LABEL_CHARS: usize = 32;
pub const MAX_DETAIL_CHARS: usize = 128;
/// At most this many `values` per service (the first by key are kept).
pub const MAX_VALUES: usize = 16;
pub const MAX_VALUE_CHARS: usize = 64;
/// The longest `stale_after` a file may ask for (a week).
pub const MAX_STALE_AFTER: u64 = 7 * 86400;

/// The state casebmc shows. The order is the display order: problems first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Down,
    /// No valid, fresh report (stale, unreadable, or an unknown state word).
    Unknown,
    Starting,
    Stopping,
    Up,
    /// Stopped on purpose.
    Stopped,
}

impl State {
    pub const NAMES: &'static [&'static str] = &["up", "down", "starting", "stopping", "stopped"];

    /// A state word as writers send it (`unknown` is casebmc's own).
    pub fn parse(s: &str) -> Option<State> {
        Some(match s {
            "up" => State::Up,
            "down" => State::Down,
            "starting" => State::Starting,
            "stopping" => State::Stopping,
            "stopped" => State::Stopped,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            State::Down => "down",
            State::Unknown => "unknown",
            State::Starting => "starting",
            State::Stopping => "stopping",
            State::Up => "up",
            State::Stopped => "stopped",
        }
    }

    /// The word on the OLED.
    pub fn short(self) -> &'static str {
        match self {
            State::Down => "DOWN",
            State::Unknown => "?",
            State::Starting => "START",
            State::Stopping => "STOP",
            State::Up => "UP",
            State::Stopped => "OFF",
        }
    }

    /// Down or unknown: raises `service_down`, drawn inverted on the OLED.
    pub fn is_problem(self) -> bool {
        matches!(self, State::Down | State::Unknown)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Service {
    /// The file name without `.json`.
    pub name: String,
    /// What the OLED shows (`label` in the file, else the name).
    pub label: String,
    pub state: State,
    /// The state word in the file, when it had one.
    pub reported: Option<String>,
    /// The writer's own explanation.
    pub detail: String,
    /// Why the state is `unknown`.
    pub error: Option<String>,
    pub since: Option<u64>,
    pub checked: Option<u64>,
    pub file: String,
    /// The writer's values for custom pages (empty unless fresh).
    pub values: BTreeMap<String, Value>,
}

/// Every service, by name, with counts per state.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Services {
    pub total: usize,
    pub up: usize,
    pub down: usize,
    pub unknown: usize,
    pub starting: usize,
    pub stopping: usize,
    pub stopped: usize,
    /// Down plus unknown.
    pub problems: usize,
    /// Sorted by name.
    pub list: Vec<Service>,
}

impl Services {
    pub fn from_list(mut list: Vec<Service>) -> Services {
        list.sort_by(|a, b| a.name.cmp(&b.name));
        let n = |s: State| list.iter().filter(|x| x.state == s).count();
        Services {
            total: list.len(),
            up: n(State::Up),
            down: n(State::Down),
            unknown: n(State::Unknown),
            starting: n(State::Starting),
            stopping: n(State::Stopping),
            stopped: n(State::Stopped),
            problems: list.iter().filter(|x| x.state.is_problem()).count(),
            list,
        }
    }

    /// Services that are meant to run (all but `stopped`).
    pub fn watched(&self) -> usize {
        self.total - self.stopped
    }

    /// Problems first, then by label (the OLED order).
    pub fn display_order(&self) -> Vec<&Service> {
        let mut v: Vec<&Service> = self.list.iter().collect();
        v.sort_by(|a, b| a.state.cmp(&b.state).then_with(|| a.label.cmp(&b.label)));
        v
    }
}

/// Whether `s` can name a service (the file name without `.json`).
pub fn is_service_name(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Control characters become spaces; at most `max` characters.
fn clean(s: &str, max: usize) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(max).collect::<String>().trim().to_string()
}

fn is_value_key(k: &str) -> bool {
    (1..=32).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The usable entries of a file's `values`.
fn values(v: Option<&Value>) -> BTreeMap<String, Value> {
    let Some(Value::Object(m)) = v else { return BTreeMap::new() };
    m.iter()
        .filter(|(k, _)| is_value_key(k))
        .filter_map(|(k, v)| {
            let v = match v {
                Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => v.clone(),
                Value::Bool(_) => v.clone(),
                Value::String(s) => Value::String(s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_VALUE_CHARS).collect()),
                _ => return None,
            };
            Some((k.clone(), v))
        })
        .take(MAX_VALUES)
        .collect()
}

fn unix(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64)),
        _ => None,
    }
}

/// Reads one file's contents into a service. `mtime` stands in for a
/// missing `checked`; `stale_after` 0 means never stale.
pub fn parse(name: &str, file: &str, data: Result<&[u8], String>, mtime: Option<u64>, now: u64, stale_after: u64) -> Service {
    let mut s = Service {
        name: name.into(),
        label: name.into(),
        state: State::Unknown,
        reported: None,
        detail: String::new(),
        error: None,
        since: None,
        checked: mtime,
        file: file.into(),
        values: BTreeMap::new(),
    };
    let v: Value = match data.and_then(|d| serde_json::from_slice(d).map_err(|e| format!("not valid JSON ({})", e))) {
        Ok(v @ Value::Object(_)) => v,
        Ok(_) => {
            s.error = Some("not a JSON object".into());
            return s;
        }
        Err(e) => {
            s.error = Some(e);
            return s;
        }
    };
    if let Some(l) = v.get("label").and_then(Value::as_str).map(|l| clean(l, MAX_LABEL_CHARS)).filter(|l| !l.is_empty()) {
        s.label = l;
    }
    if let Some(d) = v.get("detail").and_then(Value::as_str) {
        s.detail = clean(d, MAX_DETAIL_CHARS);
    }
    s.since = unix(v.get("since"));
    s.checked = unix(v.get("checked")).or(mtime);
    let word = match v.get("state") {
        Some(Value::String(w)) => w.as_str(),
        Some(_) => {
            s.error = Some("`state` is not a string".into());
            return s;
        }
        None => {
            s.error = Some("no `state`".into());
            return s;
        }
    };
    s.reported = Some(clean(word, 16));
    let Some(state) = State::parse(word) else {
        s.error = Some(format!("unknown state `{}` ({})", clean(word, 16), State::NAMES.join(", ")));
        return s;
    };
    // A writer that reports less often than `services.stale_after` says so.
    let stale_after = unix(v.get("stale_after")).map_or(stale_after, |x| x.min(MAX_STALE_AFTER));
    if state != State::Stopped && stale_after > 0 {
        match s.checked {
            Some(c) if now.saturating_sub(c) > stale_after => {
                s.error = Some(format!("no report for {} s", now - c));
                return s;
            }
            None => {
                s.error = Some("no `checked` time".into());
                return s;
            }
            _ => {}
        }
    }
    s.state = state;
    s.values = values(v.get("values"));
    s
}

/// Opens without following a link and without waiting: a FIFO named like a
/// state file would otherwise block the reader (and with it every service's
/// state and staleness) until something writes to it.
fn read_limited(path: &Path) -> Result<(Vec<u8>, Option<u64>), String> {
    let f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|e| {
        if e.raw_os_error() == Some(libc::ELOOP) {
            "a symbolic link".to_string()
        } else {
            e.to_string()
        }
    })?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("larger than {} bytes", MAX_FILE_BYTES));
    }
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
    let mut buf = Vec::new();
    f.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok((buf, mtime))
}

/// Reads every directory. Returns the services and problems worth logging
/// (unreadable directories, duplicates, too many services).
pub fn scan(dirs: &[String], now: u64, stale_after: u64) -> (Services, Vec<String>) {
    let mut found: BTreeMap<String, Service> = BTreeMap::new();
    let mut notes = Vec::new();
    for dir in dirs {
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            // Writers often create their directory only when they start.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                notes.push(format!("services: cannot read {}: {}", dir, e));
                continue;
            }
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .filter(|n| !n.starts_with('.'))
            .filter_map(|n| n.strip_suffix(".json").map(String::from))
            .collect();
        names.sort();
        for name in names {
            let path = Path::new(dir).join(format!("{}.json", name));
            let file = path.display().to_string();
            if !is_service_name(&name) {
                notes.push(format!("services: skipped {} (names are 1-32 of a-z, 0-9, _ and -)", file));
                continue;
            }
            if let Some(first) = found.get(&name) {
                notes.push(format!("services: skipped {} (`{}` already comes from {})", file, name, first.file));
                continue;
            }
            let (data, mtime) = match read_limited(&path) {
                Ok((d, m)) => (Ok(d), m),
                Err(e) => (Err(format!("cannot read ({})", e)), None),
            };
            let s = parse(&name, &file, data.as_deref().map_err(|e| e.clone()), mtime, now, stale_after);
            found.insert(name, s);
        }
    }
    if found.len() > MAX_SERVICES {
        notes.push(format!("services: {} found, showing the first {} by name", found.len(), MAX_SERVICES));
    }
    (Services::from_list(found.into_values().take(MAX_SERVICES).collect()), notes)
}

/// Turns successive scans into events.
#[derive(Debug, Default)]
pub struct Tracker {
    /// Per service: a `service_down` not yet followed by `service_up`.
    alerted: HashMap<String, bool>,
}

impl Tracker {
    /// `(event, detail)` for every service that became a problem
    /// (`service_down`, also when first seen as one) and for every one of
    /// those that is up again (`service_up`, also after `starting` on the way).
    pub fn changes(&mut self, s: &Services) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        let mut next = HashMap::new();
        for svc in &s.list {
            let mut alerted = self.alerted.get(&svc.name).copied().unwrap_or(false);
            let why = svc.error.as_deref().unwrap_or(&svc.detail);
            let text = if why.is_empty() {
                format!("{}: {}", svc.name, svc.state.name())
            } else {
                format!("{}: {} ({})", svc.name, svc.state.name(), why)
            };
            if svc.state.is_problem() && !alerted {
                out.push(("service_down", text));
                alerted = true;
            } else if svc.state == State::Up && alerted {
                out.push(("service_up", text));
                alerted = false;
            }
            next.insert(svc.name.clone(), alerted);
        }
        self.alerted = next;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(json: &str, mtime: Option<u64>, now: u64) -> Service {
        parse("dns", "/run/x/dns.json", Ok(json.as_bytes()), mtime, now, 60)
    }

    #[test]
    fn parses_states_and_fields() {
        let s = p(r#"{"state":"up","checked":1000,"since":900,"label":"AdGuard\nHome","detail":"ok","extra":1}"#, None, 1030);
        assert_eq!(s.state, State::Up);
        assert_eq!((s.since, s.checked), (Some(900), Some(1000)));
        assert_eq!(s.label, "AdGuard Home");
        assert_eq!(s.detail, "ok");
        assert_eq!(s.error, None);
        for w in State::NAMES {
            assert_eq!(p(&format!(r#"{{"state":"{}","checked":1000}}"#, w), None, 1000).state.name(), *w);
        }
    }

    #[test]
    fn unknown_when_stale_or_invalid() {
        let stale = p(r#"{"state":"up","checked":1000}"#, None, 1061);
        assert_eq!(stale.state, State::Unknown);
        assert_eq!(stale.reported.as_deref(), Some("up"));
        assert!(stale.error.unwrap().contains("61 s"));
        // The modification time stands in for `checked`.
        assert_eq!(p(r#"{"state":"down"}"#, Some(1000), 1010).state, State::Down);
        assert_eq!(p(r#"{"state":"down"}"#, None, 1010).state, State::Unknown);
        // A stopped service never goes stale.
        assert_eq!(p(r#"{"state":"stopped","checked":1}"#, None, 99999).state, State::Stopped);
        for bad in [r#"{"state":"great","checked":1000}"#, r#"{"checked":1000}"#, r#"{"state":1}"#, "[1]", "{"] {
            let s = p(bad, Some(1000), 1000);
            assert_eq!(s.state, State::Unknown, "{}", bad);
            assert!(s.error.is_some());
        }
        let unread = parse("dns", "f", Err("cannot read (denied)".into()), None, 1000, 60);
        assert_eq!(unread.state, State::Unknown);
        // stale_after = 0: never stale.
        assert_eq!(parse("dns", "f", Ok(br#"{"state":"up","checked":1}"#), None, 99999, 0).state, State::Up);
        // A file's own stale_after wins (at most a week).
        assert_eq!(p(r#"{"state":"up","checked":1000,"stale_after":7200}"#, None, 5000).state, State::Up);
        assert_eq!(p(r#"{"state":"up","checked":1000,"stale_after":10}"#, None, 1020).state, State::Unknown);
        assert_eq!(p(r#"{"state":"up","checked":0,"stale_after":99999999}"#, None, 8 * 86400).state, State::Unknown);
    }

    #[test]
    fn values_for_custom_pages() {
        let s = p(
            r#"{"state":"up","checked":1000,"values":{"queries":1234,"ratio":12.5,"ip":"100.64.0.1","on":true,
                "name":"a\nb","Bad":1,"a.b":2,"list":[1],"obj":{"x":1},"none":null}}"#,
            None,
            1000,
        );
        let keys: Vec<&str> = s.values.keys().map(String::as_str).collect();
        assert_eq!(keys, ["ip", "name", "on", "queries", "ratio"]);
        assert_eq!(s.values["queries"], serde_json::json!(1234));
        assert_eq!(s.values["name"], serde_json::json!("a b"));
        // Stale or not an object: none.
        assert!(p(r#"{"state":"up","checked":1000,"values":{"q":1}}"#, None, 1061).values.is_empty());
        assert!(p(r#"{"state":"up","checked":1000,"values":[1]}"#, None, 1000).values.is_empty());
        let many: Vec<String> = (0..40).map(|i| format!(r#""k{:02}":"{}""#, i, "x".repeat(100))).collect();
        let s = p(&format!(r#"{{"state":"up","checked":1000,"values":{{{}}}}}"#, many.join(",")), None, 1000);
        assert_eq!(s.values.len(), MAX_VALUES);
        assert_eq!(s.values["k00"].as_str().unwrap().chars().count(), MAX_VALUE_CHARS);
    }

    #[test]
    fn long_text_is_cut() {
        let long = "x".repeat(500);
        let s = p(&format!(r#"{{"state":"up","checked":1000,"label":"{0}","detail":"{0}"}}"#, long), None, 1000);
        assert_eq!(s.label.chars().count(), MAX_LABEL_CHARS);
        assert_eq!(s.detail.chars().count(), MAX_DETAIL_CHARS);
    }

    #[test]
    fn fifos_and_links_do_not_block() {
        let d = tempfile::tempdir().unwrap();
        let fifo = d.path().join("pipe.json");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: c is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        fs::write(d.path().join("real.txt"), r#"{"state":"up","checked":1000}"#).unwrap();
        std::os::unix::fs::symlink(d.path().join("real.txt"), d.path().join("link.json")).unwrap();
        fs::write(d.path().join("dns.json"), r#"{"state":"up","checked":1000}"#).unwrap();
        let (s, _) = scan(&[d.path().display().to_string()], 1000, 60);
        let get = |n: &str| s.list.iter().find(|x| x.name == n).unwrap();
        assert_eq!(get("dns").state, State::Up);
        assert_eq!(get("pipe").state, State::Unknown);
        assert!(get("pipe").error.as_deref().unwrap().contains("not a regular file"));
        assert_eq!(get("link").state, State::Unknown);
        assert!(get("link").error.as_deref().unwrap().contains("symbolic link"));
    }

    #[test]
    fn scans_directories() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        fs::write(a.path().join("dns.json"), r#"{"state":"up","checked":1000}"#).unwrap();
        fs::write(a.path().join("proxy.json"), r#"{"state":"down","checked":1000}"#).unwrap();
        fs::write(a.path().join(".proxy.json"), "{").unwrap();
        fs::write(a.path().join("notes.txt"), "x").unwrap();
        fs::write(a.path().join("Bad Name.json"), "{}").unwrap();
        fs::write(a.path().join("big.json"), vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        fs::write(b.path().join("dns.json"), r#"{"state":"down","checked":1000}"#).unwrap();
        fs::write(b.path().join("web-1.json"), r#"{"state":"stopped"}"#).unwrap();
        let dirs = [a.path().display().to_string(), b.path().display().to_string(), "/nonexistent/casebmc".into()];
        let (s, notes) = scan(&dirs, 1010, 60);
        let names: Vec<&str> = s.list.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["big", "dns", "proxy", "web-1"]);
        assert_eq!(s.list[1].state, State::Up, "the first directory wins");
        assert_eq!(s.list[0].state, State::Unknown);
        assert!(s.list[0].error.as_deref().unwrap().contains("larger"));
        assert_eq!((s.total, s.up, s.down, s.unknown, s.stopped, s.problems, s.watched()), (4, 1, 1, 1, 1, 2, 3));
        assert_eq!(notes.len(), 2, "{:?}", notes);
        let order: Vec<&str> = s.display_order().iter().map(|x| x.name.as_str()).collect();
        assert_eq!(order, ["proxy", "big", "dns", "web-1"]);
    }

    #[test]
    fn at_most_max_services() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..MAX_SERVICES + 3 {
            fs::write(d.path().join(format!("s{:02}.json", i)), r#"{"state":"stopped"}"#).unwrap();
        }
        let (s, notes) = scan(&[d.path().display().to_string()], 0, 60);
        assert_eq!(s.total, MAX_SERVICES);
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn events_on_change() {
        let svc = |state| Service {
            name: "dns".into(),
            label: "dns".into(),
            state,
            reported: None,
            detail: String::new(),
            error: None,
            since: None,
            checked: None,
            file: String::new(),
            values: BTreeMap::new(),
        };
        let mut t = Tracker::default();
        let mut step = |s: State| t.changes(&Services::from_list(vec![svc(s)])).into_iter().map(|(e, _)| e).collect::<Vec<_>>();
        assert_eq!(step(State::Starting), Vec::<&str>::new());
        assert_eq!(step(State::Up), Vec::<&str>::new());
        assert_eq!(step(State::Down), ["service_down"]);
        assert_eq!(step(State::Unknown), Vec::<&str>::new());
        assert_eq!(step(State::Starting), Vec::<&str>::new());
        assert_eq!(step(State::Up), ["service_up"], "recovered through starting");
        assert_eq!(step(State::Up), Vec::<&str>::new());
        assert_eq!(step(State::Unknown), ["service_down"]);
        assert_eq!(step(State::Up), ["service_up"]);
        let mut t2 = Tracker::default();
        assert_eq!(t2.changes(&Services::from_list(vec![svc(State::Down)]))[0].0, "service_down", "a problem at first sight");
    }
}
