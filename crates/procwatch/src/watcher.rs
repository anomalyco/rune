//! The judging half of [`watch`](crate::watch): [`Watcher`] turns samples into the warnings
//! and status lines it logs, naming the busiest threads and where the footprint sits.

use std::fmt::Write as _;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use crate::{DisplayMb, Snapshot, clean_cpu_s};
#[cfg(not(target_arch = "wasm32"))]
use crate::{Config, Event, Kind};

/// The judging half of [`watch`](crate::watch), fed samples so tests can drive it.
#[cfg(not(target_arch = "wasm32"))]
pub struct Watcher {
    pub config: Config,
    history: Vec<(Instant, Snapshot)>,
    /// The footprint last warned about (0: none yet); the next warning needs twice it.
    warned_footprint: u64,
    growth: Gate,
    cpu: Gate,
    report: Gate,
}

/// One message of a kind per window: the first goes out at once, the next a window after it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Gate {
    last: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Gate {
    /// Whether a message may go out at `now`, `window` after the last; if so, it counts as sent.
    pub(crate) fn pass(&mut self, now: Instant, window: Duration) -> bool {
        let open = self.last.is_none_or(|at| now.saturating_duration_since(at) >= window);
        if open {
            self.last = Some(now);
        }
        open
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Watcher {
    pub fn new(config: Config) -> Watcher {
        Watcher { config, history: Vec::new(), warned_footprint: 0, growth: Gate::default(), cpu: Gate::default(), report: Gate::default() }
    }

    /// Takes a sample; returns what to log.
    pub fn observe(&mut self, now: Instant, s: &Snapshot) -> Vec<Event> {
        let now = self.history.last().map_or(now, |(last, _)| now.max(*last));
        let c = &self.config;
        let mut out = Vec::new();
        // Keep one sample at or past the longest window, so a window always has a start even
        // when sleeps run a little long.
        let keep = c.growth_window.max(c.cpu_window);
        if let Some(edge) = self.history.iter().rposition(|(at, _)| now.saturating_duration_since(*at) >= keep) {
            self.history.drain(..edge);
        }
        self.history.push((now, s.clone()));
        let history = &self.history;
        // The samples from the last one at or past `window` ago up to now.
        let since = |window: Duration| {
            let start = history.iter().rposition(|(at, _)| now.saturating_duration_since(*at) >= window).unwrap_or(0);
            &history[start..]
        };
        let event = |kind, line| Event { kind, line };

        if s.footprint >= c.warn_footprint && s.footprint >= self.warned_footprint.saturating_mul(2) {
            self.warned_footprint = s.footprint;
            out.push(event(
                Kind::Footprint,
                format!("{}: warning: footprint {} (peak {}){}", c.name, DisplayMb(s.footprint), DisplayMb(s.footprint_peak), MemoryNote(s)),
            ));
        }
        let window = since(c.growth_window);
        if let Some((then, first)) = window.first()
            && now.saturating_duration_since(*then) >= c.growth_window.mul_f64(0.9)
        {
            let grew = s.footprint.saturating_sub(first.footprint);
            if grew >= c.warn_growth
                && window.windows(2).all(|w| w[1].1.footprint >= w[0].1.footprint)
                && self.growth.pass(now, c.growth_window)
            {
                out.push(event(
                    Kind::Growth,
                    format!(
                        "{}: warning: footprint grew {} in {:.0}s to {}{}",
                        c.name,
                        DisplayMb(grew),
                        c.growth_window.as_secs_f64(),
                        DisplayMb(s.footprint),
                        MemoryNote(s)
                    ),
                ));
            }
        }
        if let Some((then, old)) = since(c.cpu_window).first() {
            let span = now.saturating_duration_since(*then).as_secs_f64();
            let cores = (clean_cpu_s(s.cpu_s) - clean_cpu_s(old.cpu_s)).max(0.0) / span.max(1e-9);
            if c.warn_cpu_cores.is_finite()
                && c.warn_cpu_cores >= 0.0
                && (cores * 100.0).is_finite()
                && span >= c.cpu_window.as_secs_f64() * 0.9
                && cores >= c.warn_cpu_cores
                && self.cpu.pass(now, c.cpu_window)
            {
                out.push(event(Kind::Cpu, format!("{}: warning: {:.0}% CPU over {:.0}s: {}", c.name, cores * 100.0, span, busiest(old, s, span))));
            }
        }
        if let Some(every) = c.report
            && self.report.pass(now, every)
        {
            out.push(event(
                Kind::Report,
                format!(
                    "{}: footprint {} (peak {}), resident {}, CPU {:.1}s ({:.1}s in exited threads), {} threads, {} fds{}",
                    c.name,
                    DisplayMb(s.footprint),
                    DisplayMb(s.footprint_peak),
                    DisplayMb(s.resident),
                    clean_cpu_s(s.cpu_s),
                    s.exited_cpu_s(),
                    s.threads.len(),
                    s.fds,
                    MemoryNote(s)
                ),
            ));
        }
        out
    }
}

/// The threads that used the most CPU between two samples, as percentages of one core.
pub(crate) fn busiest(old: &Snapshot, new: &Snapshot, span: f64) -> String {
    let span = clean_cpu_s(span);
    let mut used: Vec<(&str, f64, usize)> = Vec::with_capacity(new.threads.len() + 1);
    for (idx, t) in new.threads.iter().enumerate() {
        let before = old.threads.iter().find(|o| o.id == t.id).map_or(0.0, |o| clean_cpu_s(o.cpu_s));
        let name = if t.name.is_empty() { "unnamed" } else { t.name.as_str() };
        used.push((name, (clean_cpu_s(t.cpu_s) - before).max(0.0), idx));
    }
    // Whatever the live threads don't account for went to threads that exited in between,
    // counting only their CPU since `old`, not their whole lives.
    let live: f64 = used.iter().map(|(_, s, _)| *s).sum();
    let total = (clean_cpu_s(new.cpu_s) - clean_cpu_s(old.cpu_s)).max(0.0);
    let exited = if live.is_finite() { (total - live).max(0.0) } else { 0.0 };
    if exited > 0.01 * span {
        used.push(("exited threads", exited, new.threads.len()));
    }
    used.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    let denom = span.max(1e-9);
    let mut out = String::with_capacity(64);
    for (n, s, _) in used.iter().filter(|(_, s, _)| *s > 0.0).take(4) {
        let pct = 100.0 * s / denom;
        if !pct.is_finite() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        write!(out, "{n} {pct:.0}%").ok();
    }
    out
}

/// Where the footprint sits: the counted heap, the biggest gauges, and what nothing claims.
struct MemoryNote<'a>(&'a Snapshot);

impl std::fmt::Display for MemoryNote<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.0;
        match &s.heap {
            Some(h) if h.big_blocks > 0 => write!(
                f,
                "; heap {} live, {} in {} big blocks, largest request {}",
                DisplayMb(h.live.max(0) as u64),
                DisplayMb(h.big_live.max(0) as u64),
                h.big_blocks,
                DisplayMb(h.largest as u64),
            )?,
            Some(h) => write!(
                f,
                "; heap {} live (peak {})",
                DisplayMb(h.live.max(0) as u64),
                DisplayMb(h.peak.max(0) as u64),
            )?,
            None => {}
        }
        let mut first_gauge = true;
        for (n, b) in s.gauges.iter().filter(|(_, b)| *b > 0).take(3) {
            if first_gauge {
                f.write_str("; ")?;
                first_gauge = false;
            } else {
                f.write_str(", ")?;
            }
            write!(f, "{n} {}", DisplayMb(*b as u64))?;
        }
        if let Some(bytes) = s.unaccounted() {
            write!(f, "; unaccounted {}", DisplayMb(bytes.max(0) as u64))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "watcher_tests.rs"]
mod tests;
