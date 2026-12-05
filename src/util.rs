//! Small helpers shared by every module.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Reads a sysfs/procfs file and trims trailing whitespace.
pub fn read_trim(path: impl AsRef<Path>) -> io::Result<String> {
    let s = fs::read_to_string(path)?;
    Ok(s.trim_end().to_string())
}

/// Reads a file holding one integer (sysfs style).
pub fn read_i64(path: impl AsRef<Path>) -> Option<i64> {
    read_trim(path).ok()?.trim().parse().ok()
}

/// Reads a file holding one unsigned integer, accepting `0x` hex.
pub fn read_u64_any(path: impl AsRef<Path>) -> Option<u64> {
    let s = read_trim(path).ok()?;
    parse_u64_any(s.trim())
}

pub fn parse_u64_any(s: &str) -> Option<u64> {
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

/// Writes a value to a sysfs attribute.
pub fn write_sysfs(path: impl AsRef<Path>, value: &str) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).open(path)?;
    f.write_all(value.as_bytes())
}

/// Writes `data` to `path` so that readers see either the old or the new
/// content, even across a power cut: temporary file in the same directory,
/// fsync, rename, fsync of the directory.
pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    // A new file with an unpredictable name that is never a link: the
    // directory may belong to someone else (a user's home, edited by root).
    let mut attempt = 0;
    let (tmp, mut f): (PathBuf, File) = loop {
        let suffix = random_bytes(6).map(|b| hex(&b)).unwrap_or_else(|_| format!("{}{}", std::process::id(), attempt));
        let tmp = dir.join(format!(".{}.tmp.{}", name.to_string_lossy(), suffix));
        match OpenOptions::new().write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).mode(mode).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 5 => attempt += 1,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// A limit on how many clients a listener serves at once.
#[derive(Clone)]
pub struct Slots(std::sync::Arc<std::sync::atomic::AtomicUsize>, usize);

/// Held while a client is served; frees its slot when dropped.
pub struct Slot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Slots {
    pub fn new(max: usize) -> Slots {
        Slots(Default::default(), max)
    }

    pub fn take(&self) -> Option<Slot> {
        use std::sync::atomic::Ordering;
        if self.0.fetch_add(1, Ordering::SeqCst) >= self.1 {
            self.0.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(self.0.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn unix_time() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn unix_time_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Local time as `YYYY-MM-DD hh:mm:ss`.
pub fn local_datetime(secs: u64) -> String {
    let t = secs as libc::time_t;
    // SAFETY: zeroed tm is a valid out-parameter for localtime_r.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: t and tm are valid for the call.
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Wakes the threads sleeping in [`sleep_unless`] when a stop is requested.
static STOP_WAKE: (std::sync::Mutex<()>, std::sync::Condvar) = (std::sync::Mutex::new(()), std::sync::Condvar::new());

/// Counts configuration changes, for [`sleep_until_change`].
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A pipe that becomes readable for good at a stop, so that threads blocked
/// in `poll` on a device return at once ([`poll_in`]).
static STOP_PIPE: std::sync::OnceLock<[libc::c_int; 2]> = std::sync::OnceLock::new();

fn stop_pipe() -> [libc::c_int; 2] {
    *STOP_PIPE.get_or_init(|| {
        let mut fds = [-1; 2];
        // SAFETY: fds has room for the two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            fds = [-1; 2];
        }
        fds
    })
}

/// Sets `stop` and wakes every thread in [`sleep_unless`] and [`poll_in`] at once.
pub fn request_stop(stop: &std::sync::atomic::AtomicBool) {
    let _g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    STOP_WAKE.1.notify_all();
    let w = stop_pipe()[1];
    if w >= 0 {
        // SAFETY: writes one byte from a valid buffer.
        unsafe { libc::write(w, b"x".as_ptr().cast(), 1) };
    }
}

/// Wakes the threads in [`sleep_until_change`]: the configuration changed.
pub fn notify_change() {
    let _g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    STOP_WAKE.1.notify_all();
}

/// Like [`sleep_unless`], but also returns (true) as soon as the
/// configuration changes. For threads that wait for a feature to be enabled.
pub fn sleep_until_change(stop: &std::sync::atomic::AtomicBool, total: Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    let mut g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    let seen = CHANGES.load(std::sync::atomic::Ordering::SeqCst);
    loop {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline || CHANGES.load(std::sync::atomic::Ordering::SeqCst) != seen {
            return true;
        }
        g = STOP_WAKE.1.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Waits until `fd` is readable, `timeout` passes or a stop is requested.
/// Returns the `revents` of `fd`: 0 after a timeout, a stop or a signal.
pub fn poll_in(fd: libc::c_int, timeout: Duration) -> io::Result<libc::c_short> {
    let mut pfd =
        [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: stop_pipe()[0], events: libc::POLLIN, revents: 0 }];
    // SAFETY: two valid pollfds (poll ignores a negative fd).
    let r = unsafe { libc::poll(pfd.as_mut_ptr(), 2, timeout.as_millis().min(i32::MAX as u128) as i32) };
    if r < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted { Ok(0) } else { Err(e) };
    }
    Ok(pfd[0].revents)
}

/// Sleeps for `total` unless a stop is requested with [`request_stop`]
/// (returns false then). Blocks without polling: an idle thread wakes once
/// per call, not every few milliseconds.
pub fn sleep_unless(stop: &std::sync::atomic::AtomicBool, total: Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    // The flag is checked under the lock request_stop takes, so a stop
    // between the check and the wait is never missed.
    let mut g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        g = STOP_WAKE.1.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Formats a byte count with binary units: `1.5G`, `512M`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "K", "M", "G", "T", "P"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{}{}", bytes, UNITS[0])
    } else if v >= 100.0 {
        format!("{:.0}{}", v, UNITS[i])
    } else if v >= 10.0 {
        format!("{:.1}{}", v, UNITS[i])
    } else {
        format!("{:.2}{}", v, UNITS[i])
    }
}

/// Parses `#rrggbb` or `rrggbb`.
pub fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

pub fn c_to_f(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

/// Compares two byte strings in constant time (for API tokens).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hostname() -> String {
    read_trim("/proc/sys/kernel/hostname").unwrap_or_else(|_| "localhost".into())
}

/// Reads a secret from a file, ignoring a trailing newline. Files readable by
/// group or others are refused unless `allow_group` (systemd credentials and
/// root-owned files given to the service group are fine).
pub fn read_secret(path: &Path) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path)?;
    if meta.mode() & 0o007 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is readable by others; chmod o-rwx it", path.display())));
    }
    let s = fs::read_to_string(path)?;
    Ok(s.trim_end_matches(['\n', '\r']).to_string())
}

/// Finds a secret: `$CREDENTIALS_DIRECTORY/<name>` (systemd LoadCredential=)
/// first, then the configured file.
pub fn find_secret(cred_name: &str, file: Option<&Path>) -> Option<String> {
    if let Ok(dir) = std::env::var("CREDENTIALS_DIRECTORY") {
        let p = Path::new(&dir).join(cred_name);
        if let Ok(s) = fs::read_to_string(&p) {
            return Some(s.trim_end_matches(['\n', '\r']).to_string());
        }
    }
    let p = file?;
    // Callers read secrets on every use (HTTP requests, reconnects): log a
    // failure once, and again only when it changes or after a success.
    static WARNED: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());
    let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    match read_secret(p) {
        Ok(s) => {
            warned.retain(|(q, _)| q != p);
            Some(s)
        }
        Err(e) => {
            let msg = e.to_string();
            if !warned.iter().any(|(q, m)| q == p && *m == msg) {
                log::warn!("cannot read secret {}: {}", p.display(), msg);
                warned.retain(|(q, _)| q != p);
                warned.push((p.to_path_buf(), msg));
            }
            None
        }
    }
}

/// Random bytes from the kernel.
pub fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    let mut f = File::open("/dev/urandom")?;
    io::Read::read_exact(&mut f, &mut buf)?;
    Ok(buf)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_format() {
        assert_eq!(format_bytes(512), "512B");
        assert_eq!(format_bytes(1536), "1.50K");
        assert_eq!(format_bytes(30 * 1024 * 1024 * 1024), "30.0G");
        assert_eq!(format_bytes(500 * 1024 * 1024 * 1024), "500G");
    }

    #[test]
    fn color() {
        assert_eq!(parse_color("#0a1aff"), Some((0x0a, 0x1a, 0xff)));
        assert_eq!(parse_color("ff00ff"), Some((255, 0, 255)));
        assert_eq!(parse_color("#fff"), None);
        assert_eq!(parse_color("#gg0000"), None);
    }

    #[test]
    fn atomic() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.toml");
        atomic_write(&p, b"one", 0o600).unwrap();
        atomic_write(&p, b"two", 0o600).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn hexnum() {
        assert_eq!(parse_u64_any("0x50005"), Some(0x50005));
        assert_eq!(parse_u64_any("12"), Some(12));
    }

    #[test]
    fn stop_wakes_sleepers() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let stop = Arc::new(AtomicBool::new(false));
        assert!(sleep_unless(&stop, Duration::from_millis(5)));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let r = sleep_unless(&s2, Duration::from_secs(30));
            (r, start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(50));
        request_stop(&stop);
        let (r, took) = t.join().unwrap();
        assert!(!r);
        assert!(took < Duration::from_secs(5));
    }

    #[test]
    fn change_wakes_waiters() {
        use std::sync::atomic::AtomicBool;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let r = sleep_until_change(&s2, Duration::from_secs(30));
            (r, start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(50));
        notify_change();
        let (r, took) = t.join().unwrap();
        assert!(r);
        assert!(took < Duration::from_secs(5));
    }
}
