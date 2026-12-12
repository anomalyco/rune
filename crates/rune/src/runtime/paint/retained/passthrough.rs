//! Zero-penalty pass-through checks and late demotion for stationary scrollports that fail
//! `PoseOnly` invariants, ensuring ineligible frames never block `upload_prefix`, `loop_step`, or
//! `ScrollBlit`.

#![forbid(unsafe_code)]

use rune_motion::Vec2;

use crate::present::{
    CapturedLayer, ClampedEdges, ClipProvenance, CompositingMode, FallbackReason, LayerSample,
    LayerTraits, OpenRetainedCapture, PaintedCoverage, PresentRect, RetainedLayerSpec,
    TargetGeneration, append_sampled_layer_instances,
};
use crate::runtime::RuntimeCore;

impl RuntimeCore {
    /// Returns `true` when a real scrollport (`node.scroll.is_some()`) has no active presenter
    /// scroll impulse or presenter-owned motion (its `ScrollState` already bakes the authoritative
    /// scroll offset directly into pass-through paint).
    #[inline]
    pub(super) fn retained_presenter_scroll_idle(&self, spec: &RetainedLayerSpec) -> bool {
        spec.scroll_impulse.is_none()
            && self
                .paint
                .present
                .as_deref()
                .is_none_or(|b| !b.fallback_pose_for(spec).has_active_motion)
    }

    /// Pre-paint check for whether `vp_idx`'s attached declarative `scroll_chrome` cannot certify
    /// on this frame (e.g. unrevealed `Phase::Hidden` overlay bar on an overflowing viewport,
    /// mid-fade animation, non-native style, 2-axis `scroll-bar-x` twin, or user `on_scroll_offset`).
    ///
    /// Letting stationary scrollports skip capture up front keeps `PaintKeep`, `upload_prefix`,
    /// `loop_step`, and `ScrollBlit` completely untouched on ineligible frames.
    pub(super) fn scroll_chrome_blocks_open(&self, vp_idx: usize) -> bool {
        let vp_node = &self.tree.nodes[vp_idx];
        let Some(driver) = vp_node
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.as_ref())
        else {
            return false;
        };
        if vp_node.hidden()
            || vp_node.inert()
            || self.subtree_exiting(vp_idx)
            || vp_node
                .handlers
                .get()
                .is_some_and(|h| h.on_scroll_offset.is_some())
        {
            return true;
        }
        let Some(st) = self.scroll.scrolls.get(&vp_node.id) else {
            return true;
        };
        if st.slack.height().abs() > 1e-5 {
            return true;
        }
        let Some(snap) = driver.snapshot_vertical_native(self.now_clock()) else {
            return true;
        };
        if self.scroll_chrome_animating(vp_idx) {
            return true;
        }
        if !snap.visible {
            let sp = &snap.spec;
            let len = sp.viewport_size[1] - sp.top_offset - 2.0 * sp.inset;
            let shows = sp.max_scroll[1].max(0.0) > 0.5 && len >= sp.min_thumb;
            if shows {
                return true;
            }
        }
        if let Some(outer_idx) = vp_node.parent() {
            let n_nodes = self.tree.nodes.len();
            for j in (outer_idx + 1)..n_nodes {
                if !self.is_descendant_of(j, outer_idx) {
                    break;
                }
                if self.tree.nodes[j].parent() == Some(outer_idx)
                    && self.tree.nodes[j].key.as_deref() == Some("scroll-bar-x")
                {
                    return true;
                }
            }
        }
        false
    }

    /// Routes an ineligible stationary scrollport directly to a zero-feedback pass-through
    /// `CapturedLayer::Fallback` before capture opens, returning `true` when handled.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_passthrough_ineligible_scrollport_open(
        &mut self,
        node_index: usize,
        spec: &RetainedLayerSpec,
        stationary_scrollport: bool,
        has_pose_blocking_descendants: bool,
        layer_depth: usize,
        duplicate_id: bool,
    ) -> bool {
        if !stationary_scrollport
            || !self.retained_presenter_scroll_idle(spec)
            || !(has_pose_blocking_descendants
                || layer_depth > 0
                || self.scroll_chrome_blocks_open(node_index))
        {
            return false;
        }
        let bridge = self.ensure_present_bridge(false);
        let pose = bridge.fallback_pose_for(spec);
        bridge.frame_captures.push(CapturedLayer::Fallback {
            id: spec.id,
            traits: LayerTraits::SUPPORTED_2D,
            reason: FallbackReason::StickyOverlap,
            pose,
            duplicate_id,
        });
        true
    }

    /// Returns `true` when a just-captured stationary scrollport failed post-paint `PoseOnly`
    /// invariants and should route to pass-through `Fallback` instead of `CapturedLayer::Eligible`.
    #[inline]
    pub(super) fn should_passthrough_ineligible_scrollport_close(
        &self,
        cap: &OpenRetainedCapture,
        cov: &PaintedCoverage,
    ) -> bool {
        cap.fixed_viewport_box
            && self.retained_presenter_scroll_idle(&cap.spec)
            && (cov.has_pose_blocking_descendants
                || cov.has_inner_layers_or_effects
                || cov.enclosing_layer_depth > 0
                || cov.clip_provenance != ClipProvenance::ProvenFixedRect)
    }

    /// Demotes a stationary scrollport capture that failed post-paint scroll-chrome certification
    /// back into the base instance and hit streams as a zero-feedback pass-through `Fallback`.
    pub(super) fn demote_ineligible_scrollport_capture(&mut self, idx: usize) {
        let Some((spec, content)) = self.paint.present.as_deref_mut().and_then(|p| {
            let (id, pose) = match p.frame_captures.get(idx)? {
                CapturedLayer::Eligible { spec, .. } => (spec.id, p.fallback_pose_for(spec)),
                CapturedLayer::Fallback { .. } => return None,
            };
            let placeholder = CapturedLayer::Fallback {
                id,
                traits: LayerTraits::SUPPORTED_2D,
                reason: FallbackReason::StickyOverlap,
                pose,
                duplicate_id: false,
            };
            match core::mem::replace(&mut p.frame_captures[idx], placeholder) {
                CapturedLayer::Eligible { spec, content } => Some((spec, content)),
                CapturedLayer::Fallback { .. } => None,
            }
        }) else {
            return;
        };
        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let visible_bounds = content.base_bounds.intersect(content.base_clip);
        let sample = LayerSample {
            id: spec.id,
            content_id: Some(content.key.0),
            generation: TargetGeneration(1),
            local_bounds: content.base_bounds,
            screen_bounds: content.base_bounds,
            clip_rect: content.base_clip,
            visible_bounds,
            translation: Vec2::ZERO,
            snapped_translation: Vec2::ZERO,
            translation_velocity: Vec2::ZERO,
            scroll_offset: content.base_scroll_offset,
            snapped_scroll_offset: content.base_scroll_offset,
            scroll_velocity: Vec2::ZERO,
            populated_scroll: spec.scroll.map(|sc| sc.populated),
            clamped_edges: ClampedEdges::NONE,
            opacity: 1.0,
            compositing: CompositingMode::Direct,
            has_active_motion: false,
            pinned_for_composition: false,
        };
        let mut spliced = Vec::with_capacity(content.instances.len());
        let mut spliced_marks = self
            .track_marks
            .then(|| Vec::with_capacity(content.instances.len()));
        let inserted = append_sampled_layer_instances(
            &sample,
            &content,
            vp,
            content.dpi_scale,
            &mut spliced,
            spliced_marks.as_mut(),
        );
        let z_slot = content.z_slot.min(self.instances.len());
        if inserted > 0 {
            self.instances.splice(z_slot..z_slot, spliced);
            if let Some(m) = spliced_marks {
                let ms = z_slot.min(self.marks.len());
                self.marks.splice(ms..ms, m);
            }
            let add_u32 = inserted as u32;
            #[cfg(feature = "media")]
            for (si, surf) in self.surfaces.iter_mut().enumerate() {
                if (surf.before_instance as usize) > z_slot
                    || ((surf.before_instance as usize) == z_slot && si >= content.surface_slot)
                {
                    surf.before_instance = surf.before_instance.saturating_add(add_u32);
                }
            }
            for sh in &mut self.paint.element_shaders {
                if sh.layer_instance as usize >= z_slot {
                    sh.layer_instance = sh.layer_instance.saturating_add(add_u32);
                }
            }
            for m in &mut self.paint.layer_masks {
                if m.layer_instance as usize >= z_slot {
                    m.layer_instance = m.layer_instance.saturating_add(add_u32);
                }
            }
            for ds in &mut self.paint.layer_drop_shadows {
                ds.shift_instances_from(z_slot as u32, add_u32);
            }
            for bf in &mut self.paint.backdrop_filters {
                if bf.instance as usize >= z_slot {
                    bf.instance = bf.instance.saturating_add(add_u32);
                }
            }
        }
        let eff_clip = visible_bounds.and_then(|v| v.intersect(vp));
        let ox = content.base_bounds.x - content.base_scroll_offset.x;
        let oy = content.base_bounds.y - content.base_scroll_offset.y;
        let to_world = |local: PresentRect| -> Option<[f32; 4]> {
            let clip = eff_clip?;
            PresentRect::new(ox + local.x, oy + local.y, local.w, local.h)
                .intersect(clip)
                .map(PresentRect::edges)
        };
        let hit_slot = content.hit_slot.min(self.hit.hits.len());
        let restored_hits: Vec<_> = content
            .targets
            .iter()
            .filter_map(|t| to_world(t.local_rect).map(|r| (t.node_id, r)))
            .collect();
        let added_hits = restored_hits.len();
        self.hit.hits.splice(hit_slot..hit_slot, restored_hits);
        let wheel_slot = content.wheel_slot.min(self.hit.wheel_hits.len());
        let restored_wheel: Vec<_> = content
            .wheel_targets
            .iter()
            .filter_map(|&(id, lr)| to_world(lr).map(|r| (id, r)))
            .collect();
        let added_wheel = restored_wheel.len();
        self.hit
            .wheel_hits
            .splice(wheel_slot..wheel_slot, restored_wheel);
        let help_slot = content.help_slot.min(self.hit.help_hits.len());
        let restored_help: Vec<_> = content
            .help_targets
            .iter()
            .filter_map(|&(id, lr, seq, link)| {
                to_world(lr).map(|r| (id, r, hit_slot.saturating_add(seq), link))
            })
            .collect();
        let added_help = restored_help.len();
        self.hit
            .help_hits
            .splice(help_slot..help_slot, restored_help);
        let overlay_slot = content.overlay_slot.min(self.hit.overlay_hits.len());
        let restored_ov: Vec<_> = content
            .overlay_local_rects
            .iter()
            .filter_map(|&lr| to_world(lr))
            .collect();
        let added_ov = restored_ov.len();
        self.hit
            .overlay_hits
            .splice(overlay_slot..overlay_slot, restored_ov);
        if let Some(p) = self.paint.present.as_deref_mut() {
            for later in p.frame_captures.iter_mut().skip(idx + 1) {
                if let CapturedLayer::Eligible { content: c, .. } = later {
                    if c.z_slot >= z_slot {
                        c.z_slot = c.z_slot.saturating_add(inserted);
                    }
                    if c.hit_slot >= hit_slot {
                        c.hit_slot = c.hit_slot.saturating_add(added_hits);
                    }
                    if c.wheel_slot >= wheel_slot {
                        c.wheel_slot = c.wheel_slot.saturating_add(added_wheel);
                    }
                    if c.help_slot >= help_slot {
                        c.help_slot = c.help_slot.saturating_add(added_help);
                    }
                    if c.overlay_slot >= overlay_slot {
                        c.overlay_slot = c.overlay_slot.saturating_add(added_ov);
                    }
                }
            }
        }
        self.hit.invalidate_grids();
        self.paint.keep.off_once = true;
        self.paint.keep.cycles.mark_retained_conflict();
    }
}
