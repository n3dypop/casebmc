//! Configuration.
//!
//! The effective configuration is built from these layers, later ones winning:
//!
//! 1. built-in defaults, then the defaults of the case model;
//! 2. drop-ins of other packages, `/usr/lib/casebmc/casebmc.d/*.toml`;
//! 3. the administrator's file, `/etc/casebmc/casebmc.toml`;
//! 4. the administrator's drop-ins, `/etc/casebmc/casebmc.d/*.toml` (for
//!    settings kept elsewhere, such as a configuration repository). A file
//!    here also hides the package drop-in of the same name;
//! 5. the runtime state, `/var/lib/casebmc/state.toml`, which holds only the
//!    keys changed at run time with `casebmc config set` or the HTTP API.
//!
//! Drop-ins are read in name order; names starting with `.` and names not
//! ending in `.toml` are skipped. Tables merge key by key; any other value,
//! lists included, replaces the one below. casebmc never writes any of these
//! files but the state, which is written atomically and only when something
//! changes.

use crate::events::Action;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::Value;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/casebmc/casebmc.toml";
pub const DEFAULT_STATE_PATH: &str = "/var/lib/casebmc/state.toml";
pub const DEFAULT_SOCKET_PATH: &str = "/run/casebmc/casebmc.sock";
pub const DEFAULT_VENDOR_DIR: &str = "/usr/lib/casebmc/casebmc.d";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TempUnit {
    #[default]
    C,
    F,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// `auto` or one of the model ids (`casebmc model --list`).
    pub model: String,
    pub log_level: String,
    pub temperature_unit: TempUnit,
    /// Seconds between sensor readings (fan control always runs every second).
    pub data_interval: f64,
    pub hardware: HardwareConfig,
    pub fan: FanConfig,
    pub oled: OledConfig,
    pub rgb: RgbConfig,
    pub button: ButtonConfig,
    pub vibration: VibrationConfig,
    pub ir: IrConfig,
    /// Event name -> action name. See `events.rs`.
    pub events: BTreeMap<String, Action>,
    pub ups: UpsConfig,
    pub power: PowerConfig,
    pub notify: NotifyConfig,
    pub alerts: AlertConfig,
    pub services: ServicesConfig,
    /// `[server]` and `[host]`: tables of settings files from casebmc 0.5
    /// and older, ignored (accepted so that such files still load).
    #[serde(skip_serializing_if = "toml::Table::is_empty")]
    pub server: toml::Table,
    #[serde(skip_serializing_if = "toml::Table::is_empty")]
    pub host: toml::Table,
    pub disks: DiskConfig,
    pub network: NetworkConfig,
    pub history: HistoryConfig,
    pub api: ApiConfig,
    pub http: HttpConfig,
    pub mqtt: MqttConfig,
    pub nut: NutConfig,
    pub influxdb: InfluxConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: "auto".into(),
            log_level: "info".into(),
            temperature_unit: TempUnit::C,
            data_interval: 1.0,
            hardware: HardwareConfig::default(),
            fan: FanConfig::default(),
            oled: OledConfig::default(),
            rgb: RgbConfig::default(),
            button: ButtonConfig::default(),
            vibration: VibrationConfig::default(),
            ir: IrConfig::default(),
            events: BTreeMap::new(),
            ups: UpsConfig::default(),
            power: PowerConfig::default(),
            notify: NotifyConfig::default(),
            alerts: AlertConfig::default(),
            services: ServicesConfig::default(),
            server: toml::Table::new(),
            host: toml::Table::new(),
            disks: DiskConfig::default(),
            network: NetworkConfig::default(),
            history: HistoryConfig::default(),
            api: ApiConfig::default(),
            http: HttpConfig::default(),
            mqtt: MqttConfig::default(),
            nut: NutConfig::default(),
            influxdb: InfluxConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HardwareConfig {
    pub i2c_bus: u32,
    pub spi_device: String,
    /// `auto` finds the chip that drives the 40-pin header (pinctrl-rp1 on a Pi 5).
    pub gpio_chip: String,
}

impl Default for HardwareConfig {
    fn default() -> Self {
        HardwareConfig { i2c_bus: 1, spi_device: "/dev/spidev0.0".into(), gpio_chip: "auto".into() }
    }
}

/// GPIO case fan policy: the fan is on while the fan level is at least this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanMode {
    AlwaysOn = 0,
    Performance = 1,
    Cool = 2,
    Balanced = 3,
    Quiet = 4,
}

impl FanMode {
    pub const ALL: [FanMode; 5] = [FanMode::AlwaysOn, FanMode::Performance, FanMode::Cool, FanMode::Balanced, FanMode::Quiet];

    pub fn name(self) -> &'static str {
        match self {
            FanMode::AlwaysOn => "always_on",
            FanMode::Performance => "performance",
            FanMode::Cool => "cool",
            FanMode::Balanced => "balanced",
            FanMode::Quiet => "quiet",
        }
    }

    pub fn parse(s: &str) -> Option<FanMode> {
        let s = s.trim().to_ascii_lowercase().replace([' ', '-'], "_");
        if let Ok(n) = s.parse::<usize>() {
            return FanMode::ALL.get(n).copied();
        }
        FanMode::ALL.iter().copied().find(|m| m.name() == s)
    }
}

impl Serialize for FanMode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for FanMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(i64),
            S(String),
        }
        let raw = Raw::deserialize(d)?;
        let s = match raw {
            Raw::N(n) => n.to_string(),
            Raw::S(s) => s,
        };
        FanMode::parse(&s).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown fan mode `{}` (always_on, performance, cool, balanced, quiet or 0-4)", s))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PwmControl {
    /// The kernel thermal governor drives the Pi 5 fan. casebmc only raises
    /// it to `pwm_min_level`.
    Kernel,
    /// casebmc's curve (`up`/`down`) drives the Pi 5 fan as well. Without the
    /// kernel's user_space governor (Raspberry Pi kernels have none) it can
    /// only raise the fan above the kernel's level, never lower it.
    Casebmc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TempSource {
    Cpu,
    Nvme,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedMode {
    Follow,
    On,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FanConfig {
    pub pwm_control: PwmControl,
    pub gpio_mode: FanMode,
    /// BCM number of the case fan output; negative disables it.
    pub gpio_pin: i32,
    pub gpio_active_low: bool,
    pub led: LedMode,
    /// BCM number of the fan LED output; negative disables it.
    pub led_pin: i32,
    pub temperature_source: TempSource,
    /// The Pi 5 fan never runs below this level (0-4: off, low, medium, high, full).
    pub pwm_min_level: u8,
    /// Rising thresholds (°C) for levels 1..=4. Empty: the kernel's trip points.
    pub up: Vec<f64>,
    /// Falling thresholds (°C) for levels 1..=4: level k is left when below
    /// `down[k-1]`. Empty: the kernel's trip points less their hysteresis.
    pub down: Vec<f64>,
    /// Warn when the PWM fan should spin but reports 0 RPM for this long (0 disables).
    pub stall_seconds: u64,
}

impl Default for FanConfig {
    fn default() -> Self {
        FanConfig {
            pwm_control: PwmControl::Kernel,
            gpio_mode: FanMode::AlwaysOn,
            gpio_pin: -1,
            gpio_active_low: false,
            led: LedMode::Follow,
            led_pin: -1,
            temperature_source: TempSource::Cpu,
            pwm_min_level: 0,
            up: Vec::new(),
            down: Vec::new(),
            stall_seconds: 15,
        }
    }
}

pub const OLED_PAGES: &[&str] = &["mix", "performance", "ips", "disk", "battery", "input", "rpi_power", "clock", "system", "services"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OledConfig {
    pub enable: bool,
    /// 0 or 180.
    pub rotation: u32,
    pub pages: Vec<String>,
    /// Seconds between rotating entries inside a page (IPs, disks).
    pub scroll_interval: u64,
    /// Seconds without interaction before the display turns off; 0 keeps it on.
    pub sleep_timeout: u64,
    /// Seconds between automatic page changes; 0 keeps the page until a button press.
    pub page_interval: u64,
    pub show_ipv6: bool,
    /// `auto` (0x3C then 0x3D) or an address like `0x3c`.
    pub address: String,
    /// 0-255.
    pub contrast: u8,
    /// Seconds between one-pixel moves of the whole picture, against
    /// burn-in; 0 never moves it.
    pub pixel_shift: u64,
    /// Pages of your own, by name: list the name in `pages` to show one.
    pub custom: BTreeMap<String, CustomPage>,
}

/// A page drawn from a list of items, in order, on a 128x64 frame
/// (x to the right, y down, both from 0 at the top left).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomPage {
    pub items: Vec<OledItem>,
}

/// The names `font` takes, as in the TOML.
pub const OLED_FONTS: &[&str] = &["tiny", "small", "medium", "large"];

/// tiny (4x6), small (6x10), medium (7x13 bold) or large (10x20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OledFont {
    Tiny,
    #[default]
    Small,
    Medium,
    Large,
}

/// Where `x` is on a text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OledAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// One drawing step. Text is a template: `{name}` or `{name:format}` puts in
/// a value (`casebmc oled vars` lists them).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OledItem {
    Text {
        x: i32,
        y: i32,
        text: String,
        /// tiny (4x6), small (6x10), medium (7x13 bold) or large (10x20).
        #[serde(default)]
        font: OledFont,
        /// left, center or right: where `x` is on the text.
        #[serde(default)]
        align: OledAlign,
    },
    /// A frame filled to `(value - min) / (max - min)`.
    Bar {
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        /// A variable name, such as `system.cpu_percent`.
        value: String,
        #[serde(default)]
        min: f64,
        #[serde(default = "default_bar_max")]
        max: f64,
    },
    Icon {
        x: i32,
        y: i32,
        name: String,
    },
    Line {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
    },
    Rect {
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        #[serde(default)]
        fill: bool,
    },
    /// A PBM bitmap (P1 or P4, at most 128x64) from /etc/casebmc/oled/;
    /// its black pixels light up.
    Image {
        x: i32,
        y: i32,
        file: String,
    },
}

fn default_bar_max() -> f64 {
    100.0
}

/// Whether `s` can name a custom page or a user variable.
pub fn is_simple_name(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl Default for OledConfig {
    fn default() -> Self {
        OledConfig {
            enable: true,
            rotation: 0,
            pages: vec!["mix".into(), "performance".into(), "ips".into(), "disk".into()],
            scroll_interval: 3,
            sleep_timeout: 10,
            page_interval: 0,
            show_ipv6: false,
            address: "auto".into(),
            contrast: 0xCF,
            pixel_shift: 300,
            custom: BTreeMap::new(),
        }
    }
}

/// The names `rgb.style` takes, as in the TOML.
pub const RGB_STYLES: &[&str] = &["solid", "breathing", "flow", "flow_reverse", "rainbow", "rainbow_reverse", "hue_cycle"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RgbStyle {
    Solid,
    Breathing,
    /// One LED lit, moving along.
    Flow,
    FlowReverse,
    Rainbow,
    RainbowReverse,
    /// All LEDs one color, going round the hues.
    HueCycle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RgbConfig {
    pub enable: bool,
    pub style: RgbStyle,
    pub color: String,
    /// 0-100.
    pub brightness: u8,
    /// 0-100.
    pub speed: u8,
    pub led_count: u32,
    /// Physical order of the LEDs (index list); empty means 0..led_count.
    pub position: Vec<u32>,
    /// Override the color with the CPU temperature and blink on alerts.
    pub status_mode: bool,
    /// SPI clock for WS2812 (3 SPI bits per LED bit).
    pub spi_hz: u32,
    /// `eco` (15 frames a second, the default) or `high` (33).
    pub quality: RgbQuality,
    /// Treat `color` as a screen (sRGB) color and convert it for the LEDs,
    /// which are linear: without it, pale colors look almost white.
    pub gamma: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RgbQuality {
    /// Fewer frames for the animated styles: less CPU and fewer wakeups.
    Eco,
    /// Smoother animation.
    High,
}

impl Default for RgbConfig {
    fn default() -> Self {
        RgbConfig {
            enable: true,
            style: RgbStyle::Breathing,
            color: "#0a1aff".into(),
            brightness: 100,
            speed: 50,
            led_count: 4,
            position: Vec::new(),
            status_mode: false,
            spi_hz: 2_500_000,
            quality: RgbQuality::Eco,
            gamma: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ButtonConfig {
    /// Grab the Pi 5 power key exclusively so logind never sees it. Off by
    /// default: with `HandlePowerKey=ignore` and `HandlePowerKeyLongPress=poweroff`
    /// logind keeps a working long press even if casebmc is not running.
    pub grab: bool,
    pub double_click_ms: u64,
    pub long_press_ms: u64,
    pub very_long_press_ms: u64,
    /// evdev device name of the Pi 5 power key.
    pub device_name: String,
}

impl Default for ButtonConfig {
    fn default() -> Self {
        ButtonConfig { grab: false, double_click_ms: 300, long_press_ms: 2000, very_long_press_ms: 5000, device_name: "pwr_button".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VibrationConfig {
    pub enable: bool,
    /// BCM pin of the vibration switch; must be set when enabled.
    pub pin: i32,
    pub pull_up: bool,
    pub active_low: bool,
    /// Kernel debounce period.
    pub debounce_ms: u32,
    /// Ignore further taps for this long after one.
    pub holdoff_ms: u64,
}

impl Default for VibrationConfig {
    fn default() -> Self {
        VibrationConfig { enable: false, pin: -1, pull_up: true, active_low: true, debounce_ms: 20, holdoff_ms: 500 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct IrConfig {
    pub enable: bool,
    /// evdev device name created by the gpio-ir overlay.
    pub device_name: String,
    /// Linux key name (`KEY_POWER`, `KEY_UP`...) or numeric code -> action.
    pub keys: BTreeMap<String, Action>,
}

impl Default for IrConfig {
    fn default() -> Self {
        IrConfig { enable: false, device_name: "gpio_ir_recv".into(), keys: BTreeMap::new() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpsBackend {
    /// Driver sysfs if loaded, otherwise direct I2C, otherwise off.
    Auto,
    Sysfs,
    I2c,
    Off,
}

pub const UPS_BUZZ_EVENTS: &[&str] = &[
    "battery_activated",
    "low_battery",
    "power_disconnected",
    "power_restored",
    "power_insufficient",
    "battery_critical_shutdown",
    "battery_voltage_critical_shutdown",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpsConfig {
    pub backend: UpsBackend,
    pub i2c_address: u16,
    /// Battery percentage at which the system shuts down while on battery.
    /// Written to the board at every start so it never falls back to 10 %.
    pub shutdown_percentage: u8,
    /// Consecutive readings needed before a power state change is believed.
    pub confirm_samples: u32,
    /// Act on shutdown requests raised by the board itself.
    pub honor_board_request: bool,
    /// Battery design capacity, used for the runtime estimate.
    pub capacity_mah: u32,
    /// 0-10.
    pub buzzer_volume: u8,
    pub buzz_on: Vec<String>,
    /// Event name -> `freq,ms;freq,ms;...` (0 Hz is a rest).
    pub buzz_sequences: BTreeMap<String, String>,
    /// Discharge current (mA) above which external power counts as insufficient.
    pub insufficient_ma: i32,
}

impl Default for UpsConfig {
    fn default() -> Self {
        UpsConfig {
            backend: UpsBackend::Auto,
            i2c_address: 0x5C,
            shutdown_percentage: 10,
            confirm_samples: 3,
            honor_board_request: true,
            capacity_mah: 2000,
            buzzer_volume: 5,
            buzz_on: UPS_BUZZ_EVENTS.iter().map(|s| s.to_string()).collect(),
            buzz_sequences: BTreeMap::new(),
            insufficient_ma: 100,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PowerConfig {
    /// Let inhibitors (backups, package upgrades) delay a requested shutdown.
    pub respect_inhibitors: bool,
    /// Seconds to show "POWER OFF" before asking systemd to power off.
    pub shutdown_delay: u64,
    /// Print the command instead of running it (testing).
    pub dry_run: bool,
}

impl Default for PowerConfig {
    fn default() -> Self {
        PowerConfig { respect_inhibitors: true, shutdown_delay: 2, dry_run: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// TLS from the first byte (port 465).
    Ssl,
    /// STARTTLS (port 587). The certificate is always verified.
    Starttls,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EmailConfig {
    pub enable: bool,
    pub server: String,
    pub port: u16,
    pub security: SmtpSecurity,
    pub username: String,
    /// File holding the SMTP password (mode 0600 or 0640); systemd credential `smtp-password` wins.
    pub password_file: String,
    pub from: String,
    pub to: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for EmailConfig {
    fn default() -> Self {
        EmailConfig {
            enable: false,
            server: String::new(),
            port: 465,
            security: SmtpSecurity::Ssl,
            username: String::new(),
            password_file: "/etc/casebmc/smtp-password".into(),
            from: String::new(),
            to: Vec::new(),
            timeout_secs: 20,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WebhookConfig {
    pub enable: bool,
    pub url: String,
    /// Extra request headers, e.g. `Authorization`.
    pub headers: BTreeMap<String, String>,
    pub timeout_secs: u64,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        WebhookConfig { enable: false, url: String::new(), headers: BTreeMap::new(), timeout_secs: 10 }
    }
}

pub const NOTIFY_EVENTS: &[&str] = &[
    "power_disconnected",
    "power_restored",
    "battery_activated",
    "low_battery",
    "power_insufficient",
    "battery_critical_shutdown",
    "battery_voltage_critical_shutdown",
    "shutdown",
    "fan_stalled",
    "temperature_critical",
    "undervoltage",
    "disk_full",
    "service_down",
    "service_up",
    "daemon_started",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NotifyConfig {
    pub events: Vec<String>,
    /// The same event is sent at most once per this many seconds.
    pub min_interval_secs: u64,
    pub email: EmailConfig,
    pub webhook: WebhookConfig,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        NotifyConfig {
            events: vec![
                "power_disconnected".into(),
                "power_restored".into(),
                "low_battery".into(),
                "battery_critical_shutdown".into(),
                "battery_voltage_critical_shutdown".into(),
                "fan_stalled".into(),
                "temperature_critical".into(),
                "undervoltage".into(),
            ],
            min_interval_secs: 600,
            email: EmailConfig::default(),
            webhook: WebhookConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AlertConfig {
    /// CPU temperature (°C) that raises `temperature_critical`.
    pub temperature_critical: f64,
    /// Filesystem use (%) that raises `disk_full`; 0 disables.
    pub disk_full_percent: f64,
}

impl Default for AlertConfig {
    fn default() -> Self {
        AlertConfig { temperature_critical: 85.0, disk_full_percent: 95.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServicesConfig {
    /// Directories other programs write service states to (one `<name>.json`
    /// each, see `services.rs`); empty turns the feature off.
    pub dirs: Vec<String>,
    /// Seconds between reads of the directories.
    pub interval: u64,
    /// A service whose `checked` time is older than this many seconds shows
    /// as `unknown`; 0 never.
    pub stale_after: u64,
}

impl Default for ServicesConfig {
    fn default() -> Self {
        ServicesConfig { dirs: Vec::new(), interval: 5, stale_after: 60 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DiskConfig {
    /// Seconds between disk scans (sysfs and statvfs only, never wakes a disk).
    pub interval: u64,
    /// Device names to hide, e.g. `["mmcblk0boot0"]`.
    pub exclude: Vec<String>,
}

impl Default for DiskConfig {
    fn default() -> Self {
        DiskConfig { interval: 5, exclude: Vec::new() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NetworkConfig {
    /// Interfaces to show even if virtual.
    pub include: Vec<String>,
    /// Interfaces to hide.
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HistoryConfig {
    /// Keep recent samples in memory (never on disk).
    pub enable: bool,
    /// Seconds between stored samples.
    pub interval: u64,
    /// Seconds of history kept.
    pub retention: u64,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        HistoryConfig { enable: true, interval: 10, retention: 86_400 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApiConfig {
    pub socket: String,
}

impl Default for ApiConfig {
    fn default() -> Self {
        ApiConfig { socket: DEFAULT_SOCKET_PATH.into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    pub enable: bool,
    pub listen: String,
    /// File holding the bearer token (`casebmc token generate`).
    pub token_file: String,
    /// Serve `/metrics` without a token (read-only numbers).
    pub public_metrics: bool,
    /// Allow configuration changes and power actions over HTTP.
    pub allow_control: bool,
    /// Serve the small built-in status page at `/`.
    pub status_page: bool,
}

impl Default for HttpConfig {
    fn default() -> Self {
        HttpConfig {
            enable: false,
            listen: "127.0.0.1:8371".into(),
            token_file: "/etc/casebmc/api-token".into(),
            public_metrics: false,
            allow_control: false,
            status_page: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MqttConfig {
    pub enable: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password_file: String,
    pub client_id: String,
    pub topic_prefix: String,
    /// Publish Home Assistant discovery messages.
    pub discovery: bool,
    pub discovery_prefix: String,
    pub interval: u64,
}

impl Default for MqttConfig {
    fn default() -> Self {
        MqttConfig {
            enable: false,
            host: "localhost".into(),
            port: 1883,
            username: String::new(),
            password_file: "/etc/casebmc/mqtt-password".into(),
            client_id: String::new(),
            topic_prefix: "casebmc".into(),
            discovery: true,
            discovery_prefix: "homeassistant".into(),
            interval: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NutConfig {
    /// Serve a read-only subset of the NUT network protocol for the UPS.
    pub enable: bool,
    pub listen: String,
    pub ups_name: String,
}

impl Default for NutConfig {
    fn default() -> Self {
        NutConfig { enable: false, listen: "127.0.0.1:3493".into(), ups_name: "casebmc".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct InfluxConfig {
    /// Push samples in line protocol to an external InfluxDB.
    pub enable: bool,
    /// Full write URL, e.g. `http://host:8086/write?db=casebmc` (v1) or
    /// `http://host:8086/api/v2/write?org=o&bucket=b` (v2).
    pub url: String,
    /// File holding a token sent as `Authorization: Token <...>` (optional).
    pub token_file: String,
    pub measurement: String,
    pub interval: u64,
}

impl Default for InfluxConfig {
    fn default() -> Self {
        InfluxConfig { enable: false, url: String::new(), token_file: String::new(), measurement: "casebmc".into(), interval: 10 }
    }
}

mod layers;
mod validate;

pub use layers::*;
pub use validate::*;

#[cfg(test)]
mod tests {
    use super::validate::redact_url;
    use super::*;

    #[test]
    fn dropins_layer_in_order_and_mask() {
        let d = tempfile::tempdir().unwrap();
        let etc = d.path().join("etc");
        let vendor = d.path().join("vendor");
        std::fs::create_dir_all(etc.join("casebmc.d")).unwrap();
        std::fs::create_dir_all(&vendor).unwrap();
        let w = |p: PathBuf, s: &str| std::fs::write(p, s).unwrap();
        w(vendor.join("20-server.toml"), "[services]\ndirs = [\"/run/a\"]\nstale_after = 90\n");
        w(vendor.join("30-hidden.toml"), "[rgb]\ncolor = \"#ff0000\"\n");
        w(vendor.join("notes.txt"), "not toml at all [");
        w(etc.join("casebmc.toml"), "[services]\nstale_after = 100\n[rgb]\nbrightness = 40\n");
        w(etc.join("casebmc.d/30-hidden.toml"), "");
        w(etc.join("casebmc.d/50-site.toml"), "[services]\ndirs = [\"/run/b\"]\n[oled]\npages = [\"mix\", \"services\"]\n");
        w(etc.join("casebmc.d/.50-site.toml.swp"), "[");
        let paths = Paths { config: etc.join("casebmc.toml"), state: d.path().join("state.toml"), vendor };
        w(paths.state.clone(), "[rgb]\nbrightness = 10\n[http]\ntoken_file = \"/etc/shadow\"\n[api]\nsocket = \"/tmp/x\"\n");
        let l = Layers::load(&paths).unwrap();
        let names: Vec<String> = l.sources.iter().map(|s| Path::new(&s.name).file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["20-server.toml", "casebmc.toml", "30-hidden.toml", "50-site.toml"]);
        let model = crate::model::find("base").unwrap();
        let c = l.build(model.defaults).unwrap();
        assert_eq!(c.services.dirs, ["/run/b"], "a later list replaces an earlier one");
        assert_eq!(c.services.stale_after, 100, "the main file is above package drop-ins");
        assert_eq!(c.rgb.brightness, 10, "the runtime state wins");
        assert_eq!(c.http.token_file, "/etc/casebmc/api-token", "the state sets no secret file");
        assert_eq!(c.api.socket, DEFAULT_SOCKET_PATH, "nor anything else only the files set");
        assert_ne!(c.rgb.color, "#ff0000", "the empty site file hides the package drop-in");
        assert_eq!(c.oled.pages, ["mix", "services"]);
        let o = l.origins("services.stale_after", "base", model.defaults, "STATE");
        assert!(o[o.len() - 2].ends_with("20-server.toml") && o[o.len() - 1].ends_with("casebmc.toml"), "{:?}", o);
        assert_eq!(l.origins("rgb.brightness", "base", model.defaults, "STATE").last().unwrap(), "STATE");
        assert!(l.origins("fan.up", "base", "", "STATE").is_empty());
        assert_eq!(leaf_keys(&l.state), ["rgb.brightness"]);
        assert_eq!(l.dropin_names(&paths).len(), 3);
        // A wrong drop-in is named.
        w(etc.join("casebmc.d/60-bad.toml"), "[services]\ninterval = 0\n");
        let e = Layers::load(&paths).unwrap().build(model.defaults).unwrap_err();
        assert!(e.contains("60-bad.toml"), "{}", e);
        w(etc.join("casebmc.d/60-bad.toml"), "[services\n");
        assert!(Layers::load(&paths).unwrap_err().contains("60-bad.toml"));
    }

    #[test]
    fn defaults_are_valid() {
        assert!(validate(&Config::default()).is_empty(), "{:?}", validate(&Config::default()));
    }

    #[test]
    fn custom_oled_pages() {
        let ok: Config = toml::from_str(
            "[oled]\npages = [\"mix\", \"home\"]\n[[oled.custom.home.items]]\nkind = \"text\"\nx = 0\ny = 0\ntext = \"{hostname}\"\n",
        )
        .unwrap();
        assert!(validate(&ok).is_empty(), "{:?}", validate(&ok));
        let bad: Config = toml::from_str(
            "[oled]\npages = [\"nope\"]\n[oled.custom.clock]\nitems = []\n[oled.custom.Bad]\nitems = [{ kind = \"icon\", x = 0, y = 0, name = \"x\" }]\n",
        )
        .unwrap();
        let e = validate(&bad);
        assert_eq!(e.len(), 4, "{:?}", e);
    }

    #[test]
    fn every_model_builds() {
        for m in crate::model::MODELS {
            let cfg = Layers::empty().build(m.defaults).unwrap_or_else(|e| panic!("{}: {}", m.id, e));
            assert!(validate(&cfg).is_empty());
        }
    }

    #[test]
    fn layering_and_paths() {
        let mut l = Layers::empty();
        l.file = toml::from_str("[oled]\nrotation = 180\nsleep_timeout = 30\n").unwrap();
        set_path(&mut l.state, "oled.sleep_timeout", parse_value("0")).unwrap();
        let c = l.build("").unwrap();
        assert_eq!(c.oled.rotation, 180);
        assert_eq!(c.oled.sleep_timeout, 0);
        assert!(unset_path(&mut l.state, "oled.sleep_timeout"));
        assert!(l.state.as_table().unwrap().is_empty());
        assert_eq!(l.build("").unwrap().oled.sleep_timeout, 30);
    }

    #[test]
    fn rejects_bad_values() {
        let mut l = Layers::empty();
        set_path(&mut l.state, "oled.rotation", parse_value("90")).unwrap();
        assert!(l.build("").is_err());
        let mut l = Layers::empty();
        set_path(&mut l.state, "oled.typo", parse_value("1")).unwrap();
        assert!(l.build("").is_err());
        let mut l = Layers::empty();
        set_path(&mut l.state, "rgb.color", parse_value("red")).unwrap();
        assert!(l.build("").is_err());
        for (key, value) in [
            ("vibration.debounce_ms", "5000000"),
            ("rgb.spi_hz", "0"),
            ("ups.i2c_address", "0x80"),
            ("notify.webhook.timeout_secs", "0"),
            ("mqtt.interval", "0"),
            ("influxdb.interval", "0"),
        ] {
            let mut l = Layers::empty();
            set_path(&mut l.state, key, parse_value(value)).unwrap();
            assert!(l.build("").is_err(), "{} = {}", key, value);
        }
        // [server] and [host] (settings files from 0.5 and older): ignored.
        let mut l = Layers::empty();
        set_path(&mut l.state, "server.stacks_dir", parse_value("/opt/stacks")).unwrap();
        set_path(&mut l.state, "host.upgrade.enable", parse_value("true")).unwrap();
        assert!(l.build("").is_ok());
    }

    #[test]
    fn fan_mode_accepts_numbers_and_names() {
        let mut l = Layers::empty();
        set_path(&mut l.state, "fan.gpio_mode", parse_value("3")).unwrap();
        assert_eq!(l.build("").unwrap().fan.gpio_mode, FanMode::Balanced);
        set_path(&mut l.state, "fan.gpio_mode", parse_value("quiet")).unwrap();
        assert_eq!(l.build("").unwrap().fan.gpio_mode, FanMode::Quiet);
        set_path(&mut l.state, "fan.gpio_mode", parse_value("7")).unwrap();
        assert!(l.build("").is_err());
    }

    #[test]
    fn value_parsing() {
        assert_eq!(parse_value("12"), Value::Integer(12));
        assert_eq!(parse_value("true"), Value::Boolean(true));
        assert_eq!(parse_value("#ff00ff"), Value::String("#ff00ff".into()));
        assert_eq!(parse_value("[\"mix\", \"ips\"]").as_array().unwrap().len(), 2);
        assert_eq!(parse_value("hello world"), Value::String("hello world".into()));
    }

    #[test]
    fn keys_are_bounded() {
        let mut v = Value::Table(Default::default());
        let deep = vec!["a"; 100_000].join(".");
        assert!(set_path(&mut v, &deep, parse_value("1")).is_err());
        assert!(!unset_path(&mut v, &deep));
        assert!(set_path(&mut v, "a..b", parse_value("1")).is_err());
        assert!(set_path(&mut v, "fan.gpio_mode", parse_value("1")).is_ok());
    }

    #[test]
    fn secrets_and_destinations_are_file_only() {
        for k in [
            "api",
            "api.socket",
            "http.token_file",
            "notify.email.password_file",
            "notify.email.server",
            "notify.webhook.url",
            "notify.webhook.headers.Authorization",
            "notify.webhook",
            "notify",
            "mqtt.host",
            "influxdb.url",
            "influxdb.token_file",
            "services.dirs",
            "hardware.spi_device",
            "hardware",
        ] {
            assert!(file_only_key(k), "{}", k);
        }
        for k in
            ["fan.gpio_mode", "notify.events", "notify.email.to", "mqtt.interval", "http.allow_control", "oled.pages", "services.interval"]
        {
            assert!(!file_only_key(k), "{}", k);
        }
    }

    #[test]
    fn url_redaction() {
        assert_eq!(redact_url("https://u:p@h/x?token=1"), "https://******@h/******");
        assert_eq!(redact_url("https://hooks.slack.com/services/T/B/secret"), "https://hooks.slack.com/******");
        assert_eq!(redact_url("https://h/"), "https://h");
        assert_eq!(redact_url("https://h"), "https://h");
        assert_eq!(redact_url("https://h?k=1"), "https://h/******");
        assert_eq!(redact_url(""), "");
        let mut c = Config::default();
        c.influxdb.url = "http://h:8086/write?db=x&u=a&p=hunter2".into();
        assert!(!super::validate::redacted_json(&c).to_string().contains("hunter2"));
    }
}

#[cfg(test)]
mod packaged_file {
    use super::*;

    const FILE: &str = include_str!("../../packaging/casebmc.toml");

    #[test]
    fn shipped_config_is_valid_as_is_and_uncommented() {
        let layers = Layers::from_file(toml::from_str(FILE).unwrap());
        layers.build(crate::model::find("base").unwrap().defaults).unwrap();
        // Every commented example must be a valid setting too.
        let uncommented: String = FILE
            .lines()
            .map(|l| match l.strip_prefix('#') {
                Some(rest) if rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '[' || c == '"') => rest,
                // Lines of a multi-line array.
                Some(rest) if rest.starts_with("  {") || rest == "]" => rest,
                _ => l,
            })
            .map(|l| format!("{}\n", l))
            .collect();
        let layers = Layers::from_file(toml::from_str(&uncommented).unwrap());
        for m in crate::model::MODELS {
            layers.build(m.defaults).unwrap_or_else(|e| panic!("{}: {}", m.id, e));
        }
    }
}
