//! Supported case models: which hardware each one has, its default settings
//! and the boot configuration it needs.

use serde::Serialize;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Features {
    /// SSD1306 128x64 on I2C.
    pub oled: bool,
    /// WS2812 strip on SPI MOSI (GPIO10).
    pub ws2812: bool,
    /// RGB LEDs driven by a CH32V003 at I2C 0x6A.
    pub i2c_rgb: bool,
    /// Raspberry Pi 5 fan header (kernel pwm-fan).
    pub pwm_fan: bool,
    /// Case fans switched by a GPIO.
    pub gpio_fan: bool,
    /// LED of the case fans on its own GPIO.
    pub fan_led: bool,
    /// Pi 5 power key on evdev.
    pub pi5_button: bool,
    /// Power button read from the NAS MCU at I2C 0x6A.
    pub nas_mcu: bool,
    /// PiPower 5 / UPS board at I2C 0x5C.
    pub ups: bool,
    /// IR receiver on GPIO13 (kernel rc device).
    pub ir: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub features: Features,
    /// Lines the model needs in config.txt (`casebmc bootcfg`).
    pub boot_config: &'static [&'static str],
    /// Default settings (TOML), layered under the administrator's file.
    #[serde(skip)]
    pub defaults: &'static str,
}

const IR_OVERLAY: &str = "dtoverlay=gpio-ir,gpio_pin=13,gpio_pull=up,rc-map-name=rc-rc6-mce";

pub static MODELS: &[Model] = &[
    Model {
        id: "base",
        name: "Pironman 5",
        features: Features {
            oled: true,
            ws2812: true,
            pwm_fan: true,
            gpio_fan: true,
            pi5_button: true,
            ir: true,
            i2c_rgb: false,
            fan_led: false,
            nas_mcu: false,
            ups: false,
        },
        boot_config: &["dtparam=i2c_arm=on", "dtparam=spi=on", IR_OVERLAY, "gpio=6=op,dh"],
        defaults: concat!(
            "[fan]\ngpio_pin = 6\n",
            "[rgb]\nled_count = 4\n",
            r#"
[events]
"service_down" = "oled_show_services"
"button.click" = "oled_wake_next"
"button.double_click" = "oled_prev"
"button.long_press" = "oled_show_shutdown"
"button.long_press_released" = "shutdown"
"button.very_long_press" = "none"
"vibration" = "oled_wake"
"#
        ),
    },
    Model {
        id: "max",
        name: "Pironman 5 Max",
        features: Features {
            oled: true,
            ws2812: true,
            pwm_fan: true,
            gpio_fan: true,
            fan_led: true,
            pi5_button: true,
            ir: true,
            i2c_rgb: false,
            nas_mcu: false,
            ups: false,
        },
        boot_config: &["dtparam=i2c_arm=on", "dtparam=spi=on", IR_OVERLAY, "gpio=6=op,dh"],
        defaults: concat!(
            "[fan]\ngpio_pin = 6\nled_pin = 5\n",
            "[rgb]\nled_count = 4\n",
            r#"
[events]
"service_down" = "oled_show_services"
"button.click" = "oled_wake_next"
"button.double_click" = "oled_prev"
"button.long_press" = "oled_show_shutdown"
"button.long_press_released" = "shutdown"
"button.very_long_press" = "none"
"vibration" = "oled_wake"
"#
        ),
    },
    Model {
        id: "mini",
        name: "Pironman 5 Mini",
        features: Features {
            ws2812: true,
            pwm_fan: true,
            gpio_fan: true,
            fan_led: true,
            oled: false,
            pi5_button: false,
            ir: false,
            i2c_rgb: false,
            nas_mcu: false,
            ups: false,
        },
        boot_config: &["dtparam=spi=on", "gpio=6=op,dh"],
        defaults:
            "[fan]\ngpio_pin = 6\nled_pin = 5\n[oled]\nenable = false\n[rgb]\nled_count = 4\nstyle = \"rainbow\"\ncolor = \"#ff00ff\"\n",
    },
    Model {
        id: "nas",
        name: "Pironman 5 NAS",
        features: Features {
            oled: true,
            pwm_fan: true,
            nas_mcu: true,
            ws2812: false,
            gpio_fan: false,
            fan_led: false,
            pi5_button: false,
            ir: false,
            i2c_rgb: false,
            ups: false,
        },
        boot_config: &["dtparam=i2c_arm=on", "dtoverlay=dwc2,dr_mode=host", "dtoverlay=casebmc-hat-power"],
        defaults: concat!(
            "[rgb]\nenable = false\n",
            r#"
[events]
"service_down" = "oled_show_services"
"button.click" = "oled_wake_next"
"button.double_click" = "oled_prev"
"button.long_press" = "oled_show_shutdown"
"button.long_press_released" = "shutdown"
"button.very_long_press" = "none"
"#
        ),
    },
    Model {
        id: "ups",
        name: "Pironman 5 UPS",
        features: Features {
            oled: true,
            pwm_fan: true,
            i2c_rgb: true,
            ups: true,
            ws2812: false,
            gpio_fan: false,
            fan_led: false,
            pi5_button: false,
            nas_mcu: false,
            ir: false,
        },
        boot_config: &["dtparam=i2c_arm=on", "dtoverlay=casebmc-hat-power"],
        defaults: concat!(
            "[oled]\npages = [\"mix\", \"performance\", \"ips\", \"disk\", \"battery\", \"input\", \"rpi_power\"]\n",
            "[rgb]\nled_count = 23\n",
            r#"
[events]
"service_down" = "oled_show_services"
"button.click" = "oled_wake_next"
"button.double_click" = "oled_prev"
"button.long_press" = "oled_show_shutdown"
"button.long_press_released" = "shutdown"
"button.very_long_press" = "none"
"ups.power_disconnected" = "oled_wake"
"ups.power_restored" = "oled_wake"
"ups.critical_battery" = "shutdown_critical"
"ups.board_shutdown_low_battery" = "shutdown_critical"
"ups.board_shutdown_low_voltage" = "shutdown_critical"
"ups.board_shutdown_button" = "shutdown"
"#
        ),
    },
    Model {
        id: "pipower5",
        name: "PiPower 5",
        features: Features {
            ups: true,
            oled: false,
            ws2812: false,
            i2c_rgb: false,
            pwm_fan: true,
            gpio_fan: false,
            fan_led: false,
            pi5_button: false,
            nas_mcu: false,
            ir: false,
        },
        boot_config: &["dtparam=i2c_arm=on", "dtoverlay=casebmc-hat-power"],
        defaults: concat!(
            "[oled]\nenable = false\n[rgb]\nenable = false\n",
            r#"
[events]
"service_down" = "oled_show_services"
"button.click" = "none"
"button.double_click" = "none"
"button.long_press" = "none"
"button.long_press_released" = "shutdown"
"ups.critical_battery" = "shutdown_critical"
"ups.board_shutdown_low_battery" = "shutdown_critical"
"ups.board_shutdown_low_voltage" = "shutdown_critical"
"ups.board_shutdown_button" = "shutdown"
"#
        ),
    },
    Model {
        id: "pro_max",
        name: "Pironman 5 Pro Max",
        features: Features {
            oled: true,
            ws2812: true,
            pwm_fan: true,
            pi5_button: true,
            ir: true,
            gpio_fan: false,
            fan_led: false,
            i2c_rgb: false,
            nas_mcu: false,
            ups: false,
        },
        boot_config: &["dtparam=i2c_arm=on", "dtparam=spi=on", IR_OVERLAY, "dtoverlay=casebmc-promax-fan"],
        defaults: concat!(
            "[rgb]\nled_count = 18\ncolor = \"#ff3dbe\"\nbrightness = 50\n",
            "position = [17, 16, 15, 14, 7, 6, 5, 4, 13, 12, 11, 10, 9, 8, 3, 2, 1, 0]\n",
            r#"
[events]
"service_down" = "oled_show_services"
"button.click" = "oled_wake_next"
"button.double_click" = "oled_prev"
"button.long_press" = "oled_show_shutdown"
"button.long_press_released" = "shutdown"
"button.very_long_press" = "none"
"#
        ),
    },
];

/// Model used when nothing can be detected: no OLED, no RGB, fan follows the kernel.
pub static GENERIC: Model = Model {
    id: "generic",
    name: "Raspberry Pi (no case hardware)",
    features: Features {
        pwm_fan: true,
        oled: false,
        ws2812: false,
        i2c_rgb: false,
        gpio_fan: false,
        fan_led: false,
        pi5_button: false,
        nas_mcu: false,
        ups: false,
        ir: false,
    },
    boot_config: &[],
    defaults: "[oled]\nenable = false\n[rgb]\nenable = false\n",
};

pub fn find(id: &str) -> Option<&'static Model> {
    let id = id.trim().to_ascii_lowercase().replace('-', "_");
    // Accept the upstream names too.
    let id = match id.as_str() {
        "pironman5" | "pironman5_base" => "base",
        "pironman5_max" => "max",
        "pironman5_mini" => "mini",
        "pironman5_nas" => "nas",
        "pironman5_ups" | "ultra" | "pironman5_ultra" => "ups",
        "promax" | "pironman5_pro_max" => "pro_max",
        other => other,
    };
    MODELS.iter().find(|m| m.id == id).or(if id == "generic" { Some(&GENERIC) } else { None })
}

/// What the I2C bus and the system show, for model detection.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Probe {
    pub oled: bool,
    pub ups: bool,
    pub mcu_0x6a: bool,
    pub ups_driver: bool,
    pub upstream_variant: Option<String>,
}

/// Picks a model from probe results. Returns the model and a note when the
/// choice is a guess (base and max, or base and pro_max, look the same on the bus).
pub fn detect(p: &Probe) -> (&'static Model, Option<String>) {
    if let Some(v) = &p.upstream_variant {
        if let Some(m) = find(v) {
            return (m, Some(format!("taken from the pironman5 variant file ({})", v)));
        }
    }
    let ups = p.ups || p.ups_driver;
    let m = match (p.oled, ups, p.mcu_0x6a) {
        (true, true, _) => find("ups"),
        (false, true, _) => find("pipower5"),
        (true, false, true) => find("nas"),
        (true, false, false) => {
            return (
                find("base").unwrap(),
                Some("OLED found; base, max and pro_max cannot be told apart on the bus. Set `model` if this is a Max or Pro Max.".into()),
            )
        }
        (false, false, _) => {
            return (&GENERIC, Some("no case hardware found on I2C; a Mini has none either: set `model = \"mini\"` for it.".into()))
        }
    };
    (m.unwrap(), None)
}

#[cfg(target_os = "linux")]
pub fn probe(bus: u32) -> Probe {
    use crate::hw::i2c::I2c;
    let mut p = Probe {
        ups_driver: std::path::Path::new("/sys/class/pipower5/pipower5").exists()
            || std::path::Path::new(&format!("/sys/bus/i2c/devices/{}-005c/driver", bus)).exists(),
        upstream_variant: std::fs::read_to_string("/opt/pironman5/.variant").ok().map(|s| s.trim().to_string()),
        ..Default::default()
    };
    let present = |addr: u16| I2c::open(bus, addr).map(|d| d.probe()).unwrap_or(false);
    p.oled = present(0x3C) || present(0x3D);
    if !p.ups_driver {
        p.ups = present(0x5C);
    }
    p.mcu_0x6a = present(0x6A);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection() {
        let p = Probe { oled: true, ups: true, mcu_0x6a: true, ..Default::default() };
        assert_eq!(detect(&p).0.id, "ups");
        let p = Probe { oled: true, mcu_0x6a: true, ..Default::default() };
        assert_eq!(detect(&p).0.id, "nas");
        let p = Probe { oled: true, ..Default::default() };
        assert_eq!(detect(&p).0.id, "base");
        assert!(detect(&p).1.is_some());
        let p = Probe { ups_driver: true, ..Default::default() };
        assert_eq!(detect(&p).0.id, "pipower5");
        let p = Probe { upstream_variant: Some("max".into()), ..Default::default() };
        assert_eq!(detect(&p).0.id, "max");
        assert_eq!(detect(&Probe::default()).0.id, "generic");
    }

    #[test]
    fn upstream_names() {
        assert_eq!(find("pironman5-ultra").unwrap().id, "ups");
        assert_eq!(find("PRO-MAX").unwrap().id, "pro_max");
    }
}
