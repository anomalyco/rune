//! Per-frame CPU spatial tree and flattening table (always enabled outside test overrides).
//!
//! When a frame contains no eligible scroll/sticky scopes (or when overridden off in tests), [`SpatialTree`] holds
//! zero heap allocations and [`SpatialTree::nodes`] returns `&[]`. When active, slot `0` is always
//! [`SpatialNode::IDENTITY`] and slots `1..MAX_SPATIAL_NODES` hold flattened content-local to
//! window device-pixel transforms matching `rune-paint` and `rune-cpu-boot`.

#![forbid(unsafe_code)]

use std::hash::Hasher;
use std::mem::{size_of, swap};
use std::ops::Range;

use rune_el::runtime::rect::intersect;
use rune_motion::NodeId;
use rune_paint::{MAX_SPATIAL_NODES, NO_CLIP, SPATIAL_FLAG_EXEMPT_FADE, SpatialNode, pack_clip_radii, pack_fade};

mod fade;
mod populated;
#[doc(hidden)] pub use populated::base_frac_px;
#[doc(hidden)] pub mod pose;
#[cfg(debug_assertions)] #[doc(hidden)] pub mod spill_warn;
#[doc(hidden)] pub mod rigid;
#[doc(hidden)] pub use rigid::{MAX_PROMOTED_RIGID, MAX_RIGID_TOTAL_CHILDREN, MotionQuadRecord, PromotedRigid, RIGID_PROMOTE_TTL, SpatialRigidChild, SpatialRigidScope, SpatialRigidState};
use super::damage_emit::FrameDamageHints;
use super::inh::quantize_px_f64;
use super::state::pixel_snap::{Rest, round};
use super::state::scratch::shrink_live_vec;
use crate::el::StickyEdge;
use crate::runtime::frame::idle_paint::IdlePaintStamp;
use crate::runtime::scroll::sticky;

pub(super) const OPEN_EDGE: f32 = 1e6 - 1.0;
pub(super) const MAX_FADE_CHAIN_DEPTH: u8 = 4;
/// Full paint passes a spilled scope waits before re-probing, doubling up to `SPILL_MAX_TTL`.
const SPILL_INITIAL_TTL: u16 = 8;
const SPILL_MAX_TTL: u16 = 240;
const PROMOTE_INITIAL_TTL: u16 = 60;
/// Maximum number of concurrently promoted lazy `SpatialKind::LiveRect` scopes (leaving headroom
/// inside `MAX_SPATIAL_NODES = 256` for scrollports and sticky headers).
#[doc(hidden)] pub const MAX_PROMOTED_LIVE_RECTS: usize = 16;

/// Role of a non-identity [`SpatialEntry`] in the per-frame CPU spatial tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
#[doc(hidden)] pub enum SpatialKind {
    #[default]
    Scroll = 0,
    Sticky = 1,
    LiveRect = 2,
    RigidTranslate = 3,
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! { static TEST_SPATIAL_NODES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) }; }

/// Overrides [`spatial_nodes_enabled`] on the current thread for tests, returning the prior value.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn set_spatial_nodes_for_test(enabled: Option<bool>) -> Option<bool> {
    TEST_SPATIAL_NODES.with(|c| c.replace(enabled))
}

/// Restores the prior thread-local [`spatial_nodes_enabled`] override when dropped.
#[cfg(any(test, feature = "test-helpers"))]
#[must_use]
#[doc(hidden)] pub struct SpatialNodesGuard(Option<bool>);

#[cfg(any(test, feature = "test-helpers"))]
impl Drop for SpatialNodesGuard { fn drop(&mut self) { TEST_SPATIAL_NODES.with(|c| c.set(self.0)); } }

/// Forces [`spatial_nodes_enabled`] to `enabled` on the current thread until the returned guard drops.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn guard_spatial_nodes_for_test(enabled: bool) -> SpatialNodesGuard {
    SpatialNodesGuard(set_spatial_nodes_for_test(Some(enabled)))
}

/// Runs `f` with [`spatial_nodes_enabled`] forced to `enabled` on the current thread.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn with_spatial_nodes_enabled<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    let _guard = guard_spatial_nodes_for_test(enabled);
    f()
}

const SPATIAL_COMPILED: bool = cfg!(any(feature = "retained-paint", test, feature = "test-helpers"));
/// Returns `true` when content-local spatial node emission is enabled (`retained-paint` or test
/// override via `set_spatial_nodes_for_test` / `guard_spatial_nodes_for_test` / `with_spatial_nodes_enabled`).
#[inline(always)]
#[doc(hidden)] pub fn spatial_nodes_enabled() -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(v) = TEST_SPATIAL_NODES.with(std::cell::Cell::get) { return v; }
    SPATIAL_COMPILED
}

/// Placement inputs for a sticky [`SpatialEntry`] so pure-scroll [`SpatialTree::flatten`]
/// recomputes `sticky::shift` without repainting the sticky subtree.
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct SpatialSticky {
    #[doc(hidden)] pub edge_y: Option<(StickyEdge, f32)>, #[doc(hidden)] pub edge_x: Option<(StickyEdge, f32)>,
    #[doc(hidden)] pub local_rect: [f32; 4], #[doc(hidden)] pub local_box: [f32; 4],
    #[doc(hidden)] pub band_y: [f32; 2], #[doc(hidden)] pub band_x: [f32; 2],
    #[doc(hidden)] pub vp_y_parent_sid: u16, #[doc(hidden)] pub vp_x_parent_sid: u16,
}

/// One node in the pre-order CPU spatial tree (slot `0` is always the identity sentinel).
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct SpatialEntry {
    #[doc(hidden)] pub parent: u16, #[doc(hidden)] pub node_id: NodeId, #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub kind: SpatialKind, #[doc(hidden)] pub has_scroll_y_state: bool, #[doc(hidden)] pub pixel_locked_y: bool,
    #[doc(hidden)] pub scroll_axes: [bool; 2], #[doc(hidden)] pub anc_scroll: [bool; 2],
    #[doc(hidden)] pub has_edge_fade: bool, #[doc(hidden)] pub has_soft_fade: bool,
    #[doc(hidden)] pub has_potential_fade: bool, #[doc(hidden)] pub has_active_growth: bool,
    #[doc(hidden)] pub has_stuck_shadow: bool,
    #[doc(hidden)] pub snap_int: [bool; 2], #[doc(hidden)] pub outline_glide: bool, #[doc(hidden)] pub max_chain_depth: u8,
    /// Relative translation `[dx, dy]` (points, `f64`), inherited pre-scroll rigid origin (points, `f32`),
    /// snap phase (px, `f64`), and rigid glide corr (px, `f32`).
    #[doc(hidden)] pub offset_pt: [f64; 2], #[doc(hidden)] pub base_y_pt: f64, #[doc(hidden)] pub pre_rigid_pt: [f32; 2],
    #[doc(hidden)] pub snap_phase_px: [f64; 2], #[doc(hidden)] pub rigid_corr_px: [f32; 2],
    #[doc(hidden)] pub local_clip_px: [f32; 4], #[doc(hidden)] pub own_bounds_px: [f32; 4],
    #[doc(hidden)] pub authored_fade_pt: [f32; 4],
    #[doc(hidden)] pub outer_fade: ([f32; 4], [f32; 4]), #[doc(hidden)] pub fade: ([f32; 4], [f32; 4]),
    #[doc(hidden)] pub round_clip: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub presented_bottom_pt: f32, #[doc(hidden)] pub opacity: f32, #[doc(hidden)] pub flags: u32,
    #[doc(hidden)] pub shadow_alpha_baked: f32,
    #[doc(hidden)] pub populated_local_rect: [f32; 4], #[doc(hidden)] pub cull_local_rect: [f32; 4],
    #[doc(hidden)] pub sticky: Option<SpatialSticky>,
}

impl SpatialEntry {
    #[doc(hidden)] pub const IDENTITY: Self = Self {
        parent: 0, node_id: NodeId(0), node_idx: 0, kind: SpatialKind::Scroll, scroll_axes: [false; 2],
        has_scroll_y_state: false, pixel_locked_y: false, anc_scroll: [false; 2], has_edge_fade: false,
        has_soft_fade: false, has_potential_fade: false, has_active_growth: false,
        has_stuck_shadow: false,
        snap_int: [true; 2], outline_glide: false, max_chain_depth: 0, offset_pt: [0.0; 2], base_y_pt: 0.0,
        pre_rigid_pt: [0.0; 2], snap_phase_px: [0.0; 2], rigid_corr_px: [0.0; 2],
        local_clip_px: NO_CLIP, own_bounds_px: NO_CLIP,
        authored_fade_pt: [0.0; 4], outer_fade: ([0.0; 4], NO_CLIP), fade: ([0.0; 4], NO_CLIP),
        round_clip: None, presented_bottom_pt: 0.0, opacity: 1.0, flags: 0,
        shadow_alpha_baked: 0.0,
        populated_local_rect: [0.0; 4], cull_local_rect: [0.0; 4], sticky: None,
    };
    #[inline(always)] #[doc(hidden)] pub const fn is_scroll(self) -> bool { matches!(self.kind, SpatialKind::Scroll) }
    #[inline(always)] #[doc(hidden)] pub const fn is_sticky(self) -> bool { matches!(self.kind, SpatialKind::Sticky) }
    #[inline(always)] #[doc(hidden)] pub const fn is_live_rect(self) -> bool { matches!(self.kind, SpatialKind::LiveRect) }
    #[inline(always)] #[doc(hidden)] pub const fn is_rigid_translate(self) -> bool { matches!(self.kind, SpatialKind::RigidTranslate) }
    #[inline(always)] #[doc(hidden)] pub const fn is_container(self) -> bool { matches!(self.kind, SpatialKind::Scroll | SpatialKind::RigidTranslate) }
    #[inline(always)] #[doc(hidden)] pub const fn is_leaf(self) -> bool { matches!(self.kind, SpatialKind::Sticky | SpatialKind::LiveRect) }
}

/// Bit-exact snapshot of non-position `Presented` fields verifying unchanged visuals during pure scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PresentedVisualBits {
    #[doc(hidden)] pub size: [u32; 2], #[doc(hidden)] pub opacity: u32, #[doc(hidden)] pub blur: u32,
    #[doc(hidden)] pub radius: [u32; 4], #[doc(hidden)] pub fill: [u32; 4],
    #[doc(hidden)] pub mask_inset: [u32; 4], #[doc(hidden)] pub mask_feather: [u32; 4],
    #[doc(hidden)] pub draw: u32, #[doc(hidden)] pub flags: u32, #[doc(hidden)] pub phase: u64, #[doc(hidden)] pub in_flow: bool,
}

/// Lazy promotion entry keeping a recently translating `has_live_rect()` node on `SpatialKind::LiveRect`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PromotedLiveRect {
    #[doc(hidden)] pub id: NodeId, #[doc(hidden)] pub ttl: u16,
}

/// Baseline geometry and visuals for one active `SpatialKind::LiveRect` scope (`0 B` when unused).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SpatialLiveRect {
    #[doc(hidden)] pub sid: u16, #[doc(hidden)] pub node_id: NodeId, #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub base_pos_pt: [f32; 2], #[doc(hidden)] pub base_inh_d_pt: [f32; 2],
    #[doc(hidden)] pub base_layout_sz_pt: [f32; 2], #[doc(hidden)] pub base_rigid_px: [f32; 2],
    #[doc(hidden)] pub base_parent_rest: Option<Rest>,
    #[doc(hidden)] pub base_lo_px: [f32; 2], #[doc(hidden)] pub base_extent_px: [f32; 2],
    #[doc(hidden)] pub base_exact_span_px: [f32; 2], #[doc(hidden)] pub delta_px: [f32; 2], #[doc(hidden)] pub cap_thin: bool,
    #[doc(hidden)] pub visual: PresentedVisualBits, #[doc(hidden)] pub transform: [u32; 5],
    #[doc(hidden)] pub tracks_fp: (u32, u64),
    #[doc(hidden)] pub children_start: u32, #[doc(hidden)] pub children_len: u32,
}

/// Baseline geometry and visuals for one descendant inside a `SpatialKind::LiveRect` scope.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SpatialLiveChild {
    #[doc(hidden)] pub node_id: NodeId, #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub base_pos_pt: [f32; 2], #[doc(hidden)] pub base_inh_d_pt: [f32; 2],
    #[doc(hidden)] pub base_layout_sz_pt: [f32; 2], #[doc(hidden)] pub base_rigid_px: [f32; 2],
    #[doc(hidden)] pub base_lo_px: [f32; 2], #[doc(hidden)] pub base_extent_px: [f32; 2],
    #[doc(hidden)] pub base_exact_span_px: [f32; 2], #[doc(hidden)] pub cap_thin: bool, #[doc(hidden)] pub visual: PresentedVisualBits,
    #[doc(hidden)] pub transform: [u32; 5], #[doc(hidden)] pub tracks_fp: (u32, u64), #[doc(hidden)] pub visible: bool,
}

/// Snapshot of a node carrying a strictly-waiting (`Mode::Waiting`) track (`0 B` at rest).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SpatialWaitingNode {
    #[doc(hidden)] pub node_id: NodeId, #[doc(hidden)] pub pos: [u32; 2], #[doc(hidden)] pub anchor: [u32; 2],
    #[doc(hidden)] pub transform: [u32; 5], #[doc(hidden)] pub visual: PresentedVisualBits,
    #[doc(hidden)] pub tracks_fp: (u32, u64), #[doc(hidden)] pub visible: bool,
}

/// Snapshot of non-scroll paint inputs validating the pure-scroll fast path.
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct SpatialPureScrollStamp {
    #[doc(hidden)] pub idle_base: IdlePaintStamp, #[doc(hidden)] pub vp: [f32; 4], #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub non_spatial_scroll_mix: u64, #[doc(hidden)] pub scroll_count: usize, #[doc(hidden)] pub virtual_count: usize,
}

#[derive(Clone, Copy, Default)]
struct FlattenSlot { off_pt: [f64; 2], phase_px: [f64; 2], vis_win: [f32; 4], fade_parent: u16, snap_int_y: bool }

/// One contiguous content-local instance range with a stable ID and monotonic content revision
/// for persistent GPU chunk uploads (`Renderer::prepare_chunks`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DrawChunk {
    #[doc(hidden)] pub chunk_id: u64,
    #[doc(hidden)] pub revision: u64,
    #[doc(hidden)] pub spatial_id: u16,
    #[doc(hidden)] pub range: std::ops::Range<usize>,
    #[doc(hidden)] pub local_bounds: [i32; 4],
}

/// Prior-frame 128-bit non-cryptographic content digest matching unchanged [`DrawChunk`] revisions across full builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PrevDrawChunk {
    #[doc(hidden)] pub chunk_id: u64,
    #[doc(hidden)] pub revision: u64,
    #[doc(hidden)] pub spatial_id: u16,
    #[doc(hidden)] pub start: usize,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub digest: [u64; 2],
    #[doc(hidden)] pub local_bounds: [i32; 4],
}

/// Prior-frame scope window and outline-glide mode cached for sticky cull hysteresis and `PaintKeep`.
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct PrevSpatialScope {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub parent: u16,
    #[doc(hidden)] pub kind: SpatialKind,
    #[doc(hidden)] pub outline_glide: bool,
    #[doc(hidden)] pub populated_local_rect: [f32; 4],
    #[doc(hidden)] pub cull_local_rect: [f32; 4],
    #[doc(hidden)] pub offset: [f32; 2], #[doc(hidden)] pub offset_pt: [f32; 2], #[doc(hidden)] pub base_y_pt: f64,
    #[doc(hidden)] pub clip: [f32; 4],
}

/// Spill cooldown entry suppressing repeated open-and-retry passes across consecutive full paint passes.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SpilledScope {
    #[doc(hidden)] pub id: NodeId, #[doc(hidden)] pub ttl: u16, #[doc(hidden)] pub backoff: u16,
    #[doc(hidden)] pub rigid_subtree: bool,
    #[cfg(debug_assertions)] #[doc(hidden)] pub warn: spill_warn::SpillWarnState,
}

/// Per-frame CPU spatial hierarchy and flattened GPU/CPU [`SpatialNode`] uniform table.
#[derive(Default)]
#[doc(hidden)] pub struct SpatialTree {
    #[doc(hidden)] pub nodes: Vec<SpatialNode>, offsets_pt: Vec<[f32; 2]>, #[doc(hidden)] pub entries: Vec<SpatialEntry>,
    #[doc(hidden)] pub active_stack: Vec<(usize, u16)>, #[doc(hidden)] pub prev_scopes: Vec<PrevSpatialScope>,
    #[doc(hidden)] pub prev_node_sid: Vec<u16>, #[doc(hidden)] pub cur_node_sid: Vec<u16>,
    /// Prior-pass `spatial_id` for each entry in this pass (`u16::MAX` when unmatched).
    came_from: Vec<u16>,
    #[doc(hidden)] pub spilled_nodes: Vec<SpilledScope>, #[doc(hidden)] pub spilled_gen: u64,
    #[doc(hidden)] pub promoted_live_rects: Vec<PromotedLiveRect>,
    #[doc(hidden)] pub rigid: SpatialRigidState,
    #[doc(hidden)] pub live_rects: Vec<SpatialLiveRect>,
    #[doc(hidden)] pub live_children: Vec<SpatialLiveChild>,
    #[doc(hidden)] pub waiting_nodes: Vec<SpatialWaitingNode>,
    #[doc(hidden)] pub waiting_wake_at: Option<f64>,
    #[doc(hidden)] pub draw_chunks: Vec<DrawChunk>, #[doc(hidden)] pub prev_draw_chunks: Vec<PrevDrawChunk>,
    #[doc(hidden)] pub prev_draw_chunks_scratch: Vec<PrevDrawChunk>,
    #[doc(hidden)] pub draw_chunks_stamp: (u64, u64, u64, usize), #[doc(hidden)] pub prev_draw_chunks_stamp: (u64, u64, u64, usize), #[doc(hidden)] pub next_chunk_rev: u64,
    #[doc(hidden)] pub has_layer_effects_in_chunks: bool,
    #[doc(hidden)] pub frame_vp: [f32; 4], #[doc(hidden)] pub frame_enabled: bool, #[doc(hidden)] pub disabled: bool,
    #[doc(hidden)] pub prev_had_spatial: bool, #[doc(hidden)] pub live_resize_x: bool,
    #[doc(hidden)] pub needs_retry: bool, #[doc(hidden)] pub retry_count: u8, prev_live_layout_gen: u64,
    #[doc(hidden)] pub pretagged: (u16, Range<usize>),
    #[doc(hidden)] pub prev_nodes: Vec<SpatialNode>, #[doc(hidden)] pub scroll_bg_safe_mask: [u64; 4], clip_in_scroll_mask: [u64; 4], chained_fade_mask: [u64; 4],
    #[doc(hidden)] pub prev_vp_size: Option<(u32, u32)>, #[doc(hidden)] pub last_damage_gen: u64,
    #[doc(hidden)] pub damage_hints: Option<FrameDamageHints>,
    #[doc(hidden)] pub pure_scroll_stamp: Option<SpatialPureScrollStamp>,
    scratch: Vec<FlattenSlot>, fade_iso_rects: Vec<(u16, u32, [f32; 4])>, prev_fade_iso_rects: Vec<(u16, u32, [f32; 4])>, content_hash: u64, has_non_identity: bool, fade_iso_dropped: bool, pass_iso_dropped: bool, #[doc(hidden)] pub fade_iso_hit: bool,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub fast_scroll_hits: u64,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub full_builds: u64,
}

impl SpatialTree {
    #[inline(always)] #[doc(hidden)] pub fn nodes(&self) -> &[SpatialNode] { if SPATIAL_COMPILED && self.nodes.len() > 1 { &self.nodes } else { &[] } }
    /// Exact unsnapped cumulative offset (logical points, `-0.0` normalized) for logical `paint.drawn` reads.
    #[inline(always)] #[doc(hidden)] pub fn exact_offset_pt(&self, sid: u16) -> [f32; 2] { if !SPATIAL_COMPILED { return [0.0, 0.0]; } self.offsets_pt.get(usize::from(sid)).copied().unwrap_or([0.0, 0.0]) }
    #[inline(always)] #[doc(hidden)] pub fn is_empty(&self) -> bool { !SPATIAL_COMPILED || (self.nodes.is_empty() && self.offsets_pt.is_empty() && self.entries.is_empty() && self.active_stack.is_empty() && self.cur_node_sid.is_empty() && self.draw_chunks.is_empty() && self.live_rects.is_empty() && self.live_children.is_empty() && self.waiting_nodes.is_empty() && self.fade_iso_rects.is_empty() && self.rigid.is_empty()) }
    #[inline(always)] #[doc(hidden)] pub fn draw_chunks(&self) -> &[DrawChunk] { if SPATIAL_COMPILED && self.nodes.len() > 1 { &self.draw_chunks } else { &[] } }
    #[inline(always)] #[doc(hidden)] pub fn is_chunks_valid_for(&self, stamp: (u64, u64, u64, usize)) -> bool { SPATIAL_COMPILED && self.nodes.len() > 1 && !self.draw_chunks.is_empty() && self.draw_chunks_stamp == stamp }
    #[inline(always)] #[doc(hidden)] pub fn clear_draw_chunks(&mut self, clear_prev: bool) { if !SPATIAL_COMPILED { return; } self.draw_chunks.clear(); self.draw_chunks_stamp = (0, 0, 0, 0); self.has_layer_effects_in_chunks = false; self.scroll_bg_safe_mask = [0; 4]; self.damage_hints = None; if clear_prev { self.prev_draw_chunks.clear(); self.prev_draw_chunks_scratch.clear(); self.prev_draw_chunks_stamp = (0, 0, 0, 0); } }
    #[inline(always)] #[doc(hidden)] pub fn is_active(&self) -> bool { SPATIAL_COMPILED && self.nodes.len() > 1 }
    #[inline(always)] #[doc(hidden)] pub fn has_non_identity_nodes(&self) -> bool { SPATIAL_COMPILED && self.nodes.len() > 1 && self.has_non_identity }
    #[inline(always)] #[doc(hidden)] pub fn is_active_entries(&self) -> bool { SPATIAL_COMPILED && self.entries.len() > 1 }
    #[inline(always)] #[doc(hidden)] pub fn has_open(&self) -> bool { SPATIAL_COMPILED && !self.active_stack.is_empty() }
    #[inline(always)] #[doc(hidden)] pub fn cur_sid(&self) -> u16 { if !SPATIAL_COMPILED { return 0; } self.active_stack.last().map_or(0, |&(_, s)| s) }
    #[inline(always)] #[doc(hidden)] pub fn can_push(&self) -> bool { SPATIAL_COMPILED && self.entries.len() < MAX_SPATIAL_NODES }
    #[inline(always)] #[doc(hidden)] pub fn is_owner_of_top(&self, idx: usize) -> bool { SPATIAL_COMPILED && self.active_stack.last().is_some_and(|&(o, _)| o == idx) }
    #[inline(always)] #[doc(hidden)] pub fn current_is_sticky(&self) -> bool { let s = usize::from(self.cur_sid()); s != 0 && self.entries.get(s).is_some_and(|e| e.is_sticky()) }
    #[inline(always)] #[doc(hidden)] pub fn current_is_leaf(&self) -> bool { let s = usize::from(self.cur_sid()); s != 0 && self.entries.get(s).is_some_and(|e| e.is_leaf()) }
    #[inline(always)] #[doc(hidden)] pub fn current_is_rigid_translate(&self) -> bool { let s = usize::from(self.cur_sid()); s != 0 && self.entries.get(s).is_some_and(|e| e.is_rigid_translate()) }
    #[inline(always)] #[doc(hidden)] pub fn has_scroll_entry(&self) -> bool { self.entries.iter().skip(1).any(|e| e.is_scroll()) }
    #[inline(always)] #[doc(hidden)] pub fn has_rigid_entry(&self) -> bool { self.entries.iter().skip(1).any(|e| e.is_rigid_translate()) }
    #[inline(always)] #[doc(hidden)] pub fn has_scroll_or_rigid_entry(&self) -> bool { self.entries.iter().skip(1).any(|e| e.is_container()) }
    #[inline(always)] #[doc(hidden)] pub fn needs_promoted_scope_check(&self) -> bool { SPATIAL_COMPILED && self.frame_enabled && !self.needs_retry && (self.rigid.motion || self.rigid.offset_motion || !self.promoted_live_rects.is_empty() || !self.rigid.promoted.is_empty()) }
    #[inline] #[doc(hidden)] pub fn active_rigid_sid(&self) -> Option<u16> { if !SPATIAL_COMPILED || self.rigid.scopes.is_empty() || self.active_stack.is_empty() { return None; } self.active_stack.iter().rev().find_map(|&(_, s)| self.entries.get(usize::from(s)).is_some_and(|e| e.is_rigid_translate()).then_some(s)) }
    #[inline] #[doc(hidden)] pub fn rigid_has_axis_residual(&self, rsid: u16, axis: usize, scale: f32) -> bool { let Some(e) = self.entries.get(usize::from(rsid)) else { return false; }; let (dpx, dpt) = (f64::from(self.rigid.delta_px_of(rsid)[axis]), e.offset_pt[axis] * f64::from(scale)); !(dpx.is_finite() && dpt.is_finite() && (dpx - dpt).abs() <= 1e-4) }
    #[inline(always)] #[doc(hidden)] pub fn has_live_rect_entry(&self) -> bool { self.entries.iter().skip(1).any(|e| e.is_live_rect()) }
    #[inline(always)] #[doc(hidden)] pub fn live_rect_count(&self) -> usize { self.live_rects.len() }
    #[inline(always)] #[doc(hidden)] pub fn is_live_rect_promoted(&self, id: NodeId) -> bool { self.promoted_live_rects.iter().any(|p| p.id == id && p.ttl > 0) }
    #[inline] #[doc(hidden)] pub fn promote_live_rect(&mut self, id: NodeId) -> bool {
        if let Some(p) = self.promoted_live_rects.iter_mut().find(|p| p.id == id) { p.ttl = PROMOTE_INITIAL_TTL; return false; }
        if self.is_spilled(id) || self.promoted_live_rects.len() >= MAX_PROMOTED_LIVE_RECTS { return false; }
        self.promoted_live_rects.push(PromotedLiveRect { id, ttl: PROMOTE_INITIAL_TTL });
        true
    }
    #[inline] #[doc(hidden)] pub fn evict_live_rect(&mut self, id: NodeId) { self.promoted_live_rects.retain(|p| p.id != id); }
    #[inline(always)] #[doc(hidden)] pub fn cur_outline_glide(&self) -> bool { let s = usize::from(self.cur_sid()); s != 0 && self.entries.get(s).is_some_and(|e| e.outline_glide) }
    #[inline(always)] #[doc(hidden)] pub fn is_spilled(&self, id: NodeId) -> bool { self.spilled_nodes.iter().any(|s| s.id == id && s.ttl > 0) }
    #[inline(always)] #[doc(hidden)] pub fn content_hash(&self) -> u64 { if SPATIAL_COMPILED && self.nodes.len() > 1 { self.content_hash } else { 0 } }
    #[inline(always)] #[doc(hidden)] pub fn has_soft_fade(&self, sid: u16) -> bool { self.entries.get(usize::from(sid)).is_some_and(|e| e.has_soft_fade) }
    #[inline(always)] #[doc(hidden)] pub fn mark_clip_in_scroll(&mut self, sid: u16) { let s = usize::from(sid); if s < MAX_SPATIAL_NODES { self.clip_in_scroll_mask[s / 64] |= 1u64 << (s % 64); } }
    #[inline(always)] #[doc(hidden)] pub fn has_clip_in_scroll(&self, sid: u16) -> bool { let s = usize::from(sid); s < MAX_SPATIAL_NODES && ((self.clip_in_scroll_mask[s / 64] >> (s % 64)) & 1) != 0 }
    #[inline(always)] #[doc(hidden)] pub fn mark_chained_fade(&mut self, sid: u16) { let s = usize::from(sid); if s < MAX_SPATIAL_NODES { self.chained_fade_mask[s / 64] |= 1u64 << (s % 64); } }
    #[inline(always)] #[doc(hidden)] pub fn has_chained_fade(&self, sid: u16) -> bool { let s = usize::from(sid); s < MAX_SPATIAL_NODES && ((self.chained_fade_mask[s / 64] >> (s % 64)) & 1) != 0 }
    #[inline(always)] #[doc(hidden)] pub fn record_fade_iso_rect(&mut self, sid: u16, node_idx: u32, rect: [f32; 4]) { if self.fade_iso_rects.last().is_none_or(|&(s, idx, _)| s != sid || idx != node_idx) { self.fade_iso_rects.push((sid, node_idx, rect)); } }
    #[inline] #[doc(hidden)] pub fn has_dup_aa_frac_clip(&self, sid: u16) -> bool { fade::has_dup_aa_frac_clip(&self.nodes, usize::from(sid)) }
    #[inline] #[doc(hidden)] pub fn soft_fade_edge_mask(&self, sid: u16) -> u8 { fade::soft_fade_edge_mask(&self.entries, sid) }
    #[inline] #[doc(hidden)] pub fn can_chain_soft_fade(&self, parent_sid: u16, own_mask: u8, has_round: bool) -> bool { fade::can_chain_soft_fade(&self.entries, parent_sid, own_mask, has_round) }
    #[inline(always)] #[doc(hidden)] pub fn prev_sid_of(&self, o: usize) -> u16 { if !SPATIAL_COMPILED { return 0; } self.prev_node_sid.get(o).copied().unwrap_or(0) }
    #[inline(always)] #[doc(hidden)] pub fn cur_sid_of(&self, i: usize) -> u16 { if !SPATIAL_COMPILED { return 0; } self.cur_node_sid.get(i).copied().unwrap_or(0) }
    /// Whether spatial scope topology, flattened offsets/clips, or per-node `spatial_id`
    /// assignments changed relative to the prior paint pass.
    #[inline] #[doc(hidden)] pub fn geom_changed(&self) -> bool {
        if !SPATIAL_COMPILED { return false; } let cur = self.is_active_entries();
        if !cur && !self.prev_had_spatial { return false; }
        if cur != self.prev_had_spatial || self.entries.len() != self.prev_scopes.len() { return true; }
        let common = self.cur_node_sid.len().min(self.prev_node_sid.len());
        if self.cur_node_sid[..common] != self.prev_node_sid[..common]
            || self.cur_node_sid[common..].iter().any(|&s| s != 0)
            || self.prev_node_sid[common..].iter().any(|&s| s != 0)
        {
            return true;
        }
        for sid in 1..self.entries.len() {
            let (e, ps) = (self.entries[sid], self.prev_scopes[sid]);
            let Some(sn) = self.nodes.get(sid) else { return true; };
            if e.node_id != ps.node_id || e.kind != ps.kind || e.base_y_pt.to_bits() != ps.base_y_pt.to_bits() || sn.offset.map(f32::to_bits) != ps.offset.map(f32::to_bits) || self.exact_offset_pt(sid as u16).map(f32::to_bits) != ps.offset_pt.map(f32::to_bits) || sn.clip.map(f32::to_bits) != ps.clip.map(f32::to_bits) { return true; }
        }
        false
    }
    #[inline] #[doc(hidden)] pub fn leaf_owner_parent(&self, sid: u16, i: usize) -> Option<u16> {
        self.entries.get(usize::from(sid)).filter(|e| e.is_leaf() && e.node_idx == i).map(|e| e.parent)
    }
    /// Returns the enclosing parent scope for owners opened before `tag_spatial_node_instances`.
    #[inline] #[doc(hidden)] pub fn pre_open_owner_parent(&self, sid: u16, i: usize) -> Option<u16> {
        self.entries.get(usize::from(sid)).filter(|e| !e.is_scroll() && e.node_idx == i).map(|e| e.parent)
    }
    /// Returns `(node_offset, win_clip, fade, win_fade_origin)` when active scope `sid` owns or
    /// inherits a non-zero soft fade (walking through sticky/nested ancestors).
    #[inline] #[doc(hidden)] pub fn active_fade_window(&self, sid: u16) -> Option<([f32; 2], [f32; 4], [f32; 4], [f32; 4])> { fade::active_fade_window(&self.entries, &self.nodes, sid) }
    #[inline] #[doc(hidden)] pub fn scroll_scope_owned_by(&self, i: usize) -> u16 {
        self.entries.iter().enumerate().skip(1).find_map(|(sid, e)| (e.is_scroll() && e.node_idx == i).then_some(sid as u16)).unwrap_or(0)
    }

    #[inline] #[doc(hidden)] pub fn active_cull_vp(&self, default_vp: [f32; 4]) -> [f32; 4] {
        if !SPATIAL_COMPILED { return default_vp; } for &(_, s) in self.active_stack.iter().rev() {
            if let Some(e) = self.entries.get(usize::from(s)) && !e.is_live_rect() {
                return e.cull_local_rect;
            }
        }
        default_vp
    }
    /// Finite, bounded, non-empty `cull_local_rect` of the innermost non-`LiveRect` active scope.
    #[inline] #[doc(hidden)] pub fn active_cull_local_rect(&self) -> Option<[f32; 4]> {
        if self.needs_retry { return None; }
        let c = self.active_stack.iter().rev().find_map(|&(_, s)| self.entries.get(usize::from(s)).filter(|e| !e.is_live_rect()).map(|e| e.cull_local_rect))?;
        bounded_non_empty_cull(c).then_some(c)
    }

    #[inline] #[doc(hidden)] pub fn find_vp_parent_sid(&self, vp_idx: usize) -> Option<u16> {
        self.active_stack.iter().rev().find_map(|&(o, s)| (o == vp_idx).then(|| self.entries[usize::from(s)].parent))
    }

    /// Lazily records node `i`'s emitting `spatial_id` (`0 B` when no node uses a non-zero `sid`).
    #[inline(always)] #[doc(hidden)] pub fn record_node_sid(&mut self, i: usize, n_nodes: usize, sid: u16) {
        if sid != 0 || !self.cur_node_sid.is_empty() {
            if self.cur_node_sid.len() < n_nodes { self.cur_node_sid.resize(n_nodes, 0); }
            if let Some(slot) = self.cur_node_sid.get_mut(i) { *slot = sid; }
        }
    }

    /// Propagates prior-frame node `spatial_id`s across a `PaintKeep` subtree/sibling copy.
    #[inline(always)] #[doc(hidden)] pub fn copy_kept_node_sids(&mut self, i: usize, o: usize, len: usize) {
        if len == 0 || (!self.prev_had_spatial && self.cur_node_sid.is_empty()) { return; }
        let end = i + len;
        if self.cur_node_sid.len() < end { self.cur_node_sid.resize(end, 0); }
        let copy_len = len.min(self.prev_node_sid.len().saturating_sub(o));
        if copy_len > 0 { self.cur_node_sid[i..i + copy_len].copy_from_slice(&self.prev_node_sid[o..o + copy_len]); }
        if copy_len < len { self.cur_node_sid[i + copy_len..end].fill(0); }
        if !self.prev_fade_iso_rects.is_empty() { let s = self.cur_sid(); fade::copy_kept_iso_rects(&self.prev_fade_iso_rects, &mut self.fade_iso_rects, i, o, len, s); }
    }
    #[inline] #[doc(hidden)] pub fn copy_kept_node_sid_one(&mut self, i: usize, o: usize, slot_cap: usize) {
        if !self.prev_had_spatial && self.cur_node_sid.is_empty() { return; }
        if self.cur_node_sid.len() < slot_cap { self.cur_node_sid.resize(slot_cap, 0); }
        if let Some(slot) = self.cur_node_sid.get_mut(i) { *slot = self.prev_node_sid.get(o).copied().unwrap_or(0); }
        if !self.prev_fade_iso_rects.is_empty() { let s = self.cur_sid(); fade::copy_kept_iso_rects(&self.prev_fade_iso_rects, &mut self.fade_iso_rects, i, o, 1, s); }
    }

    /// Whether `PaintKeep` may reuse old node `o` at `node_idx` under the current spatial scope
    /// without stale `spatial_id` tags or missing children after a shifted local cull window.
    #[inline(always)] #[doc(hidden)] pub fn can_reuse_keep_node(&self, node_idx: usize, o: usize) -> bool {
        let cur_sid = self.cur_sid();
        if cur_sid == 0 && !self.prev_had_spatial { return true; }
        if self.needs_retry || self.is_owner_of_top(node_idx) || self.prev_sid_of(o) != cur_sid { return false; }
        if cur_sid == 0 { return true; }
        if self.pass_iso_dropped && self.has_chained_fade(cur_sid) { return false; }
        match (self.entries.get(usize::from(cur_sid)), self.prev_scopes.get(usize::from(cur_sid))) {
            (Some(e), Some(ps)) => ps.node_id == e.node_id && ps.parent == e.parent && ps.kind == e.kind && ps.outline_glide == e.outline_glide && ps.base_y_pt.to_bits() == e.base_y_pt.to_bits() && ps.cull_local_rect.map(f32::to_bits) == e.cull_local_rect.map(f32::to_bits),
            _ => false,
        }
    }
    /// Returns `(prev_cull, cur_cull)` when a matching `Scroll` scope changed only its bounded cull rect.
    #[cold] #[inline(never)] #[doc(hidden)] pub fn keep_cull_shifted_rects(&self, node_idx: usize, o: usize) -> Option<([f32; 4], [f32; 4])> {
        let cur_sid = self.cur_sid();
        if cur_sid == 0 || self.needs_retry || (self.pass_iso_dropped && self.has_chained_fade(cur_sid)) || self.is_owner_of_top(node_idx) || self.prev_sid_of(o) != cur_sid { return None; }
        let (e, ps) = (self.entries.get(usize::from(cur_sid))?, self.prev_scopes.get(usize::from(cur_sid))?);
        (e.is_scroll() && ps.node_id == e.node_id && ps.parent == e.parent && ps.kind == e.kind && ps.outline_glide == e.outline_glide && ps.base_y_pt.to_bits() == e.base_y_pt.to_bits() && ps.cull_local_rect.map(f32::to_bits) != e.cull_local_rect.map(f32::to_bits) && bounded_non_empty_cull(ps.cull_local_rect) && bounded_non_empty_cull(e.cull_local_rect)).then_some((ps.cull_local_rect, e.cull_local_rect))
    }
    /// Prior-pass `spatial_id` that `sid` matched, when recorded on this pass.
    #[inline(always)] #[doc(hidden)] pub fn came_from_of(&self, sid: u16) -> Option<u16> { if !SPATIAL_COMPILED { return None; } self.came_from.get(usize::from(sid)).copied().filter(|&p| p != u16::MAX) }
    /// Returns `(prev_sid, prev_cull, cur_cull)` when the active `Scroll` scope matches old node
    /// `o`'s scope under a different tree-order `spatial_id` (an earlier scope opened or closed).
    #[cold] #[inline(never)] #[doc(hidden)] pub fn renumbered_scope(&self, node_idx: usize, o: usize) -> Option<(u16, [f32; 4], [f32; 4])> {
        let cur_sid = self.cur_sid();
        if cur_sid == 0 || self.needs_retry || self.is_owner_of_top(node_idx) || !self.prev_fade_iso_rects.is_empty() || self.pass_iso_dropped || self.has_chained_fade(cur_sid) { return None; }
        let from = self.came_from_of(cur_sid)?;
        if from == 0 || from == cur_sid || self.prev_sid_of(o) != from { return None; }
        let (e, ps) = (self.entries.get(usize::from(cur_sid))?, self.prev_scopes.get(usize::from(from))?);
        let same_cull = ps.cull_local_rect.map(f32::to_bits) == e.cull_local_rect.map(f32::to_bits);
        (e.is_scroll() && (same_cull || (bounded_non_empty_cull(ps.cull_local_rect) && bounded_non_empty_cull(e.cull_local_rect)))).then_some((from, ps.cull_local_rect, e.cull_local_rect))
    }
    /// True when every recorded prior-pass node in dense range `o..o + len` belongs to `sid` or `0`.
    #[inline] #[doc(hidden)] pub fn prev_subtree_in_scope(&self, o: usize, len: usize, sid: u16) -> bool {
        let end = o.saturating_add(len).min(self.prev_node_sid.len());
        o >= end || self.prev_node_sid[o..end].iter().all(|&s| s == sid || s == 0)
    }
    /// Rewrites copied `cur_node_sid` slots in `i..i + len` from `from` to the active `cur_sid`.
    #[doc(hidden)] pub fn renumber_kept_sids(&mut self, i: usize, len: usize, from: u16) {
        let (cur_sid, end) = (self.cur_sid(), i.saturating_add(len).min(self.cur_node_sid.len()));
        if i < end { for s in &mut self.cur_node_sid[i..end] { if *s == from { *s = cur_sid; } } }
    }

    /// Enables horizontal cull padding for widening vertical-only scrollports during live-size motion.
    #[inline] #[doc(hidden)] pub fn sync_live_resize_x(&mut self, springs: bool, live_layout_gen: u64) {
        self.live_resize_x = springs || (self.prev_had_spatial && self.prev_live_layout_gen != live_layout_gen);
        self.prev_live_layout_gen = live_layout_gen;
    }

    /// Resets per-pass buffers at the start of a paint walk, keeping `spilled_nodes` and prior-frame scopes on retry.
    #[doc(hidden)] pub fn begin_pass(&mut self, retry: bool, vp: [f32; 4], nodes_gen: u64, allow: bool) {
        let prev_chunks_stamp = if !retry && self.entries.len() > 1 && self.nodes.len() > 1 && !self.has_layer_effects_in_chunks {
            self.draw_chunks_stamp
        } else {
            (0, 0, 0, 0)
        };
        if !retry {
            self.prev_scopes.clear();
            (self.retry_count, self.prev_had_spatial, self.pass_iso_dropped) = (0, self.entries.len() > 1, std::mem::take(&mut self.fade_iso_dropped));
            self.prev_nodes.clear();
            if self.prev_had_spatial {
                self.prev_nodes.extend_from_slice(&self.nodes);
                let (nodes, offsets_pt) = (&self.nodes, &self.offsets_pt);
                self.prev_scopes.extend(self.entries.iter().enumerate().map(|(sid, e)| {
                    let (offset, clip) = nodes.get(sid).map_or(([0.0; 2], NO_CLIP), |n| (n.offset, n.clip));
                    let offset_pt = offsets_pt.get(sid).copied().unwrap_or([0.0; 2]);
                    PrevSpatialScope {
                        node_id: e.node_id, parent: e.parent, kind: e.kind, outline_glide: e.outline_glide,
                        populated_local_rect: e.populated_local_rect, cull_local_rect: e.cull_local_rect, offset, offset_pt, base_y_pt: e.base_y_pt, clip,
                    }
                }));
                swap(&mut self.prev_node_sid, &mut self.cur_node_sid); swap(&mut self.prev_fade_iso_rects, &mut self.fade_iso_rects);
            } else { self.prev_node_sid.clear(); self.prev_fade_iso_rects.clear(); self.prev_draw_chunks.clear(); self.prev_draw_chunks_scratch.clear(); self.prev_vp_size = None; self.last_damage_gen = 0; }
            self.rigid.begin_frame_swap(self.prev_had_spatial, self.has_layer_effects_in_chunks);
            if allow {
                self.spilled_nodes.retain_mut(|s| { if s.ttl == 0 { return false; } s.ttl -= 1; true });
            }
            if self.spilled_gen != nodes_gen {
                self.spilled_gen = nodes_gen;
                self.promoted_live_rects.retain_mut(|p| {
                    if p.ttl == 0 { return false; }
                    p.ttl -= 1;
                    true
                });
            }
        }
        self.cur_node_sid.clear(); self.came_from.clear(); self.nodes.clear(); self.offsets_pt.clear(); self.entries.clear(); self.active_stack.clear(); self.scratch.clear();
        self.live_rects.clear(); self.live_children.clear(); self.waiting_nodes.clear(); self.waiting_wake_at = None; self.rigid.begin_pass_clear();
        self.clear_draw_chunks(false);
        self.prev_draw_chunks_stamp = prev_chunks_stamp;
        (self.frame_vp, self.frame_enabled, self.needs_retry, self.pure_scroll_stamp, self.content_hash, self.has_non_identity) = (vp, allow, false, None, 0, false);
        self.pretagged = (0, 0..0); self.clip_in_scroll_mask = [0; 4]; self.chained_fade_mask = [0; 4]; self.fade_iso_rects.clear(); self.fade_iso_hit = false;
    }

    /// Records scrollport `id` as spilled (doubling its cooldown on immediate re-spill after a
    /// re-probe). Returns `true` when `id` newly enters an active spill cooldown.
    #[inline] #[doc(hidden)] pub fn record_spilled(&mut self, id: NodeId) -> bool {
        let rigid_subtree = self.rigid.scopes.iter().any(|rs| rs.node_id == id);
        self.rigid.evict(id);
        if let Some(s) = self.spilled_nodes.iter_mut().find(|s| s.id == id) {
            if s.ttl > 0 { s.rigid_subtree |= rigid_subtree; return false; }
            s.backoff = s.backoff.saturating_mul(2).clamp(SPILL_INITIAL_TTL, SPILL_MAX_TTL);
            s.ttl = s.backoff; s.rigid_subtree = rigid_subtree; #[cfg(debug_assertions)] { s.warn.cause = None; }
            return true;
        }
        self.spilled_nodes.push(SpilledScope { id, ttl: SPILL_INITIAL_TTL, backoff: SPILL_INITIAL_TTL, rigid_subtree, #[cfg(debug_assertions)] warn: Default::default() });
        true
    }

    /// Spills only the active `RigidTranslate` scope (preserving enclosing `Scroll` scopes) and requests a retry.
    #[doc(hidden)] pub fn mark_active_rigid_spilled(&mut self) {
        let Some(pos) = self.active_stack.iter().position(|&(_, s)| self.entries.get(usize::from(s)).is_some_and(|e| e.is_rigid_translate())) else { return; };
        let mut added = false;
        for idx in pos..self.active_stack.len() {
            if let Some(id) = self.entries.get(usize::from(self.active_stack[idx].1)).filter(|e| e.is_rigid_translate()).map(|e| e.node_id) && self.record_spilled(id) { added = true; }
        }
        if added { self.needs_retry = true; }
        self.active_stack.truncate(pos);
        self.pretagged = (0, 0..0);
    }
    /// Records every currently open scrollport in `spilled_nodes` and requests a retry pass.
    #[doc(hidden)] pub fn mark_active_spilled(&mut self) {
        let mut added = false;
        for idx in 0..self.active_stack.len() {
            let sid = usize::from(self.active_stack[idx].1);
            let node_id = self.entries.get(sid).filter(|e| !e.is_sticky()).map(|e| e.node_id);
            if let Some(id) = node_id && self.record_spilled(id) {
                added = true;
            }
        }
        if added { self.needs_retry = true; }
        self.active_stack.clear();
        self.pretagged = (0, 0..0);
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.begin_pass(true, [0.0; 4], self.spilled_gen, false);
        self.prev_scopes.clear(); self.prev_nodes.clear(); self.prev_node_sid.clear(); self.prev_fade_iso_rects.clear(); self.prev_draw_chunks.clear(); self.prev_draw_chunks_scratch.clear();
        self.promoted_live_rects.clear(); self.rigid.clear();
        self.prev_had_spatial = false; self.live_resize_x = false; self.fade_iso_dropped = false; self.pass_iso_dropped = false; self.retry_count = 0; self.prev_vp_size = None; self.last_damage_gen = 0; self.damage_hints = None;
    }

    /// Appends `entry` (lazily seeding slot `0`), flattens it against its parent, and records its
    /// overscanned `populated_local_rect` / `cull_local_rect`.
    #[doc(hidden)] pub fn push_entry(&mut self, mut entry: SpatialEntry, scale: f32) -> Option<u16> {
        if self.entries.is_empty() {
            self.entries.push(SpatialEntry::IDENTITY);
            self.nodes.push(SpatialNode::IDENTITY);
            self.offsets_pt.push([0.0; 2]);
            self.scratch.push(FlattenSlot { vis_win: self.frame_vp, snap_int_y: true, ..FlattenSlot::default() });
        }
        let sid = self.entries.len();
        if sid >= MAX_SPATIAL_NODES { return None; }
        let p_idx = usize::from(entry.parent).min(sid - 1);
        let parent = self.entries[p_idx];
        entry.parent = p_idx as u16;
        entry.anc_scroll = [parent.anc_scroll[0] || entry.scroll_axes[0], parent.anc_scroll[1] || entry.scroll_axes[1]];
        if entry.is_leaf() {
            (entry.has_soft_fade, entry.has_potential_fade, entry.max_chain_depth) =
                (parent.has_soft_fade, parent.has_potential_fade, parent.max_chain_depth);
        } else if entry.is_rigid_translate() {
            let clips_fade = entry.local_clip_px != NO_CLIP && (parent.has_soft_fade || parent.has_potential_fade);
            (entry.has_soft_fade, entry.has_potential_fade) = (parent.has_soft_fade, parent.has_potential_fade);
            entry.max_chain_depth = if p_idx == 0 { 1 } else if clips_fade { parent.max_chain_depth.saturating_add(1) } else { parent.max_chain_depth };
            if entry.max_chain_depth > MAX_FADE_CHAIN_DEPTH { return None; }
        } else {
            let own_soft = has_nonzero_fade(entry.fade.0) || entry.has_edge_fade;
            entry.has_soft_fade = parent.has_soft_fade || own_soft;
            entry.has_potential_fade = own_soft || entry.round_clip.is_some();
            entry.max_chain_depth = if p_idx == 0 { 1 }
                else if parent.has_potential_fade || entry.round_clip.is_some() { parent.max_chain_depth.saturating_add(1) }
                else { parent.max_chain_depth };
            if entry.max_chain_depth > MAX_FADE_CHAIN_DEPTH { return None; }
        }
        self.entries.push(entry); self.nodes.push(SpatialNode::IDENTITY); self.offsets_pt.push([0.0; 2]); self.scratch.push(FlattenSlot::default());
        self.flatten_one(sid, scale);
        if p_idx != 0 && self.has_chained_fade(p_idx as u16) {
            if entry.is_rigid_translate() && fade::has_dup_aa_frac_clip(&self.nodes, sid) { self.entries.pop(); self.nodes.pop(); self.offsets_pt.pop(); self.scratch.pop(); return None; }
            self.mark_chained_fade(sid as u16);
        }
        if self.prev_had_spatial {
            if self.came_from.is_empty() { self.came_from.push(0); }
            let from = self.came_from.get(p_idx).copied().filter(|&p| p != u16::MAX).and_then(|p| {
                let same = |ps: &PrevSpatialScope| ps.node_id == entry.node_id && ps.parent == p && ps.kind == entry.kind && ps.outline_glide == entry.outline_glide && ps.base_y_pt.to_bits() == entry.base_y_pt.to_bits();
                if self.prev_scopes.get(sid).is_some_and(same) { Some(sid as u16) } else { self.prev_scopes.iter().skip(1).position(same).map(|n| (n + 1) as u16) }
            }).unwrap_or(u16::MAX);
            self.came_from.resize(sid, u16::MAX);
            self.came_from.push(from);
        }
        self.has_non_identity |= !self.nodes[sid].is_identity();
        (self.entries[sid].populated_local_rect, self.entries[sid].cull_local_rect) =
            populated::compute_rects(self, sid, scale);
        Some(sid as u16)
    }

    fn prepare_flatten(&mut self, len: usize, vp: [f32; 4]) {
        self.nodes.resize(len, SpatialNode::IDENTITY); self.offsets_pt.resize(len, [0.0; 2]); self.scratch.resize(len, FlattenSlot::default());
        self.nodes[0] = SpatialNode::IDENTITY; self.offsets_pt[0] = [0.0; 2]; self.scratch[0] = FlattenSlot { vis_win: vp, snap_int_y: true, ..FlattenSlot::default() };
    }

    /// Walks `entries` in pre-order (slot `0` = identity), updating flattened `SpatialNode`s.
    #[doc(hidden)] pub fn flatten(&mut self, scale: f32) -> &[SpatialNode] {
        let len = self.entries.len().min(MAX_SPATIAL_NODES);
        if len <= 1 { self.nodes.clear(); self.offsets_pt.clear(); self.content_hash = 0; self.has_non_identity = false; return &[]; }
        self.prepare_flatten(len, self.frame_vp);
        for sid in 1..len { self.flatten_one(sid, scale); }
        self.recompute_hash(len);
        &self.nodes[..len]
    }

    /// Flattens `entries` and returns `true` iff every visible local window stays inside its
    /// `populated_local_rect` and every sticky entry with `stuck_shadow` keeps its baked alpha
    /// (validating the pure-scroll fast path).
    #[doc(hidden)] pub fn flatten_within_populated(&mut self, scale: f32, vp: [f32; 4]) -> bool {
        let len = self.entries.len().min(MAX_SPATIAL_NODES);
        if len <= 1 { return false; }
        self.prepare_flatten(len, vp);
        let mut saved = [(SpatialNode::IDENTITY, [0.0f32; 2], [0.0f64; 2]); MAX_SPATIAL_NODES];
        for sid in 1..len {
            saved[sid] = (self.nodes[sid], self.offsets_pt[sid], self.entries[sid].offset_pt);
            self.flatten_one(sid, scale);
            let e = &self.entries[sid];
            let shadow_changed = e.has_stuck_shadow
                && sticky::shadow_alpha([e.offset_pt[0] as f32, (e.offset_pt[1] + e.base_y_pt) as f32]).to_bits()
                    != e.shadow_alpha_baked.to_bits();
            let vw = self.scratch[sid].vis_win;
            let outside = !e.is_live_rect() && vw[2] > vw[0] && vw[3] > vw[1] && {
                let (off, pop) = (self.nodes[sid].offset, e.populated_local_rect);
                vw[0] - off[0] < pop[0] || vw[1] - off[1] < pop[1]
                    || vw[2] - off[0] > pop[2] || vw[3] - off[1] > pop[3]
            };
            let sid_u16 = sid as u16;
            let clip_shifted = self.has_clip_in_scroll(sid_u16) && {
                let pi = usize::from(e.parent).min(sid - 1);
                let (pp, pc, cp, cc) = (saved[pi].0.offset, self.nodes[pi].offset, saved[sid].0.offset, self.nodes[sid].offset);
                (e.scroll_axes[0] && (cc[0] - pc[0]).to_bits() != (cp[0] - pp[0]).to_bits()) || (e.scroll_axes[1] && (cc[1] - pc[1]).to_bits() != (cp[1] - pp[1]).to_bits())
            };
            let fade_iso = fade::iso_rect_enters_fade(&self.entries, &self.nodes, &self.fade_iso_rects, sid_u16);
            let frac_aa = self.has_chained_fade(sid_u16) && fade::has_dup_aa_frac_clip(&self.nodes, sid);
            if shadow_changed || outside || clip_shifted || fade_iso || frac_aa {
                for k in 1..=sid { (self.nodes[k], self.offsets_pt[k], self.entries[k].offset_pt) = saved[k]; }
                if fade_iso { self.fade_iso_hit = true; }
                self.pure_scroll_stamp = None;
                return false;
            }
        }
        self.recompute_hash(len);
        true
    }

    fn flatten_one(&mut self, sid: usize, scale: f32) {
        let p_idx = usize::from(self.entries[sid].parent).min(sid - 1);
        let (p_node, p_slot) = (self.nodes[p_idx], self.scratch[p_idx]);
        if let Some(st) = self.entries[sid].sticky {
            self.entries[sid].offset_pt = eval_sticky(&st, self.entries[sid].base_y_pt, p_slot.off_pt, &self.scratch[..sid]);
        }
        let e = self.entries[sid];
        let w_pt = [p_slot.off_pt[0] + e.offset_pt[0], p_slot.off_pt[1] + e.offset_pt[1]];
        let mut w_phase = [p_slot.phase_px[0] + e.snap_phase_px[0], p_slot.phase_px[1] + e.snap_phase_px[1]];
        let s = f64::from(scale);
        // Pixel-locked nested scrollports rebase onto their parent's snapped pixel (`finish/cold.rs`).
        if e.is_scroll() && p_idx != 0 && e.snap_int[1] && e.pixel_locked_y && p_slot.snap_int_y {
            w_phase[1] += f64::from(p_node.offset[1]) - (p_slot.off_pt[1] * s + p_slot.phase_px[1]);
        }
        let offset = if e.is_live_rect() || e.is_rigid_translate() {
            let d = if e.is_rigid_translate() { self.rigid.delta_px_of(sid as u16) } else { self.live_rects.iter().find_map(|lr| (lr.sid == sid as u16).then_some(lr.delta_px)).unwrap_or([0.0; 2]) };
            [p_node.offset[0] + d[0] + 0.0, p_node.offset[1] + d[1] + 0.0]
        } else {
            [snap_offset_px(w_pt[0] * s + w_phase[0], e.rigid_corr_px[0], e.snap_int[0]), snap_offset_px(w_pt[1] * s + w_phase[1], e.rigid_corr_px[1], e.snap_int[1])]
        };
        let p_has_fade = p_node.fade != [0; 4];
        let p_chain = if p_has_fade { p_idx as u16 } else { p_slot.fade_parent };
        let (clip, fade, fp) = if e.is_leaf() {
            (p_node.clip, p_node.fade, p_slot.fade_parent)
        } else if e.is_rigid_translate() {
            let win_clip = intersect(p_node.clip, translate_clip(e.local_clip_px, p_node.offset));
            if p_idx != 0 && p_has_fade && e.local_clip_px != NO_CLIP { (win_clip, [0; 4], p_idx as u16) } else { (win_clip, p_node.fade, p_slot.fade_parent) }
        } else {
            let (win_origin, has_soft) = (translate_clip(e.fade.1, p_node.offset), has_nonzero_fade(e.fade.0));
            if let Some((mask_local, radii)) = e.round_clip {
                let win_mask = translate_clip(mask_local, p_node.offset);
                let mut packed = if has_soft { pack_fade(e.fade.0, win_origin, win_mask) } else { [0; 4] };
                packed[3] = pack_clip_radii(win_mask, radii);
                let fp = if p_idx != 0 && (p_has_fade || p_node.clip != NO_CLIP) { p_idx as u16 } else { p_chain };
                (win_mask, packed, fp)
            } else {
                let win_clip = intersect(p_node.clip, translate_clip(e.local_clip_px, p_node.offset));
                let packed = if has_soft { pack_fade(e.fade.0, win_origin, win_clip) } else { [0; 4] };
                (win_clip, packed, p_chain)
            }
        };
        let mut node = SpatialNode {
            offset, opacity: (p_node.opacity * e.opacity).clamp(0.0, 1.0),
            meta: (e.flags & SPATIAL_FLAG_EXEMPT_FADE) | (u32::from(fp) << 8), clip, fade,
        };
        node.meta = node.effective_meta(); self.nodes[sid] = node; self.offsets_pt[sid] = [w_pt[0] as f32 + 0.0, w_pt[1] as f32 + 0.0];
        let phase_px = if e.is_rigid_translate() { [f64::from(offset[0]) - w_pt[0] * s, f64::from(offset[1]) - w_pt[1] * s] } else { w_phase };
        let snap_int_y = if e.is_rigid_translate() { p_slot.snap_int_y } else { e.snap_int[1] };
        self.scratch[sid] = FlattenSlot { off_pt: w_pt, phase_px, vis_win: intersect(p_slot.vis_win, clip), fade_parent: fp, snap_int_y };
    }

    fn recompute_hash(&mut self, len: usize) {
        let mut h = rune_motion::Fx::default();
        h.write_usize(len);
        h.write(bytemuck::cast_slice(&self.nodes[1..len]));
        self.content_hash = h.finish().max(1);
        self.has_non_identity = self.nodes[1..len].iter().any(|n| !n.is_identity());
    }

    /// Heap bytes retained across all vectors in this tree (`0` when unused).
    #[inline] #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(size_of::<T>()) }
        vb(&self.nodes) + vb(&self.offsets_pt) + vb(&self.entries) + vb(&self.active_stack) + vb(&self.prev_scopes)
            + vb(&self.prev_node_sid) + vb(&self.cur_node_sid) + vb(&self.came_from) + vb(&self.spilled_nodes) + vb(&self.scratch)
            + vb(&self.draw_chunks) + vb(&self.prev_draw_chunks) + vb(&self.prev_draw_chunks_scratch) + vb(&self.prev_nodes)
            + vb(&self.promoted_live_rects) + vb(&self.live_rects) + vb(&self.live_children) + vb(&self.waiting_nodes) + vb(&self.fade_iso_rects) + vb(&self.prev_fade_iso_rects) + self.rigid.heap_bytes()
    }

    /// Trims transient scratch buffers on rest while keeping live `nodes` / `entries` intact.
    #[doc(hidden)] pub fn rest(&mut self, idle_rest: bool) {
        self.pretagged = (0, 0..0);
        if self.entries.is_empty() && self.nodes.is_empty() {
            if idle_rest || (self.spilled_nodes.is_empty() && self.promoted_live_rects.is_empty() && self.rigid.promoted.is_empty() && self.heap_bytes() != 0) { self.release_hidden(); }
            return;
        }
        (self.active_stack, self.scratch, self.came_from) = (Vec::new(), Vec::new(), Vec::new());
        if idle_rest {
            let had_iso = !self.fade_iso_rects.is_empty() || !self.prev_fade_iso_rects.is_empty();
            let had_side = had_iso || !self.live_rects.is_empty() || !self.waiting_nodes.is_empty() || self.has_live_rect_entry() || self.rigid.has_any_side() || self.has_rigid_entry();
            if had_iso { self.fade_iso_dropped = true; }
            (self.prev_scopes, self.prev_node_sid, self.prev_nodes) = (Vec::new(), Vec::new(), Vec::new());
            (self.live_rects, self.live_children, self.waiting_nodes) = (Vec::new(), Vec::new(), Vec::new()); (self.fade_iso_rects, self.prev_fade_iso_rects) = (Vec::new(), Vec::new());
            self.waiting_wake_at = None;
            if had_side { self.pure_scroll_stamp = None; }
            (self.prev_vp_size, self.last_damage_gen, self.damage_hints) = (None, 0, None);
            if self.spilled_nodes.is_empty() { self.spilled_nodes = Vec::new(); } else { self.spilled_nodes.shrink_to_fit(); }
            if self.promoted_live_rects.is_empty() { self.promoted_live_rects = Vec::new(); } else { self.promoted_live_rects.shrink_to_fit(); }
            self.rigid.rest(true);
            (self.prev_draw_chunks, self.prev_draw_chunks_scratch) = (Vec::new(), Vec::new()); self.prev_draw_chunks_stamp = (0, 0, 0, 0); self.draw_chunks.shrink_to_fit();
            self.nodes.shrink_to_fit(); self.offsets_pt.shrink_to_fit(); self.entries.shrink_to_fit(); self.cur_node_sid.shrink_to_fit();
        } else {
            shrink_live_vec(&mut self.nodes, 8, false); shrink_live_vec(&mut self.offsets_pt, 8, false); shrink_live_vec(&mut self.entries, 8, false);
            shrink_live_vec(&mut self.prev_scopes, 8, false); shrink_live_vec(&mut self.prev_node_sid, 64, false);
            shrink_live_vec(&mut self.cur_node_sid, 64, false);
            shrink_live_vec(&mut self.live_rects, 8, false); shrink_live_vec(&mut self.live_children, 8, false);
            shrink_live_vec(&mut self.waiting_nodes, 8, false); shrink_live_vec(&mut self.promoted_live_rects, 8, false); shrink_live_vec(&mut self.fade_iso_rects, 8, false); shrink_live_vec(&mut self.prev_fade_iso_rects, 8, false); self.rigid.rest(false);
            shrink_live_vec(&mut self.draw_chunks, 8, false); shrink_live_vec(&mut self.prev_draw_chunks, 8, false); shrink_live_vec(&mut self.prev_draw_chunks_scratch, 8, false); shrink_live_vec(&mut self.prev_nodes, 8, false);
        }
    }

    /// Drops every heap allocation when a hidden window releases its paint backing.
    #[doc(hidden)] pub fn release_hidden(&mut self) { *self = Self::default(); }
}

fn eval_sticky(st: &SpatialSticky, base_y: f64, p_off_pt: [f64; 2], slots: &[FlattenSlot]) -> [f64; 2] {
    let last = slots.len().saturating_sub(1);
    let dy = st.edge_y.map_or(0.0, |(edge, inset)| {
        let rel64 = p_off_pt[1] - slots[usize::from(st.vp_y_parent_sid).min(last)].off_pt[1];
        if base_y != 0.0 { return populated::eval_sticky_rebased_y(edge, inset, st, base_y, rel64); }
        let rel = rel64 as f32;
        let frame = [st.band_y[0], st.band_y[1], st.local_box[0] + rel, st.local_box[1] + rel, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];
        f64::from(sticky::shift(edge, inset, [st.local_rect[0] + rel, st.local_rect[1] + rel, 0.0, 0.0], frame))
    });
    let dx = st.edge_x.map_or(0.0, |(edge, inset)| {
        let rel = (p_off_pt[0] - slots[usize::from(st.vp_x_parent_sid).min(last)].off_pt[0]) as f32;
        let frame = [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, st.band_x[0], st.band_x[1], st.local_box[2] + rel, st.local_box[3] + rel];
        sticky::shift(edge, inset, [0.0, 0.0, st.local_rect[2] + rel, st.local_rect[3] + rel], frame)
    });
    [f64::from(dx), dy]
}

#[inline(always)] fn bounded_non_empty_cull(c: [f32; 4]) -> bool { c[2] > c[0] && c[3] > c[1] && c.iter().all(|v| v.is_finite() && v.abs() < OPEN_EDGE) }
/// True when `c` is non-empty, `r` is finite, and `r` lies strictly outside `c` by `> pad` px.
#[inline(always)] #[doc(hidden)] pub fn rect_disjoint_from_cull(r: [f32; 4], c: [f32; 4], pad: f32) -> bool { c[2] > c[0] && c[3] > c[1] && r.iter().all(|v| v.is_finite()) && (r[2] < c[0] - pad || r[0] > c[2] + pad || r[3] < c[1] - pad || r[1] > c[3] + pad) }
#[inline(always)] #[doc(hidden)] pub fn has_nonzero_fade(f: [f32; 4]) -> bool { (f[0].to_bits() | f[1].to_bits() | f[2].to_bits() | f[3].to_bits()) != 0 }
#[inline(always)] #[doc(hidden)] pub fn fade_edge_mask(f: [f32; 4]) -> u8 { u8::from(f[0].to_bits() != 0) | (u8::from(f[1].to_bits() != 0) << 1) | (u8::from(f[2].to_bits() != 0) << 2) | (u8::from(f[3].to_bits() != 0) << 3) }

#[inline(always)] fn snap_offset_px(raw_px: f64, rigid_corr: f32, snap_int: bool) -> f32 {
    let q = quantize_px_f64(raw_px);
    (if snap_int { round(q) } else { q + rigid_corr }) + 0.0
}

#[inline(always)] #[doc(hidden)] pub fn translate_clip(clip: [f32; 4], offset: [f32; 2]) -> [f32; 4] {
    if offset == [0.0, 0.0] { return clip; }
    let sh = |e: f32, d: f32, open: f32| if e.abs() >= OPEN_EDGE { open } else { e + d };
    [sh(clip[0], offset[0], NO_CLIP[0]), sh(clip[1], offset[1], NO_CLIP[1]), sh(clip[2], offset[0], NO_CLIP[2]), sh(clip[3], offset[1], NO_CLIP[3])]
}
