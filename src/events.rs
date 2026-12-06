//! Events (things that happen) and actions (what casebmc does about them).
//! The mapping between the two is the `[events]` table of the config.

use serde::{Deserialize, Deserializer, Serialize};

/// Event names accepted in `[events]`.
pub const EVENTS: &[&str] = &[
    "button.click",
    "button.double_click",
    "button.long_press",
    "button.long_press_released",
    "button.very_long_press",
    "button.very_long_press_released",
    "vibration",
    "ups.power_disconnected",
    "ups.power_restored",
    "ups.battery_activated",
    "ups.low_battery",
    "ups.power_insufficient",
    "ups.critical_battery",
    "ups.board_shutdown_low_battery",
    "ups.board_shutdown_button",
    "ups.board_shutdown_low_voltage",
    "fan_stalled",
    "temperature_critical",
    "undervoltage",
    "disk_full",
    "service_down",
    "service_up",
];

pub fn is_known_event(name: &str) -> bool {
    EVENTS.contains(&name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    None,
    /// Turn the display on (without changing page).
    OledWake,
    /// Wake if asleep, otherwise go to the next page.
    OledWakeNext,
    OledNext,
    OledPrev,
    OledShowShutdown,
    OledOff,
    OledToggle,
    /// Wake and show the `services` page (only wake when it is not in `oled.pages`).
    OledShowServices,
    RgbToggle,
    /// Orderly shutdown, respecting inhibitors if configured.
    Shutdown,
    /// Shutdown that ignores inhibitors (battery about to run out).
    ShutdownCritical,
    Reboot,
}

impl Action {
    pub const NAMES: &'static [&'static str] = &[
        "none",
        "oled_wake",
        "oled_wake_next",
        "oled_next",
        "oled_prev",
        "oled_show_shutdown",
        "oled_off",
        "oled_toggle",
        "oled_show_services",
        "rgb_toggle",
        "shutdown",
        "shutdown_critical",
        "reboot",
    ];

    pub fn parse(s: &str) -> Option<Action> {
        Some(match s.trim() {
            "none" | "" => Action::None,
            "oled_wake" => Action::OledWake,
            // Upstream name.
            "oled_wake_next" | "oled_wake_page_next" => Action::OledWakeNext,
            "oled_next" => Action::OledNext,
            "oled_prev" | "oled_page_prev" => Action::OledPrev,
            "oled_show_shutdown" | "oled_show_shutdown_screen" => Action::OledShowShutdown,
            "oled_off" | "oled_clear_screen" => Action::OledOff,
            "oled_toggle" => Action::OledToggle,
            "oled_show_services" => Action::OledShowServices,
            "rgb_toggle" => Action::RgbToggle,
            "shutdown" => Action::Shutdown,
            "shutdown_critical" => Action::ShutdownCritical,
            "reboot" => Action::Reboot,
            _ => return None,
        })
    }

    /// The name in the TOML and in `casebmc action`.
    pub fn name(self) -> &'static str {
        match self {
            Action::None => "none",
            Action::OledWake => "oled_wake",
            Action::OledWakeNext => "oled_wake_next",
            Action::OledNext => "oled_next",
            Action::OledPrev => "oled_prev",
            Action::OledShowShutdown => "oled_show_shutdown",
            Action::OledOff => "oled_off",
            Action::OledToggle => "oled_toggle",
            Action::OledShowServices => "oled_show_services",
            Action::RgbToggle => "rgb_toggle",
            Action::Shutdown => "shutdown",
            Action::ShutdownCritical => "shutdown_critical",
            Action::Reboot => "reboot",
        }
    }

    pub fn is_power(self) -> bool {
        matches!(self, Action::Shutdown | Action::ShutdownCritical | Action::Reboot)
    }
}

/// Accepts the names `parse` does: the upstream aliases, and "" for none.
impl<'de> Deserialize<'de> for Action {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Action::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("unknown action `{}` ({})", s, Action::NAMES.join(", "))))
    }
}

/// Something that happened, with a short human-readable detail.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub name: String,
    pub detail: String,
    pub time: u64,
}

impl Event {
    pub fn new(name: &str, detail: impl Into<String>) -> Event {
        Event { name: name.into(), detail: detail.into(), time: crate::util::unix_secs() }
    }

    /// The name used for notifications (`ups.low_battery` -> `low_battery`).
    pub fn notify_name(&self) -> &str {
        match self.name.as_str() {
            "ups.critical_battery" | "ups.board_shutdown_low_battery" => "battery_critical_shutdown",
            "ups.board_shutdown_low_voltage" => "battery_voltage_critical_shutdown",
            n => n.strip_prefix("ups.").unwrap_or(n),
        }
    }
}

/// Recent events, kept in memory for `casebmc events`.
pub struct EventLog {
    items: std::collections::VecDeque<Event>,
    cap: usize,
}

impl EventLog {
    pub fn new(cap: usize) -> Self {
        EventLog { items: Default::default(), cap }
    }

    pub fn push(&mut self, e: Event) {
        if self.items.len() == self.cap {
            self.items.pop_front();
        }
        self.items.push_back(e);
    }

    pub fn recent(&self, n: usize) -> Vec<Event> {
        self.items.iter().rev().take(n).rev().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for n in Action::NAMES {
            assert_eq!(Action::parse(n).map(Action::name), Some(*n));
        }
        assert_eq!(Action::parse("oled_wake_page_next"), Some(Action::OledWakeNext));
        assert_eq!(Action::parse("explode"), None);
    }

    #[test]
    fn notify_names() {
        assert_eq!(Event::new("ups.low_battery", "").notify_name(), "low_battery");
        assert_eq!(Event::new("ups.critical_battery", "").notify_name(), "battery_critical_shutdown");
        assert_eq!(Event::new("fan_stalled", "").notify_name(), "fan_stalled");
    }

    #[test]
    fn log_cap() {
        let mut l = EventLog::new(2);
        for i in 0..3 {
            l.push(Event::new("vibration", i.to_string()));
        }
        let r = l.recent(10);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].detail, "1");
    }
}
