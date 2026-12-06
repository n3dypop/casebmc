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
    pub events: BTreeMap<String, String>,
    pub ups: UpsConfig,
    pub power: PowerConfig,
    pub notify: NotifyConfig,
    pub alerts: AlertConfig,
    pub services: ServicesConfig,
    pub server: ServerConfig,
    pub host: HostConfig,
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
            server: ServerConfig::default(),
            host: HostConfig::default(),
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

pub const OLED_FONTS: &[&str] = &["tiny", "small", "medium", "large"];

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
        #[serde(default = "default_font")]
        font: String,
        /// left, center or right: where `x` is on the text.
        #[serde(default = "default_align")]
        align: String,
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

fn default_font() -> String {
    "small".into()
}

fn default_align() -> String {
    "left".into()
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

pub const RGB_STYLES: &[&str] = &["solid", "breathing", "flow", "flow_reverse", "rainbow", "rainbow_reverse", "hue_cycle"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RgbConfig {
    pub enable: bool,
    pub style: String,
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
            style: "breathing".into(),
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
    pub keys: BTreeMap<String, String>,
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

/// Settings of `casebmc-stack` (the casebmc-server package); casebmcd does
/// not use them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    /// One directory per Compose stack: `<stacks_dir>/<name>/compose.yaml`.
    pub stacks_dir: String,
    /// Where the stack monitors write their states (`services.dirs` reads it).
    pub state_dir: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig { stacks_dir: "/srv/stacks".into(), state_dir: "/run/casebmc-server".into() }
    }
}

/// Upkeep of the host, done by casebmc-server; casebmcd does not use it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HostConfig {
    pub upgrade: UpgradeConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpgradeConfig {
    /// Upgrade the apt packages every day (casebmc-host-upgrade.timer).
    pub enable: bool,
}

/// What casebmc-stack reads of the configuration.
#[derive(Debug, Clone, Default)]
pub struct ServerSettings {
    pub server: ServerConfig,
    pub host: HostConfig,
    /// Files it could not read (and so did not use).
    pub skipped: Vec<String>,
}

impl ServerConfig {
    pub fn validate(&self) -> Vec<String> {
        let mut e = Vec::new();
        for (k, d) in [("server.stacks_dir", &self.stacks_dir), ("server.state_dir", &self.state_dir)] {
            if !d.starts_with('/') || d.contains('\0') || d.split('/').any(|p| p == "..") {
                e.push(format!("{}: `{}` must be an absolute path without `..`", k, d));
            }
        }
        e
    }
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

// ---------------------------------------------------------------------------
// Layering

#[derive(Debug, Clone)]
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
    /// Drop-ins of other packages.
    pub vendor: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths { config: DEFAULT_CONFIG_PATH.into(), state: DEFAULT_STATE_PATH.into(), vendor: DEFAULT_VENDOR_DIR.into() }
    }
}

impl Paths {
    /// The administrator's drop-ins: `casebmc.d/` beside the config file.
    pub fn dropin_dir(&self) -> PathBuf {
        match self.config.parent() {
            Some(p) => p.join("casebmc.d"),
            None => PathBuf::from("casebmc.d"),
        }
    }
}

/// One file of the configuration, as read.
#[derive(Debug, Clone)]
pub struct Source {
    /// The file's path.
    pub name: String,
    pub value: Value,
}

/// The raw layers, kept so that runtime changes can be applied and saved.
#[derive(Debug, Clone)]
pub struct Layers {
    /// Every file below the runtime state, merged in order.
    pub file: Value,
    pub state: Value,
    /// The files of `file`, lowest first.
    pub sources: Vec<Source>,
}

/// At most this many drop-ins are read from each directory.
pub const MAX_DROPINS: usize = 64;

/// The `*.toml` files of a drop-in directory, by name (none if it is missing).
pub fn dropins(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {}", dir.display(), e)),
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            !n.starts_with('.') && n.ends_with(".toml")
        })
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    if files.len() > MAX_DROPINS {
        return Err(format!("{}: more than {} drop-ins", dir.display(), MAX_DROPINS));
    }
    Ok(files)
}

/// The configuration files in the order they apply: vendor drop-ins (less
/// those a site drop-in of the same name masks), the main file, site
/// drop-ins. The runtime state comes after them.
fn layer_files(paths: &Paths) -> Result<Vec<PathBuf>, String> {
    let site = dropins(&paths.dropin_dir())?;
    let mut files: Vec<PathBuf> =
        dropins(&paths.vendor)?.into_iter().filter(|v| !site.iter().any(|s| s.file_name() == v.file_name())).collect();
    files.push(paths.config.clone());
    files.extend(site);
    Ok(files)
}

/// The `[server]` and `[host]` settings (for `casebmc-stack`), from every
/// layer this process can read: the main file and the runtime state are
/// readable by root and the casebmc group only, so other users see the
/// drop-ins alone.
pub fn load_server(paths: &Paths) -> Result<ServerSettings, String> {
    let mut files = layer_files(paths)?;
    files.push(paths.state.clone());
    let mut merged = Value::Table(Default::default());
    let mut skipped = Vec::new();
    for f in files {
        match std::fs::read_to_string(&f) {
            Ok(s) => merge(&mut merged, &toml::from_str::<Value>(&s).map_err(|e| format!("{}: {}", f.display(), e))?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => skipped.push(f.display().to_string()),
            Err(e) => return Err(format!("{}: {}", f.display(), e)),
        }
    }
    let server: ServerConfig = match merged.get("server") {
        Some(v) => v.clone().try_into().map_err(|e: toml::de::Error| format!("server: {}", e))?,
        None => ServerConfig::default(),
    };
    let host: HostConfig = match merged.get("host") {
        Some(v) => v.clone().try_into().map_err(|e: toml::de::Error| format!("host: {}", e))?,
        None => HostConfig::default(),
    };
    let errors = server.validate();
    if errors.is_empty() {
        Ok(ServerSettings { server, host, skipped })
    } else {
        Err(errors.join("; "))
    }
}

/// Every leaf key set in a table (`oled.pages`, `rgb.color`), sorted.
pub fn leaf_keys(v: &Value) -> Vec<String> {
    fn walk(v: &Value, prefix: &str, out: &mut Vec<String>) {
        match v {
            Value::Table(t) => {
                for (k, v) in t {
                    let key = if prefix.is_empty() { k.clone() } else { format!("{}.{}", prefix, k) };
                    walk(v, &key, out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }
    let mut out = Vec::new();
    walk(v, "", &mut out);
    out.retain(|k| !k.is_empty());
    out.sort();
    out
}

impl Layers {
    pub fn empty() -> Self {
        Layers { file: Value::Table(Default::default()), state: Value::Table(Default::default()), sources: Vec::new() }
    }

    /// Layers made of one file (tests, migration).
    pub fn from_file(file: Value) -> Self {
        Layers { file, ..Layers::empty() }
    }

    pub fn load(paths: &Paths) -> Result<Layers, String> {
        let mut sources = Vec::new();
        let mut file = Value::Table(Default::default());
        for f in layer_files(paths)? {
            let value = load_toml(&f)?;
            if !value.is_table() {
                return Err(format!("{}: not a table", f.display()));
            }
            merge(&mut file, &value);
            sources.push(Source { name: f.display().to_string(), value });
        }
        Ok(Layers { file, state: load_toml(&paths.state)?, sources })
    }

    /// The drop-ins in effect (every source but the main config file).
    pub fn dropin_names(&self, paths: &Paths) -> Vec<String> {
        let main = paths.config.display().to_string();
        self.sources.iter().filter(|s| s.name != main).map(|s| s.name.clone()).collect()
    }

    /// Where `key` is set, lowest first: the model defaults, each file and
    /// the runtime state. Empty: only the built-in default.
    pub fn origins(&self, key: &str, model: &str, model_defaults: &str, state_name: &str) -> Vec<String> {
        let mut out = Vec::new();
        if toml::from_str::<Value>(model_defaults).is_ok_and(|v| get_path(&v, key).is_some()) {
            out.push(format!("defaults of model {}", model));
        }
        for s in &self.sources {
            if get_path(&s.value, key).is_some() {
                out.push(s.name.clone());
            }
        }
        if get_path(&self.state, key).is_some() {
            out.push(state_name.to_string());
        }
        out
    }

    /// The model requested by the file or state layer (`auto` if none).
    pub fn requested_model(&self) -> String {
        for layer in [&self.state, &self.file] {
            if let Some(Value::String(m)) = layer.get("model") {
                return m.clone();
            }
        }
        "auto".into()
    }

    /// Builds the effective config for `model_defaults` (TOML text).
    pub fn build(&self, model_defaults: &str) -> Result<Config, String> {
        let defaults: Value = toml::from_str(model_defaults).map_err(|e| format!("model defaults: {}", e))?;
        let check = |layers: &[&Value]| -> Result<Config, String> {
            let mut v = defaults.clone();
            for l in layers {
                merge(&mut v, l);
            }
            let cfg: Config = v.try_into().map_err(|e: toml::de::Error| e.to_string())?;
            let errors = validate(&cfg);
            if errors.is_empty() {
                Ok(cfg)
            } else {
                Err(errors.join("; "))
            }
        };
        check(&[&self.file, &self.state]).map_err(|e| {
            // Name the files that are wrong on their own.
            let mut bad: Vec<&str> = self.sources.iter().filter(|s| check(&[&s.value]).is_err()).map(|s| s.name.as_str()).collect();
            if check(&[&self.state]).is_err() {
                bad.push("the runtime state");
            }
            if bad.is_empty() {
                e
            } else {
                format!("{} (in {})", e, bad.join(", "))
            }
        })
    }

    pub fn save_state(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(&self.state).map_err(std::io::Error::other)?;
        let body = format!(
            "# Runtime changes made with `casebmc config set` or the HTTP API.\n\
             # They override {}. Remove a key with `casebmc config unset KEY`.\n{}",
            DEFAULT_CONFIG_PATH, text
        );
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::util::atomic_write(path, body.as_bytes(), 0o640)
    }
}

fn load_toml(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {}", path.display(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Table(Default::default())),
        Err(e) => Err(format!("{}: {}", path.display(), e)),
    }
}

/// Deep merge: tables merge key by key, everything else replaces.
pub fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Table(b), Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(bv @ Value::Table(_)) if v.is_table() => merge(bv, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// Parses a command-line value as TOML (numbers, booleans, arrays, quoted
/// strings); anything else is taken as a bare string.
pub fn parse_value(s: &str) -> Value {
    let wrapped = format!("v = {}", s);
    match toml::from_str::<toml::Table>(&wrapped) {
        Ok(mut t) => t.remove("v").unwrap_or(Value::String(s.into())),
        Err(_) => Value::String(s.into()),
    }
}

/// Sets `a.b.c = value` in a table value, creating intermediate tables.
pub fn set_path(root: &mut Value, key: &str, value: Value) -> Result<(), String> {
    let parts = key_parts(key)?;
    let mut cur = root;
    for p in &parts[..parts.len() - 1] {
        let t = cur.as_table_mut().ok_or_else(|| format!("`{}` is not a table", p))?;
        cur = t.entry(p.to_string()).or_insert_with(|| Value::Table(Default::default()));
    }
    let t = cur.as_table_mut().ok_or_else(|| format!("cannot set `{}`", key))?;
    t.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// Removes `a.b.c` and any tables left empty. Returns whether it existed.
pub fn unset_path(root: &mut Value, key: &str) -> bool {
    fn rec(v: &mut Value, parts: &[&str]) -> bool {
        let Some(t) = v.as_table_mut() else { return false };
        if parts.len() == 1 {
            return t.remove(parts[0]).is_some();
        }
        let removed = match t.get_mut(parts[0]) {
            Some(child) => rec(child, &parts[1..]),
            None => false,
        };
        if removed && t.get(parts[0]).and_then(|c| c.as_table()).is_some_and(|c| c.is_empty()) {
            t.remove(parts[0]);
        }
        removed
    }
    match key_parts(key) {
        Ok(parts) => rec(root, &parts),
        Err(_) => false,
    }
}

pub fn get_path<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    let mut cur = root;
    for p in key.split('.') {
        cur = cur.get(p)?;
    }
    Some(cur)
}

/// Checks ranges and names. Returns human-readable problems.
pub fn validate(c: &Config) -> Vec<String> {
    let mut e = Vec::new();
    if crate::logger::parse_level(&c.log_level).is_none() {
        e.push(format!("log_level `{}` is not one of error, warn, info, debug, trace", c.log_level));
    }
    if !(0.2..=3600.0).contains(&c.data_interval) {
        e.push("data_interval must be 0.2-3600 seconds".into());
    }
    if c.model != "auto" && crate::model::find(&c.model).is_none() {
        e.push(format!("unknown model `{}` (see `casebmc model --list`)", c.model));
    }
    let f = &c.fan;
    if f.pwm_min_level > 4 {
        e.push("fan.pwm_min_level must be 0-4 (off, low, medium, high, full)".into());
    }
    if f.up.is_empty() && f.down.is_empty() {
        // The kernel's trip points.
    } else if f.up.len() != 4 || f.down.len() != 4 {
        e.push("fan.up and fan.down need 4 thresholds each (or neither, for the kernel's)".into());
    } else if !f.up.iter().chain(&f.down).all(|v| v.is_finite()) {
        e.push("fan thresholds must be numbers".into());
    } else {
        for i in 0..4 {
            if f.down[i] >= f.up[i] {
                e.push(format!("fan.down[{}] must be below fan.up[{}]", i, i));
            }
            if i > 0 && (f.up[i] <= f.up[i - 1] || f.down[i] <= f.down[i - 1]) {
                e.push("fan thresholds must increase".into());
            }
        }
    }
    for pin in [f.gpio_pin, f.led_pin, c.vibration.pin] {
        if pin > 27 {
            e.push(format!("GPIO {} is not on the 40-pin header (0-27)", pin));
        }
    }
    if c.vibration.enable && c.vibration.pin < 0 {
        e.push("vibration.pin must be set when vibration.enable is true".into());
    }
    let o = &c.oled;
    if o.rotation != 0 && o.rotation != 180 {
        e.push("oled.rotation must be 0 or 180".into());
    }
    if o.sleep_timeout > 3600 {
        e.push("oled.sleep_timeout must be 0-3600".into());
    }
    if o.pixel_shift != 0 && !(10..=86400).contains(&o.pixel_shift) {
        e.push("oled.pixel_shift must be 0 or 10-86400".into());
    }
    if o.scroll_interval == 0 {
        e.push("oled.scroll_interval must be at least 1".into());
    }
    for p in &o.pages {
        if !OLED_PAGES.contains(&p.as_str()) && !o.custom.contains_key(p) {
            e.push(format!("unknown OLED page `{}` ({} or a page in [oled.custom])", p, OLED_PAGES.join(", ")));
        }
    }
    for (name, page) in &o.custom {
        if !is_simple_name(name) {
            e.push(format!("oled.custom.{}: page names are 1-32 of a-z, 0-9 and _", name));
        }
        if OLED_PAGES.contains(&name.as_str()) {
            e.push(format!("oled.custom.{}: a built-in page has this name", name));
        }
        if page.items.len() > 64 {
            e.push(format!("oled.custom.{}: at most 64 items", name));
        }
        for (i, item) in page.items.iter().enumerate() {
            if let Err(m) = crate::oled::custom::check_item(item) {
                e.push(format!("oled.custom.{}.items[{}]: {}", name, i, m));
            }
        }
    }
    if o.address != "auto" && crate::util::parse_u64_any(&o.address).is_none() {
        e.push("oled.address must be `auto` or a number like 0x3c".into());
    }
    let r = &c.rgb;
    if !RGB_STYLES.contains(&r.style.as_str()) {
        e.push(format!("unknown rgb.style `{}` ({})", r.style, RGB_STYLES.join(", ")));
    }
    if crate::util::parse_color(&r.color).is_none() {
        e.push("rgb.color must be #rrggbb".into());
    }
    if r.brightness > 100 || r.speed > 100 {
        e.push("rgb.brightness and rgb.speed are 0-100".into());
    }
    if r.led_count == 0 || r.led_count > 256 {
        e.push("rgb.led_count must be 1-256".into());
    }
    if !r.position.is_empty() {
        let mut seen = vec![false; r.led_count as usize];
        for &p in &r.position {
            if p as usize >= seen.len() || std::mem::replace(&mut seen[p as usize], true) {
                e.push("rgb.position must list each LED index (0..led_count) at most once".into());
                break;
            }
        }
    }
    let b = &c.button;
    if b.long_press_ms <= b.double_click_ms || b.very_long_press_ms <= b.long_press_ms {
        e.push("button timings must satisfy double_click_ms < long_press_ms < very_long_press_ms".into());
    }
    for (ev, act) in c.events.iter().chain(c.ir.keys.iter()) {
        if crate::events::Action::parse(act).is_none() {
            e.push(format!("unknown action `{}` for `{}` ({})", act, ev, crate::events::Action::NAMES.join(", ")));
        }
    }
    for ev in c.events.keys() {
        if !crate::events::is_known_event(ev) {
            e.push(format!("unknown event `{}`", ev));
        }
    }
    let u = &c.ups;
    if !(5..=95).contains(&u.shutdown_percentage) {
        e.push("ups.shutdown_percentage must be 5-95".into());
    }
    if u.buzzer_volume > 10 {
        e.push("ups.buzzer_volume must be 0-10".into());
    }
    if !(500..=20000).contains(&u.capacity_mah) {
        e.push("ups.capacity_mah must be 500-20000".into());
    }
    if u.confirm_samples == 0 || u.confirm_samples > 30 {
        e.push("ups.confirm_samples must be 1-30".into());
    }
    for ev in &u.buzz_on {
        if !UPS_BUZZ_EVENTS.contains(&ev.as_str()) {
            e.push(format!("unknown ups.buzz_on event `{}`", ev));
        }
    }
    for (ev, seq) in &u.buzz_sequences {
        if !UPS_BUZZ_EVENTS.contains(&ev.as_str()) {
            e.push(format!("unknown ups.buzz_sequences event `{}`", ev));
        }
        if crate::ups::parse_sequence(seq).is_none() {
            e.push(format!("ups.buzz_sequences.{}: expected `freq,ms;freq,ms;...`", ev));
        }
    }
    for ev in &c.notify.events {
        if !NOTIFY_EVENTS.contains(&ev.as_str()) {
            e.push(format!("unknown notify event `{}` ({})", ev, NOTIFY_EVENTS.join(", ")));
        }
    }
    let em = &c.notify.email;
    if em.enable && (em.server.is_empty() || em.to.is_empty()) {
        e.push("notify.email needs server and at least one address in `to`".into());
    }
    if em.timeout_secs == 0 || em.timeout_secs > 120 {
        e.push("notify.email.timeout_secs must be 1-120".into());
    }
    let wh = &c.notify.webhook;
    if wh.enable && !(wh.url.starts_with("http://") || wh.url.starts_with("https://")) {
        e.push("notify.webhook.url must start with http:// or https://".into());
    }
    if c.http.enable && c.http.listen.parse::<std::net::SocketAddr>().is_err() {
        e.push("http.listen must be address:port".into());
    }
    if c.nut.enable && c.nut.listen.parse::<std::net::SocketAddr>().is_err() {
        e.push("nut.listen must be address:port".into());
    }
    if c.history.interval == 0 || c.history.retention < c.history.interval {
        e.push("history.interval must be >= 1 and history.retention >= interval".into());
    }
    if c.history.retention / c.history.interval.max(1) > 200_000 {
        e.push("history keeps at most 200000 samples; raise interval or lower retention".into());
    }
    if c.influxdb.enable && !(c.influxdb.url.starts_with("http://") || c.influxdb.url.starts_with("https://")) {
        e.push("influxdb.url must start with http:// or https://".into());
    }
    if c.mqtt.enable && c.mqtt.host.is_empty() {
        e.push("mqtt.host must be set".into());
    }
    if !c.alerts.temperature_critical.is_finite() {
        e.push("alerts.temperature_critical must be a number".into());
    }
    if !(0.0..=100.0).contains(&c.alerts.disk_full_percent) {
        e.push("alerts.disk_full_percent must be 0-100".into());
    }
    e.extend(c.server.validate());
    let sv = &c.services;
    if sv.dirs.len() > 8 {
        e.push("services.dirs: at most 8 directories".into());
    }
    for d in &sv.dirs {
        if !d.starts_with('/') || d.contains('\0') || d.split('/').any(|p| p == "..") {
            e.push(format!("services.dirs: `{}` must be an absolute path without `..`", d));
        }
    }
    if !(1..=3600).contains(&sv.interval) {
        e.push("services.interval must be 1-3600".into());
    }
    if sv.stale_after != 0 && !(sv.interval..=604_800).contains(&sv.stale_after) {
        e.push("services.stale_after must be 0 or between services.interval and 604800".into());
    }
    if c.disks.interval == 0 {
        e.push("disks.interval must be at least 1".into());
    }
    e
}

/// The config as JSON with secrets hidden (header values, URLs with credentials).
pub fn redacted_json(c: &Config) -> serde_json::Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    if let Some(h) = v.pointer_mut("/notify/webhook/headers").and_then(|h| h.as_object_mut()) {
        for val in h.values_mut() {
            *val = serde_json::Value::String("******".into());
        }
    }
    if let Some(u) = v.pointer_mut("/notify/webhook/url") {
        if let Some(s) = u.as_str() {
            *u = serde_json::Value::String(redact_url(s));
        }
    }
    v
}

fn redact_url(s: &str) -> String {
    // Keep only the scheme and host: credentials, paths (Slack, Discord and
    // many others put the token there) and queries are hidden.
    let Some(scheme_end) = s.find("://") else {
        return if s.is_empty() { String::new() } else { "******".into() };
    };
    let rest = &s[scheme_end + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (user, host) = match rest[..end].rsplit_once('@') {
        Some((_, h)) => ("******@", h),
        None => ("", &rest[..end]),
    };
    let tail = if matches!(&rest[end..], "" | "/") { "" } else { "/******" };
    format!("{}://{}{}{}", &s[..scheme_end], user, host, tail)
}

/// Settings that only the config file may change: the socket, files that
/// hold secrets and the places those secrets are sent to. A control client
/// changing them could read a secret or have it sent elsewhere.
pub fn file_only_key(key: &str) -> bool {
    const KEYS: &[&str] = &[
        "api",
        "notify.email.server",
        "notify.email.port",
        "notify.email.security",
        "notify.email.username",
        "notify.webhook.url",
        "notify.webhook.headers",
        "mqtt.host",
        "mqtt.port",
        "mqtt.username",
        "influxdb.url",
    ];
    let last = key.rsplit('.').next().unwrap_or(key);
    last.ends_with("_file") || KEYS.iter().any(|k| key == *k || key.starts_with(&format!("{}.", k)) || k.starts_with(&format!("{}.", key)))
}

/// Longest key and most levels a runtime setting may have.
const MAX_KEY_LEN: usize = 128;
const MAX_KEY_DEPTH: usize = 6;

fn key_parts(key: &str) -> Result<Vec<&str>, String> {
    let parts: Vec<&str> = key.split('.').collect();
    if key.len() > MAX_KEY_LEN || parts.len() > MAX_KEY_DEPTH || parts.iter().any(|p| p.is_empty()) {
        return Err(format!("bad key `{}`", key.chars().take(40).collect::<String>()));
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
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
        w(paths.state.clone(), "[rgb]\nbrightness = 10\n");
        let l = Layers::load(&paths).unwrap();
        let names: Vec<String> = l.sources.iter().map(|s| Path::new(&s.name).file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["20-server.toml", "casebmc.toml", "30-hidden.toml", "50-site.toml"]);
        let model = crate::model::find("base").unwrap();
        let c = l.build(model.defaults).unwrap();
        assert_eq!(c.services.dirs, ["/run/b"], "a later list replaces an earlier one");
        assert_eq!(c.services.stale_after, 100, "the main file is above package drop-ins");
        assert_eq!(c.rgb.brightness, 10, "the runtime state wins");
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
        ] {
            assert!(file_only_key(k), "{}", k);
        }
        for k in ["fan.gpio_mode", "notify.events", "notify.email.to", "mqtt.interval", "http.allow_control", "oled.pages"] {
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
    }
}

#[cfg(test)]
mod packaged_file {
    use super::*;

    const FILE: &str = include_str!("../packaging/casebmc.toml");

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
