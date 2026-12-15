//! CLI flag parsing and reproducible GPU benchmark probe state machines.

use std::io::Write as _;
use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{
    FrameEncoded, FrameOutcome, FrameStage, FrameStageEvent, PresentedOutcome, StageBoundary,
    ThreadCpuMark,
};

use crate::layout::LayoutMode;

pub const SHELF_SCROLL_KEY: &str = "shelf-scroll";
pub const DEFAULT_IDLE_RAM_SECS: f64 = 3.0;
pub const MAX_DISCARD_RETRIES: u32 = 16;

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const SCROLL_WARMUP_FRAMES: u32 = 20;
const SCROLL_HOT_DOWN_FRAMES: u32 = 70;
const SCROLL_HOT_FRAMES: u32 = 140;
const SCROLL_STEP_BURSTS: u32 = 12;
const SCROLL_BURST_MOVE_STEPS: u32 = 3;
const SCROLL_BURST_LEN: u32 = 10;
const SCROLL_EXPECTED_HOT: usize =
    (SCROLL_HOT_FRAMES + SCROLL_STEP_BURSTS * SCROLL_BURST_MOVE_STEPS) as usize;
const SCROLL_EXPECTED_QUIET: usize =
    (SCROLL_STEP_BURSTS * (SCROLL_BURST_LEN - SCROLL_BURST_MOVE_STEPS)) as usize;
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
    let (mut mode, mut probe, mut passthrough, mut i) = (
        LayoutMode::Masonry,
        ProbeKind::Interactive,
        Vec::new(),
        0usize,
    );

    while i < raw.len() {
        let arg = raw[i].as_str();
        if let Some(val) = arg.strip_prefix("--mode=") {
            mode = LayoutMode::parse(val)
                .ok_or_else(|| format!("invalid --mode `{val}` (expected masonry or uniform)"))?;
        } else if arg == "--mode" {
            let val = raw
                .get(i + 1)
                .ok_or_else(|| "--mode requires masonry or uniform".to_owned())?;
            mode = LayoutMode::parse(val)
                .ok_or_else(|| format!("invalid --mode `{val}` (expected masonry or uniform)"))?;
            i += 1;
        } else if arg == "--first-pixels" {
            probe = ProbeKind::FirstPixels;
        } else if let Some(val) = arg.strip_prefix("--idle-ram=") {
            probe = ProbeKind::IdleRam {
                secs: parse_secs(val)?,
            };
        } else if arg == "--idle-ram" {
            let secs = match raw.get(i + 1) {
                Some(next) if !next.starts_with("--") => {
                    i += 1;
                    parse_secs(next)?
                }
                _ => DEFAULT_IDLE_RAM_SECS,
            };
            probe = ProbeKind::IdleRam { secs };
        } else if arg == "--scroll-bench" {
            probe = ProbeKind::ScrollBench;
        } else if arg == "--static-repaint" {
            probe = ProbeKind::StaticRepaint;
        } else {
            passthrough.push(raw[i].clone());
        }
        i += 1;
    }

    Ok(CliConfig {
        mode,
        probe,
        passthrough,
    })
}

fn parse_secs(raw: &str) -> Result<f64, String> {
    let secs: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid --idle-ram `{raw}`"))?;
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
struct InFlightFrame {
    cpu_mark: Option<ThreadCpuMark>,
    wall_start: Instant,
    traffic_start: Option<ThreadTraffic>,
}

#[derive(Clone, Copy)]
struct FrameSample {
    cpu_us: f64,
    allocs: u64,
    alloc_bytes: u64,
}

/// UI-thread frame timing and allocation recorder fed by `on_frame_stage` and `on_frame_encoded`,
/// committing samples only when presentation is confirmed (`PresentedOutcome::Presented`).
#[derive(Default)]
pub struct ProbeRecorder {
    pub current_kind: FrameKind,
    in_flight: Option<InFlightFrame>,
    pending_redraw: Option<FrameSample>,
    last_drawn: Option<(FrameKind, FrameSample)>,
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
                let Some(start) = self.in_flight.take() else {
                    return;
                };
                let cpu_us = start
                    .cpu_mark
                    .and_then(rune::thread_cpu_since)
                    .map(|ns| ns / 1_000.0)
                    .unwrap_or_else(|| start.wall_start.elapsed().as_secs_f64() * 1e6);
                let (allocs, alloc_bytes) =
                    match (start.traffic_start, procwatch::alloc::thread_traffic()) {
                        (Some(a), Some(b)) => {
                            let d = b.delta_since(a);
                            (d.requests, d.bytes)
                        }
                        _ => (0, 0),
                    };
                self.pending_redraw = Some(FrameSample {
                    cpu_us,
                    allocs,
                    alloc_bytes,
                });
            }
        }
    }

    pub fn on_encoded(&mut self, frame: &FrameEncoded) {
        let sample = self.pending_redraw.take();
        if frame.outcome() != FrameOutcome::Drawn || self.current_kind == FrameKind::Ignore {
            return;
        }
        let sample = sample.unwrap_or_else(|| {
            let ms = frame.update_ms().unwrap_or(0.0) + frame.encode_ms().unwrap_or(0.0);
            FrameSample {
                cpu_us: ms * 1_000.0,
                allocs: 0,
                alloc_bytes: 0,
            }
        });
        self.last_drawn = Some((self.current_kind, sample));
    }

    pub fn commit_presented(&mut self) {
        let Some((kind, sample)) = self.last_drawn.take() else {
            return;
        };
        match kind {
            FrameKind::Ignore => return,
            FrameKind::Hot => self.hot_us.push(sample.cpu_us),
            FrameKind::Quiet => self.quiet_us.push(sample.cpu_us),
            FrameKind::Static => self.static_us.push(sample.cpu_us),
        }
        self.total_allocs = self.total_allocs.saturating_add(sample.allocs);
        self.total_alloc_bytes = self.total_alloc_bytes.saturating_add(sample.alloc_bytes);
        self.measured_frames = self.measured_frames.saturating_add(1);
    }

    pub fn discard_pending(&mut self) {
        self.last_drawn = None;
    }

    pub fn scroll_json(&self, mode: LayoutMode) -> Result<String, String> {
        if self.hot_us.len() < SCROLL_EXPECTED_HOT || self.quiet_us.len() < SCROLL_EXPECTED_QUIET {
            return Err(format!(
                "incomplete --scroll-bench samples: got {} hot (expected >= {}), {} quiet (expected >= {})",
                self.hot_us.len(),
                SCROLL_EXPECTED_HOT,
                self.quiet_us.len(),
                SCROLL_EXPECTED_QUIET,
            ));
        }
        let mut hot = self.hot_us.clone();
        let mut quiet = self.quiet_us.clone();
        let mut all = Vec::with_capacity(hot.len() + quiet.len());
        all.extend_from_slice(&hot);
        all.extend_from_slice(&quiet);
        hot.sort_unstable_by(f64::total_cmp);
        quiet.sort_unstable_by(f64::total_cmp);
        all.sort_unstable_by(f64::total_cmp);

        let hot_p50_us = percentile_sorted(&hot, 0.50);
        let quiet_p50_us = percentile_sorted(&quiet, 0.50);
        let p99_us = percentile_sorted(&all, 0.99);
        let denom = self.measured_frames.max(1) as f64;
        Ok(format!(
            r#"{{"mode":"{}","p50_ms":{:.3},"hot_p50_us":{:.2},"quiet_p50_us":{:.2},"p99_us":{:.2},"allocs_per_frame":{:.2},"alloc_bytes_per_frame":{:.2},"heap_live_bytes":{},"hot_samples":{},"quiet_samples":{}}}"#,
            mode.as_str(),
            hot_p50_us / 1_000.0,
            hot_p50_us,
            quiet_p50_us,
            p99_us,
            self.total_allocs as f64 / denom,
            self.total_alloc_bytes as f64 / denom,
            heap_live_bytes(),
            self.hot_us.len(),
            self.quiet_us.len(),
        ))
    }

    pub fn static_json(&self, mode: LayoutMode) -> Result<String, String> {
        let min_samples = STATIC_MEASURE_FRAMES as usize;
        if self.static_us.len() < min_samples {
            return Err(format!(
                "incomplete --static-repaint samples: got {} (expected >= {min_samples})",
                self.static_us.len(),
            ));
        }
        let mut samples = self.static_us.clone();
        samples.sort_unstable_by(f64::total_cmp);
        let p50_us = percentile_sorted(&samples, 0.50);
        let p95_us = percentile_sorted(&samples, 0.95);
        let denom = self.measured_frames.max(1) as f64;
        Ok(format!(
            r#"{{"mode":"{}","p50_ms":{:.3},"p50_us":{:.2},"p95_us":{:.2},"allocs_per_frame":{:.2},"alloc_bytes_per_frame":{:.2},"samples":{}}}"#,
            mode.as_str(),
            p50_us / 1_000.0,
            p50_us,
            p95_us,
            self.total_allocs as f64 / denom,
            self.total_alloc_bytes as f64 / denom,
            self.static_us.len(),
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollPhase {
    Init,
    Warmup { frame: u32 },
    Hot { frame: u32 },
    Stepped { burst: u32, step: u32 },
    Finishing,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollStep {
    MoveTo { y: f32, kind: FrameKind },
    HoldQuiet,
    Finish,
}

#[derive(Clone, Copy, Debug)]
pub struct ScrollMachine {
    phase: ScrollPhase,
    scroll_y: f32,
    pub discards: u32,
}

impl Default for ScrollMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollMachine {
    pub const fn new() -> Self {
        Self {
            phase: ScrollPhase::Init,
            scroll_y: 0.0,
            discards: 0,
        }
    }

    pub fn begin(&mut self) -> bool {
        if self.phase != ScrollPhase::Init {
            return false;
        }
        self.phase = ScrollPhase::Warmup { frame: 0 };
        true
    }

    pub fn next_step(&mut self) -> ScrollStep {
        match self.phase {
            ScrollPhase::Init | ScrollPhase::Done => ScrollStep::Finish,
            ScrollPhase::Warmup { frame } => {
                self.scroll_y = (frame + 1) as f32 * 60.0;
                self.phase = if frame + 1 < SCROLL_WARMUP_FRAMES {
                    ScrollPhase::Warmup { frame: frame + 1 }
                } else {
                    ScrollPhase::Hot { frame: 0 }
                };
                ScrollStep::MoveTo {
                    y: self.scroll_y,
                    kind: FrameKind::Ignore,
                }
            }
            ScrollPhase::Hot { frame } => {
                self.scroll_y = if frame < SCROLL_HOT_DOWN_FRAMES {
                    self.scroll_y + 360.0
                } else {
                    (self.scroll_y - 240.0).max(0.0)
                };
                self.phase = if frame + 1 < SCROLL_HOT_FRAMES {
                    ScrollPhase::Hot { frame: frame + 1 }
                } else {
                    ScrollPhase::Stepped { burst: 0, step: 0 }
                };
                ScrollStep::MoveTo {
                    y: self.scroll_y,
                    kind: FrameKind::Hot,
                }
            }
            ScrollPhase::Stepped { burst, step } => {
                let out = if step < SCROLL_BURST_MOVE_STEPS {
                    self.scroll_y += 720.0;
                    ScrollStep::MoveTo {
                        y: self.scroll_y,
                        kind: FrameKind::Hot,
                    }
                } else {
                    ScrollStep::HoldQuiet
                };
                self.phase = if step + 1 < SCROLL_BURST_LEN {
                    ScrollPhase::Stepped {
                        burst,
                        step: step + 1,
                    }
                } else if burst + 1 < SCROLL_STEP_BURSTS {
                    ScrollPhase::Stepped {
                        burst: burst + 1,
                        step: 0,
                    }
                } else {
                    ScrollPhase::Finishing
                };
                out
            }
            ScrollPhase::Finishing => {
                self.phase = ScrollPhase::Done;
                ScrollStep::Finish
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticPhase {
    Init,
    Warmup { remaining: u32 },
    Measuring { remaining: u32 },
    Done,
}

#[derive(Clone, Copy, Debug)]
pub struct StaticMachine {
    phase: StaticPhase,
    pub discards: u32,
}

impl Default for StaticMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StaticMachine {
    pub const fn new() -> Self {
        Self {
            phase: StaticPhase::Init,
            discards: 0,
        }
    }

    pub fn begin(&mut self) -> bool {
        if self.phase != StaticPhase::Init {
            return false;
        }
        self.phase = StaticPhase::Warmup {
            remaining: STATIC_WARMUP_FRAMES,
        };
        true
    }

    pub fn on_presented(&mut self) -> Option<FrameKind> {
        match self.phase {
            StaticPhase::Warmup { remaining } if remaining > 1 => {
                self.phase = StaticPhase::Warmup {
                    remaining: remaining - 1,
                };
                Some(FrameKind::Ignore)
            }
            StaticPhase::Warmup { .. } => {
                self.phase = StaticPhase::Measuring {
                    remaining: STATIC_MEASURE_FRAMES,
                };
                Some(FrameKind::Static)
            }
            StaticPhase::Measuring { remaining } if remaining > 1 => {
                self.phase = StaticPhase::Measuring {
                    remaining: remaining - 1,
                };
                Some(FrameKind::Static)
            }
            StaticPhase::Measuring { .. } => {
                self.phase = StaticPhase::Done;
                None
            }
            StaticPhase::Init | StaticPhase::Done => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstPixelsPhase {
    Pending,
    Armed { discards: u32 },
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IdleRamPhase {
    Pending { secs: f64 },
    Armed { secs: f64, discards: u32 },
    Waiting { secs: f64 },
    Done,
}

#[derive(Clone, Copy, Debug)]
pub enum ProbeState {
    Interactive,
    FirstPixels(FirstPixelsPhase),
    IdleRam(IdleRamPhase),
    ScrollBench(ScrollMachine),
    StaticRepaint(StaticMachine),
}

impl ProbeState {
    pub const fn from_kind(kind: ProbeKind) -> Self {
        match kind {
            ProbeKind::Interactive => Self::Interactive,
            ProbeKind::FirstPixels => Self::FirstPixels(FirstPixelsPhase::Pending),
            ProbeKind::IdleRam { secs } => Self::IdleRam(IdleRamPhase::Pending { secs }),
            ProbeKind::ScrollBench => Self::ScrollBench(ScrollMachine::new()),
            ProbeKind::StaticRepaint => Self::StaticRepaint(StaticMachine::new()),
        }
    }
}

struct MemorySample {
    heap_live_bytes: u64,
    rss_bytes: u64,
    footprint_bytes: Option<u64>,
}

fn sample_memory() -> MemorySample {
    let usage = procwatch::memory_usage();
    MemorySample {
        heap_live_bytes: heap_live_bytes(),
        rss_bytes: usage.resident.unwrap_or(0),
        footprint_bytes: usage.footprint,
    }
}

fn opt_u64_json(v: Option<u64>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "null".to_owned(),
    }
}

fn opt_mb_json(v: Option<u64>) -> String {
    match v {
        Some(n) => format!("{:.3}", n as f64 / BYTES_PER_MIB),
        None => "null".to_owned(),
    }
}

/// Maximum future horizon past callback delivery time `now` accepted for a platform-reported
/// presentation timestamp: Metal's `MTLDrawable.presentedTime` can lead `CACurrentMediaTime()`
/// by 1–2 VSync periods (60–120 Hz) when `addPresentedHandler` fires upon GPU scheduling, while
/// larger future offsets indicate bogus clock skew and fall back to `now`.
pub const MAX_PRESENT_FUTURE_HORIZON: Duration = Duration::from_millis(32);

/// Computes total elapsed time from process start to first presented pixels at callback time
/// `now`, preferring a platform-reported presentation timestamp
/// (`PresentedOutcome::Presented(Some(at))`) when it lies in
/// `[boot_instant, now + MAX_PRESENT_FUTURE_HORIZON]` and falling back to
/// `now.saturating_duration_since(boot_instant)` otherwise so pre-boot clock offsets or absurd
/// future clock skew cannot skew the metric.
pub fn first_pixels_elapsed_at(
    boot_age: Duration,
    boot_instant: Instant,
    outcome: PresentedOutcome,
    now: Instant,
) -> Duration {
    let max_at = now.checked_add(MAX_PRESENT_FUTURE_HORIZON).unwrap_or(now);
    let post_main = match outcome {
        PresentedOutcome::Presented(Some(at)) if at >= boot_instant && at <= max_at => {
            at.saturating_duration_since(boot_instant)
        }
        _ => now.saturating_duration_since(boot_instant),
    };
    boot_age + post_main
}

/// Computes total elapsed time from process start to first presented pixels using
/// `rune::time::now()` as the upper validation bound for platform-reported presentation timestamps.
pub fn first_pixels_elapsed(
    boot_age: Duration,
    boot_instant: Instant,
    outcome: PresentedOutcome,
) -> Duration {
    first_pixels_elapsed_at(boot_age, boot_instant, outcome, rune::time::now())
}

pub fn first_pixels_json(mode: LayoutMode, elapsed: Duration) -> String {
    let mem = sample_memory();
    format!(
        r#"{{"mode":"{}","first_pixels_ms":{:.3},"rss_mb":{:.3},"footprint_mb":{},"heap_live_bytes":{},"rss_bytes":{},"footprint_bytes":{}}}"#,
        mode.as_str(),
        elapsed.as_secs_f64() * 1000.0,
        mem.rss_bytes as f64 / BYTES_PER_MIB,
        opt_mb_json(mem.footprint_bytes),
        mem.heap_live_bytes,
        mem.rss_bytes,
        opt_u64_json(mem.footprint_bytes),
    )
}

pub fn idle_ram_json(mode: LayoutMode, secs: f64) -> String {
    let mem = sample_memory();
    format!(
        r#"{{"mode":"{}","footprint_mb":{},"rss_mb":{:.3},"idle_secs":{:.3},"heap_live_bytes":{},"rss_bytes":{},"footprint_bytes":{}}}"#,
        mode.as_str(),
        opt_mb_json(mem.footprint_bytes),
        mem.rss_bytes as f64 / BYTES_PER_MIB,
        secs,
        mem.heap_live_bytes,
        mem.rss_bytes,
        opt_u64_json(mem.footprint_bytes),
    )
}

pub fn emit_json_line(line: &str) {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}").ok();
    stdout.flush().ok();
}

pub fn heap_live_bytes() -> u64 {
    procwatch::alloc::live_bytes().unwrap_or(0).max(0) as u64
}

pub fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * p.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_optional_idle_ram_and_probe_flags() {
        let cfg = parse_args(["--idle-ram"].map(String::from)).unwrap();
        assert_eq!(
            cfg.probe,
            ProbeKind::IdleRam {
                secs: DEFAULT_IDLE_RAM_SECS
            }
        );
        let cfg = parse_args(["--idle-ram", "--mode", "uniform"].map(String::from)).unwrap();
        assert_eq!(
            (cfg.mode, cfg.probe),
            (
                LayoutMode::Uniform,
                ProbeKind::IdleRam {
                    secs: DEFAULT_IDLE_RAM_SECS
                }
            )
        );
        let cfg = parse_args(["--mode=masonry", "--idle-ram=5"].map(String::from)).unwrap();
        assert_eq!(
            (cfg.mode, cfg.probe),
            (LayoutMode::Masonry, ProbeKind::IdleRam { secs: 5.0 })
        );
        assert!(parse_args(["--idle-ram", "-1"].map(String::from)).is_err());
        assert_eq!(
            parse_args(["--first-pixels".into()]).unwrap().probe,
            ProbeKind::FirstPixels
        );
        assert_eq!(
            parse_args(["--scroll-bench".into()]).unwrap().probe,
            ProbeKind::ScrollBench
        );
        assert_eq!(
            parse_args(["--static-repaint".into()]).unwrap().probe,
            ProbeKind::StaticRepaint
        );
    }

    #[test]
    fn machines_complete_expected_presented_counts_and_validate_samples() {
        let mut m = ScrollMachine::new();
        assert!(m.begin());
        let (mut warm, mut hot, mut quiet, mut peak_y) = (0usize, 0usize, 0usize, 0.0_f32);
        loop {
            match m.next_step() {
                ScrollStep::MoveTo {
                    y,
                    kind: FrameKind::Ignore,
                } => {
                    warm += 1;
                    peak_y = peak_y.max(y);
                }
                ScrollStep::MoveTo {
                    y,
                    kind: FrameKind::Hot,
                } => {
                    hot += 1;
                    peak_y = peak_y.max(y);
                }
                ScrollStep::MoveTo { .. } => {}
                ScrollStep::HoldQuiet => quiet += 1,
                ScrollStep::Finish => break,
            }
        }
        assert_eq!(
            (warm, hot, quiet),
            (
                SCROLL_WARMUP_FRAMES as usize,
                SCROLL_EXPECTED_HOT,
                SCROLL_EXPECTED_QUIET
            )
        );
        assert!((peak_y - 35_520.0).abs() < 1.0);

        let mut st = StaticMachine::new();
        assert!(st.begin());
        let (mut sw, mut sm) = (0, 0);
        while let Some(k) = st.on_presented() {
            if k == FrameKind::Static {
                sm += 1;
            } else {
                sw += 1;
            }
        }
        assert_eq!((sw, sm), (STATIC_WARMUP_FRAMES - 1, STATIC_MEASURE_FRAMES));

        let empty = ProbeRecorder::default();
        assert!(empty.scroll_json(LayoutMode::Masonry).is_err());
        assert!(empty.static_json(LayoutMode::Uniform).is_err());
    }

    #[test]
    fn first_pixels_elapsed_validates_presentation_timestamp_bounds() {
        let boot_age = Duration::from_millis(42);
        let pre_boot = rune::time::now();
        let boot_instant = pre_boot + Duration::from_millis(20);
        let now = boot_instant + Duration::from_millis(100);
        let fallback_expected = boot_age + Duration::from_millis(100);

        // Valid timestamp inside [boot_instant, now] is used directly.
        let valid = first_pixels_elapsed_at(
            boot_age,
            boot_instant,
            PresentedOutcome::Presented(Some(boot_instant + Duration::from_millis(63))),
            now,
        );
        assert_eq!(valid, Duration::from_millis(105));

        // Exact endpoints remain valid.
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(boot_instant)),
                now,
            ),
            boot_age,
        );
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(now)),
                now,
            ),
            fallback_expected,
        );

        // Pre-boot timestamp (e.g. Wayland clock offset) must fall back instead of saturating to 0.
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(pre_boot)),
                now,
            ),
            fallback_expected,
        );

        // Future VSync scanout timestamp within the Metal horizon (+8 ms, up to +32 ms) is accepted.
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(now + Duration::from_millis(8))),
                now,
            ),
            fallback_expected + Duration::from_millis(8),
        );
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(now + MAX_PRESENT_FUTURE_HORIZON)),
                now,
            ),
            fallback_expected + MAX_PRESENT_FUTURE_HORIZON,
        );

        // Future timestamp past the 32 ms scanout horizon (+33 ms, +500 ms skew) falls back to `now`.
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(now + Duration::from_millis(33))),
                now,
            ),
            fallback_expected,
        );
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(Some(now + Duration::from_millis(500))),
                now,
            ),
            fallback_expected,
        );

        // Missing timestamp and discarded outcomes fall back cleanly.
        assert_eq!(
            first_pixels_elapsed_at(
                boot_age,
                boot_instant,
                PresentedOutcome::Presented(None),
                now,
            ),
            fallback_expected,
        );
        assert_eq!(
            first_pixels_elapsed_at(boot_age, boot_instant, PresentedOutcome::Discarded, now),
            fallback_expected,
        );

        let live = first_pixels_elapsed(boot_age, pre_boot, PresentedOutcome::Presented(None));
        assert!(live >= boot_age);
    }
}
