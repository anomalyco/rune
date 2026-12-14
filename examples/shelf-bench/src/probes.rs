//! CLI flag parsing and reproducible GPU benchmark probe state machines.

use std::io::Write as _;
use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{FrameEncoded, FrameOutcome, FrameStage, FrameStageEvent, StageBoundary, ThreadCpuMark};

use crate::layout::LayoutMode;

pub const SHELF_SCROLL_KEY: &str = "shelf-scroll";

const SCROLL_WARMUP_FRAMES: u32 = 20;
const SCROLL_HOT_FRAMES: u32 = 140;
const SCROLL_HOT_DOWN_FRAMES: u32 = 70;
const SCROLL_STEP_BURSTS: u32 = 12;
const SCROLL_BURST_LEN: u32 = 10;
const SCROLL_BURST_MOVE_STEPS: u32 = 3;
const STATIC_WARMUP_FRAMES: u32 = 8;
const STATIC_MEASURE_FRAMES: u32 = 120;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProbeKind {
    Interactive,
    FirstPixels,
    IdleRam { secs: f64 },
    ScrollBench,
    StaticRepaint,
}

impl ProbeKind {
    pub const fn needs_frame_metrics(self) -> bool {
        matches!(self, Self::ScrollBench | Self::StaticRepaint)
    }

    pub const fn is_benchmark(self) -> bool {
        !matches!(self, Self::Interactive)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliConfig {
    pub mode: LayoutMode,
    pub probe: ProbeKind,
    pub passthrough: Vec<String>,
}

/// Parses plain `std::env::args().skip(1)` flags without external CLI crates.
pub fn parse_args(args: impl IntoIterator<Item = String>) -> Result<CliConfig, String> {
    let raw: Vec<String> = args.into_iter().collect();
    let (mut mode, mut probe, mut passthrough, mut i) =
        (LayoutMode::Masonry, ProbeKind::Interactive, Vec::new(), 0usize);

    while i < raw.len() {
        let arg = raw[i].as_str();
        if let Some(val) = arg.strip_prefix("--mode=") {
            mode = LayoutMode::parse(val)
                .ok_or_else(|| format!("invalid --mode `{val}` (expected masonry or uniform)"))?;
        } else if arg == "--mode" {
            let val = raw.get(i + 1).ok_or_else(|| "--mode requires masonry or uniform".to_owned())?;
            mode = LayoutMode::parse(val)
                .ok_or_else(|| format!("invalid --mode `{val}` (expected masonry or uniform)"))?;
            i += 1;
        } else if arg == "--first-pixels" {
            probe = ProbeKind::FirstPixels;
        } else if let Some(val) = arg.strip_prefix("--idle-ram=") {
            probe = ProbeKind::IdleRam { secs: parse_secs(val)? };
        } else if arg == "--idle-ram" {
            let val = raw.get(i + 1).ok_or_else(|| "--idle-ram requires seconds >= 0".to_owned())?;
            probe = ProbeKind::IdleRam { secs: parse_secs(val)? };
            i += 1;
        } else if arg == "--scroll-bench" {
            probe = ProbeKind::ScrollBench;
        } else if arg == "--static-repaint" {
            probe = ProbeKind::StaticRepaint;
        } else {
            passthrough.push(raw[i].clone());
        }
        i += 1;
    }

    Ok(CliConfig { mode, probe, passthrough })
}

fn parse_secs(raw: &str) -> Result<f64, String> {
    let secs: f64 = raw.trim().parse().map_err(|_| format!("invalid --idle-ram `{raw}`"))?;
    if !secs.is_finite() || secs < 0.0 {
        return Err(format!("--idle-ram must be finite and >= 0 (got `{raw}`)"));
    }
    Ok(secs)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameKind {
    #[default]
    Ignore,
    Hot,
    Quiet,
    Static,
}

#[derive(Clone, Copy)]
struct InFlightFrame { cpu_mark: Option<ThreadCpuMark>, wall_start: Instant, traffic_start: Option<ThreadTraffic> }

#[derive(Clone, Copy)]
struct FrameSample { cpu_us: f64, allocs: u64, alloc_bytes: u64 }

/// UI-thread frame timing and allocation recorder fed by `on_frame_stage` and `on_frame_encoded`.
#[derive(Default)]
pub struct ProbeRecorder {
    pub current_kind: FrameKind,
    in_flight: Option<InFlightFrame>,
    pending: Option<FrameSample>,
    hot_us: Vec<f64>,
    quiet_us: Vec<f64>,
    static_us: Vec<f64>,
    total_allocs: u64,
    total_alloc_bytes: u64,
    measured_frames: u64,
}

impl ProbeRecorder {
    pub fn on_stage(&mut self, ev: &FrameStageEvent) {
        if ev.stage() != FrameStage::Redraw {
            return;
        }
        match ev.boundary() {
            StageBoundary::Begin => {
                self.in_flight = Some(InFlightFrame {
                    cpu_mark: rune::thread_cpu_mark(),
                    wall_start: rune::time::now(),
                    traffic_start: procwatch::alloc::thread_traffic(),
                });
            }
            StageBoundary::End => {
                let Some(start) = self.in_flight.take() else { return };
                let cpu_us = start
                    .cpu_mark
                    .and_then(rune::thread_cpu_since)
                    .map(|ns| ns / 1_000.0)
                    .unwrap_or_else(|| start.wall_start.elapsed().as_secs_f64() * 1e6);
                let (allocs, alloc_bytes) = match (start.traffic_start, procwatch::alloc::thread_traffic()) {
                    (Some(a), Some(b)) => {
                        let d = b.delta_since(a);
                        (d.requests, d.bytes)
                    }
                    _ => (0, 0),
                };
                self.pending = Some(FrameSample { cpu_us, allocs, alloc_bytes });
            }
        }
    }

    pub fn on_encoded(&mut self, frame: &FrameEncoded) {
        let sample = self.pending.take();
        if frame.outcome() == FrameOutcome::Skipped || self.current_kind == FrameKind::Ignore {
            return;
        }
        if self.current_kind == FrameKind::Static && frame.outcome() != FrameOutcome::Drawn {
            return;
        }
        let sample = sample.unwrap_or_else(|| {
            let ms = frame.update_ms().unwrap_or(0.0) + frame.encode_ms().unwrap_or(0.0);
            FrameSample { cpu_us: ms * 1_000.0, allocs: 0, alloc_bytes: 0 }
        });
        match self.current_kind {
            FrameKind::Ignore => {}
            FrameKind::Hot => self.hot_us.push(sample.cpu_us),
            FrameKind::Quiet => self.quiet_us.push(sample.cpu_us),
            FrameKind::Static => self.static_us.push(sample.cpu_us),
        }
        self.total_allocs = self.total_allocs.saturating_add(sample.allocs);
        self.total_alloc_bytes = self.total_alloc_bytes.saturating_add(sample.alloc_bytes);
        self.measured_frames = self.measured_frames.saturating_add(1);
    }

    pub fn scroll_json(&self, mode: LayoutMode) -> String {
        let mut hot = self.hot_us.clone();
        let mut quiet = self.quiet_us.clone();
        let mut all = Vec::with_capacity(hot.len() + quiet.len());
        all.extend_from_slice(&hot);
        all.extend_from_slice(&quiet);
        hot.sort_unstable_by(f64::total_cmp);
        quiet.sort_unstable_by(f64::total_cmp);
        all.sort_unstable_by(f64::total_cmp);
        let denom = self.measured_frames.max(1) as f64;
        format!(
            r#"{{"mode":"{}","hotP50Us":{:.2},"quietP50Us":{:.2},"p99Us":{:.2},"allocsPerFrame":{:.2},"allocBytesPerFrame":{:.2},"heapLiveBytes":{}}}"#,
            mode.as_str(),
            percentile_sorted(&hot, 0.50),
            percentile_sorted(&quiet, 0.50),
            percentile_sorted(&all, 0.99),
            self.total_allocs as f64 / denom,
            self.total_alloc_bytes as f64 / denom,
            heap_live_bytes(),
        )
    }

    pub fn static_json(&self, mode: LayoutMode) -> String {
        let mut samples = self.static_us.clone();
        samples.sort_unstable_by(f64::total_cmp);
        let denom = self.measured_frames.max(1) as f64;
        format!(
            r#"{{"mode":"{}","p50Us":{:.2},"p95Us":{:.2},"allocsPerFrame":{:.2},"allocBytesPerFrame":{:.2}}}"#,
            mode.as_str(),
            percentile_sorted(&samples, 0.50),
            percentile_sorted(&samples, 0.95),
            self.total_allocs as f64 / denom,
            self.total_alloc_bytes as f64 / denom,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollPhase { Warmup { frame: u32 }, Hot { frame: u32 }, Stepped { burst: u32, step: u32 }, Finishing, Done }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollStep { MoveTo { y: f32, kind: FrameKind }, HoldQuiet, FinishAndQuit, Done }

#[derive(Clone, Copy, Debug)]
pub struct ScrollMachine { phase: ScrollPhase, scroll_y: f32 }

impl Default for ScrollMachine {
    fn default() -> Self { Self::new() }
}

impl ScrollMachine {
    pub const fn new() -> Self {
        Self { phase: ScrollPhase::Warmup { frame: 0 }, scroll_y: 0.0 }
    }

    pub fn step(&mut self) -> ScrollStep {
        match self.phase {
            ScrollPhase::Warmup { frame } => {
                self.scroll_y = frame as f32 * 60.0;
                self.phase = if frame + 1 < SCROLL_WARMUP_FRAMES {
                    ScrollPhase::Warmup { frame: frame + 1 }
                } else {
                    ScrollPhase::Hot { frame: 0 }
                };
                ScrollStep::MoveTo { y: self.scroll_y, kind: FrameKind::Ignore }
            }
            ScrollPhase::Hot { frame } => {
                self.scroll_y = if frame < SCROLL_HOT_DOWN_FRAMES {
                    self.scroll_y + 220.0
                } else {
                    (self.scroll_y - 160.0).max(0.0)
                };
                self.phase = if frame + 1 < SCROLL_HOT_FRAMES {
                    ScrollPhase::Hot { frame: frame + 1 }
                } else {
                    ScrollPhase::Stepped { burst: 0, step: 0 }
                };
                ScrollStep::MoveTo { y: self.scroll_y, kind: FrameKind::Hot }
            }
            ScrollPhase::Stepped { burst, step } => {
                let out = if step < SCROLL_BURST_MOVE_STEPS {
                    self.scroll_y = (self.scroll_y + 420.0) % 28_000.0;
                    ScrollStep::MoveTo { y: self.scroll_y, kind: FrameKind::Hot }
                } else {
                    ScrollStep::HoldQuiet
                };
                self.phase = if step + 1 < SCROLL_BURST_LEN {
                    ScrollPhase::Stepped { burst, step: step + 1 }
                } else if burst + 1 < SCROLL_STEP_BURSTS {
                    ScrollPhase::Stepped { burst: burst + 1, step: 0 }
                } else {
                    ScrollPhase::Finishing
                };
                out
            }
            ScrollPhase::Finishing => {
                self.phase = ScrollPhase::Done;
                ScrollStep::FinishAndQuit
            }
            ScrollPhase::Done => ScrollStep::Done,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticPhase { Init, Warmup { remaining: u32 }, Measuring { remaining: u32 }, Done }

impl Default for StaticPhase { fn default() -> Self { Self::new() } }

impl StaticPhase {
    pub const fn new() -> Self { Self::Init }
    pub fn begin(&mut self) -> bool {
        if *self != Self::Init { return false; }
        *self = Self::Warmup { remaining: STATIC_WARMUP_FRAMES };
        true
    }
    pub fn on_presented(&mut self) -> Option<FrameKind> {
        match *self {
            Self::Warmup { remaining } if remaining > 1 => { *self = Self::Warmup { remaining: remaining - 1 }; Some(FrameKind::Ignore) }
            Self::Warmup { .. } => { *self = Self::Measuring { remaining: STATIC_MEASURE_FRAMES }; Some(FrameKind::Static) }
            Self::Measuring { remaining } if remaining > 1 => { *self = Self::Measuring { remaining: remaining - 1 }; Some(FrameKind::Static) }
            Self::Measuring { .. } => { *self = Self::Done; None }
            Self::Init | Self::Done => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ProbeState {
    Interactive,
    FirstPixels { armed: bool, done: bool },
    IdleRam { secs: f64, armed: bool, done: bool },
    ScrollBench(ScrollMachine),
    StaticRepaint(StaticPhase),
}

impl ProbeState {
    pub const fn from_kind(kind: ProbeKind) -> Self {
        match kind {
            ProbeKind::Interactive => Self::Interactive,
            ProbeKind::FirstPixels => Self::FirstPixels { armed: false, done: false },
            ProbeKind::IdleRam { secs } => Self::IdleRam { secs, armed: false, done: false },
            ProbeKind::ScrollBench => Self::ScrollBench(ScrollMachine::new()),
            ProbeKind::StaticRepaint => Self::StaticRepaint(StaticPhase::new()),
        }
    }
}

pub fn first_pixels_json(mode: LayoutMode, elapsed: Duration) -> String {
    format!(
        r#"{{"mode":"{}","firstPixelsMs":{:.3},"heapLiveBytes":{},"rssBytes":{}}}"#,
        mode.as_str(), elapsed.as_secs_f64() * 1000.0, heap_live_bytes(), rss_bytes(),
    )
}

pub fn idle_ram_json(mode: LayoutMode, secs: f64) -> String {
    format!(
        r#"{{"mode":"{}","idleSecs":{:.3},"heapLiveBytes":{},"rssBytes":{}}}"#,
        mode.as_str(), secs, heap_live_bytes(), rss_bytes(),
    )
}

pub fn emit_json_line(line: &str) {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}").ok();
    stdout.flush().ok();
}

pub fn heap_live_bytes() -> u64 { procwatch::alloc::live_bytes().unwrap_or(0).max(0) as u64 }
pub fn rss_bytes() -> u64 { procwatch::memory_usage().resident.unwrap_or(0) }

pub fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() { return 0.0; }
    let idx = (((sorted.len() - 1) as f64) * p.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flags_and_steps_probe_machines() {
        let cfg = parse_args(["--mode", "uniform", "--first-pixels"].map(String::from)).unwrap();
        assert_eq!((cfg.mode, cfg.probe), (LayoutMode::Uniform, ProbeKind::FirstPixels));
        let cfg = parse_args(["--mode=masonry", "--idle-ram=2.5"].map(String::from)).unwrap();
        assert_eq!((cfg.mode, cfg.probe), (LayoutMode::Masonry, ProbeKind::IdleRam { secs: 2.5 }));
        assert_eq!(parse_args(["--scroll-bench".into()]).unwrap().probe, ProbeKind::ScrollBench);
        assert_eq!(parse_args(["--static-repaint".into()]).unwrap().probe, ProbeKind::StaticRepaint);
        let (mut m, mut w, mut h, mut q, mut d) = (ScrollMachine::new(), 0, 0, 0, 0);
        for _ in 0..500 {
            match m.step() {
                ScrollStep::MoveTo { kind: FrameKind::Ignore, .. } => w += 1,
                ScrollStep::MoveTo { kind: FrameKind::Hot, .. } => h += 1,
                ScrollStep::MoveTo { .. } => {}
                ScrollStep::HoldQuiet => q += 1,
                ScrollStep::FinishAndQuit => { d += 1; break; }
                ScrollStep::Done => break,
            }
        }
        assert_eq!((w, h, q, d), (SCROLL_WARMUP_FRAMES, 176, 84, 1));
        let mut st = StaticPhase::new();
        assert!(st.begin());
        let (mut sw, mut sm) = (0, 0);
        while let Some(k) = st.on_presented() {
            if k == FrameKind::Static { sm += 1; } else { sw += 1; }
        }
        assert_eq!((sw, sm, st), (STATIC_WARMUP_FRAMES - 1, STATIC_MEASURE_FRAMES, StaticPhase::Done));
        assert_eq!(percentile_sorted(&[10.0, 20.0, 30.0, 40.0, 50.0], 0.5), 30.0);
    }
}