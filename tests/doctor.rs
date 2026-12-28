//! Doctor helpers, against temporary roots.

use casebmc::doctor::{logind_power_key, Check, Level};

fn write(root: &std::path::Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[test]
fn power_key_missing() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(logind_power_key(dir.path()), None);
}

#[test]
fn power_key_main_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "etc/systemd/logind.conf", "[Login]\n#HandlePowerKey=poweroff\n  HandlePowerKey= ignore \n");
    assert_eq!(logind_power_key(dir.path()).as_deref(), Some("ignore"));
}

#[test]
fn power_key_dropins_override_in_order() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "etc/systemd/logind.conf", "HandlePowerKey=poweroff\n");
    write(dir.path(), "usr/lib/systemd/logind.conf.d/a.conf", "HandlePowerKey=reboot\n");
    write(dir.path(), "etc/systemd/logind.conf.d/b.conf", "HandlePowerKey=suspend\n");
    write(dir.path(), "etc/systemd/logind.conf.d/c.conf", "HandlePowerKey=ignore\n");
    write(dir.path(), "etc/systemd/logind.conf.d/d.txt", "HandlePowerKey=halt\n");
    assert_eq!(logind_power_key(dir.path()).as_deref(), Some("ignore"));
}

#[test]
fn check_serializes_without_empty_fix() {
    let ok = Check { name: "n".into(), level: Level::Ok, detail: "d".into(), fix: None };
    let fail = Check { name: "m".into(), level: Level::Fail, detail: "e".into(), fix: Some("do it".into()) };
    let v = serde_json::to_value(&ok).unwrap();
    assert_eq!(v["level"], "ok");
    assert!(v.get("fix").is_none());
    let v = serde_json::to_value(&fail).unwrap();
    assert_eq!(v["level"], "fail");
    assert_eq!(v["fix"], "do it");
}
