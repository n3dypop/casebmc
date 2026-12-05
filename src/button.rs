//! Button gestures.
//!
//! One state machine turns press/release edges into gestures. Each gesture
//! is reported once: a long press fires when the threshold passes (not
//! repeatedly while held) and a very long press has its own events.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Click,
    DoubleClick,
    LongPress,
    LongPressReleased,
    VeryLongPress,
    VeryLongPressReleased,
}

impl Gesture {
    pub fn event_name(self) -> &'static str {
        match self {
            Gesture::Click => "button.click",
            Gesture::DoubleClick => "button.double_click",
            Gesture::LongPress => "button.long_press",
            Gesture::LongPressReleased => "button.long_press_released",
            Gesture::VeryLongPress => "button.very_long_press",
            Gesture::VeryLongPressReleased => "button.very_long_press_released",
        }
    }

    /// Button codes used by the NAS MCU and the PiPower 5 board, which
    /// classify gestures in firmware: 1 click, 2 double, 3 long (2 s),
    /// 4 long released, 5 very long (5 s), 6 very long released.
    pub fn from_board_code(code: u8) -> Option<Gesture> {
        Some(match code {
            1 => Gesture::Click,
            2 => Gesture::DoubleClick,
            3 => Gesture::LongPress,
            4 => Gesture::LongPressReleased,
            5 => Gesture::VeryLongPress,
            6 => Gesture::VeryLongPressReleased,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub double_click: Duration,
    pub long_press: Duration,
    pub very_long_press: Duration,
}

impl From<&crate::config::ButtonConfig> for Timing {
    fn from(c: &crate::config::ButtonConfig) -> Self {
        Timing {
            double_click: Duration::from_millis(c.double_click_ms),
            long_press: Duration::from_millis(c.long_press_ms),
            very_long_press: Duration::from_millis(c.very_long_press_ms),
        }
    }
}

/// Times are durations since an arbitrary origin (monotonic).
#[derive(Debug, Default)]
pub struct Machine {
    pressed_at: Option<Duration>,
    long_sent: bool,
    very_long_sent: bool,
    /// A click is waiting to see whether a second one follows.
    pending_click: Option<Duration>,
}

impl Machine {
    pub fn new() -> Machine {
        Machine::default()
    }

    /// A press is held or a click waits for a second one: tick often.
    pub fn busy(&self) -> bool {
        self.pressed_at.is_some() || self.pending_click.is_some()
    }

    pub fn press(&mut self, now: Duration) {
        if self.pressed_at.is_none() {
            self.pressed_at = Some(now);
            self.long_sent = false;
            self.very_long_sent = false;
        }
    }

    pub fn release(&mut self, now: Duration, t: &Timing) -> Option<Gesture> {
        let start = self.pressed_at.take()?;
        if self.very_long_sent {
            self.pending_click = None;
            return Some(Gesture::VeryLongPressReleased);
        }
        if self.long_sent {
            self.pending_click = None;
            return Some(Gesture::LongPressReleased);
        }
        if now.saturating_sub(start) >= t.long_press {
            // Released exactly at the threshold before a tick noticed it.
            self.pending_click = None;
            return Some(Gesture::LongPressReleased);
        }
        match self.pending_click.take() {
            Some(first) if now.saturating_sub(first) <= t.double_click * 2 => Some(Gesture::DoubleClick),
            _ => {
                self.pending_click = Some(now);
                None
            }
        }
    }

    /// Call often (every 20-100 ms): emits long presses and pending clicks.
    pub fn tick(&mut self, now: Duration, t: &Timing) -> Option<Gesture> {
        if let Some(start) = self.pressed_at {
            let held = now.saturating_sub(start);
            if !self.long_sent && held >= t.long_press {
                self.long_sent = true;
                self.pending_click = None;
                return Some(Gesture::LongPress);
            }
            if self.long_sent && !self.very_long_sent && held >= t.very_long_press {
                self.very_long_sent = true;
                return Some(Gesture::VeryLongPress);
            }
            return None;
        }
        if let Some(at) = self.pending_click {
            if now.saturating_sub(at) > t.double_click {
                self.pending_click = None;
                return Some(Gesture::Click);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    fn t() -> Timing {
        Timing { double_click: ms(300), long_press: ms(2000), very_long_press: ms(5000) }
    }

    fn run(m: &mut Machine, from: u64, to: u64) -> Vec<Gesture> {
        (from..=to).step_by(20).filter_map(|x| m.tick(ms(x), &t())).collect()
    }

    #[test]
    fn single_click() {
        let mut m = Machine::new();
        m.press(ms(0));
        assert_eq!(m.release(ms(100), &t()), None);
        assert_eq!(run(&mut m, 100, 380), vec![]);
        assert_eq!(run(&mut m, 400, 500), vec![Gesture::Click]);
    }

    #[test]
    fn double_click() {
        let mut m = Machine::new();
        m.press(ms(0));
        m.release(ms(80), &t());
        assert!(run(&mut m, 80, 200).is_empty());
        m.press(ms(220));
        assert_eq!(m.release(ms(300), &t()), Some(Gesture::DoubleClick));
        assert!(run(&mut m, 300, 1000).is_empty());
    }

    #[test]
    fn long_press_fires_once() {
        let mut m = Machine::new();
        m.press(ms(0));
        assert_eq!(run(&mut m, 0, 4000), vec![Gesture::LongPress]);
        assert_eq!(m.release(ms(4000), &t()), Some(Gesture::LongPressReleased));
        assert!(run(&mut m, 4000, 5000).is_empty());
    }

    #[test]
    fn very_long_press() {
        let mut m = Machine::new();
        m.press(ms(0));
        assert_eq!(run(&mut m, 0, 6000), vec![Gesture::LongPress, Gesture::VeryLongPress]);
        assert_eq!(m.release(ms(6000), &t()), Some(Gesture::VeryLongPressReleased));
    }

    #[test]
    fn board_codes() {
        assert_eq!(Gesture::from_board_code(1), Some(Gesture::Click));
        assert_eq!(Gesture::from_board_code(6), Some(Gesture::VeryLongPressReleased));
        assert_eq!(Gesture::from_board_code(0), None);
    }
}
