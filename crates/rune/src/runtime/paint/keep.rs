//! Paint: a subtree that would paint what it painted last time copies it instead.
//!
//! Each paint records, for every node, what its subtree emitted (its instances and their marks,
//! its hits, the atlas pages its glyphs sample, its glyph count) and what that depended on: the
//! node's commit epoch (a node built again from its element gets a new one; a node a region kept
//! keeps its own), the per-node rows paint reads (`row_dy`, `row_h`, `row_mask`), and the hash of
//! the state it inherited (`Inh`). The next paint copies a subtree whose nodes are the same ones,
//! in the same shape, none of whose scene values were presented again since, under the same
//! inherited state, in a window whose shared paint state (scale, viewport, blending, the glyph
//! atlas's key, focus) is the same. What paint would read elsewhere, or as time passes, keeps a
//! node from being copied (`static_ok`, `dynamic_ok`, and what the paint of it found).
//!
//! Debug builds paint a subtree they would copy and say on stderr where the copy would differ.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

static EPOCH: AtomicU32 = AtomicU32::new(1);

/// A new commit epoch for a node built from its element.
pub(in crate::runtime) fn next_epoch() -> u32 { EPOCH.fetch_add(1, Ordering::Relaxed) }
#[inline]
pub(super) fn current_epoch() -> u32 { EPOCH.load(Ordering::Relaxed) }

const NONE: u32 = u32::MAX;

/// `PaintRec::flags` bits.
const REC_FLAG_FITS: u8 = 1 << 0;
const REC_FLAG_OWN_HIT: u8 = 1 << 1;

/// `PaintRec::range_mask` bits for non-empty secondary `[u32; 2]` ranges stored contiguously in
/// `PaintKeep::rec_extras` (or `prev_rec_extras`) starting at `PaintRec::extra_base`.
pub(in crate::runtime::paint) const RANGE_HITS: u8 = 1 << 0;
pub(in crate::runtime::paint) const RANGE_WHEEL: u8 = 1 << 1;
pub(in crate::runtime::paint) const RANGE_OVERLAY: u8 = 1 << 2;
pub(in crate::runtime::paint) const RANGE_HELP: u8 = 1 << 3;
pub(in crate::runtime::paint) const RANGE_DROP: u8 = 1 << 4;
pub(in crate::runtime::paint) const RANGE_PAGES: u8 = 1 << 5;
pub(in crate::runtime::paint) const RANGE_IMAGES: u8 = 1 << 6;
pub(in crate::runtime::paint) const RANGE_HIT_ANY: u8 =
    RANGE_HITS | RANGE_WHEEL | RANGE_OVERLAY | RANGE_HELP | RANGE_DROP;

#[derive(Clone, Copy)]
pub(in crate::runtime) struct PaintRec {
    pub(in crate::runtime::paint) id: NodeId,
    own: u64,
    inh: u64,
    epoch: u32,
    /// Its index less its parent's (0 for a root).
    up: u32,
    /// One past its subtree's last node.
    end: u32,
    pub(in crate::runtime::paint) inst: [u32; 2],
    /// Total glyphs emitted inside this subtree.
    glyphs: u32,
    /// Start index in `PaintKeep::rec_extras` / `prev_rec_extras` (`NONE` when `range_mask == 0`).
    extra_base: u32,
    /// Bitmask of secondary ranges present at `extra_base` in ascending `RANGE_*` bit order.
    pub(in crate::runtime::paint) range_mask: u8,
    /// Bit 0: `fits` (`static_ok`), bit 1: `own_hit` (node itself emitted a hit entry).
    flags: u8,
    pub(in crate::runtime::paint) keep: bool,
    /// 0 = base stream, 1..=254 = rebased retained capture slot, 255 = open eligible capture.
    pub(in crate::runtime::paint) capture_slot: u8,
}
const _: () = assert!(std::mem::size_of::<PaintRec>() == 56);

/// Output buffer start indices `[inst, hits, wheel, overlay, help, drop, pages, images]`
/// captured before copying a kept subtree.
pub(super) type KeepBases = [usize; 8];

/// Output buffer start offsets pushed onto `PaintKeep::open_starts` in lockstep with `PaintKeep::open`.
#[derive(Clone, Copy, Default)]
struct OpenRanges {
    hits: u32,
    wheel: u32,
    overlay: u32,
    help: u32,
    drop: u32,
    pages: u32,
    images: u32,
    glyphs: u32,
}

impl Default for PaintRec {
    fn default() -> Self {
        PaintRec {
            id: NodeId(u64::MAX), own: 0, inh: 0, epoch: 0, up: 0, end: 0, inst: [0; 2],
            glyphs: 0, extra_base: NONE, range_mask: 0, flags: 0, keep: false, capture_slot: 0,
        }
    }
}

#[derive(Default)]
pub(in crate::runtime) struct PaintKeep {
    pub(in crate::runtime) cycles: cycle::CyclePaint,
    pub(in crate::runtime::paint) recs: Vec<PaintRec>,
    pub(in crate::runtime::paint) prev: Vec<PaintRec>,
    pub(in crate::runtime::paint) rec_extras: Vec<[u32; 2]>,
    pub(in crate::runtime::paint) prev_rec_extras: Vec<[u32; 2]>,
    shift: Vec<shift::ShiftRec>,
    prev_shift: Vec<shift::ShiftRec>,
    pub(in crate::runtime::paint) instances: Vec<Instance>,
    pub(in crate::runtime::paint) marks: Vec<u32>,
    /// Whether the swapped-in `marks` buffer may contain any non-zero entry (O(1) skip when false).
    pub(super) has_marks: bool,
    pub(in crate::runtime::paint) hits: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime::paint) wheel: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime::paint) overlay: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    pub(in crate::runtime::paint) drop: Vec<(NodeId, [f32; 4], usize)>,
    pub(in crate::runtime::paint) retained: super::retained::keep::RetainedKeepState,
    drawn: Vec<[f32; 4]>,
    pub(in crate::runtime::paint) drawn_scale: Vec<f32>,
    pub(in crate::runtime::paint) seen: super::state::BitVec,
    inh: Vec<Inh>,
    inh_cold: Vec<InhCold>,
    sticky_frame: Vec<[f32; 8]>,
    pages: Vec<(u16, u32)>,
    prev_pages: Vec<(u16, u32)>,
    pub(in crate::runtime) images: Vec<crate::pixels::Held>,
    prev_images: Vec<crate::pixels::Held>,
    pub(super) dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    pub(super) prev_dot_cycles: Vec<cycle::dot_cycle::KeptDotCycle>,
    /// Nodes presented again since the last paint.
    pub(in crate::runtime) moved: Vec<NodeId>,
    moved_at: Vec<bool>,
    /// The window's shared paint state at the last paint, when it could be kept from.
    key: Option<u64>,
    /// Focus state at the last recorded paint, used to dirty only affected nodes instead of
    /// invalidating `key` across the whole window.
    prev_focus: Option<String>,
    prev_focus_flags: (bool, bool, bool),
    prev_default_ring: Option<NodeId>,
    /// Live nodes whose link hover/press/focus state was active on the previous paint.
    prev_link_nodes: [Option<NodeId>; 2],
    /// This paint copies what it can, and records what it paints (Pass 0 when raised/lifted exist).
    pub(in crate::runtime::paint) on: bool,
    pub(in crate::runtime::paint) recording: bool,
    has_lifted: bool,
    pub(in crate::runtime::paint) in_lifted: bool,
    /// Frames stepped, and the one the last paint ran in: a second paint in a frame paints all.
    pub(in crate::runtime) frame: u64,
    painted: u64,
    /// `(atlas.clock, atlas.resets, text_epoch, outlines.generation)` at `keep_begin` to catch mid-frame evictions.
    atlas_stamp: (u64, u64, u64, u64),
    /// Whether this frame recorded or copied any translation-only Windfoil outline glyphs.
    pub(super) has_outlines: bool,
    /// Whether the previous frame kept Windfoil outline glyphs (pins `OutlineStore` across frames).
    pub(in crate::runtime::paint) prev_has_outlines: bool,
    /// `atlas.missed()` at `keep_open` so a capacity-missed (`Unplaced`) glyph never keeps.
    node_missed: u64,
    /// This paint's nodes: last paint's index of each, one past each subtree, whether each
    /// subtree is as it was.
    pub(in crate::runtime::paint) old: Vec<u32>,
    end: Vec<u32>,
    clean: Vec<bool>,
    fits: Vec<bool>,
    pub(super) fits_stamp: Option<(u64, u32, usize)>,
    pub(super) base_cache: Option<(scan::InhBaseKey, u64)>,
    /// Nodes a selection or text mark covers this paint.
    ranged: Vec<bool>,
    /// What `keep_begin` found for each node while copying is on: its own key and whether it
    /// may be copied, so `keep_open` doesn't ask again.
    own_at: Vec<u64>,
    keep_at: Vec<bool>,
    /// Raised/lifted subtrees and their ancestors excluded from Pass-0 keep and recording.
    lifted_excl: Vec<bool>,
    /// One past the highest node recorded this paint: the records a layer's backpatch can touch.
    pub(in crate::runtime::paint) hi: usize,
    open: Vec<usize>,
    open_starts: Vec<OpenRanges>,
    /// Last paint's index of each node by id, built when this paint's order leaves last paint's.
    pub(in crate::runtime::paint) by_id: HashMap<NodeId, u32>,
    cur_max_id: u64,
    prev_max_id: u64,
    /// Viewport bounds in device pixels for this paint pass.
    vp: [f32; 4],
    /// Debug builds: the last paint's index of a subtree painted to check its copy.
    #[cfg(debug_assertions)] verify: Vec<u32>,
    #[cfg(debug_assertions)] verify_shift: Vec<Option<shift::ShiftPlan>>,
    #[cfg(debug_assertions)] verify_span: (usize, usize),
    /// Debug/tests: execute actual keep copies instead of the verify pass (`Runtime::set_paint_keep_copies`).
    #[cfg(any(test, debug_assertions))]
    pub(in crate::runtime) force_copy: bool,
    /// Tests: nodes copied (or verified as copyable) in the last paint.
    #[cfg(test)]
    pub(in crate::runtime) last_kept: usize,
    /// Tests: suppress strict-mode panic in `record_mismatch` when intentionally probing a mismatch.
    #[cfg(test)]
    pub(in crate::runtime) allow_check_mismatch: bool,
    /// Tests: records moved down after a folded scope, over the runtime's life.
    #[cfg(test)]
    unmarked: usize,
    /// Nodes copied this paint, and why the others weren't as they were (`RUNE_PAINT_KEEP_LOG`).
    kept: usize,
    /// Per-frame paint-keep reuse counts (reset each frame step, populated on `keep_end`).
    pub(in crate::runtime) frame_hits: u32,
    pub(in crate::runtime) frame_misses: u32,
    why: [usize; 6],
    /// The next paint paints everything (the raster check's fresh paint).
    pub(in crate::runtime) off_once: bool,
    /// Debug builds: count of unshifted `keep_check` mismatches observed.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) check_mismatches: usize,
    /// Debug builds: count of scroll-shifted `check_shifted` mismatches observed.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) verify_mismatches: usize,
    /// Debug builds: panic on any self-check mismatch for this runtime (`Runtime::set_paint_keep_strict`).
    #[cfg(debug_assertions)]
    pub(in crate::runtime) strict_check: bool,
}

#[cfg(debug_assertions)]
fn should_panic_on_mismatch(strict_check: bool, is_test: bool, env: Option<&str>) -> bool {
    strict_check || env == Some("1") || (is_test && env != Some("0"))
}

/// Previous paint frame's swapped hit and geometry slices kept by [`PaintKeep`].
pub(super) struct PrevHitGeom<'a> {
    pub(super) hits: &'a [(NodeId, [f32; 4])],
    #[cfg(any(target_os = "windows", test))]
    pub(super) help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    pub(super) drawn: &'a [[f32; 4]],
    pub(super) drawn_scale: &'a [f32],
    pub(super) inh: &'a [Inh],
}

impl PrevHitGeom<'_> {
    #[inline(always)]
    pub(super) fn drawn_scale_at(&self, i: usize) -> f32 {
        self.drawn_scale.get(i).copied().unwrap_or(1.0)
    }
}

impl PaintKeep {
    /// Read-only view of the previous paint frame's swapped hit/help/drawn/inherited buffers.
    #[inline]
    pub(super) fn prev_hit_geom(&self) -> PrevHitGeom<'_> {
        PrevHitGeom {
            hits: &self.hits,
            #[cfg(any(target_os = "windows", test))]
            help: &self.help,
            drawn: &self.drawn,
            drawn_scale: &self.drawn_scale,
            inh: &self.inh,
        }
    }

    /// Debug builds: records a self-check mismatch, writes the diagnostic to stderr, and panics
    /// when strict mode is active. Cold path: healthy debug frames never call this, and release
    /// builds compile it out.
    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    pub(super) fn record_mismatch(&mut self, shifted: bool, path: &str, differ: &[&str]) {
        if shifted {
            self.verify_mismatches += 1;
        } else {
            self.check_mismatches += 1;
        }
        let kind = if shifted { " (scroll)" } else { "" };
        let joined = differ.join(", ");
        eprintln!(
            "rune: paint keep{kind}: {path} would have copied what differs: {joined} (set RUNE_PAINT_KEEP_STRICT=1 to panic)"
        );
        #[cfg(test)]
        let allowed = self.allow_check_mismatch;
        #[cfg(not(test))]
        let allowed = false;
        if !allowed {
            static STRICT_ENV: std::sync::OnceLock<Option<Box<str>>> = std::sync::OnceLock::new();
            let env = STRICT_ENV.get_or_init(|| rune_core::env::var("RUNE_PAINT_KEEP_STRICT").map(String::into_boxed_str)).as_deref();
            if should_panic_on_mismatch(self.strict_check, cfg!(test), env) {
                panic!("rune: paint keep{kind}: {path} would have copied what differs: {joined} (set RUNE_PAINT_KEEP_STRICT=1 to panic)");
            }
        }
    }
}

fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| rune_core::env::var_os("RUNE_PAINT_KEEP").is_some_and(|v| v == "0"))
}

fn log_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| match rune_core::env::var_os("RUNE_PAINT_KEEP_LOG") {
        None => 0,
        Some(v) if v == "0" => 0,
        Some(v) if v == "2" => 2,
        Some(_) => 1,
    })
}

#[inline]
fn logging() -> bool { log_level() != 0 }

#[inline(always)]
fn bits(h: &mut rune_motion::Fx, v: &[f32]) {
    // Two values a word: half the hasher's rounds.
    let (pairs, rem) = v.as_chunks::<2>();
    for p in pairs {
        h.write_u64(u64::from(p[0].to_bits()) | u64::from(p[1].to_bits()) << 32);
    }
    if let [x] = rem {
        h.write_u32(x.to_bits());
    }
}

#[cfg(debug_assertions)]
pub(super) use inh::inh_key;
pub(super) use inh::inh_keys;
pub(super) use scan::inh_keys_for;
pub(super) use shift::inh_key_from_base;

impl RuntimeCore {
    /// Before a paint clears them: last paint's output and side tables become the record copies
    /// come from.
    pub(in crate::runtime) fn keep_swap(&mut self) {
        let had_markers = self.paint.has_compositor_markers;
        let k = &mut self.paint.keep;
        k.has_marks = had_markers;
        k.prev_has_outlines = k.has_outlines;
        k.has_outlines = false;
        k.cycles.begin(self.commit.commits);
        std::mem::swap(&mut self.instances, &mut k.instances);
        // Reserve the live frame length rather than copying stale peak capacity across both
        // swap buffers (which would immediately undo rest-time shrinking).
        self.instances.clear();
        self.instances.reserve(k.instances.len());
        use std::mem::swap;
        if self.track_marks {
            swap(&mut self.marks, &mut k.marks);
            self.marks.clear();
            self.marks.reserve(k.marks.len());
        } else {
            if self.marks.capacity() > 0 { self.marks = Vec::new(); }
            if k.marks.capacity() > 0 { k.marks = Vec::new(); }
        }
        swap(&mut self.paint.drawn, &mut k.drawn);
        swap(&mut self.paint.drawn_scale, &mut k.drawn_scale);
        swap(&mut self.paint.seen, &mut k.seen);
        swap(&mut self.paint.inh_scratch, &mut k.inh);
        swap(&mut self.scroll.sticky_frame, &mut k.sticky_frame);
        swap(&mut k.recs, &mut k.prev);
        swap(&mut k.shift, &mut k.prev_shift);
        // Reserve only the previous frame's live length across twin buffers (never stale peak
        // capacity, which would undo rest/trim shrinking across ping-pong swaps).
        swap_twin(&mut k.rec_extras, &mut k.prev_rec_extras, true);
        swap_twin(&mut self.hit.hits, &mut k.hits, false);
        swap_twin(&mut self.hit.wheel_hits, &mut k.wheel, false);
        swap_twin(&mut self.hit.overlay_hits, &mut k.overlay, false);
        swap_twin(&mut self.hit.help_hits, &mut k.help, false);
        swap_twin(&mut self.hit.drop_hits, &mut k.drop, false);
        swap_twin(&mut self.paint.inh_cold, &mut k.inh_cold, true);
        swap_twin(&mut k.pages, &mut k.prev_pages, true);
        swap_twin(&mut k.images, &mut k.prev_images, true);
        swap_twin(&mut k.dot_cycles, &mut k.prev_dot_cycles, true);
        k.recs.clear(); k.recs.resize(self.tree.nodes.len(), PaintRec::default());
        k.shift.clear(); k.shift.resize(self.tree.nodes.len(), shift::ShiftRec::default());
        k.open.clear();
        k.open_starts.clear();
        k.has_lifted = false;
        k.in_lifted = false;
        k.retained.swap();
        k.prev_max_id = k.cur_max_id;
        k.cur_max_id = 0;
        k.hi = 0;
        k.kept = 0;
        k.base_cache = None;
    }

    /// Resets current-frame `PaintKeep` recording buffers before a same-frame fresh fallback retry
    /// without swapping away the previous frame's kept buffers.
    pub(in crate::runtime) fn keep_reset_retry(&mut self) {
        let k = &mut self.paint.keep;
        k.has_outlines = false;
        k.cycles.begin(self.commit.commits);
        k.recs.clear();
        k.recs.resize(self.tree.nodes.len(), PaintRec::default());
        k.shift.clear();
        k.shift.resize(self.tree.nodes.len(), shift::ShiftRec::default());
        k.rec_extras.clear();
        k.pages.clear();
        k.images.clear();
        k.dot_cycles.clear();
        k.open.clear();
        k.open_starts.clear();
        k.has_lifted = false;
        k.in_lifted = false;
        k.retained.clear_cur();
        k.cur_max_id = 0;
        k.hi = 0;
        k.kept = 0;
        k.base_cache = None;
        k.off_once = true;
    }

    /// Whether this paint copies what it can, from the window's shared state, and if so which
    /// of its subtrees are as last paint left them.
    pub(in crate::runtime) fn keep_begin(&mut self, tree_order: bool, vp: [f32; 4], default_ring: Option<usize>, sel: &[(usize, usize, usize)], marks: &[(usize, usize, usize)]) {
        let second = self.paint.keep.painted == self.paint.keep.frame;
        self.paint.keep.painted = self.paint.keep.frame;
        // Flying flights still paint out of order dynamically; `.raise()` and lifted anchors are
        // excluded per-node (lifted subtrees + ancestors) so Pass-0 sibling subtrees keep cleanly.
        let flying = !self.motion.flying.is_empty();
        let has_lifted = !flying && (self.tree.has_raise || self.paint.has_lifted_anchors());
        let shareable = !flying && self.motion.flights().is_empty() && self.paint.paint_rank.is_none()
            && !self.commit.defaults.force_focus_rings && !disabled() && !self.paint.is_snapshot();
        let cur_focus = self.kbd.focus.path();
        let cur_focus_flags = (self.kbd.focus.keyboard(), self.kbd.focus.shown(), self.kbd.focus.entered_by_keys());
        let cur_default_ring = default_ring.map(|i| self.tree.nodes[i].id);
        let cur_links = self.active_link_nodes();
        let key = shareable.then(|| {
            let mut h = rune_motion::Fx::default();
            bits(&mut h, &[self.env.scale]);
            bits(&mut h, &vp);
            (self.paint.srgb_blend, self.paint.native_dot_cycles, self.time_scale > 0.0, self.track_marks, self.reduced_motion, self.host.system_reduced_transparency, self.env.system_dark, self.text.emit_key(), self.tree.has_sticky, tree_order).hash(&mut h);
            let ring = self.default_focus_ring();
            bits(&mut h, &[ring.width, ring.offset, ring.color.r, ring.color.g, ring.color.b, ring.color.a]);
            h.finish()
        });
        if logging() && !shareable {
            eprintln!("rune: paint keep off: text flights {}, flying {}, rank {}", self.motion.flights().len(), self.motion.flying.len(), self.paint.paint_rank.is_some());
        }
        let is_snap = self.paint.is_snapshot();
        let atlas_stamp = self.keep_atlas_stamp();
        let k = &mut self.paint.keep;
        (k.recording, k.has_lifted, k.in_lifted, k.atlas_stamp) = (!flying && !is_snap, has_lifted, false, atlas_stamp);
        let prev_hits_ok = k.prev.first().is_some_and(|r| {
            r.capture_slot != super::retained::keep::BASE_CAPTURE_SLOT || {
                let ex = &k.prev_rec_extras;
                r.hits(ex)[1] as usize <= k.hits.len()
                    && r.wheel(ex)[1] as usize <= k.wheel.len()
                    && r.overlay(ex)[1] as usize <= k.overlay.len()
                    && r.help(ex)[1] as usize <= k.help.len()
                    && r.drop_hits(ex)[1] as usize <= k.drop.len()
            }
        });
        k.on = key.is_some() && key == k.key && !second && !std::mem::take(&mut k.off_once) && prev_hits_ok;
        (k.key, k.vp) = (key, vp);
        let n = self.tree.nodes.len();
        #[cfg(debug_assertions)] {
            k.verify.clear(); k.verify_shift.clear(); k.verify_span = (0, 0);
            if !k.force_copy { k.verify.resize(n, NONE); k.verify_shift.resize(n, None); }
        }
        if !k.recording {
            scan::sync_focus_stamp(k, cur_focus, cur_focus_flags, cur_default_ring);
            k.prev_link_nodes = cur_links;
            return;
        }
        let has_ranged = !sel.is_empty() || !marks.is_empty();
        k.ranged.clear();
        if has_ranged {
            k.ranged.resize(n, false);
            for r in sel.iter().chain(marks) {
                if let Some(at) = k.ranged.get_mut(r.0) { *at = true; }
            }
        }
        if has_lifted { scan::prepare_lifted(self, tree_order); }
        // Last paint's index of each node: cursor advance + 1-step lookahead + suffix-only by_id.
        let k = &mut self.paint.keep;
        k.cur_max_id = scan::match_prev_ids(&self.tree.nodes, &k.prev, k.prev_max_id, &mut k.old, &mut k.by_id);
        scan::fill_fits(self);
        let k = &mut self.paint.keep;
        if !k.on {
            scan::sync_focus_stamp(k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
            k.prev_link_nodes = cur_links;
            return;
        }
        k.moved_at.clear(); k.moved_at.resize(n, false);
        for id in &k.moved {
            if let Some(&i) = self.tree.node_index.get(id) && i < n { k.moved_at[i] = true; }
        }
        scan::mark_focus_dirty(&self.tree, k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
        scan::mark_links_dirty(&self.tree, k, cur_links);
        // One past each subtree, and whether each node is as it was.
        k.end.clear(); k.end.resize(n, n as u32);
        k.clean.clear(); k.clean.resize(n, false);
        k.open.clear(); k.own_at.clear(); k.keep_at.clear();
        let scan_ctx = scan::ScanCtx::new(self, has_ranged);
        for i in 0..n {
            let parent = self.tree.nodes[i].parent();
            let (own, fit) = scan::own_and_dynamic(self, &scan_ctx, i);
            let k = &mut self.paint.keep;
            k.own_at.push(own);
            k.keep_at.push(fit);
            while let Some(&r) = k.open.last() && parent.is_none_or(|p| r > p) {
                k.end[r] = i as u32;
                k.open.pop();
            }
            k.open.push(i);
            let o = k.old[i];
            if logging() {
                let why = if !fit { 0 } else if o == NONE { 1 } else if k.moved_at[i] { 2 } else if k.prev[o as usize].epoch != self.tree.nodes[i].epoch { 3 } else if k.prev[o as usize].own != own { 4 } else { 5 };
                k.why[why] += 1;
                if (why == 2 || why == 3) && log_level() == 2 {
                    eprintln!("rune: paint keep:   {} {}", if why == 2 { "moved" } else { "rebuilt" }, self.tree.nodes[i].path);
                }
            }
            k.clean[i] = fit && o != NONE && !k.moved_at[i] && {
                let r = &k.prev[o as usize];
                let up = parent.map_or(0, |p| (i - p) as u32);
                r.epoch == self.tree.nodes[i].epoch && r.own == own
                    && parent.map_or(r.up == 0, |p| {
                        let po = k.old[p];
                        po != NONE
                            && r.up > 0
                            && o >= r.up
                            && o - r.up == po
                            && (r.up == up || self.tree.nodes[p].looping.is_none())
                    })
            };
        }
        let k = &mut self.paint.keep;
        k.open.clear();
        for i in (0..n).rev() {
            let o = k.old[i];
            if k.clean[i] && k.prev[o as usize].end - o != k.end[i] - i as u32 {
                k.clean[i] = false;
            }
            if let Some(p) = self.tree.nodes[i].parent() {
                let up = (i - p) as u32;
                let same_slot = o != NONE
                    && k.prev[o as usize].up == up
                    && k.old[p] != NONE
                    && o >= up
                    && o - up == k.old[p];
                if !k.clean[i] || !same_slot {
                    k.clean[p] = false;
                }
            }
        }
    }

    #[inline]
    fn keep_atlas_stamp(&self) -> (u64, u64, u64, u64) {
        (self.text.atlas.clock(), self.text.atlas.resets(), self.text.text_epoch(), self.text.atlas.outlines.generation())
    }
    #[inline]
    fn is_lifted_root(&self, i: usize) -> bool { self.tree.nodes[i].vis_flags.raise() || self.paint.is_lifted_anchor(i) }

    /// Opens node `i`'s record, before it paints anything.
    pub(in crate::runtime) fn keep_open(&mut self, i: usize, glyphs: usize) {
        self.paint.slide_node_opens(i, self.instances.len(), self.env.scale);
        if !self.paint.keep.recording { return; }
        if self.paint.keep.has_lifted && !self.paint.keep.in_lifted && self.is_lifted_root(i) {
            debug_assert!(self.paint.keep.open.is_empty(), "keep_close(None) closed Pass 0 before Pass 1");
            self.paint.keep.in_lifted = true;
        }
        if self.paint.keep.in_lifted {
            let k = &mut self.paint.keep;
            k.recs[i].id = self.tree.nodes[i].id;
            k.recs[i].epoch = self.tree.nodes[i].epoch;
            k.recs[i].set_fits(k.fits[i]);
            return;
        }
        self.paint.keep.node_missed = self.text.atlas.missed();
        let (own, keep) = scan::own_and_keep(self, i);
        let (keep, capture_slot) = self.retained_keep_open_state(i, keep);
        let starts = OpenRanges {
            hits: self.hit.hits.len() as u32,
            wheel: self.hit.wheel_hits.len() as u32,
            overlay: self.hit.overlay_hits.len() as u32,
            help: self.hit.help_hits.len() as u32,
            drop: self.hit.drop_hits.len() as u32,
            pages: self.paint.keep.pages.len() as u32,
            images: self.paint.keep.images.len() as u32,
            glyphs: glyphs as u32,
        };
        let rec = PaintRec {
            id: self.tree.nodes[i].id,
            own,
            inh: 0,
            epoch: self.tree.nodes[i].epoch,
            up: self.tree.nodes[i].parent().map_or(0, |p| (i - p) as u32),
            end: 0,
            inst: [self.instances.len() as u32; 2],
            glyphs: 0,
            extra_base: NONE,
            range_mask: 0,
            flags: if self.paint.keep.fits[i] { REC_FLAG_FITS } else { 0 },
            keep,
            capture_slot,
        };
        let k = &mut self.paint.keep;
        k.recs[i] = rec;
        k.open.push(i);
        k.open_starts.push(starts);
        k.hi = k.hi.max(i + 1);
    }
}

mod close;
mod copy;
#[path = "cycle.rs"]
pub(super) mod cycle;
#[path = "keep_scan.rs"]
mod scan;
#[path = "reclip.rs"]
mod reclip;
#[path = "shift.rs"]
mod shift;
#[path = "slide.rs"]
mod slide;
pub(in crate::runtime::paint) use reclip::{rest_paint_state, shrink_tight_clear, shrink_tight_vec};
pub(in crate::runtime::paint) use scan::NodeImage;
pub(in crate::runtime) use shift::ShiftNode;

/// Swaps `now` and `was`, optionally clears `now`, and reserves only for `was`'s live length
/// (never copying stale peak `was.capacity()`, which would undo rest/trim shrinking across twins).
fn swap_twin<T>(now: &mut Vec<T>, was: &mut Vec<T>, clear: bool) {
    std::mem::swap(now, was);
    if clear { now.clear(); }
    let need = was.len();
    if now.capacity() < need {
        now.reserve(need.saturating_sub(now.len()));
    }
}

#[cfg(test)]
#[path = "keep_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "keep_modal_tests.rs"]
mod modal_tests;
#[cfg(test)]
#[path = "keep_pixels_tests.rs"]
mod pixels_tests;
#[cfg(test)]
#[path = "keep_rebuilt_tests.rs"]
mod rebuilt_tests;
#[cfg(test)]
#[path = "keep_raise_tests.rs"]
mod raise_tests;
#[cfg(test)]
#[path = "keep_trim_tests.rs"]
mod trim_tests;
#[cfg(test)]
#[path = "keep_atlas_tests.rs"]
mod atlas_tests;
#[cfg(test)]
#[path = "keep_scaled_tests.rs"]
mod scaled_tests;
