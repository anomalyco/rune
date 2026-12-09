//! Dropping detached nodes and pruning per-node tables across commits and finished exits.

use super::*;

/// Reveal states kept for texts that left the tree, newest first: a keyed child that comes back
/// under its old path still shows its words (r349). One that never comes back would otherwise
/// keep its entry, and its path, for the window's life, so only this many stay and the oldest
/// leave.
pub(in crate::runtime) const REVEALS_KEPT: usize = 64;

impl RuntimeCore {
    /// Forgets the ids of paths that left with nothing kept under their id, so a session that
    /// mounts many distinct keys (a long virtual list scrolled end to end) doesn't keep them all.
    /// A path whose id still holds scroll, growth or reveal state keeps it, so it comes back
    /// with that state as before.
    pub(in crate::runtime) fn prune_path_ids(&mut self) {
        if self.tree.path_ids.len() <= self.tree.node_index.len() { return; }
        let Self { tree, scroll, motion, .. } = self;
        tree.path_ids.retain(|_, id| {
            tree.node_index.contains_key(id) || scroll.scrolls.contains_key(id) || motion.stacks.contains_key(id) || motion.grows.contains_key(id) || motion.has_reveal(*id)
        });
    }

    /// Recomputes node-derived presence flags in a single pass over `self.nodes`.
    /// Returns whether any node has a loop spec.
    pub(in crate::runtime) fn refresh_node_flags(&mut self) -> bool {
        let (mut dissolve, mut cache, mut pix, mut drawn_ly, mut mount, mut key_up, mut any_press, mut link_hover, mut pointer_lock, mut sticky, mut raise, mut any_loop) =
            (false, false, false, false, false, false, false, false, false, false, false, false);
        let (mut ordered, mut above, mut link_help, mut icon_help, mut text_help, mut hover_alone, mut hover_share, mut hover_change, mut group_motion, mut hover_or_press, mut live_pixels, mut disabled) =
            (false, false, false, false, false, false, false, false, false, false, false, false);
        let (mut explicit_cursor, mut hover_scale, mut group_scale, mut has_portal) = (false, false, false, false);
        let mut versioned_shape_nodes = std::mem::take(&mut self.tree.versioned_shape_nodes);
        versioned_shape_nodes.clear();
        let mut input_indices = std::mem::take(&mut self.tree.input_indices);
        input_indices.clear();
        let mut fade_stops: Option<[f32; 2]> = None;
        for (node_idx, n) in self.tree.nodes.iter().enumerate() {
            input_indices.preorder &= n.parent().is_none_or(|p| p < node_idx);
            dissolve |= n.vis_flags.blend() == crate::render::Blend::PlusLighter;
            cache |= n.vis_flags.cache();
            if let Some(c) = n.cold.get() {
                disabled |= c.a11y.disabled;
                if let Some(r) = c.rare.get() {
                    if r.input.is_some() {
                        input_indices.inputs.push(node_idx);
                    }
                    pix |= r.pixel_aspect.is_some();
                    sticky |= r.sticky.as_deref().is_some_and(crate::el::Sticky::has_edge);
                    if let Some(a) = r.above.as_ref() {
                        above = true;
                        if !a.backdrop {
                            input_indices.above_overlays.push(node_idx);
                        }
                    }
                    if r.portal.as_deref().is_some_and(|p| p.meta.is_some()) {
                        has_portal = true;
                        input_indices.portal_roots.push(node_idx);
                    }
                    any_loop |= r.looping.is_some();
                }
            }
            let mut press_hand = false;
            let mut has_on_press = false;
            if let Some(h) = n.handlers.get() {
                drawn_ly |= h.on_drawn_layout.is_some() || h.on_visible.is_some() || h.on_intersection.is_some() || h.drawn_rect.is_some();
                mount |= h.on_mount.is_some();
                key_up |= h.key_layer_up.is_some();
                if h.key_layer.is_some() || h.key_layer_up.is_some() {
                    input_indices.key_layers.push(node_idx);
                }
                if h.on_escape.is_some() {
                    input_indices.escape_nodes.push(node_idx);
                }
                if h.on_any_press.is_some() {
                    any_press = true;
                    input_indices.any_press_nodes.push(node_idx);
                }
                if h.modal.is_some() {
                    input_indices.modal_nodes.push(node_idx);
                }
                input_indices.has_pointer_move |= h.on_pointer_move.is_some();
                has_on_press = h.on_press.is_some();
                pointer_lock |= h.pointer_lock.is_some();
                hover_change |= h.on_hover_change.is_some();
                press_hand = h.press_scale.is_some() || h.press_offset.is_some();
                if h.cursor.is_some() {
                    explicit_cursor |= Self::is_handlerless_explicit_cursor(n);
                }
            }
            let (mut vc_group_motion, mut vc_hover_paint, mut vc_press_paint, mut vc_scale) = (false, false, false, false);
            if let Some(vc) = n.vis.cold.get() {
                hover_alone |= vc.hover_alone;
                hover_share |= vc.hover_share.is_some();
                vc_group_motion = vc.group_motion.is_some();
                group_motion |= vc_group_motion;
                let (hs, gs) = (vc.hover_scale.is_some(), vc.group_scale.is_some());
                hover_scale |= hs;
                group_scale |= gs;
                vc_scale = hs || gs;
                vc_hover_paint = vc.hover_fill.is_some() || vc.hover_border.is_some() || vc.hover_brightness.is_some();
                vc_press_paint = vc.press_color.is_some() || vc.press_fill.is_some() || vc.press_border.is_some() || vc.press_brightness.is_some();
                live_pixels |= vc.pixels.is_some();
                if vc.shape_builder.as_ref().is_some_and(|sb| sb.is_versioned()) {
                    versioned_shape_nodes.push(node_idx);
                }
            }
            hover_or_press |= n.vis.hover().a > 0.0 || vc_hover_paint || n.vis_flags.hover_group() || n.vis.press().a > 0.0 || vc_press_paint || press_hand || vc_group_motion || vc_scale;
            if let Some(tc) = n.text_spec().and_then(|t| t.cold.get()) {
                link_hover |= tc.on_link_hover.is_some();
                link_help |= tc.links.iter().any(|l| l.help.is_some());
                icon_help |= tc.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some()));
                text_help |= !tc.helps.is_empty();
                live_pixels |= tc.pills.iter().any(crate::text::PillChip::has_image);
            }
            if let Some(f) = n.focus.get() {
                if f.key_up.is_some() {
                    key_up = true;
                    input_indices.key_up_nodes.push(node_idx);
                }
                if f.default && has_on_press {
                    input_indices.default_buttons.push(node_idx);
                }
            }
            raise |= n.vis_flags.raise();
            ordered |= n.vis.paint_order != 0;
            if let Some(packed) = n.scroll_edges.fade_style.packed_stops() {
                debug_assert!(
                    fade_stops.is_none_or(|prev| prev == packed),
                    "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {fade_stops:?} vs {packed:?}"
                );
                fade_stops = Some(packed);
            }
        }
        self.tree.has_dissolve = dissolve;
        self.tree.has_cache = cache;
        self.tree.has_pixel_aspect = pix;
        self.tree.has_drawn_layout = drawn_ly;
        self.tree.has_mount = mount;
        self.tree.has_key_up = key_up;
        self.tree.has_any_press = any_press;
        self.tree.has_link_hover = link_hover;
        self.tree.has_link_help = link_help;
        self.tree.has_icon_help = icon_help;
        self.tree.has_text_help = text_help;
        self.tree.has_pointer_lock = pointer_lock;
        self.tree.has_hover_alone = hover_alone;
        self.tree.has_hover_share = hover_share;
        self.tree.has_hover_change = hover_change;
        self.tree.has_group_motion = group_motion;
        self.tree.has_hover_scale = hover_scale;
        self.tree.has_group_scale = group_scale;
        self.tree.has_hover_or_press_visuals = hover_or_press;
        self.tree.has_live_pixels = live_pixels;
        input_indices.mark_fresh(self.tree.nodes_gen(), &self.tree.nodes);
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        self.tree.has_disabled = disabled;
        self.tree.has_explicit_cursor = explicit_cursor;
        self.tree.has_sticky = self.holding() || sticky;
        self.tree.has_raise = raise;
        self.tree.has_paint_order = ordered;
        self.tree.has_above = above;
        self.tree.has_portal = has_portal;
        self.tree.fade_stops = fade_stops.unwrap_or([0.0; 2]);
        any_loop
    }

    pub(in crate::runtime) fn prune_detached_tables(&mut self, prune_paths: bool) -> bool {
        let any_loop = self.refresh_node_flags();
        self.paint.prune_caches(self.tree.has_cache, &self.scene, &mut self.text.atlas.resident_caches);
        self.paint.prune_static_scales(&self.scene);
        let tracing = self.tracing();
        self.motion.prune_detached(&self.scene, &self.tree.node_index, REVEALS_KEPT, tracing);
        if !self.scroll.scrolls.is_empty() {
            self.scroll.scrolls.retain(|id, _| self.scene.contains(*id));
        }
        if !self.commit.virtuals.is_empty() {
            let mut detached = Vec::new();
            for path in self.commit.virtuals.keys() {
                let node = self.tree.path_ids.get(path.as_str())
                    .and_then(|id| self.tree.node_index.get(id))
                    .and_then(|&i| self.tree.nodes.get(i));
                if !node.is_some_and(|n| n.virtual_list()) {
                    detached.push((path.clone(), node.is_some()));
                }
            }
            for (path, reused_non_virtual) in detached {
                if let Some(list) = self.commit.virtuals.remove(&path)
                    && !reused_non_virtual
                {
                    self.commit.recent_virtuals.park(path, list);
                }
            }
        }
        {
            let Self { commit, tree, .. } = self;
            commit.recent_virtuals.drop_matching(|path| {
                tree.path_ids.get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| tree.nodes.get(i))
                    .is_some_and(|n| !n.virtual_list())
            });
        }
        if !self.commit.virtual_items.is_empty() {
            let Self { commit, tree, .. } = self;
            commit.virtual_items.retain_matching(|path| {
                tree.path_ids.get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| tree.nodes.get(i))
                    .is_some_and(|n| n.virtual_items())
            });
        }
        if !self.edit.input_scroll.is_empty() {
            let Self { edit, tree, .. } = self;
            edit.input_scroll.retain(|path, _| {
                tree.index_of_path(path)
                    .is_some_and(|i| tree.nodes[i].input.as_ref().is_some_and(|inp| inp.single_line))
            });
        }
        if prune_paths {
            self.prune_path_ids();
        }
        any_loop
    }

    pub(in crate::runtime) fn prune_exited(&mut self) {
        // Fills last commit's spare buffer and keeps this one as the next spare: a few thousand
        // nodes would otherwise grow a fresh Vec, megabytes, on every frame a node exits.
        self.nodes_replaced();
        let mut old = std::mem::replace(&mut self.tree.nodes, std::mem::take(&mut self.tree.spare_nodes));
        self.tree.nodes.clear();
        self.tree.nodes.reserve(old.len());
        let mut remap = std::mem::take(&mut self.commit.apply_scratch.remap);
        remap.clear();
        remap.resize(old.len(), None);
        self.tree.node_index.rebuild(old.len());
        for (old_idx, mut n) in old.drain(..).enumerate() {
            if !self.scene.contains(n.id) {
                self.hover_pruned(&n);
                self.motion.remove_reveal(n.id);
                continue;
            }
            n.set_parent(n.parent().and_then(|p| remap[p]));
            let idx = self.tree.nodes.len();
            remap[old_idx] = Some(idx);
            self.tree.node_index.insert(n.id, idx);
            self.tree.nodes.push(n);
        }
        self.tree.spare_nodes = old;
        self.commit.memo.on_prune(&remap);
        remap.clear();
        self.commit.apply_scratch.remap = remap;
        self.prune_detached_tables(false);
        if !self.paint.layer_paint_order().is_empty() || !self.motion.flying.is_empty() || self.tree.has_sticky || self.tree.has_raise || self.tree.has_paint_order || self.tree.has_above || self.tree.has_portal { self.update_layer_paint_order(); }
        self.refresh_modal_index();
        // A removed element's live sources (a `Pixels` stream) stop waking this window.
        if self.frame.has_live_subscriptions() {
            let keep = self.frame.live.dirty();
            self.subscribe_live();
            self.frame.live.pruned(keep);
        }
    }
}
