//! Small helpers shared by every module.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Reads one line of at most `max` bytes into `line` (cleared first).
/// Returns `Ok(false)` at end of input and an error for a longer line, so
/// that the limit applies to each line rather than to the whole stream.
pub fn read_line_bounded(r: &mut impl io::BufRead, line: &mut String, max: u64) -> io::Result<bool> {
    line.clear();
    let n = io::BufRead::read_line(&mut io::Read::take(&mut *r, max), line)?;
    if n as u64 >= max && !line.ends_with('\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    Ok(n > 0)
}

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
    atomic_write_owned(path, data, mode, None)
}

/// [`atomic_write`], with the file's group set before it takes the
/// place of the old one (owner: the caller, usually root).
pub fn atomic_write_owned(path: &Path, data: &[u8], mode: u32, gid: Option<libc::gid_t>) -> io::Result<()> {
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
        if let Some(g) = gid {
            use std::os::fd::AsRawFd;
            // SAFETY: f is an open file; -1 keeps the owner. The mode is set
            // again because the umask applied to it (the group must read).
            if unsafe { libc::fchown(f.as_raw_fd(), u32::MAX, g) } != 0 || unsafe { libc::fchmod(f.as_raw_fd(), mode) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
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

pub fn unix_time() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn unix_time_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A time in the local time zone.
#[derive(Debug, Clone, Copy)]
pub struct LocalTime {
    pub year: i32,
    /// 1-12.
    pub mon: i32,
    pub mday: i32,
    pub hour: i32,
    pub min: i32,
    pub sec: i32,
    /// 0 = Sunday.
    pub wday: usize,
}

impl LocalTime {
    /// `secs` (Unix time) in the local time zone.
    pub fn at(secs: u64) -> LocalTime {
        let t = secs as libc::time_t;
        // SAFETY: zeroed tm is a valid out-parameter for localtime_r.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: t and tm are valid for the call.
        unsafe { libc::localtime_r(&t, &mut tm) };
        LocalTime {
            year: tm.tm_year + 1900,
            mon: tm.tm_mon + 1,
            mday: tm.tm_mday,
            hour: tm.tm_hour,
            min: tm.tm_min,
            sec: tm.tm_sec,
            wday: tm.tm_wday.clamp(0, 6) as usize,
        }
    }

    pub fn now() -> LocalTime {
        LocalTime::at(unix_secs())
    }

    /// `YYYY-MM-DD`.
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.mon, self.mday)
    }

    /// `hh:mm:ss`.
    pub fn time(&self) -> String {
        format!("{:02}:{:02}:{:02}", self.hour, self.min, self.sec)
    }
}

/// Local time as `YYYY-MM-DD hh:mm:ss`.
pub fn local_datetime(secs: u64) -> String {
    let t = LocalTime::at(secs);
    format!("{} {}", t.date(), t.time())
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
/// others are refused; group read is allowed (root-owned files given to the
/// service's group).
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
    #[test]
    fn bounded_lines() {
        let data = format!("{}\n{}\nshort\n", "a".repeat(10), "b".repeat(10));
        let mut r = std::io::BufReader::new(data.as_bytes());
        let mut line = String::new();
        // Each line is limited on its own, so many lines can pass.
        assert!(super::read_line_bounded(&mut r, &mut line, 11).unwrap());
        assert!(super::read_line_bounded(&mut r, &mut line, 11).unwrap());
        assert!(super::read_line_bounded(&mut r, &mut line, 11).unwrap());
        assert_eq!(line, "short\n");
        assert!(!super::read_line_bounded(&mut r, &mut line, 11).unwrap());
        let mut r = std::io::BufReader::new("toolongline\n".as_bytes());
        assert!(super::read_line_bounded(&mut r, &mut line, 5).is_err());
    }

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
}
