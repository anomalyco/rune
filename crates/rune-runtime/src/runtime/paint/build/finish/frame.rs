//! Setup and teardown shared by each frame's paint walk.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

impl PaintBuildFinishFrameCoreExt for RuntimeCore {
    #[inline(never)]
    fn begin_paint_frame(&mut self, s: f32, retry: bool) -> PaintFrameInit {
        let masked_pass = self.paint.is_masked_snapshot_pass();
        if !masked_pass {
            if retry {
                self.keep_reset_retry();
            } else {
                self.begin_retained_paint();
                self.begin_upload_prefix_frame();
                self.keep_swap();
            }
            self.instances.clear();
            self.paint.keep.or_insert().built_srgb_blend = (!self.paint.is_snapshot()).then_some(self.paint.srgb_blend);
            self.paint.selection_rect_indices.clear();
            if !retry {
                // Quads a text hasn't drawn with for a while go, with the layouts they hold.
                if let Some(text_quads) = self.paint.text_quads.get_mut() {
                    text_quads.begin_frame();
                }
                if let Some(gradient_glyphs) = self.paint.gradient_glyphs.get_mut() {
                    gradient_glyphs.begin_frame();
                }
                crate::runtime::hooks::begin_stroke_frame();
                let mut pinned_pages = self.paint.pinned_retained_glyph_pages();
                let pin_outlines = !self.motion.flights().is_empty() || self.paint.keep.or_init().prev_has_outlines;
                if !self.motion.flights().is_empty() {
                    pinned_pages |= self.paint_flight_glyph_pages_cold();
                }
                if !self.paint.is_snapshot()
                    && let Some(after) = self.text.begin_frame_with_pins(pinned_pages, pin_outlines)
                {
                    self.schedule_wakes([after]);
                }
            }
            self.marks.clear();
            self.paint.icon_aprons.clear();
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            if let Some(probes) = self.paint.pixel_probes_mut() && !probes.is_empty() {
                probes.clear();
            }
            self.surfaces.clear();
            self.paint.clear_materials();
            self.paint.clear_web_images();
            self.paint.clear_native_views();
            self.paint.clear_dot_cycles();
            self.hit.clear_frame_hits(retry);
            self.hit.clear_help_hits();
            self.clear_drop_hits();
            self.hit.sync_pending_packed_seq();
            self.motion.reset_loops_active();
            self.paint.scale_frame = None;
            self.paint.videos_active = false;
            self.paint.shader_clocks_active = false;
            self.paint.element_shaders.clear(); self.paint.layer_masks.clear(); self.paint.layer_motion_blurs.clear(); self.paint.layer_scroll_fade_blurs.clear(); self.paint.layer_drop_shadows.clear(); self.paint.backdrop_filters.clear(); self.paint.effect_backdrops.clear(); self.paint.presence_blur_cohort.clear(); self.paint.open_sfb_exempt.clear();
            self.paint.has_compositor_markers = false;
            self.paint.animated_icons = false;
            self.paint.animated_icons_shown = false;
            self.paint.node_animated_icon = false;
            self.paint.node_image = paint_keep::NodeImage::None;
            self.paint.caret_blink_seen = false;
            self.paint.icon_anim_wake = None;
            if !retry && self.caret_blink_eligible() {
                self.edit.caret_blink.tick_if_due(self.clock, self.host.system_caret_blink);
            }
            self.motion.clear_loop_wake();
            self.hit.overlay_hits.clear();
        }
        #[cfg(feature = "media")]
        let video_clock = {
            let now = crate::time::now();
            match self.wall_start {
                None => crate::native_surface::Clock::Virtual(self.clock),
                Some(_) => crate::native_surface::Clock::Display(self.frame.frame_target().filter(|t| *t > now).unwrap_or(now)),
            }
        };
        #[cfg(not(feature = "media"))]
        let video_clock = super::VideoClock;
        let video_signature = 0u64;
        let n_nodes = self.tree.nodes.len();
        self.paint.snapshot_reset_pass(n_nodes);
        self.paint.inh_scratch.clear();
        self.paint.inh_clips.clear();
        self.paint.inh_cold.clear();
        self.paint.cleared_snap_parent_cold = None;
        self.paint.inh_mods.clear();
        self.paint.inh_mods_anim_base = None;
        self.paint.turn_scratch.clear();
        self.paint.unturned_drawn.clear();
        self.paint.self_origin_delta.clear();
        self.paint.offset_snap_now.clear();
        if !masked_pass {
            self.pointer.flight_rests_mut().clear();
        }
        paint_keep::reserve_twin_headroom(&mut self.paint.inh_scratch, n_nodes, 64);
        self.paint.inh_scratch.resize(n_nodes, Inh::default());
        self.paint.drawn.clear();
        paint_keep::reserve_twin_headroom(&mut self.paint.drawn, n_nodes, 64);
        self.paint.drawn.resize(n_nodes, [0.0; 4]);
        self.paint.drawn_scale.clear();
        self.paint.seen.clear_and_resize(n_nodes);
        self.scroll.stuck.clear();
        self.scroll.sticky_nodes.clear_painted();
        self.scroll.sticky_bands.clear();
        if self.tree.has_sticky {
            self.begin_sticky_paint_cold(n_nodes);
        } else {
            self.scroll.sticky_frame.clear();
        }
        let mut sel_ranges = paint_state::PooledRanges::take();
        self.painted_selection_ranges_into(sel_ranges.as_mut_vec());
        let mut mark_ranges = paint_state::PooledRanges::take();
        self.mark_ranges_into(mark_ranges.as_mut_vec());
        self.ime_area = None;
        self.edit.ime_option_as_alt = crate::OptionAsAlt::None;
        self.edit.ime_purpose = crate::ImePurpose::Normal;
        let now = self.t;
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let glyph_count = 0usize;
        let ambient: Option<f64> = None;
        // Retain scope capacity across frames. Records preserve absolute instance indices
        // for images, video insertions, retained springs and compositor list ranges.
        let mut layers = std::mem::take(&mut self.paint.layer_scratch);
        layers.clear();

        let default_ring = self.default_ring_owner();
        let paint_state_hash = if masked_pass {
            0
        } else {
            self.begin_versioned_shape_frame();
            self.prepare_dissolve();
            let hash = self.prepare_cache_layers(&sel_ranges, &mark_ranges, default_ring);
            self.place_growth_rows();
            if self.tree.has_above { self.tree.prepare_key_index(self.commit.commit_gen(), 0); }
            hash
        };

        let flying = !self.motion.flying.is_empty();
        let tree_order = self.paint.needs_tree_order();
        if !masked_pass {
            self.paint.fast.or_insert().begin_build(tree_order);
            self.keep_begin(tree_order, vp, default_ring, &sel_ranges, &mark_ranges);
        }
        let active_cache: Option<ActiveCache> = None;
        let pixel_snap = self.paint.pixel_snap.or_insert();
        if retry {
            pixel_snap.reset_pass();
        } else {
            pixel_snap.begin_frame(self.t, [vp[2], vp[3]]);
        }
        pixel_snap.set_settled(self.settled);
        pixel_snap.set_reduced_motion(self.reduced_motion);
        pixel_snap.set_cpu_integer_rigid(self.host.renderer_kind.is_cpu());
        PaintFrameInit {
            video_clock,
            video_signature,
            n_nodes,
            sel_ranges,
            mark_ranges,
            now,
            vp,
            glyph_count,
            ambient,
            layers,
            paint_state_hash,
            flying,
            tree_order,
            default_ring,
            active_cache,
        }
    }

    #[inline(never)]
    fn finish_paint_frame(
        &mut self,
        mut layers: Vec<(usize, usize, usize)>,
        mut active_cache: Option<ActiveCache>,
        mut glyph_count: usize,
        video_signature: u64,
        mut ambient: Option<f64>,
    ) -> bool {
        if self.paint.is_masked_snapshot_pass() {
            return self.finish_masked_snapshot_paint_cold(layers, active_cache, glyph_count);
        }
        crate::runtime::hooks::end_stroke_frame();
        if !self.paint.caret_blink_seen {
            self.edit.caret_blink.deactivate();
        }
        if !self.paint.icon_anim_clocks.is_empty() {
            self.prune_icon_anim_clocks_cold();
        }
        if !self.paint.last_anchor_targets.is_empty() {
            self.prune_last_anchor_targets_cold();
        }
        self.keep_close(None, &mut layers, &mut active_cache, &mut glyph_count);
        self.keep_end();
        self.record_scroll_slots([0.0, 0.0, self.viewport.0 * self.env.scale, self.viewport.1 * self.env.scale]);
        self.prune_versioned_shape_slots();
        self.finish_versioned_shape_frame();
        if !self.paint.is_snapshot()
            && self.paint.tracks_native_materials()
            && !self.paint.material_fallbacks.is_empty()
            && !self.paint.material_fallback_warned
        {
            self.warn_material_fallback_cold();
        }
        self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
        self.paint.layer_scratch = layers;
        self.finish_retained_paint();
        self.hit
            .finish_frame_packed_hits(self.tree.nodes_gen(), self.commit.commit_gen());
        let was_built = self.tree.built && self.tree.built_matches();
        let hit_changed = self.update_hit_geom_gens(was_built) || self.paint.has_active_retained_layers();
        // A moving chip can enter a stationary pointer. Re-evaluate against this frame's
        // geometry without inventing pointer-move or drag events on animation frames. Tooltips
        // follow the hold this decides.
        let skip_interaction = !hit_changed && was_built && !self.needs_build_interaction();
        let queued = self.frame.queue.len();
        let held = if skip_interaction {
            None
        } else {
            self.pointer.pos.map(|(x, y)| self.refresh_hover_for_build(x, y))
        };
        if !skip_interaction {
            self.frame.queue.observe_since(queued);
        }
        self.update_help();
        if self.paint.is_snapshot() {
            self.snapshot_drag_preview();
        } else if crate::app_drag::peek_global().is_some() {
            self.paint_app_drag_preview();
        } else {
            self.pointer.app_drag.preview.clear_drawn();
        }
        self.resolve_native_view_occluders();
        self.resolve_ca_dot_cycles(&mut ambient);
        self.tree.built = true;
        self.tree.build_gen = self.tree.build_gen.wrapping_add(1);
        self.land_unseen_entrances();
        self.tree.note_built();
        if video_signature != self.paint.video_signature {
            // A video loaded, ended or failed: views reading its state re-run next frame.
            self.paint.video_signature = video_signature;
            self.commit.dirty = true;
            self.paint.videos_active = true;
        }
        if self.track_marks { self.marks.resize(self.instances.len(), 0); }
        self.finish_upload_prefix_frame();
        self.stats.glyphs = glyph_count;
        self.paint.keep.or_insert().cycles.ambient_period = ambient;
        self.ambient = ambient.map(|dt| dt as f32);
        // A live transform can change hover paint with no handler and no running spring.
        // Retarget from the new geometry and schedule the frame that samples that paint. A
        // commit that moved the indices left keyboard focus hover (`El::hover_group`) to
        // this pass too.
        let interaction = !skip_interaction
            && (self.pointer.pos.is_some() || self.kbd.focus.keyboard() || self.kbd.armed_space.is_held() || !self.pointer.active_tracks_empty() || self.pointer.captured())
            && self.update_interaction(held);
        let build_changed = self.frame.queue.len() > queued || interaction;
        if build_changed {
            self.paint.fast.or_insert().last_build_interaction = true;
        } else if let Some(fast) = self.paint.fast.get_mut() {
            fast.last_build_interaction = false;
        }
        build_changed
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait PaintBuildFinishFrameCoreExt {
    fn begin_paint_frame(&mut self, s: f32, retry: bool) -> PaintFrameInit;
    fn finish_paint_frame(&mut self, layers: Vec<(usize, usize, usize)>, active_cache: Option<ActiveCache>, glyph_count: usize, video_signature: u64, ambient: Option<f64>) -> bool;
}

#[inline(always)]
fn frame_bits_eq(a: [f32; 8], b: [f32; 8]) -> bool {
    (0..8).all(|k| a[k].to_bits() == b[k].to_bits())
}

#[inline(always)]
fn is_pure_viewport_band(f: &[f32; 8]) -> bool {
    f[2].to_bits() == f32::NEG_INFINITY.to_bits()
        && f[3].to_bits() == f32::INFINITY.to_bits()
        && f[6].to_bits() == f32::NEG_INFINITY.to_bits()
        && f[7].to_bits() == f32::INFINITY.to_bits()
}

/// Compact per-frame sticky-frame table replacing dense `n_nodes × 32 B` `Vec<[f32; 8]>` twins.
///
/// Non-ancestor nodes only inherit their enclosing scroll viewport's 4-float band (1–4 distinct
/// entries per window); only ancestors of sticky/held nodes also store their own content box.
/// Distinct `[f32; 8]` entries live in `frames` indexed by 1-based `idx: Vec<u16>` (`0` =
/// `sticky::UNBOUNDED`, `u16::MAX` = sparse overflow in `overflow`).
#[derive(Clone, Default)]
#[doc(hidden)] pub struct StickyFrameTable {
    frames: Vec<[f32; 8]>,
    idx: Vec<u16>,
    overflow: Vec<(u32, u32)>,
    ancestors: paint_state::BitVec,
    sticky_x_ancestors: paint_state::BitVec,
    ancestors_gen: Option<(u64, u64)>,
    has_below_sticky_x: bool,
}

/// Iterator yielding `&[f32; 8]` per node in a [`StickyFrameTable`].
#[doc(hidden)] pub struct StickyFrameIter<'a> {
    table: &'a StickyFrameTable,
    pos: usize,
}

impl<'a> Iterator for StickyFrameIter<'a> {
    type Item = &'a [f32; 8];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let i = self.pos;
        if i < self.table.idx.len() {
            self.pos = i + 1;
            Some(&self.table[i])
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.table.idx.len().saturating_sub(self.pos);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for StickyFrameIter<'_> {}

impl<'a> IntoIterator for &'a StickyFrameTable {
    type Item = &'a [f32; 8];
    type IntoIter = StickyFrameIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl std::ops::Index<usize> for StickyFrameTable {
    type Output = [f32; 8];

    #[inline(always)]
    fn index(&self, i: usize) -> &[f32; 8] {
        match self.idx[i] {
            0 => &sticky::UNBOUNDED,
            u16::MAX => {
                let key = i as u32;
                let pos = self
                    .overflow
                    .binary_search_by_key(&key, |&(k, _)| k)
                    .expect("sticky_frame overflow entry missing");
                &self.frames[self.overflow[pos].1 as usize]
            }
            id => &self.frames[(id - 1) as usize],
        }
    }
}

impl PartialEq for StickyFrameTable {
    fn eq(&self, other: &Self) -> bool {
        self.idx.len() == other.idx.len() && (0..self.idx.len()).all(|i| self[i] == other[i])
    }
}

impl std::fmt::Debug for StickyFrameTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl StickyFrameTable {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self::default()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.idx.len()
    }


    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.frames.clear();
        self.idx.clear();
        self.overflow.clear();
        self.ancestors.clear();
        self.sticky_x_ancestors.clear();
        self.ancestors_gen = None;
        self.has_below_sticky_x = false;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_below_sticky_x(&mut self) {
        self.has_below_sticky_x = true;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_below_sticky_x(&self) -> bool {
        self.has_below_sticky_x
    }

    #[inline(always)]
    #[doc(hidden)] pub fn raw_idx(&self, i: usize) -> u16 {
        self.idx[i]
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_ancestor(&mut self, i: usize) {
        self.ancestors.set(i, true);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_ancestor(&self, i: usize) -> bool {
        self.ancestors.get(i).copied().unwrap_or(false)
    }

    /// Marks node `i` as a strict ancestor (strictly beneath its enclosing horizontal scroll
    /// viewport) of a horizontal sticky node pinned to `side` (`0` = physical Left, `1` = physical
    /// Right). Lazily allocates `2 * n_nodes` bits only when a horizontal sticky node exists, and
    /// returns `true` when that `(i, side)` bit was already set.
    #[inline]
    #[doc(hidden)] pub fn mark_sticky_x_ancestor(
        &mut self,
        i: usize,
        side: usize,
        n_nodes: usize,
    ) -> bool {
        let bits = n_nodes * 2;
        if self.sticky_x_ancestors.len() != bits {
            self.sticky_x_ancestors.clear_and_resize(bits);
        }
        let bit = i * 2 + side;
        if self.sticky_x_ancestors[bit] {
            return true;
        }
        self.sticky_x_ancestors.set(bit, true);
        false
    }

    /// Two-bit physical-side mask (`1` = Left, `2` = Right) of horizontal sticky descendants
    /// strictly beneath node `i` owned by `i`'s nearest enclosing horizontal scroll viewport.
    #[inline(always)]
    #[doc(hidden)] pub fn sticky_x_ancestor_mask(&self, i: usize) -> u8 {
        let bit = i * 2;
        if bit + 1 >= self.sticky_x_ancestors.len() {
            return 0;
        }
        u8::from(self.sticky_x_ancestors[bit]) | (u8::from(self.sticky_x_ancestors[bit + 1]) << 1)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get(&self, i: usize) -> Option<&[f32; 8]> {
        (i < self.idx.len()).then(|| &self[i])
    }

    #[inline]
    #[doc(hidden)] pub fn iter(&self) -> StickyFrameIter<'_> {
        StickyFrameIter { table: self, pos: 0 }
    }

    #[inline]
    #[doc(hidden)] pub fn frames_len(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    #[doc(hidden)] pub fn has_overflow(&self) -> bool {
        !self.overflow.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn truncate_frames(&mut self, len: usize) {
        if self.overflow.is_empty() && self.frames.len() > len {
            self.frames.truncate(len);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn distinct_bands(&self) -> usize {
        self.frames.len()
    }

    /// Resets the table for `n` nodes, sizing `idx` with `1.125×` headroom to avoid 2× doubling.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn prepare(&mut self, n: usize) {
        self.prepare_reusing_ancestors(n, None);
    }

    /// Resets per-frame bands for `n` nodes while reusing the cached `ancestors` bitmap when
    /// `nodes_gen` matches the previous pass on this twin. Returns `true` if `ancestors` must be
    /// populated by the caller.
    #[inline]
    #[doc(hidden)] pub fn prepare_reusing_ancestors(&mut self, n: usize, nodes_gen: Option<u64>) -> bool {
        self.prepare_reusing_ancestors_keyed(n, nodes_gen.map(|g| (g, 0)))
    }

    /// Resets per-frame bands for `n` nodes while reusing the cached `ancestors` bitmap when
    /// `key` (`(nodes_gen, holds_sig)`) matches the previous pass on this twin. Returns `true`
    /// if `ancestors` must be populated by the caller.
    #[inline]
    #[doc(hidden)] pub fn prepare_reusing_ancestors_keyed(
        &mut self,
        n: usize,
        key: Option<(u64, u64)>,
    ) -> bool {
        self.frames.clear();
        self.overflow.clear();
        self.idx.clear();
        self.has_below_sticky_x = false;
        paint_keep::reserve_twin_headroom(&mut self.idx, n, 64);
        self.idx.resize(n, 0);
        if let Some(expected_key) = key
            && self.ancestors_gen == Some(expected_key)
            && self.ancestors.len() == n
        {
            return false;
        }
        self.ancestors.clear_and_resize(n);
        self.sticky_x_ancestors.clear();
        self.ancestors_gen = key;
        true
    }

    /// Replays a scroll-shifted sticky frame for node `dst` from `prev[src]` using a local
    /// `(last_old_id, last_new_id)` cache, fast-pathing `UNBOUNDED` (`0`) and pure-viewport
    /// bands (`±INFINITY` content bounds) so shifted subtrees avoid redundant `intern_frame` scans.
    #[inline(always)]
    #[doc(hidden)] pub fn copy_shifted_one(
        &mut self,
        dst: usize,
        src: usize,
        prev: &Self,
        ddx: f32,
        ddy: f32,
        last: &mut (u16, u16),
    ) {
        let old_id = prev.idx[src];
        if old_id == 0 {
            self.idx[dst] = 0;
            return;
        }
        if old_id != u16::MAX && old_id == last.0 {
            self.idx[dst] = last.1;
            return;
        }
        let sf = prev[src];
        let shifted = if is_pure_viewport_band(&sf) {
            sf
        } else {
            [
                sf[0],
                sf[1],
                sf[2] + ddy,
                sf[3] + ddy,
                sf[4],
                sf[5],
                sf[6] + ddx,
                sf[7] + ddx,
            ]
        };
        let new_id = Self::intern_frame(&mut self.frames, &mut self.overflow, dst, shifted);
        self.idx[dst] = new_id;
        if old_id != u16::MAX && new_id != u16::MAX {
            *last = (old_id, new_id);
        }
    }

    #[inline]
    fn intern_frame(
        frames: &mut Vec<[f32; 8]>,
        overflow: &mut Vec<(u32, u32)>,
        i: usize,
        frame: [f32; 8],
    ) -> u16 {
        if frame_bits_eq(frame, sticky::UNBOUNDED) {
            return 0;
        }
        let max_inline = u16::MAX as usize - 1;
        let scan_from = frames.len().saturating_sub(32);
        for (off, &entry) in frames[scan_from..].iter().enumerate() {
            let pos = scan_from + off;
            if pos < max_inline && frame_bits_eq(entry, frame) {
                return (pos + 1) as u16;
            }
        }
        let pos = frames.len();
        frames.push(frame);
        if pos < max_inline {
            (pos + 1) as u16
        } else {
            let (key, val) = (i as u32, pos as u32);
            match overflow.last() {
                Some(&(last_k, _)) if last_k < key => overflow.push((key, val)),
                None => overflow.push((key, val)),
                _ => match overflow.binary_search_by_key(&key, |&(k, _)| k) {
                    Ok(at) => overflow[at].1 = val,
                    Err(at) => overflow.insert(at, (key, val)),
                },
            }
            u16::MAX
        }
    }

    /// Interns `frame` and records it for node `i`.
    #[inline]
    #[doc(hidden)] pub fn set(&mut self, i: usize, frame: [f32; 8]) {
        self.idx[i] = Self::intern_frame(&mut self.frames, &mut self.overflow, i, frame);
    }

    /// Fast path for non-scroll, non-sticky-ancestor nodes: inherits only the enclosing viewport
    /// band `[up[0], up[1], -inf, +inf, up[4], up[5], -inf, +inf]` in O(1).
    #[inline(always)]
    #[doc(hidden)] pub fn set_from_parent_band(&mut self, i: usize, parent: Option<usize>) {
        let Some(pr) = parent else {
            self.idx[i] = 0;
            return;
        };
        let pid = self.idx[pr];
        if pid == 0 {
            self.idx[i] = 0;
            return;
        }
        if pid != u16::MAX {
            let up = &self.frames[(pid - 1) as usize];
            if is_pure_viewport_band(up) {
                self.idx[i] = pid;
                return;
            }
            let band = [
                up[0],
                up[1],
                f32::NEG_INFINITY,
                f32::INFINITY,
                up[4],
                up[5],
                f32::NEG_INFINITY,
                f32::INFINITY,
            ];
            self.set(i, band);
            return;
        }
        let up = self[pr];
        self.set(
            i,
            [
                up[0],
                up[1],
                f32::NEG_INFINITY,
                f32::INFINITY,
                up[4],
                up[5],
                f32::NEG_INFINITY,
                f32::INFINITY,
            ],
        );
    }

    /// Copies `len` entries from `prev[src..src + len]` into `self[dst..dst + len]`, caching the
    /// last remapped band handle so copied subtrees run in O(len) integer copies.
    #[doc(hidden)] pub fn copy_range_from(
        &mut self,
        dst: usize,
        src: usize,
        len: usize,
        prev: &Self,
    ) {
        self.copy_range_from_cached(dst, src, len, prev, &mut []);
    }

    /// Like [`Self::copy_range_from`], reusing per-frame `prev -> cur` band handle remaps in
    /// `remap` across sibling kept subtrees so each distinct band interns once per frame.
    #[doc(hidden)] pub fn copy_range_from_cached(
        &mut self,
        dst: usize,
        src: usize,
        len: usize,
        prev: &Self,
        remap: &mut [u16],
    ) {
        let dst_idx = &mut self.idx[dst..dst + len];
        if prev.frames.is_empty() && prev.overflow.is_empty() {
            dst_idx.fill(0);
            return;
        }
        let src_idx = &prev.idx[src..src + len];
        let mut last = (0u16, 0u16);
        for (d, (dst_slot, &old_id)) in dst_idx.iter_mut().zip(src_idx).enumerate() {
            if old_id == 0 {
                *dst_slot = 0;
            } else if old_id != u16::MAX && old_id == last.0 {
                *dst_slot = last.1;
            } else if old_id != u16::MAX
                && let Some(&mapped) = remap.get((old_id - 1) as usize)
                && mapped != 0
            {
                *dst_slot = mapped;
                last = (old_id, mapped);
            } else {
                let frame = prev[src + d];
                let new_id = Self::intern_frame(&mut self.frames, &mut self.overflow, dst + d, frame);
                *dst_slot = new_id;
                if old_id != u16::MAX && new_id != u16::MAX {
                    if let Some(slot) = remap.get_mut((old_id - 1) as usize) {
                        *slot = new_id;
                    }
                    last = (old_id, new_id);
                }
            }
        }
    }

    /// Clones logical entries for `range` into a standalone compact [`StickyFrameTable`].
    #[doc(hidden)] pub fn slice_clone(&self, range: std::ops::Range<usize>) -> Self {
        let len = range.end.saturating_sub(range.start);
        let mut out = Self::default();
        if len > 0 {
            out.idx.resize(len, 0);
            out.copy_range_from(0, range.start, len, self);
        }
        out
    }

    /// Shrinks live table buffers symmetrically (`1.125×` on active trim, exact `1.0×` / floor on
    /// idle rest).
    #[doc(hidden)] pub fn rest(&mut self, floor: usize, idle_rest: bool) {
        paint_keep::shrink_live_vec(&mut self.frames, 16, idle_rest);
        paint_keep::shrink_live_vec(&mut self.idx, floor, idle_rest);
        paint_keep::shrink_live_vec(&mut self.overflow, 0, idle_rest);
        self.ancestors.shrink_tight(floor);
        let sticky_x_floor = if self.sticky_x_ancestors.len() == 0 { 0 } else { floor * 2 };
        self.sticky_x_ancestors.shrink_tight(sticky_x_floor);
    }

    /// Clears all entries and shrinks capacities down to `node_floor` / `frames_floor`.
    #[doc(hidden)] pub fn shrink_clear(&mut self, node_floor: usize, frames_floor: usize) {
        paint_keep::shrink_tight_clear(&mut self.frames, frames_floor);
        paint_keep::shrink_tight_clear(&mut self.idx, node_floor);
        paint_keep::shrink_tight_clear(&mut self.overflow, 0);
        self.ancestors.shrink_tight_clear(node_floor);
        self.sticky_x_ancestors.shrink_tight_clear(0);
        self.ancestors_gen = None;
    }

    /// O(1) retained heap bytes of all backing buffers in this table.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.frames.capacity().saturating_mul(std::mem::size_of::<[f32; 8]>())
            + self.idx.capacity().saturating_mul(std::mem::size_of::<u16>())
            + self.overflow.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>())
            + self.ancestors.heap_bytes()
            + self.sticky_x_ancestors.heap_bytes()
    }
}
