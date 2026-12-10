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
pub(in crate::runtime) fn next_epoch() -> u32 {
    EPOCH.fetch_add(1, Ordering::Relaxed)
}

#[inline]
pub(super) fn current_epoch() -> u32 {
    EPOCH.load(Ordering::Relaxed)
}

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
pub(in crate::runtime) struct PaintRec {
    pub(in crate::runtime::paint) id: NodeId,
    epoch: u32,
    /// Its index less its parent's (0 for a root).
    up: u32,
    own: u64,
    inh: u64,
    /// One past its subtree's last node.
    end: u32,
    pub(in crate::runtime::paint) inst: [u32; 2],
    pub(in crate::runtime::paint) hits: [u32; 2],
    /// Its range of `Runtime::wheel_hits`, kept with the hits so a reused subtree's wheel entries come back too.
    pub(in crate::runtime::paint) wheel: [u32; 2],
    pub(in crate::runtime::paint) overlay: [u32; 2],
    pub(in crate::runtime::paint) help: [u32; 2],
    pub(in crate::runtime::paint) drop: [u32; 2],
    pages: [u32; 2],
    images: [u32; 2],
    glyphs: [u32; 2],
    /// What its own fields say (`static_ok`), kept while its epoch is.
    fits: bool,
    pub(in crate::runtime::paint) keep: bool,
    /// 0 = base stream, 1..=254 = rebased retained capture slot, 255 = open eligible capture.
    pub(in crate::runtime::paint) capture_slot: u8,
}
const _: () = assert!(std::mem::size_of::<PaintRec>() == 112);

/// Output buffer start indices `[inst, hits, wheel, overlay, help, drop, pages, images, glyphs]`
/// captured before copying a kept subtree.
pub(super) type KeepBases = [usize; 9];

impl PaintRec {
    #[inline(always)]
    pub(super) fn rebase(self, root: PaintRec, b: KeepBases, o: usize, i: usize, up: u32, inh: u64) -> Self {
        let sh = |a: [u32; 2], from: u32, to: usize| a.map(|v| v - from + to as u32);
        PaintRec {
            up, inh, end: self.end - o as u32 + i as u32,
            inst: sh(self.inst, root.inst[0], b[0]), hits: sh(self.hits, root.hits[0], b[1]),
            wheel: sh(self.wheel, root.wheel[0], b[2]), overlay: sh(self.overlay, root.overlay[0], b[3]),
            help: sh(self.help, root.help[0], b[4]), drop: sh(self.drop, root.drop[0], b[5]),
            pages: sh(self.pages, root.pages[0], b[6]), images: sh(self.images, root.images[0], b[7]),
            glyphs: sh(self.glyphs, root.glyphs[0], b[8]),
            capture_slot: if self.capture_slot == 0 { 0 } else { super::retained::keep::ACTIVE_CAPTURE_SLOT }, ..self
        }
    }
}

impl Default for PaintRec {
    fn default() -> Self {
        PaintRec { id: NodeId(u64::MAX), epoch: 0, up: 0, own: 0, inh: 0, end: 0, inst: [0; 2], hits: [0; 2], wheel: [0; 2], overlay: [0; 2], help: [0; 2], drop: [0; 2], pages: [0; 2], images: [0; 2], glyphs: [0; 2], fits: false, keep: false, capture_slot: 0 }
    }
}

#[derive(Default)]
pub(in crate::runtime) struct PaintKeep {
    pub(in crate::runtime) cycles: cycle::CyclePaint,
    pub(in crate::runtime::paint) recs: Vec<PaintRec>,
    pub(in crate::runtime::paint) prev: Vec<PaintRec>,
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
    drawn_scale: Vec<f32>,
    seen: Vec<bool>,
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
        k.cycles.begin(self.commit.commits);
        std::mem::swap(&mut self.instances, &mut k.instances);
        // Reserve the live frame length rather than copying stale peak capacity across both
        // swap buffers (which would immediately undo rest-time shrinking).
        self.instances.clear();
        self.instances.reserve(k.instances.len());
        use std::mem::swap;
        swap(&mut self.marks, &mut k.marks);
        self.marks.clear();
        self.marks.reserve(k.marks.len());
        swap(&mut self.paint.drawn, &mut k.drawn);
        swap(&mut self.paint.drawn_scale, &mut k.drawn_scale);
        swap(&mut self.paint.seen, &mut k.seen);
        swap(&mut self.paint.inh_scratch, &mut k.inh);
        swap(&mut self.scroll.sticky_frame, &mut k.sticky_frame);
        swap(&mut k.recs, &mut k.prev);
        swap(&mut k.shift, &mut k.prev_shift);
        // The other pairs too, as the instances above: a paint that grows one buffer doesn't
        // leave the frame after it to grow the other.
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
        k.has_lifted = false;
        k.in_lifted = false;
        k.retained.swap();
        k.prev_max_id = k.cur_max_id;
        k.cur_max_id = 0;
        k.hi = 0;
        k.kept = 0;
        k.base_cache = None;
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
        let k = &mut self.paint.keep;
        k.recording = !flying && !is_snap;
        k.has_lifted = has_lifted;
        k.in_lifted = false;
        k.on = key.is_some() && key == k.key && !second && !std::mem::take(&mut k.off_once) && !k.prev.is_empty();
        k.key = key;
        k.vp = vp;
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
        k.ranged.clear();
        k.ranged.resize(n, false);
        for r in sel.iter().chain(marks) {
            if let Some(at) = k.ranged.get_mut(r.0) { *at = true; }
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
        k.moved_at.clear();
        k.moved_at.resize(n, false);
        for id in &k.moved {
            if let Some(&i) = self.tree.node_index.get(id) && i < n { k.moved_at[i] = true; }
        }
        scan::mark_focus_dirty(&self.tree, k, self.kbd.focus.path(), cur_focus_flags, cur_default_ring);
        scan::mark_links_dirty(&self.tree, k, cur_links);
        // One past each subtree, and whether each node is as it was.
        k.end.clear();
        k.end.resize(n, n as u32);
        k.clean.clear();
        k.clean.resize(n, false);
        k.open.clear();
        k.own_at.clear();
        k.keep_at.clear();
        let scan_ctx = scan::ScanCtx::new(self);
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
    fn is_lifted_root(&self, i: usize) -> bool {
        self.tree.nodes[i].vis_flags.raise() || self.paint.is_lifted_anchor(i)
    }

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
            k.recs[i].fits = k.fits[i];
            return;
        }
        let (own, keep) = scan::own_and_keep(self, i);
        let (keep, capture_slot) = self.retained_keep_open_state(i, keep);
        let rec = PaintRec {
            id: self.tree.nodes[i].id,
            epoch: self.tree.nodes[i].epoch,
            up: self.tree.nodes[i].parent().map_or(0, |p| (i - p) as u32),
            own,
            inh: 0,
            end: 0,
            inst: [self.instances.len() as u32; 2],
            hits: [self.hit.hits.len() as u32; 2],
            wheel: [self.hit.wheel_hits.len() as u32; 2],
            overlay: [self.hit.overlay_hits.len() as u32; 2],
            help: [self.hit.help_hits.len() as u32; 2],
            drop: [self.hit.drop_hits.len() as u32; 2],
            pages: [self.paint.keep.pages.len() as u32; 2],
            images: [self.paint.keep.images.len() as u32; 2],
            glyphs: [glyphs as u32; 2],
            fits: self.paint.keep.fits[i],
            keep,
            capture_slot,
        };
        let k = &mut self.paint.keep;
        k.recs[i] = rec;
        k.open.push(i);
        k.hi = k.hi.max(i + 1);
    }

    /// Node `i` inherits `pinh`: copies its subtree from the last paint when that's what it would
    /// paint, and returns how many nodes it holds.
    pub(in crate::runtime) fn keep_or_paint(&mut self, i: usize, pinh: &Inh, pcold_buf: Option<&InhCold>, glyph_count: &mut usize) -> Option<usize> {
        // Only a node that can be copied needs what it inherits.
        if !self.paint.keep.recording || self.paint.keep.in_lifted || !self.paint.keep.recs[i].keep { return None; }
        let (inh, inh_base) = scan::cached_inh_keys(&mut self.paint.keep.base_cache, &self.paint.inh_cold, &self.tree.nodes, self.tree.has_sticky, &self.scroll.sticky_frame, i, pinh, pcold_buf);
        self.paint.keep.recs[i].inh = inh;
        let sr = &mut self.paint.keep.shift[i];
        sr.inh_base = inh_base;
        sr.origin = [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]];
        let k = &self.paint.keep;
        if !k.on || !k.clean[i] { return None; }
        let o = k.old[i] as usize;
        let r = k.prev[o];
        let end = k.end[i] as usize;
        if !r.keep || r.end as usize - o != end - i || !self.retained_keep_slot_matches(r.capture_slot) { return None; }
        #[cfg(debug_assertions)]
        let force_copy = k.force_copy;
        let plan = if r.inh == inh {
            None
        } else {
            let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
            Some(shift::plan(self, i, o, pinh, pcold, inh, inh_base)?)
        };
        if r.capture_slot != 0 {
            let sr = self.paint.keep.prev_shift[o];
            let shift_px = plan.map_or([0.0; 2], |p| [p.ddx_px, p.ddy_px]);
            if !self.retained_keep_can_copy(r, (i, o, end), ((sr.flags & shift::ANY_SEEN) != 0, sr.bounds, sr.cull, shift_px)) { return None; }
        }
        let needs_images = plan.is_none_or(|p| p.mode == shift::ShiftMode::Visible);
        let imgs = r.images[0] as usize..r.images[1] as usize;
        #[cfg(debug_assertions)]
        if !force_copy {
            if needs_images && !self.paint.keep.prev_images[imgs].iter().all(|h| self.images.can_hold(h)) {
                return None;
            }
            // Checked as one: what it holds paints as it does, inside it.
            let (a, b) = self.paint.keep.verify_span;
            if !(a..b).contains(&i) {
                self.paint.keep.verify[i] = o as u32;
                self.paint.keep.verify_shift[i] = plan;
                self.paint.keep.verify_span = (i, end);
                self.paint.keep.kept += end - i;
            }
            return None;
        }
        if needs_images && !self.images.hold_all(&self.paint.keep.prev_images[imgs]) {
            return None;
        }
        match plan {
            None => self.keep_copy(i, o, end, glyph_count),
            Some(plan) => shift::copy_shifted(self, i, o, end, plan, glyph_count),
        }
        self.paint.keep.hi = self.paint.keep.hi.max(end);
        Some(end - i)
    }

    pub(super) fn begin_kept_copy(&mut self, o: usize, glyph_count: usize) -> (PaintRec, KeepBases) {
        let k = &mut self.paint.keep;
        k.open.pop();
        (k.prev[o], [self.instances.len(), self.hit.hits.len(), self.hit.wheel_hits.len(), self.hit.overlay_hits.len(), self.hit.help_hits.len(), self.hit.drop_hits.len(), k.pages.len(), k.images.len(), glyph_count])
    }

    pub(super) fn finish_kept_copy(&mut self, i: usize, o: usize, len: usize, r_inst0: u32, inst_at: usize, dot_shift: Option<[f32; 2]>) {
        // Copying popped `i` from `k.open` and skipped `keep_close`, so fold its shift
        // metadata (INNER_CLIP, bounds, cull, hits, visibility) into its freshly painted parent.
        let k = &mut self.paint.keep;
        if let Some(p) = self.tree.nodes[i].parent() {
            let closed = k.recs[i];
            k.recs[p].keep &= closed.keep;
            shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, i, p);
        }
        k.kept += len;
        if let Some(delta) = dot_shift { self.keep_copy_dot_cycles(i, o, len, r_inst0, inst_at, delta); }
    }

    fn keep_copy(&mut self, i: usize, o: usize, end: usize, glyph_count: &mut usize) {
        let len = end - i;
        let (r, bases) = self.begin_kept_copy(o, *glyph_count);
        shift::copy_kept_visible(self, r, bases, glyph_count, None);
        let paint = &mut self.paint;
        paint.drawn[i..end].copy_from_slice(&paint.keep.drawn[o..o + len]);
        paint.drawn_scale[i..end].copy_from_slice(&paint.keep.drawn_scale[o..o + len]);
        paint.seen[i..end].copy_from_slice(&paint.keep.seen[o..o + len]);
        paint.inh_scratch[i..end].copy_from_slice(&paint.keep.inh[o..o + len]);
        if !paint.keep.inh_cold.is_empty() {
            let mut last = (0u32, 0u32);
            for d in 0..len {
                let old = paint.inh_scratch[i + d].cold;
                if old != 0 {
                    let mapped = shift::remap_kept_inh_cold_one(&self.tree.nodes, &paint.inh_scratch, &mut paint.inh_cold, &paint.keep, (i, o, i + d), old, &mut last);
                    paint.inh_scratch[i + d].cold = mapped;
                }
            }
        }
        if self.tree.has_sticky { self.scroll.sticky_frame[i..end].copy_from_slice(&paint.keep.sticky_frame[o..o + len]); }
        // Records for the next paint, as if it had painted them here.
        let k = &mut paint.keep;
        k.shift[i..end].copy_from_slice(&k.prev_shift[o..o + len]);
        let root_up = self.tree.nodes[i].parent().map_or(0, |pr| (i - pr) as u32);
        for d in 0..len {
            let p = k.prev[o + d];
            k.recs[i + d] = p.rebase(r, bases, o, i, if d == 0 { root_up } else { p.up }, p.inh);
        }
        self.finish_kept_copy(i, o, len, r.inst[0], bases[0], Some([0.0, 0.0]));
    }

    /// Node `i` painted itself (not yet its children): what it emitted, and what painting it
    /// found, say whether it can be copied.
    pub(in crate::runtime) fn keep_painted(&mut self, i: usize, painted_ok: bool, shift_node: Option<shift::ShiftNode>) {
        let node_image = std::mem::take(&mut self.paint.node_image);
        if !self.paint.keep.recording || self.paint.keep.in_lifted { return; }
        if let Some(info) = shift_node {
            shift::note_painted(self, i, info);
        }
        let k = &mut self.paint.keep;
        let start = k.recs[i].inst[0] as usize;
        let (mut ok, mut img_insts) = (painted_ok, 0usize);
        for q in &self.instances[start..] {
            let kind = q.params[1];
            if kind == KIND_IMAGE {
                img_insts += 1;
            } else if kind == KIND_EFFECT || kind == crate::render::KIND_BACKDROP_BLUR || (kind == KIND_GLYPH && q.radii[3] > 0.0) {
                ok = false;
            } else if kind == KIND_GLYPH {
                let (page, texels) = (q.params[2] as u16, (q.rect[2] * if q.radii[0] == 1.0 { 3.0 } else { 1.0 } * q.rect[3]) as u32);
                let from = k.recs[i].pages[0] as usize;
                match k.pages[from..].iter_mut().find(|p| p.0 == page) {
                    Some(p) => p.1 += texels,
                    None => k.pages.push((page, texels)),
                }
            }
        }
        match node_image {
            NodeImage::Held(held) if img_insts == 1 => k.images.push(held),
            NodeImage::None if img_insts == 0 => {}
            _ => ok = false,
        }
        if k.retained.take_node_unpainted() { ok = false; }
        k.recs[i].keep &= ok;
    }

    /// Closes the records of the open subtrees node `next`'s parent isn't inside (all of them
    /// for None), with the layers they opened.
    pub(in crate::runtime) fn keep_close(&mut self, parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize) {
        if !self.paint.keep.recording || self.paint.keep.in_lifted { return; }
        while let Some(&r) = self.paint.keep.open.last() {
            if let Some(Some(p)) = parent && r <= p { break; }
            while let Some(&(owner, start, surface_start)) = layers.last() {
                if owner < r { break; }
                layers.pop();
                let before = self.instances.len();
                let folded = if active_cache.is_some_and(|ac| ac.instance_start == start) {
                    let ac = active_cache.take().unwrap();
                    self.paint.close_cached_layer(&self.tree.nodes, &mut self.instances, &mut self.surfaces, &mut self.marks, self.track_marks, &mut self.text, self.commit.commit_gen(), ac, start, surface_start, glyph_count);
                    self.instances.len() < before
                } else {
                    !self.close_retained_ancestor_layer(start) && self.paint.end_paint_layer(&self.tree.nodes, &mut self.instances, &mut self.surfaces, &mut self.marks, start, surface_start)
                };
                // A scope folded into its one primitive took its marker out: what its subtree
                // recorded after the marker moved down one.
                if folded {
                    let owner_slot = self.retained_unmark_owner_slot(owner);
                    scan::unmark_after(&mut self.paint.keep, owner, start, owner_slot);
                } else if self.instances.len() != before + 1 {
                    // A cached scope elided or replaced what it drew.
                    self.paint.keep.recs[owner].keep = false;
                }
            }
            self.paint.keep.open.pop();
            let k = &mut self.paint.keep;
            let rec = &mut k.recs[r];
            (rec.help[1], rec.drop[1]) = (self.hit.help_hits.len() as u32, self.hit.drop_hits.len() as u32);
            rec.inst[1] = self.instances.len() as u32;
            rec.hits[1] = self.hit.hits.len() as u32;
            rec.wheel[1] = self.hit.wheel_hits.len() as u32;
            rec.overlay[1] = self.hit.overlay_hits.len() as u32;
            rec.pages[1] = k.pages.len() as u32;
            rec.images[1] = k.images.len() as u32;
            rec.glyphs[1] = *glyph_count as u32;
            let closed = *rec;
            if let Some(p) = self.tree.nodes[r].parent() {
                k.recs[p].keep &= closed.keep;
                shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, r, p);
            }
            if self.retained_capture_is_node(r) { self.close_open_retained_capture(); }
            #[cfg(debug_assertions)]
            if self.paint.keep.verify.get(r).is_some_and(|&o| o != NONE) { self.keep_check(r); }
        }
    }

    /// The end of a paint: what was moved is painted, and what wasn't kept is said.
    pub(in crate::runtime) fn keep_end(&mut self) {
        self.paint.close_slide(self.instances.len(), self.env.scale);
        let n = self.tree.nodes.len();
        let k = &mut self.paint.keep;
        k.moved.clear();
        if !k.recording {
            k.frame_misses = k.frame_misses.saturating_add(n.min(u32::MAX as usize) as u32);
            k.recs.clear();
            k.cur_max_id = 0;
            return;
        }
        debug_assert!(k.open.is_empty(), "paint closed every subtree");
        // Subtree ends: reuse `k.end` computed in `keep_begin` when `k.on`, else derive once.
        if k.on {
            for (rec, &end) in k.recs.iter_mut().zip(&k.end) { rec.end = end; }
        } else {
            let open = &mut k.open;
            for i in 0..n {
                let parent = self.tree.nodes[i].parent();
                while let Some(&r) = open.last() && parent.is_none_or(|p| r > p) {
                    k.recs[r].end = i as u32;
                    open.pop();
                }
                open.push(i);
            }
            for r in open.drain(..) { k.recs[r].end = n as u32; }
        }
        k.frame_hits = k.frame_hits.saturating_add(k.kept.min(u32::MAX as usize) as u32);
        k.frame_misses = k.frame_misses.saturating_add(n.saturating_sub(k.kept).min(u32::MAX as usize) as u32);
        #[cfg(test)]
        {
            k.last_kept = k.kept;
        }
        if logging() {
            eprintln!("rune: paint keep: {} of {} nodes copied (on: {}; unfit {}, new {}, moved {}, rebuilt {}, rows {}, as they were {})", k.kept, n, k.on, k.why[0], k.why[1], k.why[2], k.why[3], k.why[4], k.why[5]);
            k.why = [0; 6];
        }
    }

    /// Debug builds: subtree `r` painted what its copy from the last paint would have.
    #[cfg(debug_assertions)]
    fn keep_check(&mut self, r: usize) {
        let o = self.paint.keep.verify[r] as usize;
        if let Some(plan) = self.paint.keep.verify_shift[r] {
            shift::check_shifted(self, r, o, plan);
            return;
        }
        let k = &self.paint.keep;
        let (now, was) = (k.recs[r], k.prev[o]);
        let prev = super::retained::keep::prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let mut differ = Vec::new();
        if !self.keep_check_instances_match(o, k.end[r] as usize - r, was.inst[0], &self.instances[range(now.inst)], prev.instances) { differ.push("instances"); }
        self.check_kept_hits(now, was, &mut differ, |a, b| a == b);
        let len = k.end[r] as usize - r;
        if self.paint.drawn[r..r + len] != k.drawn[o..o + len] || self.paint.drawn_scale[r..r + len] != k.drawn_scale[o..o + len] || self.paint.seen[r..r + len] != k.seen[o..o + len] { differ.push("drawn rects"); }
        if (0..len).any(|d| inh_key(&self.paint.inh_scratch[r + d], &self.paint.inh_cold) != inh_key(&k.inh[o + d], &k.inh_cold)) { differ.push("inherited state"); }
        if self.tree.has_sticky && self.scroll.sticky_frame[r..r + len] != k.sticky_frame[o..o + len] { differ.push("sticky frames"); }
        if self.hit.overlay_hits[range(now.overlay)] != *prev.overlay { differ.push("overlay hits"); }
        self.check_kept_common_tails(r, now, was, &mut differ, false, true);
    }

    /// Debug builds: compares rebased hit/wheel/help/drop slices in place (zero allocation).
    #[cfg(debug_assertions)]
    pub(super) fn check_kept_hits(&self, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, rect_eq: impl Fn([f32; 4], [f32; 4]) -> bool) {
        let prev = super::retained::keep::prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let pair_diff = |a: &[(NodeId, [f32; 4])], b: &[(NodeId, [f32; 4])]| a.len() != b.len() || a.iter().zip(b).any(|(&(i1, r1), &(i2, r2))| i1 != i2 || !rect_eq(r1, r2));
        if pair_diff(&self.hit.hits[range(now.hits)], prev.hits) { differ.push("hits"); }
        if pair_diff(&self.hit.wheel_hits[range(now.wheel)], prev.wheel) { differ.push("wheel hits"); }
        let (ah, bh) = (&self.hit.help_hits[range(now.help)], prev.help);
        if ah.len() != bh.len() || ah.iter().zip(bh).any(|(&(i1, r1, s1, l1), &(i2, r2, s2, l2))| i1 != i2 || !rect_eq(r1, r2) || s1 - now.hits[0] as usize != s2 - was.hits[0] as usize || l1 != l2) { differ.push("help hits"); }
        let (ad, bd) = (&self.hit.drop_hits[range(now.drop)], prev.drop);
        if ad.len() != bd.len() || ad.iter().zip(bd).any(|(&(i1, r1, s1), &(i2, r2, s2))| i1 != i2 || !rect_eq(r1, r2) || s1 - now.hits[0] as usize != s2 - was.hits[0] as usize) { differ.push("drop hits"); }
    }

    /// Debug builds: compares marks, glyph count, atlas pages, and held images shared by
    /// `keep_check` and `shift::check_shifted`, then records any mismatch.
    #[cfg(debug_assertions)]
    pub(super) fn check_kept_common_tails(&mut self, r: usize, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, shifted: bool, allow_image_race: bool) {
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        if self.track_marks && self.marks.get(range(now.inst)) != super::retained::keep::prev_paint_slices(&self.paint, was).marks { differ.push("marks"); }
        let k = &self.paint.keep;
        if now.glyphs[1] - now.glyphs[0] != was.glyphs[1] - was.glyphs[0] { differ.push("glyph count"); }
        if k.pages[range(now.pages)] != k.prev_pages[range(was.pages)] { differ.push("atlas pages"); }
        if k.images[range(now.images)] != k.prev_images[range(was.images)] { differ.push("held images"); }
        if !differ.is_empty() && !(allow_image_race && self.held_images_raced(was.images, differ)) {
            let path = self.tree.nodes[r].path.as_str();
            self.paint.keep.record_mismatch(shifted, path, differ);
        }
    }

    /// Whether a debug check mismatch is explained by a held image changing after `keep_or_paint`'s `can_hold`.
    #[cfg(debug_assertions)]
    fn held_images_raced(&self, was_images: [u32; 2], differ: &[&str]) -> bool {
        let imgs = was_images[0] as usize..was_images[1] as usize;
        !imgs.is_empty() && differ.contains(&"held images")
            && differ.iter().all(|&d| matches!(d, "held images" | "instances" | "marks"))
            && !self.paint.keep.prev_images[imgs].iter().all(|h| self.images.can_hold(h))
    }
}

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
pub(in crate::runtime::paint) use scan::{NodeImage, rest_paint_state};
pub(in crate::runtime) use shift::ShiftNode;

/// Swaps `now` and `was`, optionally clears `now`, and ensures `now` holds at least `was`'s capacity.
fn swap_twin<T>(now: &mut Vec<T>, was: &mut Vec<T>, clear: bool) {
    std::mem::swap(now, was);
    if clear { now.clear(); }
    if now.capacity() < was.capacity() {
        now.reserve_exact(was.capacity() - now.len());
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
