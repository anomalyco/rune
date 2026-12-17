//! Retained node, inherited paint state, scroll, growth stack and frame stats types.
use super::*;

mod accessors;
mod flags;
mod node_cold;
mod node_pack;
mod tables;
mod tree_state;

pub(crate) use flags::{NodeFlags, NodeLayoutFlags};
pub(crate) use node_cold::{NodeCold, NodeRare};
pub(crate) use node_pack::{NodeColdSlot, NodeKey, NodePath, NodeText, ParentIdx};
pub(crate) use rune_present::timing::fast_paths::CrossBoundaryCounts;
pub(crate) use tables::NodeTables;
pub(crate) use tree_state::TreeState;
pub(in crate::runtime) use tree_state::{HitGeomMeta, InputIndices, reserve_quarter_octave, sync_tracked_slab_gauge};

/// A node's place under a growth stack's row. The row's height carries vertical motion there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RowLayout {
    /// Not inside a growth row.
    Free,
    /// Inside one: layout snaps.
    Snaps,
    /// Inside one under `El::animate_layout`: x and width spring, y and height snap.
    Horizontal,
}

/// Authored placeholder preserved once `LiveText` overwrites `TextSpec::content`, so layout
/// re-measures (window resize, memo reuse, virtual remount) keep the reserved placeholder box
/// instead of measuring the current live string.
#[derive(Clone)]
pub(in crate::runtime) struct LivePlaceholder {
    /// Cased authored placeholder string (matching `TextSpec::content` before latching).
    pub(in crate::runtime) content: String,
    /// Placeholder `TextSpec::shape` key at the flattened scale.
    pub(in crate::runtime) shape: Option<(u32, u64)>,
    /// Authored placeholder `inline_boxes` (empty when the text has no `El::inline` children).
    pub(in crate::runtime) inline_boxes: Vec<crate::text::InlineBoxRun>,
    /// Cached unwrapped `(scale_bits, text_epoch, width, height)` in logical points for `!spec.wrap`.
    pub(in crate::runtime) single_line_size: Option<(u32, u64, f32, f32)>,
    /// Cached first-line baseline offset from the layout top edge in logical points matching
    /// `single_line_size`.
    pub(in crate::runtime) single_line_baseline: Option<f32>,
}

#[derive(Clone)]
pub(crate) struct Node {
    pub id: NodeId,
    pub path: NodePath,
    pub key: NodeKey,
    pub(crate) handlers: crate::cold::Cold<crate::el::Handlers>,
    /// Combined text + cold metadata slot (`8 B` inline on 64-bit).
    pub(super) cold: NodeColdSlot,
    pub vis: Visual,
    /// Layout target in root space: x0, y0, x1, y1 in points.
    pub target: [f32; 4],
    /// Layout target in parent space.
    pub local: MRect,
    pub(super) taffy: SlotId,
    /// A new one each time it's built from its element; a node a region keeps keeps it
    /// (`paint_keep`).
    pub(super) epoch: u32,
    /// Bit-packed booleans and tiny enums (`NodeFlags`).
    pub(super) flags: NodeFlags,
    /// Compact 4-byte optional parent index into `TreeState::nodes`.
    pub(super) parent_idx: ParentIdx,
    /// Compact 1-byte accessible role tag (`RoleTag::CUSTOM` reads `NodeCold::custom_role`).
    pub(super) role_tag: crate::el::RoleTag,
    pub(crate) vis_flags: crate::el::VisualFlags,
    /// Per-tree table index for inherited `El::hover_motion_within` (`0` = none, `255` =
    /// `NodeRare::hover_within_overflow`).
    pub(super) hover_within_idx: u8,
    /// Per-tree table index for inherited layout spring (`0` = `tok::motion::DEFAULT`, `1` =
    /// `Spring::NONE`, `255` = `NodeRare::motion_overflow`).
    pub(super) motion_idx: u8,
    /// Per-tree table index for padding + border inset (`0` = `[0.0; 4]`, `255` =
    /// `NodeRare::inset_overflow`).
    pub(super) inset_idx: u8,
    /// Bit-packed layout-axis metadata captured from Taffy's `CompactStyle` (`NodeLayoutFlags`).
    pub(super) layout_flags: NodeLayoutFlags,
    /// Per-tree table index for inherited `El::lang` (`0` = none, `255` = `NodeRare::lang_overflow`).
    pub(super) lang_idx: u8,
}

// Keep `Node` packed at 136 bytes on 64-bit (down from 144 B via thin 8 B `NodePath`, saving
// 8 B per node across both ping-pong `Vec<Node>` buffers `nodes` and `spare_nodes`, with zero
// extra heap boxes on keyed container nodes; text nodes and cold/memo roots share one `NodeExtra` box).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Node>() == 136);

impl std::ops::Deref for Node {
    type Target = NodeCold;
    #[inline(always)]
    fn deref(&self) -> &NodeCold {
        &self.cold
    }
}

/// What kept a frame animating, as bits in traces (`quality.why`).
pub(crate) struct AnimSource;

impl AnimSource {
    pub const TRACKS: u16 = 1;
    pub const GROWTH: u16 = 2;
    pub const SCROLL: u16 = 4;
    pub const REVEAL: u16 = 8;
    pub const LOOP: u16 = 16;
    pub const SCALE_SETTLE: u16 = 32;
    pub const VIDEO: u16 = 64;
    pub const TEXT_FLIGHT: u16 = 128;
    pub const LIVE: u16 = 256;
    pub const VIRTUAL_FILL: u16 = 512;
    pub const TEXT_FILL: u16 = 1024;
    pub const ICON_ANIM: u16 = 2048;
    pub const SHADER_CLOCK: u16 = 4096;
    pub const CARET_PULSE: u16 = 8192;
    pub const NAMES: [&'static str; 14] = [
        "tracks",
        "growth",
        "scroll",
        "reveal",
        "loop",
        "scale-settle",
        "video",
        "text-flight",
        "live",
        "virtual-fill",
        "text-fill",
        "icon-anim",
        "shader-clock",
        "caret-pulse",
    ];

    pub fn names(bits: u16) -> Vec<&'static str> {
        Self::NAMES
            .iter()
            .enumerate()
            .filter(|(i, _)| bits & (1 << i) != 0)
            .map(|(_, n)| *n)
            .collect()
    }
}

/// Where a glide goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GlideTo {
    /// The content's bottom, as it moves (`Tx::scroll_to_bottom`).
    Bottom,
    /// An offset an app or a reveal asked for (`Tx::scroll_to`), while the content reaches it.
    Offset(f64),
    /// Like [`Self::Offset`], but keeps a `stick_bottom` viewport detached if landing clamps to
    /// the bottom (from a reveal composed with `Tx::release_stick_bottom`).
    OffsetDetached(f64),
    /// The end a growth stack shrinks to under a reader who scrolled up (`ease_to_shrunk_end`),
    /// retargeted as its rows move.
    ShrunkEnd(f64),
    /// Analytic fling/release settle glide onto a CSS Scroll Snap target (`runtime/scroll/snap.rs`).
    Snap(f64),
}

impl GlideTo {
    /// The offset it heads for, `None` for the bottom.
    pub(super) fn offset(self) -> Option<f64> {
        match self {
            GlideTo::Bottom => None,
            GlideTo::Offset(to)
            | GlideTo::OffsetDetached(to)
            | GlideTo::ShrunkEnd(to)
            | GlideTo::Snap(to) => Some(to),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ScrollState {
    pub(crate) offset: f64,
    /// What moves it, with the hand's latches for this frame (`runtime/scroll/mode.rs`).
    pub(super) mode: ScrollMode,
    pub(crate) max: f64,
    /// At-bottom state last sent to `El::on_at_bottom`.
    pub(super) at_bottom: Option<bool>,
    /// State last sent to `El::on_far_from_bottom`.
    pub(super) far_from_bottom: Option<bool>,
    /// State last sent to `El::on_near_top`.
    pub(super) near_top: Option<bool>,
    /// Whether the last frame drew the content's bottom on the viewport's (see `stuck_offset`).
    pub(super) held: bool,
    /// Content shrank out from under a reader who had scrolled up, clamping them to its new
    /// end: they stay there without following it until a hand or a glide moves them.
    pub(super) let_down: bool,
    /// The horizontal offset the last frame drew the content at, in points.
    pub(crate) drawn_x: f32,
    /// Where it drew the vertical offset, and the pinned end's hold (`scroll_drawn`).
    pub(crate) drawn: PixelHold,
    /// Reflow and virtual-window sub-pixel phase absorbed into `offset` so stationary rows keep
    /// their pixel-snap phase across resize/reflow commits (`scroll_drawn::SnapPhase`).
    pub(super) snap_phase: SnapPhase,
    /// Room freed under a pinned growth stack, held under its last row (see `step_slack`).
    pub(super) slack: scroll_bottom::Slack,
    /// Presented scroll end during a pinned fold through zero overflow.
    pub(super) fold_range: Option<scroll_bottom::FoldRange>,
    /// The horizontal axis of `El::scroll_x` and `El::scroll_xy`; all zero on a vertical one.
    pub(crate) x: AxisScroll,
    /// What `El::on_scroll_offset` has been told, and which handler heard it
    /// (`runtime/scroll/watch.rs`).
    pub(super) watch: super::scroll_watch::Watch,
    /// Declarative scroll-chrome delivery state (`runtime/scroll/watch.rs`).
    pub(super) chrome_watch: super::scroll_watch::ChromeWatch,
    /// The spring `Tx::scroll_to_with` gave the running glide, on both axes; `GLIDE` when none.
    pub(super) spring: Option<rune_motion::Spring>,
    /// An app's instant scroll (`Tx::scroll_to_instant` and the like) landed less than
    /// `scroll_nudge::NUDGE_HOLD` ago, so content moved under a still pointer and hover waits
    /// for it to pass while the app steps its own glide frame by frame
    /// (`runtime/input/hover.rs`).
    pub(super) nudge: scroll_nudge::Nudge,
    /// A hand scroll (wheel, trackpad pan, notch ease, fling coast, or snap settling one) moved
    /// this viewport less than `scroll_nudge::HAND_HOLD` ago: leaves land as content scrolls off
    /// a still pointer, while entries wait for the scroll to pause (`runtime/input/hover.rs`).
    pub(super) hand: scroll_nudge::Nudge,
    /// One-shot per-key disarm state for `El::stick_bottom_stop_at` (`runtime/scroll/stop.rs`).
    pub(super) stop: super::scroll::stop::StopState,
    /// Retained CSS Scroll Snap target and settle-report state (`runtime/scroll/snap.rs`).
    pub(super) snap: super::scroll::snap::SnapState,
    /// Direct/user or explicit scroll (`ScrollState::moved`) ran since the last scroll step;
    /// promoted into `user_scrolling` by `step_scroll` independently of scroll observers.
    pub(super) user_direct: bool,
    /// A direct/user or explicit scroll (or vertical coast) was active on the last scroll step;
    /// cleared on every `step_scroll` independently of scroll observers.
    pub(super) user_scrolling: bool,
    /// Net keep/anchor/fold-hold vertical scroll shift (points) committed during the current frame.
    pub(crate) frame_keep_y: f64,
    /// Whether any hand, wheel, glide, momentum, or touch scroll moved this viewport on the frame.
    pub(crate) frame_scroll_motion: bool,
    /// Whether an in-flight `Tx::fling` momentum or elastic edge return owns `[x, y]` with
    /// touch-parity `TOUCH_END_COAST_VEL` stop cutoff and rubber-band rebound
    /// (`runtime/scroll/fling.rs`).
    pub(super) coast_elastic: [bool; 2],
    /// Per-axis constant deceleration (`pt/s²`) for an in-flight `Tx::fling_with` linear coast
    /// (`0.0` = touch-parity exponential `SCROLL_DECAY`, `> 0.0` = constant linear deceleration
    /// until exact rest `v == 0.0`).
    pub(super) coast_decel: [f32; 2],
    /// Whether an in-flight `Tx::fling_with` coast (or its pending same-frame post-coast snap
    /// settle) on `[x, y]` keeps gliding under reduced motion.
    pub(super) coast_keep_reduced: [bool; 2],
    /// Whether an in-flight CSS Scroll Snap glide on `[x, y]` was launched by `Tx::fling` so a
    /// new mouse press (`interrupt_scroll_coast(None)`) halts it cleanly.
    pub(super) fling_snap: [bool; 2],
    /// Last committed layout overflow (points, negative while content fits), updated at the end of
    /// commit layout/scroll sync so `apply_growth_stack` knows pre-commit spare/available room.
    pub(super) prev_layout_overflow: Option<f64>,
    /// Drawn vertical scroll offset (points) painted for this viewport on the current frame.
    pub(super) paint_drawn_y: f64,
    /// Exact unquantized vertical scroll offset (points) painted for this viewport on this frame.
    pub(super) paint_exact_y: f64,
    /// Tree node index of this viewport during the current paint walk (`None` when concealed/unpainted).
    pub(super) paint_scroll_idx: Option<usize>,
}

impl ScrollState {
    /// Clears all per-axis `Tx::fling` / `Tx::fling_with` runtime flags on `axis` (`0 = x`, `1 = y`).
    #[inline]
    pub(in crate::runtime) fn clear_fling_axis(&mut self, axis: usize) {
        self.coast_elastic[axis] = false;
        self.coast_decel[axis] = 0.0;
        self.coast_keep_reduced[axis] = false;
        self.fling_snap[axis] = false;
    }
}

/// What moves a viewport's horizontal offset, one motion at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum XMotion {
    /// Where a hand, an app or a motion left it.
    #[default]
    Rest,
    /// Coasting from a fling or a touch at `v` points a second, decaying.
    Momentum(f32),
    /// Gliding on a spring (`ScrollState::glide_spring`) at `v` points a second to `aim`
    /// (`Tx::scroll_to` / `Tx::scroll_to_with_hand`).
    Glide {
        v: f32,
        aim: f64,
        direct: bool,
        snap: bool,
    },
    /// Easing to where a notched mouse wheel sent it (`runtime/scroll/wheel.rs`).
    Wheel(scroll_wheel::WheelEase),
}

/// A scroll viewport's horizontal offset, motion and limit (points).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AxisScroll {
    pub(crate) offset: f64,
    pub(super) motion: XMotion,
    pub(crate) max: f64,
    /// The viewport's flow (`El::dir`): right to left, its content starts at its right edge and
    /// `offset` counts how far it moved right, uncovering what is to the left.
    pub(super) flow: crate::el::Flow,
}

impl AxisScroll {
    /// How far left the content draws, in points: `offset`, or less it in a right-to-left
    /// viewport.
    pub(in crate::runtime) fn shift(&self) -> f64 {
        match self.flow {
            crate::el::Flow::Ltr => self.offset,
            crate::el::Flow::Rtl => -self.offset,
        }
    }

    /// `delta` points of physical movement (positive moving content right) as a change of
    /// `offset`.
    pub(crate) fn toward(&self, delta: f64) -> f64 {
        match self.flow {
            crate::el::Flow::Ltr => -delta,
            crate::el::Flow::Rtl => delta,
        }
    }

    /// Current target offset: in-flight glide aim or wheel-ease target, else `offset`.
    pub(in crate::runtime) fn target(&self) -> f64 {
        let hi = if self.max.is_finite() && self.max > 0.0 {
            self.max
        } else {
            0.0
        };
        match self.motion {
            XMotion::Glide { aim, .. } => aim.clamp(0.0, hi),
            XMotion::Wheel(curve) => curve.target().clamp(0.0, hi),
            XMotion::Rest | XMotion::Momentum(_) => self.offset,
        }
    }

    /// Its momentum (points a second), 0 unless coasting.
    pub(super) fn coast(&self) -> f32 {
        match self.motion {
            XMotion::Momentum(v) => v,
            _ => 0.0,
        }
    }

    /// A glide or a wheel's ease moves it on its own.
    pub(super) fn carried(&self) -> bool {
        matches!(self.motion, XMotion::Glide { .. } | XMotion::Wheel(_))
    }

    /// Coasting at `v` from here; at 0 a coast stops, and a glide or a wheel's ease runs on.
    pub(super) fn set_coast(&mut self, v: f32) {
        if v != 0.0 {
            self.motion = XMotion::Momentum(v);
        } else if matches!(self.motion, XMotion::Momentum(_)) {
            self.motion = XMotion::Rest;
        }
    }
}

/// Per-row vertical margins owned by a growth [`Stack`], interpolated linearly from
/// `(start_top, start_bottom)` at `start_h` to `(top, bottom)` at `scale_ref_h` while opening,
/// resurrecting, or closing (`scale_ref_h == 0.0` = full margins held steady).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct RowMargin {
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) start_top: f32,
    pub(super) start_bottom: f32,
    pub(super) start_h: f32,
    /// Reference height for opening/resurrecting/closing margin scaling (`0.0` = full margins).
    pub(super) scale_ref_h: f32,
}

impl RowMargin {
    #[inline]
    pub(in crate::runtime) fn settled(top: f32, bottom: f32) -> Self {
        Self { top, bottom, start_top: 0.0, start_bottom: 0.0, start_h: 0.0, scale_ref_h: 0.0 }
    }

    #[inline]
    pub(in crate::runtime) fn scaling(
        top: f32,
        bottom: f32,
        start_top: f32,
        start_bottom: f32,
        start_h: f32,
        scale_ref_h: f32,
    ) -> Self {
        Self { top, bottom, start_top, start_bottom, start_h, scale_ref_h }
    }

    #[inline]
    pub(in crate::runtime) fn scale(self, h: f32) -> f32 {
        let span = self.scale_ref_h - self.start_h;
        if self.scale_ref_h > 1e-4 && span > 1e-4 {
            ((h - self.start_h) / span).clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    #[inline]
    pub(in crate::runtime) fn effective(self, h: f32) -> (f32, f32) {
        let k = self.scale(h);
        (
            self.start_top + (self.top - self.start_top) * k,
            self.start_bottom + (self.bottom - self.start_bottom) * k,
        )
    }

    #[inline]
    pub(in crate::runtime) fn settle(&mut self) {
        self.start_top = 0.0;
        self.start_bottom = 0.0;
        self.start_h = 0.0;
        self.scale_ref_h = 0.0;
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Stack {
    /// Row ids in presented order, including rows still closing after removal.
    pub(super) order: Vec<NodeId>,
    /// Removed rows: when their space starts closing.
    pub(super) closing: HashMap<NodeId, f64>,
    /// Last known target top (container-relative) per row, for rows that left.
    pub(super) tops: HashMap<NodeId, f32>,
    /// Per-row vertical margins; empty (zero allocation) for stacks whose rows have zero margin.
    pub(super) margins: HashMap<NodeId, RowMargin>,
    /// Per-row signed height deficit (`layout_h - presented_h`, points) delegated to descendant
    /// growth stacks; empty (zero allocation) for flat stacks.
    pub(super) nested_deficits: HashMap<NodeId, f64>,
    pub(super) pad_top: f32,
    pub(super) pad_bottom: f32,
    pub(super) gap: f32,
    pub(super) width: f32,
    /// A width change the rows still wait out (heights it defers go in `pending_heights`).
    pub(super) width_hold: WidthHold,
    pub(super) pending_heights: HashMap<NodeId, f32>,
    /// The window size at the last commit.
    pub(super) window: (f32, f32),
    /// The list viewport in the last layout, apart from the window (e.g. above a dock).
    pub(super) viewport_height: f32,
    pub(super) handoff: row_reorder::handoff::Handoff,
    /// How far its rows grew (positive steps only) this frame.
    pub(super) grown: f32,
    /// Whether any row in the stack still has height left to grow.
    pub(crate) growing: bool,
    /// Whether any row in the stack is still animating.
    pub(crate) moving: bool,
    pub(super) reorder: row_reorder::Reorder,
    pub(super) seams: Vec<row_reorder::joined::Seam>,
    pub(super) slides: content_slide::ContentSlides,
    /// Fold rows opening or shutting together as one block.
    pub(super) runs: Vec<growth_runs::GrowthRun>,
    /// Last committed Taffy vertical slot extent per live row (`layout_h + mt + mb`), for causal
    /// pinned-growth delta accounting across commits.
    pub(super) layout_slots: HashMap<NodeId, f64>,
    /// Stack row gap at the previous commit, for gap delta accounting when rows enter `closing`.
    pub(super) prev_gap: f32,
    /// Causal pinned-growth phase (points) folded from rows that retired ahead of `order[0]`.
    pub(super) pinned_lead: f64,
    /// Causal pinned-growth scroll-absorbed phase (points) accumulated strictly after each row.
    pub(super) pinned_after: HashMap<NodeId, f64>,
    /// Effective display scale `pinned_lead` / `pinned_after` were accumulated at; scale change resets them.
    pub(super) pinned_scale: f32,
    /// Exiting rows whose growth height collapsed to zero while their presence fade still runs.
    pub(super) shut_exits: Vec<NodeId>,
}

impl Stack {
    /// Folds a retiring row's `pinned_after` shift into its immediate surviving predecessor in
    /// `order`, or into `pinned_lead` if none precedes it.
    #[inline]
    pub(in crate::runtime) fn fold_retired_pinned_after(
        pinned_after: &mut HashMap<NodeId, f64>,
        pinned_lead: &mut f64,
        old: NodeId,
        prev_surviving: Option<NodeId>,
    ) {
        if let Some(v) = pinned_after.remove(&old)
            && v != 0.0
        {
            match prev_surviving {
                Some(prev) => {
                    let entry = pinned_after.entry(prev).or_insert(0.0);
                    *entry += v;
                    if entry.abs() < 1e-9 {
                        pinned_after.remove(&prev);
                    }
                }
                None => {
                    *pinned_lead += v;
                    if pinned_lead.abs() < 1e-9 {
                        *pinned_lead = 0.0;
                    }
                }
            }
        }
    }

    /// Whether row `id` currently has an active or deferred target taller than its height.
    #[inline]
    pub(in crate::runtime) fn row_growing(&self, id: &NodeId, g: &GrowTrack) -> bool {
        g.target > g.h + 1.0 / 128.0
            || self
                .pending_heights
                .get(id)
                .is_some_and(|&h| h > g.h + 1.0 / 128.0)
    }

    /// Effective `(top, bottom)` vertical margins for row `id` at presented height `h`.
    #[inline]
    pub(in crate::runtime) fn row_margin(&self, id: &NodeId, h: f32) -> (f32, f32) {
        if self.margins.is_empty() {
            return (0.0, 0.0);
        }
        self.margins.get(id).map_or((0.0, 0.0), |m| m.effective(h))
    }

    /// Whether row `id`'s effective vertical margins still differ from its settled margins.
    #[inline]
    pub(in crate::runtime) fn row_margin_unsettled(&self, id: &NodeId, h: f32) -> bool {
        if self.margins.is_empty() {
            return false;
        }
        self.margins.get(id).is_some_and(|m| {
            let (mt, mb) = m.effective(h);
            (mt - m.top).abs() > 1e-4 || (mb - m.bottom).abs() > 1e-4
        })
    }

    /// Signed difference `(effective_top + effective_bottom) - (top + bottom)` for row `id` at `h`.
    #[inline]
    pub(in crate::runtime) fn row_margin_delta(&self, id: &NodeId, h: f32) -> f32 {
        if self.margins.is_empty() {
            return 0.0;
        }
        self.margins.get(id).map_or(0.0, |m| {
            let (mt, mb) = m.effective(h);
            (mt + mb) - (m.top + m.bottom)
        })
    }

    /// Container-relative presented top edge of `target_id` along `order` (points), including
    /// `pad_top`, inter-row `gap`, preceding rows' heights and margins, and `target_id`'s own
    /// effective top margin. Returns `None` when `target_id` is not in `order`.
    #[inline]
    pub(in crate::runtime) fn presented_row_top(
        &self,
        order: &[NodeId],
        grows: &HashMap<NodeId, GrowTrack>,
        target_id: NodeId,
    ) -> Option<f64> {
        let mut y = f64::from(self.pad_top);
        let mut first_row = true;
        for id in order {
            let Some(g) = grows.get(id) else {
                if *id == target_id {
                    if !first_row {
                        y += f64::from(self.gap);
                    }
                    let (mt, _) = self.row_margin(id, 0.0);
                    return Some(y + f64::from(mt));
                }
                continue;
            };
            if !first_row {
                y += f64::from(self.gap);
            }
            first_row = false;
            let (mt, mb) = self.row_margin(id, g.h);
            y += f64::from(mt);
            if *id == target_id {
                return Some(y);
            }
            let nested = if self.nested_deficits.is_empty() {
                0.0
            } else {
                self.nested_deficits.get(id).copied().unwrap_or(0.0)
            };
            y += (f64::from(g.h) - nested).max(0.0) + f64::from(mb);
        }
        None
    }
}

/// A growth stack whose width changed: its rows measure at the new width at once, but their
/// new heights wait until the width is stable, and a streaming row shrinks only a while after.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum WidthHold {
    #[default]
    Off,
    /// Heights wait until `until`; a streaming row may shrink from `shrink_from`.
    Rewrap { until: f64, shrink_from: f64 },
}

impl WidthHold {
    /// Seconds new heights wait after a width change.
    const HOLD: f64 = 0.12;
    /// Seconds a streaming row keeps its height after a width change before it may shrink.
    const SHRINK: f64 = 0.4;

    /// The width changed at `now`.
    pub(super) fn rewrap(now: f64) -> WidthHold {
        WidthHold::Rewrap {
            until: now + Self::HOLD,
            shrink_from: now + Self::SHRINK,
        }
    }

    /// Whether a height set at `at` waits for the width to settle.
    pub(super) fn defers(self, at: f64) -> bool {
        matches!(self, WidthHold::Rewrap { until, .. } if at < until)
    }

    /// Whether a streaming row may shrink at `now`.
    pub(super) fn may_shrink(self, now: f64) -> bool {
        !matches!(self, WidthHold::Rewrap { shrink_from, .. } if now < shrink_from)
    }
}

/// What a press on a window drag region asks the shell to do, synchronously in that press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitlebarAction {
    /// Move the window with the pointer (the system tracks the drag).
    Drag,
    /// The titlebar double-click action (zoom, minimise or nothing, per system setting).
    DoubleClick,
}

/// Runtime frame statistics. The `remount_blocked_*` counters and
/// `remount_cross_boundary_reasons` count bounded-remount admission attempts, including
/// attempts whose measurement later settles layout reads or rebuilds the view.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    /// View commits run since the runtime started (always equals `rebuilds + relayouts + remounts`).
    /// In debug builds, one self-check commit runs a quarter second after the last commit on the
    /// next event whose handler called [`Tx::live_only`](crate::Tx::live_only) unless
    /// [`Runtime::check_live_only`](crate::Runtime::check_live_only)`(false)` was called (release
    /// builds never check), so a test counting commits turns the check off.
    pub commits: u64,
    /// Commits that ran the app's `view` function (including any relayout or remount that fell
    /// back to a full rebuild).
    pub rebuilds: u64,
    /// Commits that reused the last tree and only re-ran layout (e.g. a window resize with
    /// unchanged state).
    pub relayouts: u64,
    /// Commits that reused the last tree and only remounted entering `virtual_rows` /
    /// `virtual_items` windows without running `view`.
    pub remounts: u64,
    pub layout_nodes: usize,
    /// Total live layout nodes (`nodes.len()`) in the most recent committed measurement pass.
    pub layout_total_nodes: usize,
    /// Taffy cache-miss solver evaluations summed across all actual solver passes in the most
    /// recent commit (multi-pass solves, trailing/inline solves, retries, and fallbacks included).
    pub layout_solver_visits: usize,
    /// Nodes placed from Taffy `BoxLayout` geometry summed across all placement passes in the
    /// most recent commit (excluding untouched exterior span carries).
    pub layout_placed_nodes: usize,
    /// Text-bearing nodes visited by the post-placement text-layout sweep summed across all
    /// passes in the most recent commit (excluding untouched exterior kept text spans).
    pub layout_text_visited_nodes: usize,
    /// Canonical layout commit kind of the most recent committed measurement pass (`"rebuild"`,
    /// `"relayout"`, `"remount_full"`, `"remount_bounded"`, or `"retained"`).
    pub layout_commit_kind: Option<&'static str>,
    /// Cumulative `CommitKind::Remount` commits solved strictly inside an eligible fixed-scrollport
    /// `LayoutBoundary` without dirtying or solving exterior ancestors.
    pub bounded_remounts: u64,
    /// Remounts blocked from `LayoutBoundary` due to `!= 1` virtual-rows plan, `virtual_items`,
    /// or sibling/nested virtual containers.
    pub remount_blocked_multi_or_items: u64,
    /// Remounts blocked from `LayoutBoundary` due to content-sizing windows, unsupported layout
    /// engines, or font/image/scale epoch drift.
    pub remount_blocked_sizing_or_epoch: u64,
    /// Remounts blocked from `LayoutBoundary` due to a horizontal list, root scrollport, X-axis
    /// scrolling, unclipped overflow, or non-zero scrollbar gutter.
    pub remount_blocked_scrollport: u64,
    /// Remounts blocked from `LayoutBoundary` due to non-invariant scrollport border-box style,
    /// flex grow/shrink, baseline propagation, or intrinsic/grid ancestor coupling.
    pub remount_blocked_boundary_style: u64,
    /// Remounts blocked from `LayoutBoundary` due to sticky/pinned headers, escaping out-of-flow
    /// descendants, anchored overlays, portals, `span_y_of`, `aspect_fit`, or trailing inline boxes.
    pub remount_blocked_interior_hazard: u64,
    /// Remounts blocked from `LayoutBoundary` due to layout reads, exterior anchors/`span_y_of`,
    /// nested scrolls, active selection/IME/focus relocation, or active motion crossing the boundary.
    pub remount_blocked_cross_boundary: u64,
    /// Breakdown of `remount_blocked_cross_boundary`; each rejected attempt counts once.
    pub remount_cross_boundary_reasons: CrossBoundaryCounts,
    /// Remounts whose speculative subtree solve was rejected before publish (e.g. synchronous
    /// mid-pass font-epoch advance or boundary box drift) and fell back to a full-root solve.
    pub remount_blocked_post_check: u64,
    pub glyphs: usize,
    pub shaped: u32,
}

impl FrameStats {
    /// Total `CommitKind::Remount` commits that fell back to a full-root solve across all
    /// `LayoutBoundary` blocker categories.
    #[inline]
    pub const fn remount_boundary_blocked_total(&self) -> u64 {
        self.remount_blocked_multi_or_items
            + self.remount_blocked_sizing_or_epoch
            + self.remount_blocked_scrollport
            + self.remount_blocked_boundary_style
            + self.remount_blocked_interior_hazard
            + self.remount_blocked_cross_boundary
            + self.remount_blocked_post_check
    }

    #[inline]
    pub(crate) fn reset_layout_pass(&mut self) {
        self.layout_total_nodes = 0;
        self.layout_solver_visits = 0;
        self.layout_placed_nodes = 0;
        self.layout_text_visited_nodes = 0;
        self.layout_commit_kind = None;
    }
}
#[cfg(test)]
#[path = "width_hold_tests.rs"]
mod width_hold_tests;
