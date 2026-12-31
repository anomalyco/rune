//! Setup and teardown shared by each frame's paint walk.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

impl PaintBuildFinishFrameCoreExt for RuntimeCore {
    #[inline(never)]
    fn begin_paint_frame(&mut self, s: f32, retry: bool) -> PaintFrameInit {
        let masked_pass = self.paint.is_masked_snapshot_pass();
        let build_guard = if masked_pass {
            PaintBuildGuard::none()
        } else {
            PaintBuildGuard::enter(&self.paint.in_paint_build)
        };
        if !masked_pass {
            if retry {
                // Only `build.rs` spatial-spill aborts enter here (no glyph-atlas overflow callers).
                self.keep_reset_retry();
            } else {
                self.begin_upload_prefix_frame();
                self.keep_swap();
            }
            self.begin_spatial_frame(retry, [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s]);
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
                crate::runtime::paint::hooks::begin_stroke_frame();
                let mut pinned_pages = 0;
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
            self.paint.element_shaders.clear(); self.paint.layer_masks.clear(); self.paint.layer_motion_blurs.clear(); self.paint.layer_scroll_fade_blurs.clear(); self.paint.layer_drop_shadows.clear(); self.paint.layer_render_effects.clear(); self.paint.backdrop_filters.clear(); self.paint.effect_backdrops.clear(); self.paint.presence_blur_cohort.clear(); self.paint.open_sfb_exempt.clear(); self.paint.spatial.rigid.motion_quads.clear();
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
        let n_nodes = self.tree.slot_cap();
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
        self.edit.ime_private = false;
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
        let mut tree_order = self.paint.needs_tree_order();
        if !masked_pass {
            self.paint.fast.or_insert().begin_build(tree_order);
            self.keep_begin(tree_order, vp, default_ring, &sel_ranges, &mark_ranges);
            let refreshed = self.paint.needs_tree_order();
            if refreshed != tree_order {
                tree_order = refreshed;
                self.paint.fast.or_insert().last_build_tree_order = tree_order;
            }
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
            build_guard,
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
        crate::runtime::paint::hooks::end_stroke_frame();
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
        // Snapshot `RigidTranslate` descendant baselines (including `tracks_fp`) before
        // `refresh_hover_for_build`, `land_unseen_entrances`, and `update_interaction` mutate
        // `self.scene` for the next frame, so `reconcile_rigid_scopes` compares against what
        // was actually painted into `PaintKeep`.
        if !self.paint.spatial.rigid.scopes.is_empty() && self.paint.spatial.is_active_entries() {
            self.snapshot_spatial_rigid_scopes(self.env.scale);
        }
        let vp = [0.0, 0.0, self.viewport.0 * self.env.scale, self.viewport.1 * self.env.scale];
        if !self.paint.spatial.is_active_entries() { self.record_scroll_slots(vp); }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        self.record_offset_slots(vp);
        self.prune_versioned_shape_slots();
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        self.prune_direct_fill_slots();
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        self.prune_live_text_slots();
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
        self.hit
            .finish_frame_packed_hits(self.tree.nodes_gen(), self.commit.commit_gen());
        let was_built = self.tree.built && self.tree.built_matches();
        let hit_changed = self.update_hit_geom_gens(was_built);
        // A moving chip can enter a stationary pointer. Re-evaluate against this frame's
        // geometry without inventing pointer-move or drag events on animation frames. Tooltips
        // follow the hold this decides.
        let skip_interaction = !hit_changed && was_built && !self.needs_build_interaction();
        let track_link = !skip_interaction && !self.paint.is_snapshot() && self.pointer.pos.is_some();
        let prev_link = track_link.then(|| self.hovered_link()).flatten();
        let prev_span_hover = track_link.then(|| self.hovered_span_hover()).flatten();
        let queued = self.frame.queue.len();
        let held = if skip_interaction {
            None
        } else {
            self.pointer.pos.map(|(x, y)| self.refresh_hover_for_build(x, y))
        };
        let link_changed = track_link && (self.hovered_link() != prev_link || self.hovered_span_hover() != prev_span_hover);
        if link_changed {
            // Link hover paint reads `pointer.hovered` during the walk above; when hover refresh
            // flips the hovered link without an `on_link_hover` handler or hover-group track,
            // force a follow-up paint so `IdlePaintStamp` is not stamped over the stale frame.
            self.paint.repaint_pending = true;
        }
        if !skip_interaction {
            self.frame.queue.observe_since(queued);
        }
        self.update_help();
        // `build()` exits without popping `active_stack` after the final node; clear it (and any
        // leftover `pretagged` span) before post-walk overlays such as the drag preview emit.
        self.paint.spatial.active_stack.clear();
        self.paint.spatial.pretagged = (0, 0..0);
        if self.paint.is_snapshot() {
            self.snapshot_drag_preview();
        } else {
            #[cfg(any(feature = "app-drag", test, feature = "test-helpers"))]
            if crate::app_drag::peek_global().is_some() {
                self.paint_app_drag_preview();
            } else {
                self.pointer.app_drag.preview.clear_drawn();
            }
            #[cfg(not(any(feature = "app-drag", test, feature = "test-helpers")))]
            self.pointer.app_drag.preview.clear_drawn();
        }
        self.resolve_native_view_occluders();
        self.resolve_ca_dot_cycles(&mut ambient);
        self.resolve_ca_carets();
        self.tree.built = true;
        if self.scroll.scoped_anchors_skipped {
            self.scroll.clear_scoped_anchor_skips();
        }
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
        let build_changed = self.frame.queue.len() > queued || interaction || link_changed;
        if build_changed {
            self.paint.fast.or_insert().last_build_interaction = true;
        } else if let Some(fast) = self.paint.fast.get_mut() {
            fast.last_build_interaction = false;
        }
        self.paint.spatial.frame_enabled = false;
        if !self.paint.spatial.is_empty() {
            self.finish_spatial_frame(self.env.scale, vp, build_changed);
        }
        build_changed
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildFinishFrameCoreExt {
    fn begin_paint_frame(&mut self, s: f32, retry: bool) -> PaintFrameInit;
    fn finish_paint_frame(&mut self, layers: Vec<(usize, usize, usize)>, active_cache: Option<ActiveCache>, glyph_count: usize, video_signature: u64, ambient: Option<f64>) -> bool;
}

#[doc(hidden)] pub use crate::runtime::paint::state::{StickyFrameIter, StickyFrameTable};
