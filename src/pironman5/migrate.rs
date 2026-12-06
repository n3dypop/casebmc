//! Import of a pironman5 `config.json` (`/opt/pironman5/config.json`) into
//! casebmc settings. Secrets are never put into the TOML: the SMTP password
//! is returned separately so that it can go to a 0640 file.

use serde_json::Value as J;
use toml::Value as T;

pub const UPSTREAM_CONFIG: &str = "/opt/pironman5/config.json";
pub const UPSTREAM_VARIANT: &str = "/opt/pironman5/.variant";

#[derive(Debug, Default)]
pub struct Migration {
    /// Settings as a TOML table.
    pub settings: toml::Table,
    pub smtp_password: Option<String>,
    /// Keys that were understood but have no casebmc equivalent, and why.
    pub skipped: Vec<String>,
    /// Keys not recognised at all.
    pub unknown: Vec<String>,
}

fn set(t: &mut toml::Table, key: &str, v: T) {
    let mut root = T::Table(std::mem::take(t));
    let _ = crate::config::set_path(&mut root, key, v);
    if let T::Table(x) = root {
        *t = x;
    }
}

fn int(v: &J) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)).or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn boolean(v: &J) -> Option<bool> {
    v.as_bool().or_else(|| v.as_i64().map(|i| i != 0)).or_else(|| match v.as_str()?.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    })
}

fn string_list(v: &J) -> Option<Vec<T>> {
    match v {
        J::Array(a) => Some(a.iter().filter_map(|x| x.as_str()).map(|s| T::String(s.to_string())).collect()),
        J::String(s) => Some(s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| T::String(s.to_string())).collect()),
        _ => None,
    }
}

/// Converts the upstream JSON (`{"system": {...}}`, or the older `{"auto": {...}}`).
pub fn convert(json: &J, variant: Option<&str>) -> Migration {
    let mut m = Migration::default();
    if let Some(v) = variant.and_then(crate::model::find) {
        set(&mut m.settings, "model", T::String(v.id.into()));
    }
    let Some(sys) = json.get("system").or_else(|| json.get("auto")).and_then(|s| s.as_object()) else {
        m.unknown.push("(no `system` section)".into());
        return m;
    };
    for (k, v) in sys {
        let t = &mut m.settings;
        let ok = match k.as_str() {
            "temperature_unit" => v.as_str().map(|s| set(t, "temperature_unit", T::String(s.to_ascii_uppercase()))).is_some(),
            "debug_level" => v
                .as_str()
                .and_then(crate::logger::parse_level)
                .map(|l| set(t, "log_level", T::String(l.as_str().to_ascii_lowercase())))
                .is_some(),
            "data_interval" => v.as_f64().map(|f| set(t, "data_interval", T::Float(f))).is_some(),
            "rgb_enable" => boolean(v).map(|b| set(t, "rgb.enable", T::Boolean(b))).is_some(),
            "rgb_color" => {
                v.as_str().map(|s| set(t, "rgb.color", T::String(format!("#{}", s.trim_start_matches('#').to_ascii_lowercase())))).is_some()
            }
            "rgb_brightness" => int(v).map(|i| set(t, "rgb.brightness", T::Integer(i.clamp(0, 100)))).is_some(),
            "rgb_speed" => int(v).map(|i| set(t, "rgb.speed", T::Integer(i.clamp(0, 100)))).is_some(),
            "rgb_style" => v.as_str().map(|s| set(t, "rgb.style", T::String(s.into()))).is_some(),
            "rgb_led_count" => int(v).map(|i| set(t, "rgb.led_count", T::Integer(i))).is_some(),
            "rgb_position" => {
                v.as_array().map(|a| set(t, "rgb.position", T::Array(a.iter().filter_map(int).map(T::Integer).collect()))).is_some()
            }
            "gpio_fan_mode" => int(v).map(|i| set(t, "fan.gpio_mode", T::Integer(i.clamp(0, 4)))).is_some(),
            "gpio_fan_pin" => int(v).map(|i| set(t, "fan.gpio_pin", T::Integer(i))).is_some(),
            "gpio_fan_led" => v.as_str().map(|s| set(t, "fan.led", T::String(s.to_ascii_lowercase()))).is_some(),
            "gpio_fan_led_pin" => int(v).map(|i| set(t, "fan.led_pin", T::Integer(i))).is_some(),
            "oled_enable" => boolean(v).map(|b| set(t, "oled.enable", T::Boolean(b))).is_some(),
            "oled_rotation" => int(v).map(|i| set(t, "oled.rotation", T::Integer(if i == 180 { 180 } else { 0 }))).is_some(),
            "oled_pages" => string_list(v)
                .map(|l| {
                    let pages: Vec<T> = l
                        .into_iter()
                        .map(|p| T::String(p.as_str().unwrap_or("").trim_start_matches("oled_page_").to_string()))
                        .filter(|p| crate::config::OLED_PAGES.contains(&p.as_str().unwrap_or("")))
                        .collect();
                    set(t, "oled.pages", T::Array(pages))
                })
                .is_some(),
            "oled_sleep_timeout" => int(v).map(|i| set(t, "oled.sleep_timeout", T::Integer(i.clamp(0, 3600)))).is_some(),
            "scroll_interval" | "oled_scroll_interval" => int(v).map(|i| set(t, "oled.scroll_interval", T::Integer(i.max(1)))).is_some(),
            "vibration_switch_pin" => int(v)
                .map(|i| {
                    set(t, "vibration.pin", T::Integer(i));
                    set(t, "vibration.enable", T::Boolean(true));
                })
                .is_some(),
            "vibration_switch_pull_up" => boolean(v).map(|b| set(t, "vibration.pull_up", T::Boolean(b))).is_some(),
            "shutdown_percentage" => int(v).map(|i| set(t, "ups.shutdown_percentage", T::Integer(i.clamp(5, 95)))).is_some(),
            "pipower5_buzzer_volume" => int(v).map(|i| set(t, "ups.buzzer_volume", T::Integer(i.clamp(0, 10)))).is_some(),
            "pipower5_buzz_on" => string_list(v).map(|l| set(t, "ups.buzz_on", T::Array(l))).is_some(),
            "pipower5_buzz_sequence" => v
                .as_object()
                .map(|o| {
                    for (ev, seq) in o {
                        if let Some(s) = seq.as_str().filter(|s| crate::ups::parse_sequence(s).is_some()) {
                            set(t, &format!("ups.buzz_sequences.{}", ev), T::String(s.into()));
                        }
                    }
                })
                .is_some(),
            "send_email_on" => string_list(v).map(|l| set(t, "notify.events", T::Array(l))).is_some(),
            "send_email_to" => string_list(v)
                .map(|l| {
                    if !l.is_empty() {
                        set(t, "notify.email.enable", T::Boolean(true));
                    }
                    set(t, "notify.email.to", T::Array(l))
                })
                .is_some(),
            "smtp_server" => v.as_str().map(|s| set(t, "notify.email.server", T::String(s.into()))).is_some(),
            "smtp_port" => int(v).map(|i| set(t, "notify.email.port", T::Integer(i))).is_some(),
            "smtp_email" => v
                .as_str()
                .map(|s| {
                    set(t, "notify.email.username", T::String(s.into()));
                    set(t, "notify.email.from", T::String(s.into()));
                })
                .is_some(),
            "smtp_security" => v
                .as_str()
                .map(|s| {
                    let sec = match s.to_ascii_lowercase().as_str() {
                        "tls" | "starttls" => "starttls",
                        "none" | "" => "none",
                        _ => "ssl",
                    };
                    set(t, "notify.email.security", T::String(sec.into()))
                })
                .is_some(),
            "smtp_password" => {
                m.smtp_password = v.as_str().filter(|s| !s.is_empty()).map(String::from);
                true
            }
            "database_retention_days" | "enable_history" => {
                m.skipped.push(format!("{}: history is kept in memory; use /metrics or the InfluxDB push for long-term storage", k));
                true
            }
            "rgb_led_count_min" | "oled_disk" | "oled_network_interface" | "oled_sleep" | "default_dashboard_page" => {
                m.skipped.push(format!("{}: no longer needed", k));
                true
            }
            k if k.starts_with("rgb_matrix") => {
                m.skipped.push(format!("{}: RGB matrix hardware is not supported", k));
                true
            }
            _ => false,
        };
        if !ok {
            m.unknown.push(k.clone());
        }
    }
    m
}

/// TOML text for the settings, with a header.
pub fn render(m: &Migration, source: &str) -> String {
    let mut s = format!("# Imported from {} by `casebmc pironman5 migrate`.\n", source);
    s.push_str("# The common settings with their defaults and a description: /usr/share/casebmc/examples/casebmc.toml\n");
    if m.smtp_password.is_some() {
        s.push_str("# The SMTP password is not stored here: put it in /etc/casebmc/smtp-password (mode 0640, group casebmc).\n");
    }
    s.push_str(&toml::to_string_pretty(&m.settings).unwrap_or_default());
    s
}

/// Checks rendered text the way the daemon loads a config file: parsed,
/// merged over the defaults of the model it names (generic for `auto`) and
/// validated. The error lists every problem.
pub fn check(text: &str) -> Result<(), String> {
    let value: toml::Value = toml::from_str(text).map_err(|e| e.to_string())?;
    let layers = crate::config::Layers::from_file(value);
    let id = layers.requested_model();
    let model =
        if id == "auto" { &crate::model::GENERIC } else { crate::model::find(&id).ok_or_else(|| format!("unknown model `{}`", id))? };
    layers.build(model.defaults).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_upstream_keys() {
        let j: J = serde_json::from_str(
            r##"{"system": {
                "temperature_unit": "F", "debug_level": "WARNING", "rgb_color": "0a1aff", "rgb_brightness": 150,
                "gpio_fan_mode": 3, "gpio_fan_led": "follow", "oled_pages": ["mix", "oled_page_disk", "bogus"],
                "oled_rotation": 90, "shutdown_percentage": 20, "smtp_password": "secret", "smtp_security": "tls",
                "send_email_to": "a@example.org", "smtp_server": "smtp.example.org", "pipower5_buzz_sequence": {"low_battery": "440,50"},
                "enable_history": true, "mystery": 1
            }}"##,
        )
        .unwrap();
        let m = convert(&j, Some("max"));
        let text = render(&m, "test");
        assert!(!text.contains("secret"));
        assert_eq!(m.smtp_password.as_deref(), Some("secret"));
        assert_eq!(m.unknown, vec!["mystery"]);
        let parsed: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(parsed["model"].as_str(), Some("max"));
        assert_eq!(parsed["log_level"].as_str(), Some("warn"));
        assert_eq!(parsed["rgb"]["brightness"].as_integer(), Some(100));
        assert_eq!(parsed["rgb"]["color"].as_str(), Some("#0a1aff"));
        assert_eq!(parsed["oled"]["pages"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["oled"]["rotation"].as_integer(), Some(0));
        assert_eq!(parsed["notify"]["email"]["security"].as_str(), Some("starttls"));
        // The result must be a valid casebmc config.
        check(&text).unwrap();
        assert!(check("model = \"max\"\n[oled]\nrotation = 90\n").is_err());
    }
}
