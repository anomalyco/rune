//! Setup and teardown shared by each frame's paint walk.

use super::*;

impl RuntimeCore {
    #[inline(always)]
    pub(in crate::runtime::paint::build) fn begin_paint_frame(&mut self, s: f32, retry: bool) -> PaintFrameInit {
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
            if !retry {
                // Quads a text hasn't drawn with for a while go, with the layouts they hold.
                self.paint.text_quads.begin_frame();
                self.paint.gradient_glyphs.begin_frame();
                let mut pinned_pages = self.paint.pinned_retained_glyph_pages();
                let pin_outlines = !self.motion.flights().is_empty() || self.paint.keep.prev_has_outlines;
                for f in self.motion.flights() {
                    for q in &f.glyphs {
                        if q.params[1] == KIND_GLYPH {
                            pinned_pages |= 1u32 << (q.params[2] as u32).min(31);
                        }
                    }
                }
                if !self.paint.is_snapshot()
                    && let Some(after) = self.text.begin_frame_with_pins(pinned_pages, pin_outlines)
                {
                    self.schedule_wakes([after]);
                }
            }
            self.marks.clear();
            self.paint.icon_aprons.clear();
            if !self.paint.pixel_probes.is_empty() { self.paint.pixel_probes.clear(); }
            self.surfaces.clear();
            self.paint.clear_materials();
            self.paint.clear_web_images();
            self.paint.clear_native_views();
            self.paint.clear_dot_cycles();
            self.hit.clear_frame_hits();
            self.hit.clear_help_hits();
            self.clear_drop_hits();
            self.motion.reset_loops_active();
            self.paint.scale_frame = None;
            self.paint.videos_active = false;
            self.paint.shader_clocks_active = false;
            self.paint.element_shaders.clear(); self.paint.layer_masks.clear(); self.paint.layer_motion_blurs.clear(); self.paint.layer_scroll_fade_blurs.clear(); self.paint.backdrop_filters.clear(); self.paint.open_sfb_exempt.clear();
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
                None => crate::video::Clock::Virtual(self.clock),
                Some(_) => crate::video::Clock::Display(self.frame.frame_target().filter(|t| *t > now).unwrap_or(now)),
            }
        };
        #[cfg(not(feature = "media"))]
        let video_clock = super::VideoClock;
        let video_signature = 0u64;
        let n_nodes = self.tree.nodes.len();
        self.paint.snapshot_reset_pass(n_nodes);
        self.paint.inh_scratch.clear();
        self.paint.inh_cold.clear();
        self.paint.turn_scratch.clear();
        self.paint.unturned_drawn.clear();
        self.paint.self_origin_delta.clear();
        self.paint.offset_snap_now.clear();
        if !masked_pass {
            self.pointer.flight_rests_mut().clear();
        }
        self.paint.inh_scratch.resize(n_nodes, Inh::default());
        self.paint.drawn.clear();
        self.paint.drawn.resize(n_nodes, [0.0; 4]);
        self.paint.drawn_scale.clear();
        self.paint.seen.clear_and_resize(n_nodes);
        self.scroll.stuck.clear();
        self.scroll.sticky_bands.clear();
        self.scroll.sticky_frame.clear();
        if self.tree.has_sticky {
            self.scroll.stuck.resize(n_nodes, [0.0; 2]);
            self.scroll.sticky_frame.resize(n_nodes, sticky::UNBOUNDED);
        }
        let sel_ranges = self.painted_selection_ranges();
        let mark_ranges = self.mark_ranges();
        self.ime_area = None;
        self.edit.ime_option_as_alt = crate::OptionAsAlt::None;
        self.edit.ime_purpose = crate::ImePurpose::Normal;
        let now = self.t;
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let glyph_count = 0usize;
        let ambient: Option<f32> = None;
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
            self.paint.fast.begin_build(tree_order);
            self.keep_begin(tree_order, vp, default_ring, &sel_ranges, &mark_ranges);
        }
        let active_cache: Option<ActiveCache> = None;
        if retry {
            self.paint.pixel_snap.reset_pass();
        } else {
            self.paint.pixel_snap.begin_frame(self.t, [vp[2], vp[3]]);
        }
        self.paint.pixel_snap.set_settled(self.settled);
        self.paint.pixel_snap.set_reduced_motion(self.reduced_motion);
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

    #[inline(always)]
    pub(in crate::runtime::paint::build) fn finish_paint_frame(
        &mut self,
        mut layers: Vec<(usize, usize, usize)>,
        mut active_cache: Option<ActiveCache>,
        mut glyph_count: usize,
        video_signature: u64,
        mut ambient: Option<f32>,
    ) -> bool {
        if self.paint.is_masked_snapshot_pass() {
            self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
            self.paint.layer_scratch = layers;
            self.snapshot_drag_preview();
            return false;
        }
        if !self.paint.caret_blink_seen {
            self.edit.caret_blink.deactivate();
        }
        if !self.paint.icon_anim_clocks.is_empty() {
            let tree = &self.tree;
            self.paint.icon_anim_clocks.retain(|&(id, scope_id, icon_key), _| {
                let Some(&idx) = tree.node_index.get(&id) else { return false };
                let n = &tree.nodes[idx];
                if scope_id == id.0 {
                    return n.vis.icon.as_ref().is_some_and(|(ic, _)| ic.cache_key() == icon_key);
                }
                // Paragraph-split (`ISOLATE`) and middle-elided chip pills paint with shifted byte
                // offsets in `scope_id`, so retain live pill clocks by `(id, icon_key)`.
                n.text().is_some_and(|t| {
                    t.cold.pills.iter().any(|p| {
                        p.icon.is_some_and(|ic| {
                            crate::text::IconCacheKey::Static(ic as *const crate::text::Icon as usize) == icon_key
                        })
                    })
                })
            });
        }
        if !self.paint.last_anchor_targets.is_empty() {
            self.paint.last_anchor_targets.retain(|id, _| self.tree.node_index.contains_key(id));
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
            self.paint.material_fallback_warned = true;
            let fallen = self.paint.material_fallbacks.len();
            let total = self.paint.materials.len() + fallen;
            eprintln!("{}", crate::system_material::fallback_notice(fallen, total, self.paint.max_native_materials));
        }
        self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
        self.paint.layer_scratch = layers;
        self.finish_retained_paint();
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
        if self.paint.is_snapshot() { self.snapshot_drag_preview(); } else { self.paint_app_drag_preview(); }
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
        self.ambient = ambient;
        // A live transform can change hover paint with no handler and no running spring.
        // Retarget from the new geometry and schedule the frame that samples that paint. A
        // commit that moved the indices left keyboard focus hover (`El::hover_group`) to
        // this pass too.
        let interaction = !skip_interaction
            && (self.pointer.pos.is_some() || self.kbd.focus.keyboard() || !self.pointer.active_tracks_empty() || self.pointer.captured())
            && self.update_interaction(held);
        let build_changed = self.frame.queue.len() > queued || interaction;
        self.paint.fast.last_build_interaction = build_changed;
        build_changed
    }
}
