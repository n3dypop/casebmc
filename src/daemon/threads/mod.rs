//! The daemon's threads, one per hardware function (see `spawn`).

mod dispatch;
mod fan;
mod input;
mod oled;
mod rgb;
mod sensors;
mod ups;

pub(crate) use dispatch::dispatch_thread;
pub(crate) use fan::fan_thread;
pub(crate) use input::{ir_thread, nas_button_thread, power_key_thread, vibration_thread};
pub(crate) use oled::{oled_thread, visible_pages};
pub(crate) use rgb::rgb_thread;
pub(crate) use sensors::{sensor_thread, services_thread};
pub(crate) use ups::ups_thread;
