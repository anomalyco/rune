//! Exclusive stage timing accumulator and in-place per-attempt LIFO unwind state machine.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{FrameStage, FrameStageEvent, StageBoundary};

pub(crate) const KNOWN_STAGES: usize = 17;
/// Total stage slots exported in `dictionaries.stages` and `ExportFrame::stages_us`
/// (17 known stages plus `"other"` at index `17`).
pub const EXPORT_STAGE_COUNT: usize = KNOWN_STAGES + 1;
pub(crate) const MAX_STACK_DEPTH: usize = 64;

/// Canonical stable wire names matching [`ALL_STAGES`] at indices `0..17` plus `"other"` at `17`.
pub const STAGE_NAMES: [&str; EXPORT_STAGE_COUNT] = [
    "redraw",
    "display_link",
    "acquire",
    "runtime",
    "view",
    "commit",
    "layout",
    "text",
    "glyph_atlas",
    "paint",
    "apply",
    "upload",
    "encode",
    "submit",
    "present",
    "text_warm",
    "system_font_fallback",
    "other",
];

/// Canonical table of known [`FrameStage`] variants. Never exposes enum discriminants as wire IDs.
pub(crate) const ALL_STAGES: [FrameStage; KNOWN_STAGES] = [
    FrameStage::Redraw,
    FrameStage::DisplayLink,
    FrameStage::Acquire,
    FrameStage::Runtime,
    FrameStage::View,
    FrameStage::Commit,
    FrameStage::Layout,
    FrameStage::Text,
    FrameStage::GlyphAtlas,
    FrameStage::Paint,
    FrameStage::Apply,
    FrameStage::Upload,
    FrameStage::Encode,
    FrameStage::Submit,
    FrameStage::Present,
    FrameStage::TextWarm,
    FrameStage::SystemFontFallback,
];

#[inline]
pub(crate) fn stage_index(stage: FrameStage) -> Option<usize> {
    match stage {
        FrameStage::Redraw => Some(0),
        FrameStage::DisplayLink => Some(1),
        FrameStage::Acquire => Some(2),
        FrameStage::Runtime => Some(3),
        FrameStage::View => Some(4),
        FrameStage::Commit => Some(5),
        FrameStage::Layout => Some(6),
        FrameStage::Text => Some(7),
        FrameStage::GlyphAtlas => Some(8),
        FrameStage::Paint => Some(9),
        FrameStage::Apply => Some(10),
        FrameStage::Upload => Some(11),
        FrameStage::Encode => Some(12),
        FrameStage::Submit => Some(13),
        FrameStage::Present => Some(14),
        FrameStage::TextWarm => Some(15),
        FrameStage::SystemFontFallback => Some(16),
        _ => None,
    }
}

#[inline]
pub(crate) fn stage_name_by_index(idx: usize) -> &'static str {
    STAGE_NAMES.get(idx).copied().unwrap_or("other")
}

#[inline]
pub(crate) fn stage_name(stage: FrameStage) -> &'static str {
    stage_index(stage).map_or("other", stage_name_by_index)
}

/// Optional default UI presentation grouping over raw exclusive [`FrameStage`] durations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StageGroup {
    Host,
    View,
    Layout,
    Text,
    Paint,
    EncodeSubmit,
    Pacing,
    Other,
}

/// Default grouping for a [`FrameStage`]. Unknown future stages map to [`StageGroup::Other`].
pub fn default_stage_group(stage: FrameStage) -> StageGroup {
    match stage {
        FrameStage::Redraw | FrameStage::Runtime => StageGroup::Host,
        FrameStage::View | FrameStage::Commit => StageGroup::View,
        FrameStage::Layout | FrameStage::Apply => StageGroup::Layout,
        FrameStage::Text
        | FrameStage::GlyphAtlas
        | FrameStage::TextWarm
        | FrameStage::SystemFontFallback => StageGroup::Text,
        FrameStage::Paint => StageGroup::Paint,
        FrameStage::Upload | FrameStage::Encode | FrameStage::Submit => StageGroup::EncodeSubmit,
        FrameStage::DisplayLink | FrameStage::Acquire | FrameStage::Present => StageGroup::Pacing,
        _ => StageGroup::Other,
    }
}

/// Exclusive CPU wall-clock durations accumulated per [`FrameStage`] for one frame (or mean
/// across complete frames). Raw stage times are never rescaled to match `FrameEncoded` work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageTimes {
    known: [Duration; KNOWN_STAGES],
    other: Duration,
}

impl StageTimes {
    pub fn get(&self, stage: FrameStage) -> Duration {
        match stage_index(stage) {
            Some(idx) => self.known[idx],
            None => Duration::ZERO,
        }
    }

    pub fn other(&self) -> Duration {
        self.other
    }

    pub fn iter(&self) -> impl Iterator<Item = (FrameStage, Duration)> + '_ {
        ALL_STAGES
            .iter()
            .copied()
            .zip(self.known.iter().copied())
            .filter(|(_, d)| !d.is_zero())
    }

    pub fn pacing_calls(&self) -> Duration {
        self.get(FrameStage::DisplayLink)
            .saturating_add(self.get(FrameStage::Acquire))
            .saturating_add(self.get(FrameStage::Present))
    }

    pub fn largest_non_pacing_stage(&self) -> Option<FrameStage> {
        let mut best: Option<(FrameStage, Duration)> = None;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if matches!(
                stage,
                FrameStage::Redraw
                    | FrameStage::DisplayLink
                    | FrameStage::Acquire
                    | FrameStage::Present
            ) {
                continue;
            }
            let d = self.known[idx];
            if d.is_zero() {
                continue;
            }
            if best.is_none_or(|(_, prev)| d > prev) {
                best = Some((stage, d));
            }
        }
        best.map(|(s, _)| s)
    }

    pub fn group(&self, group: StageGroup) -> Duration {
        if group == StageGroup::Other {
            return self.other;
        }
        let mut sum = Duration::ZERO;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if default_stage_group(stage) == group {
                sum = sum.saturating_add(self.known[idx]);
            }
        }
        sum
    }

    pub fn largest_in(&self, group: StageGroup) -> Option<FrameStage> {
        let mut best: Option<(FrameStage, Duration)> = None;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if default_stage_group(stage) != group {
                continue;
            }
            let d = self.known[idx];
            if d.is_zero() {
                continue;
            }
            if best.is_none_or(|(_, prev)| d > prev) {
                best = Some((stage, d));
            }
        }
        best.map(|(s, _)| s)
    }

    pub(crate) fn add_stage(&mut self, stage: FrameStage, duration: Duration) {
        match stage_index(stage) {
            Some(idx) => self.known[idx] = self.known[idx].saturating_add(duration),
            None => self.other = self.other.saturating_add(duration),
        }
    }

    pub(crate) fn known_slice(&self) -> &[Duration; KNOWN_STAGES] {
        &self.known
    }

    pub(crate) fn total_exclusive_nanos(&self) -> u128 {
        let mut sum = self.other.as_nanos();
        for d in &self.known {
            sum = sum.saturating_add(d.as_nanos());
        }
        sum
    }

    /// Exclusive duration across non-pacing stages (`total - pacing_calls`).
    pub(crate) fn work_exclusive_nanos(&self) -> u128 {
        self.total_exclusive_nanos().saturating_sub(self.pacing_calls().as_nanos())
    }

    pub(crate) fn from_mean_nanos(known_ns: &[u128; KNOWN_STAGES], other_ns: u128, count: usize) -> Self {
        let denom = count as u128;
        let to_dur = |ns: u128| {
            let avg = ns / denom;
            let secs = (avg / 1_000_000_000).min(u128::from(u64::MAX)) as u64;
            let sub = (avg % 1_000_000_000) as u32;
            Duration::new(secs, sub)
        };
        let mut known = [Duration::ZERO; KNOWN_STAGES];
        for i in 0..KNOWN_STAGES {
            known[i] = to_dur(known_ns[i]);
        }
        Self { known, other: to_dur(other_ns) }
    }
}

#[derive(Clone, Copy, Debug)]
struct StackFrame {
    stage: FrameStage,
    start: Instant,
    child_elapsed: Duration,
}

#[derive(Clone, Copy, Debug, Default)]
enum AttemptPhase {
    #[default]
    Idle,
    Collecting {
        seq: u64,
        depth: usize,
        times: StageTimes,
        alloc_start: Option<ThreadTraffic>,
    },
    Closed {
        seq: u64,
        times: StageTimes,
        ui_alloc: Option<ThreadTraffic>,
    },
    Invalid {
        seq: u64,
    },
}

/// Explicit per-attempt stage-unwinding state machine with an in-place reusable stack buffer
/// (never copies the 64-slot stack array across state transitions).
#[derive(Clone, Debug)]
pub(crate) struct AttemptReducer {
    phase: AttemptPhase,
    stack: [Option<StackFrame>; MAX_STACK_DEPTH],
}

impl Default for AttemptReducer {
    fn default() -> Self {
        Self { phase: AttemptPhase::Idle, stack: [None; MAX_STACK_DEPTH] }
    }
}

impl AttemptReducer {
    pub(crate) fn reset(&mut self) {
        self.phase = AttemptPhase::Idle;
    }

    pub(crate) fn on_interrupted(&mut self) {
        self.phase = match self.phase {
            AttemptPhase::Collecting { seq, .. } | AttemptPhase::Closed { seq, .. } => {
                AttemptPhase::Invalid { seq }
            }
            other => other,
        };
    }

    pub(crate) fn on_stage(&mut self, event: &FrameStageEvent) {
        self.on_stage_parts(event.at(), event.stage(), event.boundary(), event.seq());
    }

    pub(crate) fn on_stage_parts(
        &mut self,
        at: Instant,
        stage: FrameStage,
        boundary: StageBoundary,
        seq: Option<u64>,
    ) {
        let Some(seq) = seq else {
            return;
        };

        if stage == FrameStage::Redraw && boundary == StageBoundary::Begin {
            self.stack[0] = Some(StackFrame {
                stage: FrameStage::Redraw,
                start: at,
                child_elapsed: Duration::ZERO,
            });
            self.phase = AttemptPhase::Collecting {
                seq,
                depth: 1,
                times: StageTimes::default(),
                alloc_start: procwatch::alloc::thread_traffic(),
            };
            return;
        }

        let AttemptPhase::Collecting { seq: cur_seq, depth, times, alloc_start } = &mut self.phase
        else {
            return;
        };
        if *cur_seq != seq {
            self.phase = AttemptPhase::Invalid { seq: *cur_seq };
            return;
        }

        match boundary {
            StageBoundary::Begin => {
                if *depth >= MAX_STACK_DEPTH {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return;
                }
                if *depth > 0
                    && let Some(parent) = self.stack[*depth - 1]
                    && at < parent.start
                {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return;
                }
                self.stack[*depth] = Some(StackFrame {
                    stage,
                    start: at,
                    child_elapsed: Duration::ZERO,
                });
                *depth += 1;
            }
            StageBoundary::End => {
                if *depth == 0 {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return;
                }
                let Some(top) = self.stack[*depth - 1].take() else {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return;
                };
                *depth -= 1;
                if top.stage != stage || at < top.start {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return;
                }
                let total = at.saturating_duration_since(top.start);
                if top.child_elapsed > total {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return;
                }
                let exclusive = total.saturating_sub(top.child_elapsed);
                times.add_stage(top.stage, exclusive);
                if *depth > 0
                    && let Some(parent) = self.stack[*depth - 1].as_mut()
                {
                    parent.child_elapsed = parent.child_elapsed.saturating_add(total);
                }
                if *depth == 0 {
                    let alloc_end = procwatch::alloc::thread_traffic();
                    let ui_alloc = alloc_start.zip(alloc_end).map(|(start, end)| ThreadTraffic {
                        requests: end.requests.wrapping_sub(start.requests),
                        bytes: end.bytes.wrapping_sub(start.bytes),
                    });
                    let finished_seq = *cur_seq;
                    let finished_times = *times;
                    self.phase = AttemptPhase::Closed {
                        seq: finished_seq,
                        times: finished_times,
                        ui_alloc,
                    };
                }
            }
        }
    }

    pub(crate) fn take_for_encoded(
        &mut self,
        seq: u64,
    ) -> (Option<StageTimes>, Option<ThreadTraffic>) {
        match self.phase {
            AttemptPhase::Closed { seq: s, times, ui_alloc } if s == seq => {
                self.phase = AttemptPhase::Idle;
                (Some(times), ui_alloc)
            }
            AttemptPhase::Collecting { seq: s, .. } if s == seq => {
                self.phase = AttemptPhase::Idle;
                (None, None)
            }
            // Mismatched seq: keep the active/closed attempt intact for its own Encoded report.
            AttemptPhase::Closed { .. } | AttemptPhase::Collecting { .. } => (None, None),
            AttemptPhase::Invalid { seq: s } if s == seq => {
                self.phase = AttemptPhase::Idle;
                (None, None)
            }
            AttemptPhase::Invalid { .. } | AttemptPhase::Idle => (None, None),
        }
    }
}
