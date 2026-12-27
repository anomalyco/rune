//! Retained node, inherited paint state, scroll, growth stack and frame stats types.
use super::*;

#[doc(hidden)] pub mod accessors;
#[doc(hidden)] pub mod commit_delta;
#[doc(hidden)] pub mod flags;
#[doc(hidden)] pub mod geom;
#[doc(hidden)] pub mod node_cold;
#[doc(hidden)] pub mod node_pack;
#[doc(hidden)] pub mod old_tree;
#[doc(hidden)] pub mod solve_meta;
#[doc(hidden)] pub mod tables;
#[doc(hidden)] pub mod topo;
#[doc(hidden)] pub mod tree_state;

#[doc(hidden)] pub use commit_delta::{CommitDelta, CommitUndo};
#[doc(hidden)] pub use flags::{NodeFlags, NodeGeomFlags, NodeLayoutFlags};
#[doc(hidden)] pub use solve_meta::{SCAN_ASPECT_FIT, SCAN_AUTO_LINE_WIDGETS, SCAN_SECURE, SCAN_TRAILING, SCAN_VALID, ScanFlags, SolveMeta};
#[doc(hidden)] pub use geom::{
    NodeGeom, copy_geom_from, inset_bits_eq, rect_bits_eq, restore_local_override,
    save_and_override_local, set_local_override, set_placed_geom, set_zero_geom, set_zero_target,
};
#[doc(hidden)] pub use node_cold::{NodeCold, NodeRare};
#[doc(hidden)] pub use node_pack::{NodeColdSlot, NodeKey, NodePath, NodeText, ParentIdx};
#[doc(hidden)] pub use old_tree::{OldChildrenIter, OldTreeScratch, OldTreeView};
#[doc(hidden)] pub use rune_present::timing::fast_paths::CrossBoundaryCounts;
#[doc(hidden)] pub use tables::NodeTables;
#[doc(hidden)] pub use topo::{
    ChildrenIter, ChildrenRevIter, PreorderCursor, PreorderIter, SlotTopo, TOPO_NONE,
    link_child_after, link_child_tail, rebuild_topo, rebuild_topo_alive, unlink_slot,
};
#[cfg(debug_assertions)]
#[doc(hidden)] pub use topo::debug_verify_topo;
#[doc(hidden)] pub use tree_state::{ExitingSlots, NodesIter, SavedTreeStorage, SlotNodesIter, TreeLayoutMut, TreeState};
#[doc(hidden)] pub use tree_state::{HitGeomMeta, InputIndices, reserve_quarter_octave, sync_tracked_slab_gauge};

/// Dense slot index into [`TreeState::nodes`] and [`TreeState::topo`].
#[doc(hidden)] pub type NodeSlot = usize;

/// A node's place under a growth stack's row. The row's height carries vertical motion there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[doc(hidden)] pub enum RowLayout {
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
#[doc(hidden)] pub struct LivePlaceholder {
    /// Cased authored placeholder string (matching `TextSpec::content` before latching).
    #[doc(hidden)] pub content: String,
    /// Placeholder `TextSpec::shape` key at the flattened scale.
    #[doc(hidden)] pub shape: Option<(u32, u64)>,
    /// Authored placeholder `inline_boxes` (empty when the text has no `El::inline` children).
    #[doc(hidden)] pub inline_boxes: Vec<crate::text::InlineBoxRun>,
    /// Cached unwrapped `(scale_bits, text_epoch, width, height)` in logical points for `!spec.wrap`.
    #[doc(hidden)] pub single_line_size: Option<(u32, u64, f32, f32)>,
    /// Cached first-line baseline offset from the layout top edge in logical points matching
    /// `single_line_size`.
    #[doc(hidden)] pub single_line_baseline: Option<f32>,
}

#[derive(Clone)]
#[doc(hidden)] pub struct Node {
    pub id: NodeId,
    pub path: NodePath,
    pub key: NodeKey,
    #[doc(hidden)] pub handlers: crate::cold::Cold<crate::el::Handlers>,
    /// Combined text + cold metadata slot (`8 B` inline on 64-bit).
    #[doc(hidden)] pub cold: NodeColdSlot,
    pub vis: Visual,
    #[doc(hidden)] pub taffy: SlotId,
    /// A new one each time it's built from its element; a node a region keeps keeps it
    /// (`paint_keep`).
    #[doc(hidden)] pub epoch: u32,
    /// Bit-packed booleans and tiny enums (`NodeFlags`).
    #[doc(hidden)] pub flags: NodeFlags,
    /// Compact 4-byte optional parent index into `TreeState::nodes`.
    #[doc(hidden)] pub parent_idx: ParentIdx,
    /// Compact 1-byte accessible role tag (`RoleTag::CUSTOM` reads `NodeCold::custom_role`).
    #[doc(hidden)] pub role_tag: crate::el::RoleTag,
    #[doc(hidden)] pub vis_flags: crate::el::VisualFlags,
    /// Per-tree table index for inherited `El::hover_motion_within` (`0` = none, `255` =
    /// `NodeRare::hover_within_overflow`).
    #[doc(hidden)] pub hover_within_idx: u8,
    /// Per-tree table index for inherited layout spring (`0` = `tok::motion::DEFAULT`, `1` =
    /// `Spring::NONE`, `255` = `NodeRare::motion_overflow`).
    #[doc(hidden)] pub motion_idx: u8,
    /// Bit-packed geometry-source flags (override, RTL parent mirroring, exiting, zero, hidden).
    #[doc(hidden)] pub geom_flags: NodeGeomFlags,
    /// Bit-packed layout-axis metadata captured from Taffy's `CompactStyle` (`NodeLayoutFlags`).
    #[doc(hidden)] pub layout_flags: NodeLayoutFlags,
    /// Per-tree table index for inherited `El::lang` (`0` = none, `255` = `NodeRare::lang_overflow`).
    #[doc(hidden)] pub lang_idx: u8,
}

// Keep `Node` packed at 104 bytes on 64-bit (down from 120 B after moving root-space `target`
// origins into non-ping-ponged `TreeState::root_origins`, saving 32 B across `nodes` and
// `spare_nodes` minus 8 B per node in `root_origins` = net 24 B/node).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Node>() == 104);

impl std::ops::Deref for Node {
    type Target = NodeCold;
    #[inline(always)]
    fn deref(&self) -> &NodeCold {
        &self.cold
    }
}

/// What kept a frame animating, as bits in traces (`quality.why`).
#[doc(hidden)] pub struct AnimSource;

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
#[doc(hidden)] pub enum GlideTo {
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
    #[doc(hidden)] pub fn offset(self) -> Option<f64> {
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
#[doc(hidden)] pub struct ScrollState {
    #[doc(hidden)] pub offset: f64,
    /// What moves it, with the hand's latches for this frame (`runtime/scroll/mode.rs`).
    #[doc(hidden)] pub mode: ScrollMode,
    #[doc(hidden)] pub max: f64,
    /// At-bottom state last sent to `El::on_at_bottom`.
    #[doc(hidden)] pub at_bottom: Option<bool>,
    /// State last sent to `El::on_far_from_bottom`.
    #[doc(hidden)] pub far_from_bottom: Option<bool>,
    /// State last sent to `El::on_near_top`.
    #[doc(hidden)] pub near_top: Option<bool>,
    /// Whether the last frame drew the content's bottom on the viewport's (see `stuck_offset`).
    #[doc(hidden)] pub held: bool,
    /// Content shrank out from under a reader who had scrolled up, clamping them to its new
    /// end: they stay there without following it until a hand or a glide moves them.
    #[doc(hidden)] pub let_down: bool,
    /// The horizontal offset the last frame drew the content at, in points.
    #[doc(hidden)] pub drawn_x: f32,
    /// Where it drew the vertical offset, and the pinned end's hold (`scroll_drawn`).
    #[doc(hidden)] pub drawn: PixelHold,
    /// Reflow and virtual-window sub-pixel phase absorbed into `offset` so stationary rows keep
    /// their pixel-snap phase across resize/reflow commits (`scroll_drawn::SnapPhase`).
    #[doc(hidden)] pub snap_phase: SnapPhase,
    /// Room freed under a pinned growth stack, held under its last row (see `step_slack`).
    #[doc(hidden)] pub slack: scroll_bottom::Slack,
    /// Presented scroll end during a pinned fold through zero overflow.
    #[doc(hidden)] pub fold_range: Option<scroll_bottom::FoldRange>,
    /// The horizontal axis of `El::scroll_x` and `El::scroll_xy`; all zero on a vertical one.
    #[doc(hidden)] pub x: AxisScroll,
    /// What `El::on_scroll_offset` has been told, and which handler heard it
    /// (`runtime/scroll/watch.rs`).
    #[doc(hidden)] pub watch: super::scroll_watch::Watch,
    /// What `El::on_scroll_offset_state` / `El::on_scroll_offset_handler` has been told
    /// (`runtime/scroll/watch.rs`).
    #[doc(hidden)] pub tx_watch: super::scroll_watch::TxWatch,
    /// Declarative scroll-chrome delivery state (`runtime/scroll/watch.rs`).
    #[doc(hidden)] pub chrome_watch: super::scroll_watch::ChromeWatch,
    /// The spring `Tx::scroll_to_with` gave the running glide, on both axes; `GLIDE` when none.
    #[doc(hidden)] pub spring: Option<rune_motion::Spring>,
    #[doc(hidden)] pub tween: [Option<scroll_offset::GlideTween>; 2],
    /// An app's instant scroll (`Tx::scroll_to_instant` and the like) landed less than
    /// `scroll_nudge::NUDGE_HOLD` ago, so content moved under a still pointer and hover waits
    /// for it to pass while the app steps its own glide frame by frame
    /// (`runtime/input/hover.rs`).
    #[doc(hidden)] pub nudge: scroll_nudge::Nudge,
    /// A hand scroll (wheel, trackpad pan, notch ease, fling coast, or snap settling one) moved
    /// this viewport less than `scroll_nudge::HAND_HOLD` ago: leaves land as content scrolls off
    /// a still pointer, while entries wait for the scroll to pause (`runtime/input/hover.rs`).
    #[doc(hidden)] pub hand: scroll_nudge::Nudge,
    /// One-shot per-key disarm state for `El::stick_bottom_stop_at` (`runtime/scroll/stop.rs`).
    #[doc(hidden)] pub stop: super::scroll::stop::StopState,
    /// Retained CSS Scroll Snap target and settle-report state (`runtime/scroll/snap.rs`).
    #[doc(hidden)] pub snap: super::scroll::snap::SnapState,
    /// Direct/user or explicit scroll (`ScrollState::moved`) ran since the last scroll step;
    /// promoted into `user_scrolling` by `step_scroll` independently of scroll observers.
    #[doc(hidden)] pub user_direct: bool,
    /// A direct/user or explicit scroll (or vertical coast) was active on the last scroll step;
    /// cleared on every `step_scroll` independently of scroll observers.
    #[doc(hidden)] pub user_scrolling: bool,
    /// Net keep/anchor/fold-hold vertical scroll shift (points) committed during the current frame.
    #[doc(hidden)] pub frame_keep_y: f64,
    /// Whether any hand, wheel, glide, momentum, or touch scroll moved this viewport on the frame.
    #[doc(hidden)] pub frame_scroll_motion: bool,
    /// Whether an in-flight `Tx::fling` momentum or elastic edge return owns `[x, y]` with
    /// touch-parity `TOUCH_END_COAST_VEL` stop cutoff and rubber-band rebound
    /// (`runtime/scroll/fling.rs`).
    #[doc(hidden)] pub coast_elastic: [bool; 2],
    /// Per-axis constant deceleration (`pt/s²`) for an in-flight `Tx::fling_with` linear coast
    /// (`0.0` = touch-parity exponential `SCROLL_DECAY`, `> 0.0` = constant linear deceleration
    /// until exact rest `v == 0.0`).
    #[doc(hidden)] pub coast_decel: [f32; 2],
    /// Whether an in-flight `Tx::fling_with` coast (or its pending same-frame post-coast snap
    /// settle) on `[x, y]` keeps gliding under reduced motion.
    #[doc(hidden)] pub coast_keep_reduced: [bool; 2],
    /// Whether an in-flight CSS Scroll Snap glide on `[x, y]` was launched by `Tx::fling` so a
    /// new mouse press (`interrupt_scroll_coast(None)`) halts it cleanly.
    #[doc(hidden)] pub fling_snap: [bool; 2],
    /// Last committed layout overflow (points, negative while content fits), updated at the end of
    /// commit layout/scroll sync so `apply_growth_stack` knows pre-commit spare/available room.
    #[doc(hidden)] pub prev_layout_overflow: Option<f64>,
    /// Drawn vertical scroll offset (points) painted for this viewport on the current frame.
    #[doc(hidden)] pub paint_drawn_y: f64,
    /// Exact unquantized vertical scroll offset (points) painted for this viewport on this frame.
    #[doc(hidden)] pub paint_exact_y: f64,
    /// Tree node index of this viewport during the current paint walk (`None` when concealed/unpainted).
    #[doc(hidden)] pub paint_scroll_idx: Option<usize>,
    /// Defer upper-bound clamping on `[x, y]` until the next layout commit (`Tx::shift_scroll_ends` under `live_only`).
    #[doc(hidden)] pub defer_upper_clamp: [bool; 2],
}

impl ScrollState {
    /// Clears all per-axis `Tx::fling` / `Tx::fling_with` runtime flags on `axis` (`0 = x`, `1 = y`).
    #[inline]
    #[doc(hidden)] pub fn clear_fling_axis(&mut self, axis: usize) {
        self.coast_elastic[axis] = false;
        self.coast_decel[axis] = 0.0;
        self.coast_keep_reduced[axis] = false;
        self.fling_snap[axis] = false;
    }
}

/// What moves a viewport's horizontal offset, one motion at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum XMotion {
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
#[doc(hidden)] pub struct AxisScroll {
    #[doc(hidden)] pub offset: f64,
    #[doc(hidden)] pub motion: XMotion,
    #[doc(hidden)] pub max: f64,
    /// The viewport's flow (`El::dir`): right to left, its content starts at its right edge and
    /// `offset` counts how far it moved right, uncovering what is to the left.
    #[doc(hidden)] pub flow: crate::el::Flow,
}

impl AxisScroll {
    /// How far left the content draws, in points: `offset`, or less it in a right-to-left
    /// viewport.
    #[doc(hidden)] pub fn shift(&self) -> f64 {
        match self.flow {
            crate::el::Flow::Ltr => self.offset,
            crate::el::Flow::Rtl => -self.offset,
        }
    }

    /// `delta` points of physical movement (positive moving content right) as a change of
    /// `offset`.
    #[doc(hidden)] pub fn toward(&self, delta: f64) -> f64 {
        match self.flow {
            crate::el::Flow::Ltr => -delta,
            crate::el::Flow::Rtl => delta,
        }
    }

    /// Current target offset: in-flight glide aim or wheel-ease target, else `offset`.
    #[doc(hidden)] pub fn target(&self) -> f64 {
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
    #[doc(hidden)] pub fn coast(&self) -> f32 {
        match self.motion {
            XMotion::Momentum(v) => v,
            _ => 0.0,
        }
    }

    /// A glide or a wheel's ease moves it on its own.
    #[doc(hidden)] pub fn carried(&self) -> bool {
        matches!(self.motion, XMotion::Glide { .. } | XMotion::Wheel(_))
    }

    /// Coasting at `v` from here; at 0 a coast stops, and a glide or a wheel's ease runs on.
    #[doc(hidden)] pub fn set_coast(&mut self, v: f32) {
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
#[doc(hidden)] pub struct RowMargin {
    #[doc(hidden)] pub top: f32,
    #[doc(hidden)] pub bottom: f32,
    #[doc(hidden)] pub start_top: f32,
    #[doc(hidden)] pub start_bottom: f32,
    #[doc(hidden)] pub start_h: f32,
    /// Reference height for opening/resurrecting/closing margin scaling (`0.0` = full margins).
    #[doc(hidden)] pub scale_ref_h: f32,
}

impl RowMargin {
    #[inline]
    #[doc(hidden)] pub fn settled(top: f32, bottom: f32) -> Self {
        Self { top, bottom, start_top: 0.0, start_bottom: 0.0, start_h: 0.0, scale_ref_h: 0.0 }
    }

    #[inline]
    #[doc(hidden)] pub fn scaling(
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
    #[doc(hidden)] pub fn scale(self, h: f32) -> f32 {
        let span = self.scale_ref_h - self.start_h;
        if self.scale_ref_h > 1e-4 && span > 1e-4 {
            ((h - self.start_h) / span).clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    #[inline]
    #[doc(hidden)] pub fn effective(self, h: f32) -> (f32, f32) {
        let k = self.scale(h);
        (
            self.start_top + (self.top - self.start_top) * k,
            self.start_bottom + (self.bottom - self.start_bottom) * k,
        )
    }

    #[inline]
    #[doc(hidden)] pub fn settle(&mut self) {
        self.start_top = 0.0;
        self.start_bottom = 0.0;
        self.start_h = 0.0;
        self.scale_ref_h = 0.0;
    }
}

/// Geometry and generation stamp validating [`Stack::place_prefix`] across frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PlacePrefixStamp {
    #[doc(hidden)] pub scene_before_bits: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub presence_gen: u64,
    #[doc(hidden)] pub mutation_gen: u64,
    #[doc(hidden)] pub frame_land_gen: u64,
    #[doc(hidden)] pub live_layout_gen: u64,
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub cp_y_bits: u32,
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub pad_top_bits: u32,
    #[doc(hidden)] pub gap_bits: u32,
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct Stack {
    /// Row ids in presented order, including rows still closing after removal.
    #[doc(hidden)] pub order: Vec<NodeId>,
    /// Removed rows: when their space starts closing.
    #[doc(hidden)] pub closing: HashMap<NodeId, f64>,
    /// Last known target top (container-relative) per row, for rows that left.
    #[doc(hidden)] pub tops: HashMap<NodeId, f32>,
    /// Per-row vertical margins; empty (zero allocation) for stacks whose rows have zero margin.
    #[doc(hidden)] pub margins: HashMap<NodeId, RowMargin>,
    /// Per-row signed height deficit (`layout_h - presented_h`, points) delegated to descendant
    /// growth stacks; empty (zero allocation) for flat stacks.
    #[doc(hidden)] pub nested_deficits: HashMap<NodeId, f64>,
    #[doc(hidden)] pub pad_top: f32,
    #[doc(hidden)] pub pad_bottom: f32,
    #[doc(hidden)] pub gap: f32,
    #[doc(hidden)] pub width: f32,
    /// A width change the rows still wait out (heights it defers go in `pending_heights`).
    #[doc(hidden)] pub width_hold: WidthHold,
    #[doc(hidden)] pub pending_heights: HashMap<NodeId, f32>,
    /// The window size at the last commit.
    #[doc(hidden)] pub window: (f32, f32),
    /// The list viewport in the last layout, apart from the window (e.g. above a dock).
    #[doc(hidden)] pub viewport_height: f32,
    #[doc(hidden)] pub handoff: row_reorder::handoff::Handoff,
    /// How far its rows grew (positive steps only) this frame.
    #[doc(hidden)] pub grown: f32,
    /// Whether any row in the stack still has height left to grow.
    #[doc(hidden)] pub growing: bool,
    /// Whether any row in the stack is still animating.
    #[doc(hidden)] pub moving: bool,
    #[doc(hidden)] pub reorder: row_reorder::Reorder,
    #[doc(hidden)] pub seams: Vec<row_reorder::joined::Seam>,
    #[doc(hidden)] pub slides: content_slide::ContentSlides,
    /// Fold rows opening or shutting together as one block.
    #[doc(hidden)] pub runs: Vec<growth_runs::GrowthRun>,
    /// Last committed Taffy vertical slot extent per live row (`layout_h + mt + mb`), for causal
    /// pinned-growth delta accounting across commits.
    #[doc(hidden)] pub layout_slots: HashMap<NodeId, f64>,
    /// Stack row gap at the previous commit, for gap delta accounting when rows enter `closing`.
    #[doc(hidden)] pub prev_gap: f32,
    /// Causal pinned-growth phase (points) folded from rows that retired ahead of `order[0]`.
    #[doc(hidden)] pub pinned_lead: f64,
    /// Causal pinned-growth scroll-absorbed phase (points) accumulated strictly after each row.
    #[doc(hidden)] pub pinned_after: HashMap<NodeId, f64>,
    /// Effective display scale `pinned_lead` / `pinned_after` were accumulated at; scale change resets them.
    #[doc(hidden)] pub pinned_scale: f32,
    /// Exiting rows whose growth height collapsed to zero while their presence fade still runs.
    #[doc(hidden)] pub shut_exits: Vec<NodeId>,
    /// Contiguous leading rows in `order` verified fully idle for `step_growth_cold`.
    #[doc(hidden)] pub settled_prefix: usize,
    /// Cached bit-exact `f64` sum of `f64::from(g.h).max(0.0)` across
    /// `order[..settled_prefix_h_len]` when `margins` and `nested_deficits` are empty.
    #[doc(hidden)] pub settled_prefix_h: f64,
    /// Number of leading rows summed into `settled_prefix_h` (`<= settled_prefix`).
    #[doc(hidden)] pub settled_prefix_h_len: usize,
    /// Cached exact-settled leading row count for `place_growth_rows_cold` (`<= settled_prefix`).
    #[doc(hidden)] pub place_prefix: usize,
    /// Cumulative `y` (points, shifted by `-scene_before`) right after `order[..place_prefix]`.
    #[doc(hidden)] pub place_prefix_y: f64,
    /// Maximum pre-order tree index among rows in `order[..place_prefix]`.
    #[doc(hidden)] pub place_prefix_max_ri: usize,
    /// `AnimationStore::touch_seq()` when `place_prefix` was last verified clean.
    #[doc(hidden)] pub place_prefix_touch_seq: u64,
    /// Stamp validating `place_prefix` / `place_prefix_y` / `place_prefix_max_ri`.
    #[doc(hidden)] pub place_prefix_stamp: PlacePrefixStamp,
}

impl Stack {
    /// Resets cached settled-prefix cursors for `step_growth_cold`, `stack_presented_h`, and
    /// `place_growth_rows_cold`.
    #[inline]
    #[doc(hidden)] pub fn invalidate_prefixes(&mut self) {
        self.settled_prefix = 0;
        self.invalidate_settled_prefix_h();
        self.invalidate_place_prefix();
    }

    /// Resets only the cached `stack_presented_h` settled prefix sum.
    #[inline]
    #[doc(hidden)] pub fn invalidate_settled_prefix_h(&mut self) {
        self.settled_prefix_h = 0.0;
        self.settled_prefix_h_len = 0;
    }

    /// Resets only the cached `place_growth_rows_cold` settled prefix.
    #[inline]
    #[doc(hidden)] pub fn invalidate_place_prefix(&mut self) {
        self.place_prefix = 0;
        self.place_prefix_y = 0.0;
        self.place_prefix_max_ri = 0;
        self.place_prefix_touch_seq = 0;
        self.place_prefix_stamp = PlacePrefixStamp::default();
    }
    /// Folds a retiring row's `pinned_after` shift into its immediate surviving predecessor in
    /// `order`, or into `pinned_lead` if none precedes it.
    #[inline]
    #[doc(hidden)] pub fn fold_retired_pinned_after(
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
    #[doc(hidden)] pub fn row_growing(&self, id: &NodeId, g: &GrowTrack) -> bool {
        g.target > g.h + 1.0 / 128.0
            || self
                .pending_heights
                .get(id)
                .is_some_and(|&h| h > g.h + 1.0 / 128.0)
    }

    /// Effective `(top, bottom)` vertical margins for row `id` at presented height `h`.
    #[inline]
    #[doc(hidden)] pub fn row_margin(&self, id: &NodeId, h: f32) -> (f32, f32) {
        if self.margins.is_empty() {
            return (0.0, 0.0);
        }
        self.margins.get(id).map_or((0.0, 0.0), |m| m.effective(h))
    }

    /// Whether row `id`'s effective vertical margins still differ from its settled margins.
    #[inline]
    #[doc(hidden)] pub fn row_margin_unsettled(&self, id: &NodeId, h: f32) -> bool {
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
    #[doc(hidden)] pub fn row_margin_delta(&self, id: &NodeId, h: f32) -> f32 {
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
    #[doc(hidden)] pub fn presented_row_top(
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
#[doc(hidden)] pub enum WidthHold {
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
    #[doc(hidden)] pub fn rewrap(now: f64) -> WidthHold {
        WidthHold::Rewrap {
            until: now + Self::HOLD,
            shrink_from: now + Self::SHRINK,
        }
    }

    /// Whether a height set at `at` waits for the width to settle.
    #[doc(hidden)] pub fn defers(self, at: f64) -> bool {
        matches!(self, WidthHold::Rewrap { until, .. } if at < until)
    }

    /// Whether a streaming row may shrink at `now`.
    #[doc(hidden)] pub fn may_shrink(self, now: f64) -> bool {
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
    #[doc(hidden)] pub fn reset_layout_pass(&mut self) {
        self.layout_total_nodes = 0;
        self.layout_solver_visits = 0;
        self.layout_placed_nodes = 0;
        self.layout_text_visited_nodes = 0;
        self.layout_commit_kind = None;
    }
}
