//! Kiosk mode for a screen attached to the Pi (the Pro Max 4.3" display):
//! a full-screen browser on the read-only status page.
//!
//! Only an XDG autostart entry for the current desktop user is written.
//! Display-manager autologin is left to the administrator (raspi-config).

use std::path::PathBuf;

pub const ENTRY: &str = "casebmc-kiosk.desktop";

pub fn autostart_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|c| c.join("autostart"))
}

pub fn desktop_entry(url: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=casebmc status\nComment=Full-screen casebmc status page\nExec=casebmc kiosk launch --url {}\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n",
        url
    )
}

pub fn default_url(listen: &str) -> String {
    let port = listen.rsplit(':').next().unwrap_or("8371");
    format!("http://127.0.0.1:{}/", port)
}

pub fn enable(url: &str) -> Result<PathBuf, String> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Err("run this as the desktop user, not root".into());
    }
    let dir = autostart_dir().ok_or("no HOME")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    let p = dir.join(ENTRY);
    crate::util::atomic_write(&p, desktop_entry(url).as_bytes(), 0o644).map_err(|e| format!("{}: {}", p.display(), e))?;
    Ok(p)
}

pub fn disable() -> Result<Option<PathBuf>, String> {
    let p = autostart_dir().ok_or("no HOME")?.join(ENTRY);
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(Some(p)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {}", p.display(), e)),
    }
}

fn in_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Browser command line for `url`.
pub fn browser_command(url: &str) -> Option<Vec<String>> {
    for b in ["chromium-browser", "chromium", "google-chrome"] {
        if in_path(b) {
            return Some(
                [
                    b,
                    "--kiosk",
                    "--noerrdialogs",
                    "--disable-infobars",
                    "--incognito",
                    "--no-first-run",
                    "--check-for-update-interval=31536000",
                    url,
                ]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            );
        }
    }
    if in_path("firefox") {
        return Some(vec!["firefox".into(), "--kiosk".into(), url.into()]);
    }
    None
}

/// Waits for the status page to answer, then runs the browser.
pub fn launch(url: &str) -> Result<(), String> {
    let argv = browser_command(url).ok_or("no browser found (chromium, google-chrome or firefox)")?;
    let hostport = url.trim_start_matches("http://").split('/').next().unwrap_or("127.0.0.1:8371").to_string();
    for _ in 0..60 {
        if std::net::TcpStream::connect(&hostport).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let st = std::process::Command::new(&argv[0]).args(&argv[1..]).status().map_err(|e| format!("{}: {}", argv[0], e))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("{} exited with {}", argv[0], st))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry() {
        assert_eq!(default_url("127.0.0.1:9000"), "http://127.0.0.1:9000/");
        assert!(desktop_entry("http://127.0.0.1:8371/").contains("Exec=casebmc kiosk launch --url http://127.0.0.1:8371/"));
    }
}
