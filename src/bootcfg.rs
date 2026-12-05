//! `config.txt` handling: which lines a model needs, whether they are in
//! effect, and a safe way to add them.
//!
//! Lines are added in one block marked `# casebmc begin` / `# casebmc end`
//! under an explicit `[all]`, so they never land inside a `[pi4]`-style
//! conditional section. The file is replaced atomically after a backup.

use std::path::{Path, PathBuf};

pub const BEGIN: &str = "# casebmc begin (managed by `casebmc bootcfg`)";
pub const END: &str = "# casebmc end";

pub const CONFIG_CANDIDATES: &[&str] = &["/boot/firmware/config.txt", "/boot/config.txt"];
/// Overlay sources shipped by the package (`.dts`; a `.dtbo` there is used
/// as it is).
pub const OVERLAY_SOURCE: &str = "/usr/share/casebmc/overlays";
/// Overlays compiled by `casebmc bootcfg apply` (as root). Outside the
/// daemon's own state directory: what lands on the boot partition must not
/// be writable by the daemon account.
pub const OVERLAY_STORE: &str = "/var/lib/casebmc-boot/overlays";

pub fn find_config(root: &Path) -> Option<PathBuf> {
    CONFIG_CANDIDATES.iter().map(|c| root.join(c.trim_start_matches('/'))).find(|p| p.is_file())
}

fn norm(line: &str) -> String {
    line.split('#').next().unwrap_or("").chars().filter(|c| !c.is_whitespace()).collect()
}

/// Whether a `[filter]` section applies to a Raspberry Pi 5.
fn section_applies(filter: &str) -> bool {
    matches!(filter.to_ascii_lowercase().as_str(), "all" | "pi5" | "board-type=0x17")
}

/// The lines in effect on a Pi 5 (normalised), with `dtparam=a=1,b=2` split.
pub fn effective_lines(text: &str) -> Vec<String> {
    let mut active = true;
    let mut out = Vec::new();
    for raw in text.lines() {
        let l = raw.trim();
        if let Some(f) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            active = section_applies(f.trim());
            continue;
        }
        if !active {
            continue;
        }
        let n = norm(l);
        if n.is_empty() {
            continue;
        }
        if let Some(params) = n.strip_prefix("dtparam=") {
            for p in params.split(',') {
                out.push(format!("dtparam={}", p));
            }
        } else {
            out.push(n);
        }
    }
    out
}

/// Lines of `wanted` that are not in effect.
pub fn missing<'a>(text: &str, wanted: &[&'a str]) -> Vec<&'a str> {
    let have = effective_lines(text);
    wanted
        .iter()
        .copied()
        .filter(|w| {
            let n = norm(w);
            if have.contains(&n) {
                return false;
            }
            // `dtparam=i2c_arm=on` is also written `dtparam=i2c=on`.
            !(n == "dtparam=i2c_arm=on" && have.iter().any(|h| h == "dtparam=i2c=on"))
        })
        .collect()
}

/// Lines left by pironman5 / PiPower 5 installers.
pub fn upstream_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| {
            let n = norm(l);
            n.starts_with("dtoverlay=sunfounder-pironman5") || n.starts_with("dtoverlay=sunfounder-pipower5")
        })
        .map(String::from)
        .collect()
}

/// Removes the casebmc block (markers included).
pub fn remove_block(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    let mut skipped_all = false;
    for l in text.lines() {
        let t = l.trim();
        if t == BEGIN {
            inside = true;
            // Drop the `[all]` we put right before the block.
            if out.ends_with("[all]\n") && !skipped_all {
                out.truncate(out.len() - "[all]\n".len());
                skipped_all = true;
            }
            continue;
        }
        if inside {
            if t == END {
                inside = false;
            }
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// The new file text with the missing lines added (an existing casebmc block
/// is rewritten). Returns `None` when nothing is missing and no block exists.
pub fn apply(text: &str, wanted: &[&str]) -> Option<String> {
    let base = remove_block(text);
    let need = missing(&base, wanted);
    if need.is_empty() {
        return if base.trim_end() == text.trim_end() { None } else { Some(base) };
    }
    let mut out = base;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("\n[all]\n");
    out.push_str(BEGIN);
    out.push('\n');
    for l in need {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str(END);
    out.push('\n');
    if out == text {
        None
    } else {
        Some(out)
    }
}

/// Overlays named in `wanted` that casebmc provides (`casebmc-*`).
pub fn own_overlays(wanted: &[&str]) -> Vec<String> {
    wanted
        .iter()
        .filter_map(|l| l.strip_prefix("dtoverlay="))
        .map(|o| o.split(',').next().unwrap_or(o).to_string())
        .filter(|o| o.starts_with("casebmc-"))
        .collect()
}

/// The overlays directory the firmware reads for `config` (with `text`, its
/// content): next to it, under `os_prefix` if one is set.
pub fn overlay_dir(config: &Path, text: &str) -> PathBuf {
    let base = config.parent().unwrap_or(Path::new("/"));
    let prefix = effective_lines(text).iter().rev().find_map(|l| l.strip_prefix("os_prefix=").map(String::from)).unwrap_or_default();
    // `os_prefix` is a directory ("current/") or a name prefix; only a
    // directory changes where `overlays/` is.
    match prefix.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() && !dir.split('/').any(|c| c == "..") => base.join(dir).join("overlays"),
        _ => base.join("overlays"),
    }
}

/// Copies a compiled overlay into the overlays directory of `config`
/// (`text` its content). Uses a `.dtbo` from the package or the store, and
/// otherwise compiles the package's `.dts` into the store with `dtc`.
pub fn install_overlay(root: &Path, config: &Path, text: &str, name: &str, dry_run: bool) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    let dtbo_name = format!("{}.dtbo", name);
    let store = root.join(OVERLAY_STORE.trim_start_matches('/'));
    let src_dir = root.join(OVERLAY_SOURCE.trim_start_matches('/'));
    let dst_dir = overlay_dir(config, text);
    if !dst_dir.is_dir() {
        return Err(format!("{} does not exist; is {} the boot configuration?", dst_dir.display(), config.display()));
    }
    let mut compiled = [src_dir.join(&dtbo_name), store.join(&dtbo_name)].into_iter().find(|p| p.is_file());
    if compiled.is_none() {
        let dts = src_dir.join(format!("{}.dts", name));
        if !dts.is_file() {
            return Err(format!("overlay {} not found in {}", name, src_dir.display()));
        }
        let out = store.join(&dtbo_name);
        notes.push(format!("dtc -@ -I dts -O dtb -o {} {}", out.display(), dts.display()));
        if !dry_run {
            std::fs::create_dir_all(&store).map_err(|e| e.to_string())?;
            let st = std::process::Command::new("dtc")
                .args(["-@", "-q", "-I", "dts", "-O", "dtb", "-o"])
                .arg(&out)
                .arg(&dts)
                .status()
                .map_err(|e| format!("cannot run dtc ({}); install the device-tree-compiler package", e))?;
            if !st.success() {
                return Err(format!("dtc failed for {}", dts.display()));
            }
        }
        compiled = Some(out);
    }
    let compiled = compiled.expect("set above");
    let dst = dst_dir.join(&dtbo_name);
    notes.push(format!("copy {} -> {}", compiled.display(), dst.display()));
    if !dry_run {
        let data = std::fs::read(&compiled).map_err(|e| format!("{}: {}", compiled.display(), e))?;
        crate::util::atomic_write(&dst, &data, 0o644).map_err(|e| format!("{}: {}", dst.display(), e))?;
    }
    Ok(notes)
}

/// Writes `text` to `path` after copying the old file to `/var/backups/casebmc/`.
pub fn write_with_backup(root: &Path, path: &Path, text: &str) -> Result<PathBuf, String> {
    let old = std::fs::read(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let dir = root.join("var/backups/casebmc");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "config.txt".into());
    let backup = dir.join(format!("{}.{}", name, crate::util::unix_secs()));
    std::fs::write(&backup, &old).map_err(|e| format!("{}: {}", backup.display(), e))?;
    crate::util::atomic_write(path, text.as_bytes(), 0o644).map_err(|e| format!("{}: {}", path.display(), e))?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WANT: &[&str] = &["dtparam=i2c_arm=on", "dtparam=spi=on", "gpio=6=op,dh"];

    #[test]
    fn overlays_follow_the_config_and_os_prefix() {
        let c = Path::new("/boot/firmware/config.txt");
        assert_eq!(
            overlay_dir(
                c,
                "dtparam=spi=on
"
            ),
            Path::new("/boot/firmware/overlays")
        );
        assert_eq!(
            overlay_dir(
                c,
                "os_prefix=current/
"
            ),
            Path::new("/boot/firmware/current/overlays")
        );
        assert_eq!(
            overlay_dir(
                c,
                "os_prefix=new-
"
            ),
            Path::new("/boot/firmware/overlays")
        );
        assert_eq!(
            overlay_dir(
                c,
                "os_prefix=../x/
"
            ),
            Path::new("/boot/firmware/overlays")
        );
        assert_eq!(
            overlay_dir(
                c,
                "[pi4]
os_prefix=old/
"
            ),
            Path::new("/boot/firmware/overlays")
        );
    }

    #[test]
    fn sections_matter() {
        let t = "dtparam=audio=on\n[pi4]\ndtparam=spi=on\n[all]\ndtparam=i2c_arm=on,spi=off\n";
        assert_eq!(missing(t, WANT), vec!["dtparam=spi=on", "gpio=6=op,dh"]);
        let t = "[pi5]\ndtparam=spi=on\ngpio=6=op,dh\n[all]\ndtparam=i2c=on # comment\n";
        assert!(missing(t, WANT).is_empty());
    }

    #[test]
    fn apply_appends_under_all_and_is_idempotent() {
        let t = "dtparam=audio=on\n[cm4]\notg_mode=1\n";
        let once = apply(t, WANT).unwrap();
        assert!(once.contains("[cm4]\notg_mode=1\n\n[all]\n# casebmc begin"));
        assert!(missing(&once, WANT).is_empty());
        assert_eq!(apply(&once, WANT), None, "nothing to do the second time");
        let back = remove_block(&once);
        assert_eq!(back.trim_end(), t.trim_end());
    }

    #[test]
    fn block_is_rewritten() {
        let t = "dtparam=spi=on\n";
        let a = apply(t, &["dtparam=i2c_arm=on"]).unwrap();
        let b = apply(&a, &["dtparam=i2c_arm=on", "gpio=6=op,dh"]).unwrap();
        assert_eq!(b.matches(BEGIN).count(), 1);
        assert!(b.contains("gpio=6=op,dh") && b.contains("dtparam=i2c_arm=on"));
    }

    #[test]
    fn leftovers() {
        let t = "dtoverlay=sunfounder-pironman5\n  dtoverlay=sunfounder-pipower5 \ndtoverlay=gpio-ir\n";
        assert_eq!(upstream_lines(t).len(), 2);
        assert_eq!(own_overlays(&["dtoverlay=casebmc-hat-power", "dtoverlay=dwc2,dr_mode=host"]), vec!["casebmc-hat-power"]);
    }
}
