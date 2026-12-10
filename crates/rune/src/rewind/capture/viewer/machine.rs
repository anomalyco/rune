//! Explicit state machine for the offline `.runecap` time-travel viewer.
//!
//! Uses [`crate::machine::Effects`] and [`crate::machine::Attempt`] so playback timers, cadence
//! switches, frame seeking, suspicious-frame jumps, stage hit-testing, and inspector tabs never
//! rely on implicit boolean/Option clusters or stale timer callbacks.

use std::sync::Arc;

use crate::machine::{Attempt, Effects, Seq};

use super::analysis::{
    CaptureAnalysis, ElementDelta, ElementState, StageTransform, SuspiciousKind,
};
use crate::rewind::capture::Runecap;

/// Padding inside the stage canvas used for both rendering and hit-testing.
pub(crate) const STAGE_PAD_PT: f32 = 20.0;

/// Playback rate presets for timeline scrubbing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackCadence {
    /// Steps at 240 Hz (4.17 ms per frame) for crisp high-refresh frame scrubbing.
    #[default]
    Hz240,
    /// Steps at 120 Hz (8.33 ms per frame).
    Hz120,
    /// Steps at 60 Hz (16.67 ms per frame).
    Hz60,
    /// Steps at 30 Hz (33.33 ms per frame) for easier visual inspection.
    Hz30,
    /// Plays using the captured frame interval (`dt_ms`, clamped to `1..=250 ms`).
    Captured,
    /// Quarter-speed playback of captured intervals (`4x` slower, clamped to `16..=1000 ms`).
    SlowMo4x,
}

impl PlaybackCadence {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hz240 => "240 Hz",
            Self::Hz120 => "120 Hz",
            Self::Hz60 => "60 Hz",
            Self::Hz30 => "30 Hz",
            Self::Captured => "1x cap",
            Self::SlowMo4x => "0.25x",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Hz240 => Self::Hz120,
            Self::Hz120 => Self::Hz60,
            Self::Hz60 => Self::Hz30,
            Self::Hz30 => Self::Captured,
            Self::Captured => Self::SlowMo4x,
            Self::SlowMo4x => Self::Hz240,
        }
    }

    /// Interval in seconds before the next frame advance.
    pub fn step_secs(self, observed_dt_ms: Option<f32>) -> f64 {
        match self {
            Self::Hz240 => 1.0 / 240.0,
            Self::Hz120 => 1.0 / 120.0,
            Self::Hz60 => 1.0 / 60.0,
            Self::Hz30 => 1.0 / 30.0,
            Self::Captured => {
                let ms = observed_dt_ms
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(16.67)
                    .clamp(1.0, 250.0);
                f64::from(ms) / 1000.0
            }
            Self::SlowMo4x => {
                let ms = observed_dt_ms
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(16.67)
                    .clamp(4.0, 250.0);
                f64::from(ms) * 4.0 / 1000.0
            }
        }
    }
}

/// Active playback phase inside a loaded capture viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PlaybackState {
    #[default]
    Paused,
    Playing {
        attempt: Attempt,
        next_due: f64,
        cadence: PlaybackCadence,
    },
}

impl PlaybackState {
    #[inline]
    pub const fn is_playing(self) -> bool {
        matches!(self, Self::Playing { .. })
    }
}

/// Right-hand inspector tab selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InspectorTab {
    /// Per-frame geometry/opacity deltas (`dx`, `dy`, `dw`, `dh`, `Δopacity`) and element detail.
    #[default]
    Deltas,
    /// Freeze-time allowlisted semantic tree and incremental `semantic_deltas`.
    Semantics,
    /// Intervals, perf observations, coarse events, unsupported features, privacy & truncations.
    Diagnostics,
}

/// Cached reconstruction for the active frame so rendering and stage hit-testing never replay
/// checkpoints multiple times per frame.
#[derive(Clone, Debug, Default)]
struct FrameCache {
    elements: Vec<ElementState>,
    deltas: Vec<ElementDelta>,
}

/// State valid only while a `.runecap` v1 bundle is loaded and analyzed.
#[derive(Clone, Debug)]
pub struct LoadedViewer {
    pub analysis: Arc<CaptureAnalysis>,
    pub source_label: Option<String>,
    /// Current retained timeline frame (`0` when `retained_frame_count() == 0`).
    pub frame: usize,
    pub playback: PlaybackState,
    pub cadence: PlaybackCadence,
    pub selected_element: Option<u32>,
    /// All recorded boxes containing the last stage click (smallest-area first).
    pub overlap_candidates: Vec<u32>,
    pub overlap_index: usize,
    pub tab: InspectorTab,
    pub selected_semantic_delta: usize,
    pub show_trails: bool,
    pub show_unchanged: bool,
    cache: FrameCache,
}

impl LoadedViewer {
    fn from_analysis(analysis: CaptureAnalysis, source_label: Option<String>) -> Self {
        let landing_frame = analysis.initial_focus().landing_frame.unwrap_or(0);
        let initial_element = match analysis.initial_focus().target.as_ref() {
            Some(susp) => match &susp.kind {
                SuspiciousKind::GeometryJump { element_ids, .. } => element_ids.first().copied(),
                _ => None,
            },
            None => None,
        };
        let initial_tab = if analysis.is_rewind_disabled() {
            InspectorTab::Semantics
        } else {
            InspectorTab::Deltas
        };
        let mut loaded = Self {
            analysis: Arc::new(analysis),
            source_label,
            frame: landing_frame,
            playback: PlaybackState::Paused,
            cadence: PlaybackCadence::Hz240,
            selected_element: initial_element,
            overlap_candidates: Vec::new(),
            overlap_index: 0,
            tab: initial_tab,
            selected_semantic_delta: 0,
            show_trails: true,
            show_unchanged: true,
            cache: FrameCache::default(),
        };
        loaded.refresh_cache();
        loaded
    }

    fn refresh_cache(&mut self) {
        if self.analysis.is_rewind_disabled() {
            self.cache.elements = self.analysis.freeze_time_boxes();
            self.cache.deltas.clear();
        } else {
            let (elements, deltas) = self.analysis.frame_snapshot(self.frame);
            self.cache.elements = elements;
            self.cache.deltas = deltas;
        }
    }

    fn set_frame(&mut self, next: usize) {
        if self.frame != next {
            self.frame = next;
            self.refresh_cache();
        }
        self.overlap_candidates.clear();
        self.overlap_index = 0;
    }

    /// Retained frame index if the capture has at least one retained timeline frame.
    #[inline]
    pub fn current_retained_frame(&self) -> Option<usize> {
        (!self.analysis.is_rewind_disabled()).then_some(self.frame)
    }

    /// Cached recorded boxes for the active frame (or freeze-time semantic boxes when Rewind was
    /// disabled).
    #[inline]
    pub fn cached_elements(&self) -> &[ElementState] {
        &self.cache.elements
    }

    /// Cached sorted element deltas for the active retained frame (empty when Rewind was disabled).
    #[inline]
    pub fn cached_deltas(&self) -> &[ElementDelta] {
        &self.cache.deltas
    }
}

/// Top-level viewer state: either waiting for a capture, showing a bounded decode error, or
/// inspecting a loaded `.runecap` bundle.
#[derive(Clone, Debug, Default)]
pub enum ViewerState {
    #[default]
    Empty,
    Error {
        source_label: Option<String>,
        message: String,
    },
    Loaded(Box<LoadedViewer>),
}

/// Inputs driving the viewer state machine.
#[derive(Clone, Debug)]
pub enum ViewerEvent {
    LoadBytes {
        source_label: Option<String>,
        bytes: Vec<u8>,
    },
    LoadRunecap {
        source_label: Option<String>,
        runecap: Box<Runecap>,
    },
    LoadError {
        source_label: Option<String>,
        message: String,
    },
    SeekFrame(usize),
    StepFrame(isize),
    JumpFirstSuspicious,
    JumpNextSuspicious(isize),
    TogglePlay {
        now: f64,
    },
    Pause,
    SetCadence {
        cadence: PlaybackCadence,
        now: f64,
    },
    CycleCadence {
        now: f64,
    },
    TimerDue {
        attempt: Attempt,
        now: f64,
    },
    SelectElement(Option<u32>),
    StageClick {
        x: f32,
        y: f32,
        stage_w: f32,
        stage_h: f32,
    },
    CycleOverlap,
    SetTab(InspectorTab),
    SelectSemanticDelta(usize),
    ToggleTrails,
    ToggleUnchanged,
    ClearSelection,
}

/// Side effects requested by [`step`] for the host caller to execute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewerEffect {
    /// Schedule a timer wake at `due` seconds on the runtime clock (`Tx::wake_at`).
    WakeAt(f64),
    /// State changed visibly; re-render the viewer.
    Redraw,
}

/// Pure state transition function for the offline `.runecap` viewer.
pub fn step(seq: &mut Seq, state: &mut ViewerState, event: ViewerEvent) -> Effects<ViewerEffect> {
    match event {
        ViewerEvent::LoadBytes {
            source_label,
            bytes,
        } => {
            // Invalidate any in-flight playback attempt from a previously loaded capture.
            let _ = seq.next();
            match CaptureAnalysis::from_bytes(&bytes) {
                Ok(analysis) => {
                    *state = ViewerState::Loaded(Box::new(LoadedViewer::from_analysis(
                        analysis,
                        source_label,
                    )));
                }
                Err(err) => {
                    *state = ViewerState::Error {
                        source_label,
                        message: err.to_string(),
                    };
                }
            }
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::LoadRunecap {
            source_label,
            runecap,
        } => {
            let _ = seq.next();
            let analysis = CaptureAnalysis::from_runecap(*runecap);
            *state = ViewerState::Loaded(Box::new(LoadedViewer::from_analysis(
                analysis,
                source_label,
            )));
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::LoadError {
            source_label,
            message,
        } => {
            let _ = seq.next();
            *state = ViewerState::Error {
                source_label,
                message,
            };
            Effects::one(ViewerEffect::Redraw)
        }
        other => {
            let ViewerState::Loaded(loaded) = state else {
                return Effects::none();
            };
            step_loaded(seq, loaded, other)
        }
    }
}

fn step_loaded(
    seq: &mut Seq,
    loaded: &mut LoadedViewer,
    event: ViewerEvent,
) -> Effects<ViewerEffect> {
    let frame_count = loaded.analysis.retained_frame_count();
    match event {
        ViewerEvent::SeekFrame(target) => {
            if frame_count == 0 {
                return Effects::none();
            }
            let clamped = target.min(frame_count - 1);
            let was_playing = loaded.playback.is_playing();
            loaded.playback = PlaybackState::Paused;
            if loaded.frame != clamped || was_playing {
                loaded.set_frame(clamped);
                Effects::one(ViewerEffect::Redraw)
            } else {
                Effects::none()
            }
        }
        ViewerEvent::StepFrame(delta) => {
            if frame_count == 0 {
                return Effects::none();
            }
            let was_playing = loaded.playback.is_playing();
            loaded.playback = PlaybackState::Paused;
            let next = loaded
                .frame
                .saturating_add_signed(delta)
                .min(frame_count - 1);
            if next != loaded.frame {
                loaded.set_frame(next);
                Effects::one(ViewerEffect::Redraw)
            } else if was_playing {
                Effects::one(ViewerEffect::Redraw)
            } else {
                Effects::none()
            }
        }
        ViewerEvent::JumpFirstSuspicious => {
            loaded.playback = PlaybackState::Paused;
            let landing = loaded
                .analysis
                .initial_focus()
                .landing_frame
                .map(|f| f.min(frame_count.saturating_sub(1)));
            let jump_el = loaded
                .analysis
                .initial_focus()
                .target
                .as_ref()
                .and_then(|susp| match &susp.kind {
                    SuspiciousKind::GeometryJump { element_ids, .. } => {
                        element_ids.first().copied()
                    }
                    _ => None,
                });
            if let Some(target_frame) = landing {
                loaded.set_frame(target_frame);
            } else {
                loaded.overlap_candidates.clear();
                loaded.overlap_index = 0;
            }
            if let Some(first_id) = jump_el {
                loaded.selected_element = Some(first_id);
            }
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::JumpNextSuspicious(dir) => {
            if frame_count == 0 {
                return Effects::none();
            }
            loaded.playback = PlaybackState::Paused;
            let Some(next_frame) = loaded.analysis.next_suspicious_retained(loaded.frame, dir)
            else {
                return Effects::none();
            };
            loaded.set_frame(next_frame);
            if let Some(jump_id) = loaded
                .analysis
                .suspicious_frames()
                .iter()
                .filter(|s| s.retained_frame == Some(next_frame))
                .find_map(|s| match &s.kind {
                    SuspiciousKind::GeometryJump { element_ids, .. } => {
                        element_ids.first().copied()
                    }
                    _ => None,
                })
            {
                loaded.selected_element = Some(jump_id);
            }
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::TogglePlay { now } => {
            if frame_count <= 1 {
                loaded.playback = PlaybackState::Paused;
                return Effects::none();
            }
            match loaded.playback {
                PlaybackState::Playing { .. } => {
                    loaded.playback = PlaybackState::Paused;
                    Effects::one(ViewerEffect::Redraw)
                }
                PlaybackState::Paused => start_playing(seq, loaded, now),
            }
        }
        ViewerEvent::Pause => {
            if loaded.playback.is_playing() {
                loaded.playback = PlaybackState::Paused;
                Effects::one(ViewerEffect::Redraw)
            } else {
                Effects::none()
            }
        }
        ViewerEvent::SetCadence { cadence, now } => {
            loaded.cadence = cadence;
            if loaded.playback.is_playing() && frame_count > 1 {
                start_playing(seq, loaded, now)
            } else {
                Effects::one(ViewerEffect::Redraw)
            }
        }
        ViewerEvent::CycleCadence { now } => {
            loaded.cadence = loaded.cadence.next();
            if loaded.playback.is_playing() && frame_count > 1 {
                start_playing(seq, loaded, now)
            } else {
                Effects::one(ViewerEffect::Redraw)
            }
        }
        ViewerEvent::TimerDue { attempt, now } => {
            let PlaybackState::Playing {
                attempt: active,
                next_due,
                cadence,
            } = loaded.playback
            else {
                return Effects::none();
            };
            if active != attempt || now < next_due || frame_count <= 1 {
                return Effects::none();
            }
            loaded.set_frame((loaded.frame + 1) % frame_count);
            let dt = cadence.step_secs(loaded.analysis.frame_interval_ms(loaded.frame));
            let next = (next_due + dt).max(now + 1.0 / 480.0);
            loaded.playback = PlaybackState::Playing {
                attempt: active,
                next_due: next,
                cadence,
            };
            Effects::two(ViewerEffect::Redraw, ViewerEffect::WakeAt(next))
        }
        ViewerEvent::SelectElement(id) => {
            if loaded.selected_element == id {
                return Effects::none();
            }
            loaded.selected_element = id;
            if let Some(sel) = id {
                if let Some(pos) = loaded.overlap_candidates.iter().position(|&c| c == sel) {
                    loaded.overlap_index = pos;
                } else {
                    loaded.overlap_candidates.clear();
                    loaded.overlap_index = 0;
                }
            } else {
                loaded.overlap_candidates.clear();
                loaded.overlap_index = 0;
            }
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::StageClick {
            x,
            y,
            stage_w,
            stage_h,
        } => {
            let transform = StageTransform::fit(
                loaded.analysis.viewport_pt(),
                [stage_w, stage_h],
                STAGE_PAD_PT,
            );
            let hits = CaptureAnalysis::hit_test_boxes(loaded.cached_elements(), x, y, transform);
            if hits.is_empty() {
                loaded.selected_element = None;
                loaded.overlap_candidates.clear();
                loaded.overlap_index = 0;
            } else if hits == loaded.overlap_candidates && !hits.is_empty() {
                loaded.overlap_index = (loaded.overlap_index + 1) % hits.len();
                loaded.selected_element = Some(hits[loaded.overlap_index]);
            } else {
                loaded.selected_element = Some(hits[0]);
                loaded.overlap_candidates = hits;
                loaded.overlap_index = 0;
            }
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::CycleOverlap => {
            if loaded.overlap_candidates.len() <= 1 {
                return Effects::none();
            }
            loaded.overlap_index = (loaded.overlap_index + 1) % loaded.overlap_candidates.len();
            loaded.selected_element = Some(loaded.overlap_candidates[loaded.overlap_index]);
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::SetTab(tab) => {
            if loaded.tab == tab {
                Effects::none()
            } else {
                loaded.tab = tab;
                Effects::one(ViewerEffect::Redraw)
            }
        }
        ViewerEvent::SelectSemanticDelta(idx) => {
            let count = loaded.analysis.runecap().semantic_deltas.len();
            if count == 0 {
                return Effects::none();
            }
            let clamped = idx.min(count - 1);
            if loaded.selected_semantic_delta == clamped {
                Effects::none()
            } else {
                loaded.selected_semantic_delta = clamped;
                Effects::one(ViewerEffect::Redraw)
            }
        }
        ViewerEvent::ToggleTrails => {
            loaded.show_trails = !loaded.show_trails;
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::ToggleUnchanged => {
            loaded.show_unchanged = !loaded.show_unchanged;
            Effects::one(ViewerEffect::Redraw)
        }
        ViewerEvent::ClearSelection => {
            let changed =
                loaded.selected_element.is_some() || !loaded.overlap_candidates.is_empty();
            loaded.selected_element = None;
            loaded.overlap_candidates.clear();
            loaded.overlap_index = 0;
            if changed {
                Effects::one(ViewerEffect::Redraw)
            } else {
                Effects::none()
            }
        }
        ViewerEvent::LoadBytes { .. }
        | ViewerEvent::LoadRunecap { .. }
        | ViewerEvent::LoadError { .. } => Effects::none(),
    }
}

fn start_playing(seq: &mut Seq, loaded: &mut LoadedViewer, now: f64) -> Effects<ViewerEffect> {
    let attempt = seq.next();
    let cadence = loaded.cadence;
    let dt = cadence.step_secs(loaded.analysis.frame_interval_ms(loaded.frame));
    let due = now + dt;
    loaded.playback = PlaybackState::Playing {
        attempt,
        next_due: due,
        cadence,
    };
    Effects::two(ViewerEffect::Redraw, ViewerEffect::WakeAt(due))
}
