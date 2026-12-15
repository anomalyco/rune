//! Exclusive stage timing accumulator and in-place per-attempt LIFO unwind state machine.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{FrameStage, FrameStageEvent, StageBoundary};

pub(crate) const KNOWN_STAGES: usize = 24;
/// Total stage slots exported in `dictionaries.stages` and `ExportFrame::stages_us`
/// (24 known stages plus `"other"` at index `24`).
pub const EXPORT_STAGE_COUNT: usize = KNOWN_STAGES + 1;
pub(crate) const MAX_STACK_DEPTH: usize = 64;

/// Canonical stable wire names matching [`ALL_STAGES`] at indices `0..24` plus `"other"` at `24`.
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
    "input",
    "motion",
    "a11y",
    "poll",
    "damage",
    "occlude",
    "layers",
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
    FrameStage::Input,
    FrameStage::Motion,
    FrameStage::A11y,
    FrameStage::Poll,
    FrameStage::Damage,
    FrameStage::Occlude,
    FrameStage::Layers,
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
        FrameStage::Input => Some(17),
        FrameStage::Motion => Some(18),
        FrameStage::A11y => Some(19),
        FrameStage::Poll => Some(20),
        FrameStage::Damage => Some(21),
        FrameStage::Occlude => Some(22),
        FrameStage::Layers => Some(23),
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
        FrameStage::Redraw
        | FrameStage::Runtime
        | FrameStage::Input
        | FrameStage::Motion
        | FrameStage::A11y
        | FrameStage::Poll => StageGroup::Host,
        FrameStage::View | FrameStage::Commit => StageGroup::View,
        FrameStage::Layout | FrameStage::Apply => StageGroup::Layout,
        FrameStage::Text
        | FrameStage::GlyphAtlas
        | FrameStage::TextWarm
        | FrameStage::SystemFontFallback => StageGroup::Text,
        FrameStage::Paint | FrameStage::Occlude | FrameStage::Layers => StageGroup::Paint,
        FrameStage::Upload
        | FrameStage::Encode
        | FrameStage::Submit
        | FrameStage::Damage => StageGroup::EncodeSubmit,
        FrameStage::DisplayLink | FrameStage::Acquire | FrameStage::Present => StageGroup::Pacing,
        _ => StageGroup::Other,
    }
}

#[inline]
fn dur_to_ns_u32(d: Duration) -> u32 {
    d.as_nanos().min(u128::from(u32::MAX)) as u32
}

#[inline]
fn ns_u32_to_dur(ns: u32) -> Duration {
    Duration::from_nanos(u64::from(ns))
}

/// Exclusive CPU wall-clock durations accumulated per [`FrameStage`] for one frame (or mean
/// across complete frames), packed internally as saturating `u32` nanoseconds (`<= 4.295 s` per
/// stage). Raw stage times are never rescaled to match `FrameEncoded` work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageTimes {
    known_ns: [u32; KNOWN_STAGES],
    other_ns: u32,
}
const _: () = assert!(std::mem::size_of::<StageTimes>() == 100);

impl StageTimes {
    pub fn get(&self, stage: FrameStage) -> Duration {
        match stage_index(stage) {
            Some(idx) => ns_u32_to_dur(self.known_ns[idx]),
            None => Duration::ZERO,
        }
    }

    pub fn other(&self) -> Duration {
        ns_u32_to_dur(self.other_ns)
    }

    pub fn iter(&self) -> impl Iterator<Item = (FrameStage, Duration)> + '_ {
        ALL_STAGES
            .iter()
            .copied()
            .zip(self.known_ns.iter().copied())
            .filter(|&(_, ns)| ns != 0)
            .map(|(stage, ns)| (stage, ns_u32_to_dur(ns)))
    }

    pub fn pacing_calls(&self) -> Duration {
        self.get(FrameStage::DisplayLink)
            .saturating_add(self.get(FrameStage::Acquire))
            .saturating_add(self.get(FrameStage::Present))
    }

    pub fn largest_non_pacing_stage(&self) -> Option<FrameStage> {
        let mut best: Option<(FrameStage, u32)> = None;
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
            let ns = self.known_ns[idx];
            if ns == 0 {
                continue;
            }
            if best.is_none_or(|(_, prev)| ns > prev) {
                best = Some((stage, ns));
            }
        }
        best.map(|(s, _)| s)
    }

    pub fn group(&self, group: StageGroup) -> Duration {
        if group == StageGroup::Other {
            return self.other();
        }
        let mut sum_ns = 0u64;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if default_stage_group(stage) == group {
                sum_ns += u64::from(self.known_ns[idx]);
            }
        }
        Duration::from_nanos(sum_ns)
    }

    pub fn largest_in(&self, group: StageGroup) -> Option<FrameStage> {
        let mut best: Option<(FrameStage, u32)> = None;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if default_stage_group(stage) != group {
                continue;
            }
            let ns = self.known_ns[idx];
            if ns == 0 {
                continue;
            }
            if best.is_none_or(|(_, prev)| ns > prev) {
                best = Some((stage, ns));
            }
        }
        best.map(|(s, _)| s)
    }

    pub(crate) fn add_stage(&mut self, stage: FrameStage, duration: Duration) {
        let add = dur_to_ns_u32(duration);
        match stage_index(stage) {
            Some(idx) => self.known_ns[idx] = self.known_ns[idx].saturating_add(add),
            None => self.other_ns = self.other_ns.saturating_add(add),
        }
    }

    #[inline]
    pub(crate) fn known_ns(&self) -> &[u32; KNOWN_STAGES] {
        &self.known_ns
    }

    #[inline]
    pub(crate) fn other_ns(&self) -> u32 {
        self.other_ns
    }

    pub(crate) fn total_exclusive_nanos(&self) -> u128 {
        let mut sum = u128::from(self.other_ns);
        for &ns in &self.known_ns {
            sum = sum.saturating_add(u128::from(ns));
        }
        sum
    }

    /// Exclusive duration across non-pacing stages (`total - pacing_calls`).
    pub(crate) fn work_exclusive_nanos(&self) -> u128 {
        self.total_exclusive_nanos().saturating_sub(self.pacing_calls().as_nanos())
    }

    pub(crate) fn from_mean_nanos(
        known_ns: &[u128; KNOWN_STAGES],
        other_ns: u128,
        count: usize,
    ) -> Self {
        let denom = count as u128;
        let to_ns = |ns: u128| (ns / denom).min(u128::from(u32::MAX)) as u32;
        let mut known = [0u32; KNOWN_STAGES];
        for (dst, &src) in known.iter_mut().zip(known_ns.iter()) {
            *dst = to_ns(src);
        }
        Self { known_ns: known, other_ns: to_ns(other_ns) }
    }
}

/// Exclusive UI-thread allocation traffic (`gross_bytes` allocated and signed
/// `net_bytes = gross - dealloc`) accumulated per [`FrameStage`] across one frame attempt or an
/// export ring horizon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StageAlloc {
    known_gross: [u64; KNOWN_STAGES],
    other_gross: u64,
    known_net: [i64; KNOWN_STAGES],
    other_net: i64,
}

impl StageAlloc {
    #[inline]
    pub(crate) fn add_stage(&mut self, stage: FrameStage, gross_bytes: u64, net_bytes: i64) {
        if gross_bytes == 0 && net_bytes == 0 {
            return;
        }
        match stage_index(stage) {
            Some(idx) => {
                self.known_gross[idx] = self.known_gross[idx].saturating_add(gross_bytes);
                self.known_net[idx] = self.known_net[idx].saturating_add(net_bytes);
            }
            None => {
                self.other_gross = self.other_gross.saturating_add(gross_bytes);
                self.other_net = self.other_net.saturating_add(net_bytes);
            }
        }
    }

    #[inline]
    pub(crate) fn add_stage_traffic(&mut self, stage: FrameStage, traffic: ThreadTraffic) {
        self.add_stage(stage, traffic.bytes, traffic.net_bytes());
    }

    #[inline]
    pub(crate) fn merge(&mut self, other: &Self) {
        for (dst, &src) in self.known_gross.iter_mut().zip(other.known_gross.iter()) {
            *dst = dst.saturating_add(src);
        }
        self.other_gross = self.other_gross.saturating_add(other.other_gross);
        for (dst, &src) in self.known_net.iter_mut().zip(other.known_net.iter()) {
            *dst = dst.saturating_add(src);
        }
        self.other_net = self.other_net.saturating_add(other.other_net);
    }

    #[inline]
    pub(crate) fn slot(&self, idx: usize) -> (u64, i64) {
        if idx < KNOWN_STAGES {
            (self.known_gross[idx], self.known_net[idx])
        } else if idx == KNOWN_STAGES {
            (self.other_gross, self.other_net)
        } else {
            (0, 0)
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn get(&self, stage: FrameStage) -> (u64, i64) {
        match stage_index(stage) {
            Some(idx) => (self.known_gross[idx], self.known_net[idx]),
            None => (self.other_gross, self.other_net),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StackFrame {
    stage: FrameStage,
    start: Instant,
    child_elapsed: Duration,
    start_traffic: Option<ThreadTraffic>,
    child_gross: u64,
    child_dealloc: u64,
}

#[derive(Clone, Copy, Debug, Default)]
enum AttemptPhase {
    #[default]
    Idle,
    Collecting {
        seq: u64,
        depth: usize,
        times: StageTimes,
        stage_alloc: StageAlloc,
        alloc_start: Option<ThreadTraffic>,
    },
    Closed {
        seq: u64,
        times: StageTimes,
        stage_alloc: StageAlloc,
        ui_alloc: Option<ThreadTraffic>,
    },
    Invalid {
        seq: u64,
    },
}

/// Completed post-frame `FrameStage::A11y` timing and UI-thread allocation delta captured at the
/// exact `A11y::Begin..End` stage boundaries.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PostFrameA11y {
    pub(crate) seq: Option<u64>,
    pub(crate) dur: Duration,
    pub(crate) ui_alloc: Option<ThreadTraffic>,
}

/// Explicit per-attempt stage-unwinding state machine with an in-place reusable stack buffer
/// (never copies the 64-slot stack array across state transitions).
#[derive(Clone, Debug)]
pub(crate) struct AttemptReducer {
    phase: AttemptPhase,
    stack: [Option<StackFrame>; MAX_STACK_DEPTH],
    post_a11y_start: Option<(Instant, Option<u64>, Option<ThreadTraffic>)>,
}

impl Default for AttemptReducer {
    fn default() -> Self {
        Self {
            phase: AttemptPhase::Idle,
            stack: [None; MAX_STACK_DEPTH],
            post_a11y_start: None,
        }
    }
}

impl AttemptReducer {
    pub(crate) fn reset(&mut self) {
        self.phase = AttemptPhase::Idle;
        self.post_a11y_start = None;
    }

    pub(crate) fn on_interrupted(&mut self) {
        self.post_a11y_start = None;
        self.phase = match self.phase {
            AttemptPhase::Collecting { seq, .. } | AttemptPhase::Closed { seq, .. } => {
                AttemptPhase::Invalid { seq }
            }
            other => other,
        };
    }

    pub(crate) fn on_stage(&mut self, event: &FrameStageEvent) -> Option<PostFrameA11y> {
        self.on_stage_parts(event.at(), event.stage(), event.boundary(), event.seq())
    }

    pub(crate) fn on_stage_parts(
        &mut self,
        at: Instant,
        stage: FrameStage,
        boundary: StageBoundary,
        seq: Option<u64>,
    ) -> Option<PostFrameA11y> {
        if stage == FrameStage::A11y && !matches!(self.phase, AttemptPhase::Collecting { .. }) {
            match boundary {
                StageBoundary::Begin => {
                    self.post_a11y_start = Some((at, seq, procwatch::alloc::thread_traffic()));
                    return None;
                }
                StageBoundary::End => {
                    let (start, start_seq, alloc_start) = self.post_a11y_start.take()?;
                    if start_seq != seq || at < start {
                        return None;
                    }
                    let dur = at.saturating_duration_since(start);
                    let alloc_end = procwatch::alloc::thread_traffic();
                    let delta_alloc = alloc_start.zip(alloc_end).map(|(s, e)| e.delta_since(s));
                    if let AttemptPhase::Closed {
                        seq: closed_seq,
                        times,
                        stage_alloc,
                        ui_alloc,
                    } = &mut self.phase
                        && seq.is_none_or(|s| s == *closed_seq)
                    {
                        times.add_stage(FrameStage::A11y, dur);
                        if let Some(extra) = delta_alloc {
                            stage_alloc.add_stage_traffic(FrameStage::A11y, extra);
                            *ui_alloc = match *ui_alloc {
                                Some(prev) => Some(prev.saturating_add(extra)),
                                None if extra.bytes > 0
                                    || extra.dealloc_bytes > 0
                                    || extra.requests > 0 =>
                                {
                                    Some(extra)
                                }
                                None => None,
                            };
                        }
                        return None;
                    }
                    return Some(PostFrameA11y { seq, dur, ui_alloc: delta_alloc });
                }
            }
        }

        let seq = seq?;

        if stage == FrameStage::Redraw && boundary == StageBoundary::Begin {
            self.post_a11y_start = None;
            let start_traffic = procwatch::alloc::thread_traffic();
            self.stack[0] = Some(StackFrame {
                stage: FrameStage::Redraw,
                start: at,
                child_elapsed: Duration::ZERO,
                start_traffic,
                child_gross: 0,
                child_dealloc: 0,
            });
            self.phase = AttemptPhase::Collecting {
                seq,
                depth: 1,
                times: StageTimes::default(),
                stage_alloc: StageAlloc::default(),
                alloc_start: start_traffic,
            };
            return None;
        }

        let AttemptPhase::Collecting {
            seq: cur_seq,
            depth,
            times,
            stage_alloc,
            alloc_start,
        } = &mut self.phase
        else {
            return None;
        };
        if *cur_seq != seq {
            self.phase = AttemptPhase::Invalid { seq: *cur_seq };
            return None;
        }

        match boundary {
            StageBoundary::Begin => {
                if *depth >= MAX_STACK_DEPTH {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return None;
                }
                if *depth > 0
                    && let Some(parent) = self.stack[*depth - 1]
                    && at < parent.start
                {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return None;
                }
                self.stack[*depth] = Some(StackFrame {
                    stage,
                    start: at,
                    child_elapsed: Duration::ZERO,
                    start_traffic: procwatch::alloc::thread_traffic(),
                    child_gross: 0,
                    child_dealloc: 0,
                });
                *depth += 1;
            }
            StageBoundary::End => {
                if *depth == 0 {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return None;
                }
                let Some(top) = self.stack[*depth - 1].take() else {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return None;
                };
                *depth -= 1;
                if top.stage != stage || at < top.start {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return None;
                }
                let total = at.saturating_duration_since(top.start);
                if top.child_elapsed > total {
                    self.phase = AttemptPhase::Invalid { seq: *cur_seq };
                    return None;
                }
                let exclusive = total.saturating_sub(top.child_elapsed);
                times.add_stage(top.stage, exclusive);
                let end_traffic = procwatch::alloc::thread_traffic();
                if let (Some(start_t), Some(end_t)) = (top.start_traffic, end_traffic) {
                    let total_delta = end_t.delta_since(start_t);
                    let excl_gross = total_delta.bytes.saturating_sub(top.child_gross);
                    let excl_dealloc = total_delta.dealloc_bytes.saturating_sub(top.child_dealloc);
                    let excl_net = ThreadTraffic {
                        requests: 0,
                        bytes: excl_gross,
                        dealloc_bytes: excl_dealloc,
                    }
                    .net_bytes();
                    stage_alloc.add_stage(top.stage, excl_gross, excl_net);
                    if *depth > 0
                        && let Some(parent) = self.stack[*depth - 1].as_mut()
                    {
                        parent.child_gross = parent.child_gross.saturating_add(total_delta.bytes);
                        parent.child_dealloc =
                            parent.child_dealloc.saturating_add(total_delta.dealloc_bytes);
                    }
                }
                if *depth > 0
                    && let Some(parent) = self.stack[*depth - 1].as_mut()
                {
                    parent.child_elapsed = parent.child_elapsed.saturating_add(total);
                }
                if *depth == 0 {
                    let ui_alloc = alloc_start
                        .zip(end_traffic)
                        .map(|(start, end)| end.delta_since(start));
                    let finished_seq = *cur_seq;
                    let finished_times = *times;
                    let finished_stage_alloc = *stage_alloc;
                    self.phase = AttemptPhase::Closed {
                        seq: finished_seq,
                        times: finished_times,
                        stage_alloc: finished_stage_alloc,
                        ui_alloc,
                    };
                }
            }
        }
        None
    }

    pub(crate) fn take_for_encoded(
        &mut self,
        seq: u64,
    ) -> (Option<StageTimes>, Option<StageAlloc>, Option<ThreadTraffic>) {
        match self.phase {
            AttemptPhase::Closed { seq: s, times, stage_alloc, ui_alloc } if s == seq => {
                self.phase = AttemptPhase::Idle;
                (Some(times), ui_alloc.map(|_| stage_alloc), ui_alloc)
            }
            AttemptPhase::Collecting { seq: s, .. } if s == seq => {
                self.phase = AttemptPhase::Idle;
                (None, None, None)
            }
            // Mismatched seq: keep the active/closed attempt intact for its own Encoded report.
            AttemptPhase::Closed { .. } | AttemptPhase::Collecting { .. } => (None, None, None),
            AttemptPhase::Invalid { seq: s } if s == seq => {
                self.phase = AttemptPhase::Idle;
                (None, None, None)
            }
            AttemptPhase::Invalid { .. } | AttemptPhase::Idle => (None, None, None),
        }
    }
}
