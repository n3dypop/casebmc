//! evdev key input (Pi 5 power key, IR receiver).

use super::{errno, ioc, IOC_WRITE};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

const EVIOCGRAB: u64 = ioc(IOC_WRITE, b'E' as u64, 0x90, std::mem::size_of::<libc::c_int>() as u64);
pub const EV_KEY: u16 = 0x01;
pub const KEY_POWER: u16 = 116;

/// Finds `/dev/input/eventN` for the device whose name is `name`
/// (from `/proc/bus/input/devices`).
pub fn find_device(name: &str) -> Option<String> {
    let text = std::fs::read_to_string("/proc/bus/input/devices").ok()?;
    parse_devices(&text, name)
}

pub fn parse_devices(text: &str, name: &str) -> Option<String> {
    for block in text.split("\n\n") {
        let matches = block.lines().any(|l| l.strip_prefix("N: Name=").is_some_and(|n| n.trim().trim_matches('"') == name));
        if !matches {
            continue;
        }
        for l in block.lines() {
            if let Some(h) = l.strip_prefix("H: Handlers=") {
                if let Some(ev) = h.split_whitespace().find(|t| t.starts_with("event")) {
                    return Some(format!("/dev/input/{}", ev));
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: u16,
    /// 0 release, 1 press, 2 autorepeat.
    pub value: i32,
}

pub struct InputDevice {
    file: File,
    grabbed: bool,
    pub path: String,
}

impl InputDevice {
    pub fn open(path: &str) -> io::Result<InputDevice> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
        Ok(InputDevice { file, grabbed: false, path: path.into() })
    }

    /// Exclusive access: other readers (logind) stop receiving events.
    pub fn grab(&mut self) -> io::Result<()> {
        let one: libc::c_int = 1;
        // SAFETY: EVIOCGRAB takes an int by value.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB as libc::Ioctl, one as libc::c_ulong) } < 0 {
            return Err(errno());
        }
        self.grabbed = true;
        Ok(())
    }

    /// Waits up to `timeout` and returns the key events that arrived.
    pub fn read_keys(&mut self, timeout: Duration) -> io::Result<Vec<KeyEvent>> {
        // Returns early at a stop, so the wait can be long.
        let revents = crate::util::poll_in(self.file.as_raw_fd(), timeout)?;
        if revents == 0 {
            return Ok(Vec::new());
        }
        if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "input device went away"));
        }
        const SZ: usize = std::mem::size_of::<libc::input_event>();
        let mut buf = [0u8; SZ * 32];
        let n = match self.file.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0,
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for chunk in buf[..n].as_chunks::<SZ>().0 {
            // SAFETY: chunk is exactly one input_event, read_unaligned copes with alignment.
            let ev: libc::input_event = unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const libc::input_event) };
            if ev.type_ == EV_KEY {
                out.push(KeyEvent { code: ev.code, value: ev.value });
            }
        }
        Ok(out)
    }
}

impl Drop for InputDevice {
    fn drop(&mut self) {
        if self.grabbed {
            let zero: libc::c_int = 0;
            // SAFETY: release the grab on our own fd.
            unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB as libc::Ioctl, zero as libc::c_ulong) };
        }
    }
}

/// Linux key names for the IR key map (subset; numbers are accepted too).
pub fn key_code(name: &str) -> Option<u16> {
    if let Ok(n) = name.parse::<u16>() {
        return Some(n);
    }
    Some(match name {
        "KEY_ESC" => 1,
        "KEY_1" => 2,
        "KEY_2" => 3,
        "KEY_3" => 4,
        "KEY_4" => 5,
        "KEY_5" => 6,
        "KEY_6" => 7,
        "KEY_7" => 8,
        "KEY_8" => 9,
        "KEY_9" => 10,
        "KEY_0" => 11,
        "KEY_ENTER" => 28,
        "KEY_UP" => 103,
        "KEY_LEFT" => 105,
        "KEY_RIGHT" => 106,
        "KEY_DOWN" => 108,
        "KEY_MUTE" => 113,
        "KEY_VOLUMEDOWN" => 114,
        "KEY_VOLUMEUP" => 115,
        "KEY_POWER" => 116,
        "KEY_PAUSE" => 119,
        "KEY_STOP" => 128,
        "KEY_MENU" => 139,
        "KEY_BACK" => 158,
        "KEY_PLAYPAUSE" => 164,
        "KEY_HOME" => 172,
        "KEY_OK" => 352,
        "KEY_INFO" => 358,
        "KEY_RED" => 398,
        "KEY_GREEN" => 399,
        "KEY_YELLOW" => 400,
        "KEY_BLUE" => 401,
        "KEY_CHANNELUP" => 402,
        "KEY_CHANNELDOWN" => 403,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_power_button() {
        let text = "I: Bus=0019 Vendor=0001 Product=0001 Version=0100\nN: Name=\"gpio_ir_recv\"\nH: Handlers=kbd event1 \n\n\
                    I: Bus=0019\nN: Name=\"pwr_button\"\nP: Phys=gpio-keys/input0\nH: Handlers=kbd event0 \nB: EV=3\n";
        assert_eq!(parse_devices(text, "pwr_button").as_deref(), Some("/dev/input/event0"));
        assert_eq!(parse_devices(text, "gpio_ir_recv").as_deref(), Some("/dev/input/event1"));
        assert_eq!(parse_devices(text, "nothing"), None);
    }
}
