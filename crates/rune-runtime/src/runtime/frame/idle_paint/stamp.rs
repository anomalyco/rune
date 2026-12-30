//! Snapshot, hashing, and post-`loop_step` synchronization for [`IdlePaintStamp`].

use std::hash::{Hash, Hasher};

use crate::runtime::RuntimeCore;

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
fn fx_step(acc: u64, word: u64) -> u64 {
    (acc.rotate_left(5) ^ word).wrapping_mul(FX_K)
}

/// Compact snapshot of every external paint input read by [`RuntimeCore::build`].
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct IdlePaintStamp {
    commits: u64,
    nodes_gen: u64,
    node_count: usize,
    build_gen: u64,
    text_fill_gen: u64,
    live_paint_text_gen: u64,
    live_layout_gen: u64,
    composition_gen: u64,
    touch_selection_rev: u64,
    scale_bits: u32,
    viewport_bits: [u32; 2],
    window_scale_bits: u32,
    text_emit_key: u64,
    #[doc(hidden)] pub atlas_rasterized: u64,
    atlas_resets: u64,
    #[doc(hidden)] pub outlines_gen: u64,
    icon_swap_id: u64,
    image_max_side: u32,
    image_layout_gen: u64,
    #[doc(hidden)] pub active_shape_hash: u64,
    #[doc(hidden)] pub caret_blink_stamp: u64,
    #[doc(hidden)] pub scroll_mix: u64,
    state_hash: u64,
}

impl IdlePaintStamp {
    #[inline]
    #[doc(hidden)] pub fn matches_ignoring_active_shapes(self, other: Self) -> bool {
        Self {
            active_shape_hash: 0,
            ..self
        } == Self {
            active_shape_hash: 0,
            ..other
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches_ignoring_live_text(self, other: Self) -> bool {
        Self {
            live_paint_text_gen: 0,
            ..self
        } == Self {
            live_paint_text_gen: 0,
            ..other
        }
    }

    #[cfg(all(
        debug_assertions,
        not(any(feature = "retained-paint", test, feature = "test-helpers")),
    ))]
    #[inline]
    #[doc(hidden)] pub fn matches_ignoring_caret_blink(self, other: Self) -> bool {
        Self {
            caret_blink_stamp: 0,
            ..self
        } == Self {
            caret_blink_stamp: 0,
            ..other
        }
    }
}

impl RuntimeCore {
    /// Fast O(1) pre-check of every scalar stamp field before walking scrollports, keeps, or
    /// versioned shape nodes in [`Self::compute_idle_paint_stamp`].
    #[inline]
    #[doc(hidden)] pub fn idle_stamp_scalars_match(&self, prev: IdlePaintStamp) -> bool {
        prev.live_paint_text_gen == self.frame.live_paint_text_gen
            && self.idle_stamp_scalars_match_ignoring_live_text(prev)
    }

    /// Like [`Self::idle_stamp_scalars_match`], ignoring `live_paint_text_gen` for fixed-box
    /// in-place `El::live_text` splicing.
    #[inline]
    #[doc(hidden)] pub fn idle_stamp_scalars_match_ignoring_live_text(&self, prev: IdlePaintStamp) -> bool {
        prev.commits == self.commit.commits
            && prev.nodes_gen == self.tree.nodes_gen()
            && prev.node_count == self.tree.live_len()
            && prev.build_gen == self.tree.build_gen
            && prev.text_fill_gen == self.tree.text_fill_gen
            && prev.live_layout_gen == self.frame.live_layout_gen
            && prev.composition_gen == self.edit.composition_gen
            && prev.touch_selection_rev == self.edit.touch_selection_rev
            && prev.scale_bits == self.env.scale.to_bits()
            && prev.viewport_bits == [self.viewport.0.to_bits(), self.viewport.1.to_bits()]
            && prev.window_scale_bits == self.window_scale().to_bits()
            && prev.text_emit_key == self.text.emit_key()
            && prev.atlas_rasterized == self.text.atlas.rasterized()
            && prev.atlas_resets == self.text.atlas.resets()
            && prev.outlines_gen == self.text.atlas.outlines.generation()
            && prev.icon_swap_id == crate::text::icon::swap_id() as u64
            && prev.image_max_side == crate::pixels::max_side()
            && prev.image_layout_gen == self.images.layout_gen()
    }

    /// Order-independent mix of every scrollport offset/slack/held state and single-line
    /// `input_scroll` offset.
    #[inline]
    #[doc(hidden)] pub fn compute_scroll_mix(&self) -> u64 {
        let mut scroll_mix = 0u64;
        for (&id, st) in &self.scroll.scrolls {
            let packed = (u64::from(st.held) << 32) | u64::from(st.slack.height().to_bits());
            let h = fx_step(
                fx_step(
                    fx_step(fx_step(0, id.0), st.offset.to_bits()),
                    st.x.offset.to_bits(),
                ),
                packed,
            );
            scroll_mix = scroll_mix.wrapping_add(h);
        }
        if !self.edit.input_scroll.is_empty() {
            for (path, &off) in &self.edit.input_scroll {
                let mut sh = rune_motion::Fx::default();
                path.hash(&mut sh);
                sh.write_u32(off.to_bits());
                scroll_mix = scroll_mix.wrapping_add(sh.finish());
            }
        }
        scroll_mix
    }

    #[doc(hidden)] pub fn compute_idle_paint_stamp(&self) -> IdlePaintStamp {
        self.compute_idle_paint_stamp_with_scroll_mix(None)
    }

    #[doc(hidden)] pub fn compute_idle_paint_stamp_with_scroll_mix(
        &self,
        cached_scroll_mix: Option<u64>,
    ) -> IdlePaintStamp {
        let mut h = rune_motion::Fx::default();
        (
            self.paint.srgb_blend,
            self.transparent,
            self.track_marks,
            self.reduced_motion,
            self.host.system_reduced_transparency,
            self.env.system_dark,
            self.host.window_focused,
            self.host.nonactivating_overlay,
            self.host.window_resting,
            crate::runtime::hooks::paint::material_flags_bits(&self.paint),
            self.paint.max_native_materials(),
            self.text.smoothing,
        )
            .hash(&mut h);
        (
            self.time_scale.to_bits(),
            self.text.font_smoothing(),
            self.text.text_tuning().key_bits(),
            self.host.page.is_some(),
            self.images.animated_images_paused(),
            self.host.system_invert_colors,
            self.host.blur_allowed(),
        )
            .hash(&mut h);
        let (page_win_top, page_win_h) = self.page_window();
        for v in [
            self.root_y_offset(),
            self.page_scroll_y(),
            page_win_top,
            page_win_h,
        ] {
            h.write_u32(v.to_bits());
        }
        for c in self.clear_color() {
            h.write_u32(c.to_bits());
        }
        self.kbd.focus.path().hash(&mut h);
        self.kbd.focus_gen.hash(&mut h);
        self.kbd.armed_space.node().map(|id| id.0).hash(&mut h);
        (
            self.kbd.focus.keyboard(),
            self.kbd.focus.shown(),
            self.kbd.focus.entered_by_keys(),
            self.kbd.focus.hovered(),
            self.default_ring_owner(),
            self.active_modal(),
            self.commit.defaults.force_focus_rings,
        )
            .hash(&mut h);
        if let Some(ring) = self.commit.defaults.focus_ring {
            let c = ring.color;
            [ring.width, ring.offset, c.r, c.g, c.b, c.a]
                .map(f32::to_bits)
                .hash(&mut h);
        }
        self.commit
            .defaults
            .foreground
            .map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits))
            .hash(&mut h);
        self.commit.defaults.marks.hash(&mut h);
        self.pointer.left().hash(&mut h);
        self.pointer.hovers().hash(&mut h);
        self.pointer.hover_held().hash(&mut h);
        self.pointer.hover_hold_released().hash(&mut h);
        if let Some((id, link)) = self.hovered_link() {
            h.write_u8(1);
            h.write_u64(id.0);
            link.hash(&mut h);
        } else {
            h.write_u8(0);
        }
        if let Some((id, span)) = self.hovered_span_hover() {
            h.write_u8(1);
            h.write_u64(id.0);
            span.hash(&mut h);
        } else {
            h.write_u8(0);
        }
        self.pointer.hash_help_paint_state(&mut h);
        self.edit.link_focus().hash(&mut h);
        if let Some(dc) = self.edit.text_drag.drop_caret() {
            h.write_u8(1);
            dc.path.hash(&mut h);
            dc.byte.hash(&mut h);
            matches!(dc.side, crate::text::Affinity::Upstream).hash(&mut h);
        } else {
            h.write_u8(0);
        }
        matches!(self.edit.selectable.affinity, crate::text::Affinity::Upstream).hash(&mut h);
        if let Some(sel) = self.edit.selectable.phase.selection() {
            h.write_u8(1);
            sel.path.hash(&mut h);
            sel.content.len().hash(&mut h);
            sel.anchor.hash(&mut h);
            sel.focus.hash(&mut h);
            sel.between.hash(&mut h);
            if let Some(far) = sel.far.as_ref() {
                h.write_u8(1);
                far.path.hash(&mut h);
                far.content.len().hash(&mut h);
            } else {
                h.write_u8(0);
            }
        } else {
            h.write_u8(0);
        }
        for keep in self.scroll.requests.keeps() {
            h.write_u8(1);
            keep.path.hash(&mut h);
            keep.viewport.hash(&mut h);
            h.write_u32(keep.was.to_bits());
            keep.explicit.hash(&mut h);
            if let Some(hold) = &keep.hold {
                h.write_u8(1);
                hold.path.hash(&mut h);
                h.write_u32(hold.inset.to_bits());
                hold.just_finished_give.hash(&mut h);
                hold.just_finished_shut_frames.hash(&mut h);
            } else {
                h.write_u8(0);
            }
        }
        h.write_u8(0);

        let scroll_mix = cached_scroll_mix.unwrap_or_else(|| self.compute_scroll_mix());
        let caret_blink_stamp = self.compute_caret_blink_stamp();
        let active_shape_hash = self.active_shape_hash(false);

        IdlePaintStamp {
            commits: self.commit.commits,
            nodes_gen: self.tree.nodes_gen(),
            node_count: self.tree.live_len(),
            build_gen: self.tree.build_gen,
            text_fill_gen: self.tree.text_fill_gen,
            live_paint_text_gen: self.frame.live_paint_text_gen,
            live_layout_gen: self.frame.live_layout_gen,
            composition_gen: self.edit.composition_gen,
            touch_selection_rev: self.edit.touch_selection_rev,
            scale_bits: self.env.scale.to_bits(),
            viewport_bits: [self.viewport.0.to_bits(), self.viewport.1.to_bits()],
            window_scale_bits: self.window_scale().to_bits(),
            text_emit_key: self.text.emit_key(),
            atlas_rasterized: self.text.atlas.rasterized(),
            atlas_resets: self.text.atlas.resets(),
            outlines_gen: self.text.atlas.outlines.generation(),
            icon_swap_id: crate::text::icon::swap_id() as u64,
            image_max_side: crate::pixels::max_side(),
            image_layout_gen: self.images.layout_gen(),
            active_shape_hash,
            caret_blink_stamp,
            scroll_mix,
            state_hash: h.finish(),
        }
    }

    #[doc(hidden)] pub fn compute_caret_blink_stamp(&self) -> u64 {
        let mut bh = rune_motion::Fx::default();
        if self.paint.caret_offloaded()
            && let Some((target, started)) = self.edit.caret_blink.hard_state()
        {
            bh.write_u8(2);
            target.hash(&mut bh);
            bh.write_u64(started.to_bits());
            let timeout = crate::runtime::selection::blink::idle_timeout_secs();
            bh.write_u64(timeout.to_bits());
            (self.clock >= started + timeout).hash(&mut bh);
        } else {
            bh.write_u8(1);
            bh.write_u64(self.edit.caret_blink.paint_stamp());
        }
        self.paint.native_carets.hash(&mut bh);
        let blink_eligible = self.caret_blink_eligible();
        blink_eligible.hash(&mut bh);
        (blink_eligible && !self.reduced_motion).hash(&mut bh);
        self.caret_window_focused().hash(&mut bh);
        if let Some(timing) = self.host.system_caret_blink {
            let (on, off) = timing.as_secs_pair();
            bh.write_u8(1);
            bh.write_u64(on.to_bits());
            bh.write_u64(off.to_bits());
        } else {
            bh.write_u8(0);
        }
        bh.finish()
    }

    #[doc(hidden)] pub fn active_shape_hash(&self, painted: bool) -> u64 {
        if !self.tree.has_versioned_shapes() {
            return 0;
        }
        let mut sh = rune_motion::Fx::default();
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(n) = self.tree.get_node(i)
                && let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref())
                && sb.is_active()
            {
                sh.write_u64(n.id.0);
                if painted {
                    match crate::runtime::hooks::paint::shape_painted_rev(self, n.id, n.epoch) {
                        Some(rev) => {
                            sh.write_u8(1);
                            sh.write_u64(rev);
                        }
                        None => sh.write_u8(0),
                    }
                } else {
                    sh.write_u8(1);
                    sh.write_u64(sb.current_rev());
                }
            }
        }
        sh.finish()
    }

    /// Captures the pre-step [`IdlePaintStamp`] and mutable stamp counters before `loop_step` or
    /// `paint_cycle_tick` mutates slots so only deltas produced inside the step are reconciled
    /// (external mutations still fail closed).
    #[inline]
    #[doc(hidden)] pub fn idle_stamp_loop_snapshot(&self) -> LoopStepStampSnapshot {
        LoopStepStampSnapshot {
            saved_stamp: crate::runtime::hooks::paint::idle_stamp(&self.paint),
            atlas_rasterized: self.text.atlas.rasterized(),
            outlines_gen: self.text.atlas.outlines.generation(),
            caret_blink_stamp: self.compute_caret_blink_stamp(),
        }
    }

    /// Reconciles `self.paint.fast.idle_stamp` after a successful `loop_step` or
    /// `paint_cycle_tick` (O(1) without shape splices, or O(versioned_shapes) when refreshing
    /// `active_shape_hash`), updating ONLY fields that the step actually mutated and applied to
    /// `self.instances` (never masking external `icon_swap_id`, `atlas_resets`, `prepare_text`, or
    /// focus/timing changes).
    #[doc(hidden)] pub fn sync_idle_stamp_after_loop_step(
        &mut self,
        snap: LoopStepStampSnapshot,
        applied_caret_pulse: bool,
        applied_shape_splice: bool,
    ) {
        // `apply_loop_shape_splices` conservatively clears `idle_stamp`; restore the pre-splice
        // stamp so we can refresh its exact reconciled `active_shape_hash` in place.
        let mut prev = match crate::runtime::hooks::paint::idle_stamp(&self.paint) {
            Some(prev) => prev,
            None if applied_shape_splice => match snap.saved_stamp {
                Some(saved) => saved,
                None => return,
            },
            None => return,
        };
        let atlas_after = self.text.atlas.rasterized();
        if atlas_after != snap.atlas_rasterized && prev.atlas_rasterized == snap.atlas_rasterized {
            prev.atlas_rasterized = atlas_after;
        }
        let outlines_after = self.text.atlas.outlines.generation();
        if outlines_after != snap.outlines_gen && prev.outlines_gen == snap.outlines_gen {
            prev.outlines_gen = outlines_after;
        }
        if applied_caret_pulse && prev.caret_blink_stamp == snap.caret_blink_stamp {
            prev.caret_blink_stamp = self.compute_caret_blink_stamp();
        }
        if applied_shape_splice {
            prev.active_shape_hash = self.active_shape_hash(true);
        }
        crate::runtime::hooks::paint::set_idle_stamp(&mut self.paint, Some(prev));
    }
}

/// Pre-step snapshot of [`IdlePaintStamp`] and mutable atlas/caret counters paired with
/// [`RuntimeCore::sync_idle_stamp_after_loop_step`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LoopStepStampSnapshot {
    saved_stamp: Option<IdlePaintStamp>,
    atlas_rasterized: u64,
    outlines_gen: u64,
    caret_blink_stamp: u64,
}
