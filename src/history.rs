//! Recent history kept in memory only (nothing written to the SD card).
//! Long-term storage is left to an external time-series database
//! (Prometheus scraping `/metrics`, or the InfluxDB push).

use serde::Serialize;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq)]
pub struct Sample {
    pub t: u64,
    pub cpu_percent: f32,
    pub cpu_temperature: Option<f32>,
    pub memory_percent: f32,
    pub net_rx_bps: f32,
    pub net_tx_bps: f32,
    pub fan_level: u8,
    pub fan_rpm: Option<f32>,
    pub battery_percent: Option<f32>,
}

pub struct History {
    buf: VecDeque<Sample>,
    cap: usize,
}

impl History {
    pub fn new(retention: u64, interval: u64) -> History {
        let cap = (retention / interval.max(1)).clamp(1, 200_000) as usize;
        History { buf: VecDeque::with_capacity(cap.min(4096)), cap }
    }

    pub fn resize(&mut self, retention: u64, interval: u64) {
        self.cap = (retention / interval.max(1)).clamp(1, 200_000) as usize;
        while self.buf.len() > self.cap {
            self.buf.pop_front();
        }
    }

    pub fn push(&mut self, s: Sample) {
        if self.buf.len() >= self.cap {
            self.buf.pop_front();
        }
        self.buf.push_back(s);
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Samples newer than `since`, averaged down to at most `max_points`.
    pub fn query(&self, since: u64, max_points: usize) -> Vec<Sample> {
        let items: Vec<&Sample> = self.buf.iter().filter(|s| s.t >= since).collect();
        if items.len() <= max_points || max_points == 0 {
            return items.into_iter().copied().collect();
        }
        let per = items.len().div_ceil(max_points);
        items.chunks(per).map(average).collect()
    }
}

fn avg_opt(v: impl Iterator<Item = Option<f32>>) -> Option<f32> {
    let (sum, n) = v.flatten().fold((0.0, 0), |(s, n), x| (s + x, n + 1));
    if n == 0 {
        None
    } else {
        Some(sum / n as f32)
    }
}

fn average(c: &[&Sample]) -> Sample {
    let n = c.len() as f32;
    Sample {
        t: c[c.len() - 1].t,
        cpu_percent: c.iter().map(|s| s.cpu_percent).sum::<f32>() / n,
        cpu_temperature: avg_opt(c.iter().map(|s| s.cpu_temperature)),
        memory_percent: c.iter().map(|s| s.memory_percent).sum::<f32>() / n,
        net_rx_bps: c.iter().map(|s| s.net_rx_bps).sum::<f32>() / n,
        net_tx_bps: c.iter().map(|s| s.net_tx_bps).sum::<f32>() / n,
        fan_level: c.iter().map(|s| s.fan_level).max().unwrap_or(0),
        fan_rpm: avg_opt(c.iter().map(|s| s.fan_rpm)),
        battery_percent: avg_opt(c.iter().map(|s| s.battery_percent)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_and_downsample() {
        let mut h = History::new(100, 10);
        for t in 0..20 {
            h.push(Sample { t, cpu_percent: t as f32, ..Default::default() });
        }
        assert_eq!(h.len(), 10);
        assert_eq!(h.query(0, 0).first().unwrap().t, 10);
        let d = h.query(0, 5);
        assert_eq!(d.len(), 5);
        assert_eq!(d[0].cpu_percent, 10.5);
        assert_eq!(h.query(18, 100).len(), 2);
    }
}
