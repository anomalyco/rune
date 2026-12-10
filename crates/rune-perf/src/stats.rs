use crate::{RECENT, Sample, WINDOW_MS};
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default)]
pub(crate) struct Stats {
    pub recent: VecDeque<Sample>,
    total: u64,
    anomalies: u64,
    suppressed: u64,
    max_work: Option<f64>,
    max_bytes: Option<u64>,
    log_second: u64,
    logged: u32,
}

impl Stats {
    pub fn accept(&mut self, s: Sample) -> bool {
        self.total += 1;
        if let Some(v) = s.frame.work_ms() {
            self.max_work = Some(self.max_work.map_or(v, |old| old.max(v)));
        }
        if let Some(v) = s.frame.allocated_bytes {
            self.max_bytes = Some(self.max_bytes.map_or(v, |old| old.max(v)));
        }
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(s);
        self.prune(s.at_ms);
        if !s.anomaly() {
            return false;
        }
        self.anomalies += 1;
        if self.log_second != s.at_ms / 1000 {
            self.log_second = s.at_ms / 1000;
            self.logged = 0;
        }
        if self.logged == 10 {
            self.suppressed += 1;
            return false;
        }
        self.logged += 1;
        true
    }

    pub fn prune(&mut self, now: u64) {
        while self
            .recent
            .front()
            .is_some_and(|s| now.saturating_sub(s.at_ms) > WINDOW_MS)
        {
            self.recent.pop_front();
        }
    }

    pub fn json(&self) -> Value {
        let mut scratch = Vec::with_capacity(self.recent.len());
        let mut metric = |f: fn(&Sample) -> Option<f64>| {
            scratch.clear();
            scratch.extend(self.recent.iter().filter_map(f));
            percentiles_slice(&mut scratch)
        };
        let work_ms = metric(|s| s.frame.work_ms());
        let ui_allocated_bytes = metric(|s| s.frame.allocated_bytes.map(|n| n as f64));
        let input_to_frame_ms = metric(|s| s.frame.input_to_frame_ms);
        let gpu_ms = metric(|s| s.frame.gpu_ms);
        json!({"total": self.total, "anomalies": self.anomalies, "log_suppressed": self.suppressed,
            "lifetime_max_work_ms": self.max_work, "lifetime_max_ui_allocated_bytes": self.max_bytes,
            "recent_count": self.recent.len(), "timed_count": self.recent.iter().filter(|s| s.frame.work_ms().is_some()).count(),
            "window_ms": WINDOW_MS, "capacity": RECENT,
            "work_ms": work_ms,
            "ui_allocated_bytes": ui_allocated_bytes,
            "input_to_frame_ms": input_to_frame_ms,
            "gpu_ms": gpu_ms,
            "latest": self.recent.back().map(|s| s.json()),
            "recent_anomalies": self.recent.iter().rev().filter(|s| s.anomaly()).take(20).map(|s| s.json()).collect::<Vec<_>>()})
    }
}

#[cfg(test)]
pub(crate) fn percentiles(mut values: Vec<f64>) -> Value {
    percentiles_slice(&mut values)
}

fn percentiles_slice(values: &mut [f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_unstable_by(f64::total_cmp);
    let p = |q: f64| values[((values.len() as f64 * q).ceil() as usize).saturating_sub(1)];
    json!({"p50": p(0.5), "p95": p(0.95), "max": values.last(), "count": values.len()})
}
