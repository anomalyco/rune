//! Lazy auto-pose virtual scrollport activation, scrollport-scoped certificate digesting, and
//! disjoint image-atlas safety checks for GPU pose-only retained scrolling.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2};
use rune_paint::Kind;
use rune_present::bridge::ArmAttemptState;

use super::super::passthrough::LazyArmViewport;
use crate::present::{
    FallbackReason, LayerTraits, PopulatedRange, PresentBridge, RetainedLayerSpec, ScrollConfig,
};
use crate::runtime::RuntimeCore;

#[inline]
fn fnv_mix(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
}

impl PaintRetainedVirtualWindowAutoPoseCoreExt for RuntimeCore {
    /// Computes a scrollport-scoped FNV-1a digest combining scrollport/list node epochs, parent
    /// inherited paint state (`inh_scratch` clip/opacity/scale/transform/effects plus exact
    /// rounded mask and color-matrix coefficients), the ancestor `NodeId` chain (excluding ancestor
    /// subtree epochs so unrelated sibling commits keep the certificate live), and every mounted
    /// descendant's `(id, epoch)` inside `vp_idx`.
    fn scrollport_scoped_digest(&self, vp_idx: usize, list_idx: usize) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let vp_node = &self.tree.nodes[vp_idx];
        let list_node = &self.tree.nodes[list_idx];
        fnv_mix(&mut h, vp_node.id.0);
        fnv_mix(&mut h, u64::from(vp_node.epoch));
        fnv_mix(&mut h, list_node.id.0);
        fnv_mix(&mut h, u64::from(list_node.epoch));
        if let Some(p_idx) = vp_node.parent() {
            if let Some(pinh) = self.paint.inh_scratch.get(p_idx) {
                let (clip, pclip) = self.paint.inh_clips_of(pinh);
                let cold = self.paint.inh_cold_of(pinh);
                let pmod = self.paint.inh_mod_of(pinh);
                for v in [
                    pinh.opacity.to_bits(),
                    pmod.paint_opacity.to_bits(),
                    pmod.scale.to_bits(),
                    pinh.dx.to_bits(),
                    pinh.dy.to_bits(),
                    pmod.turn,
                    pinh.rigid[0].to_bits(),
                    pinh.rigid[1].to_bits(),
                    u32::from(pinh.flags),
                    cold.blur.to_bits(),
                    cold.brightness.to_bits(),
                    u32::from(cold.rounded.is_some())
                        | (u32::from(cold.color_matrix.is_some()) << 1),
                ] {
                    fnv_mix(&mut h, u64::from(v));
                }
                for v in clip.into_iter().chain(pclip).chain(cold.paint_fade) {
                    fnv_mix(&mut h, u64::from(v.to_bits()));
                }
                if let Some((mask_rect, radii)) = cold.rounded {
                    for v in mask_rect.into_iter().chain(radii) {
                        fnv_mix(&mut h, u64::from(v.to_bits()));
                    }
                }
                if let Some(cm) = cold.color_matrix {
                    for v in cm.to_array() {
                        fnv_mix(&mut h, u64::from(v.to_bits()));
                    }
                }
            }
            let mut anc = Some(p_idx);
            while let Some(a) = anc {
                let an = &self.tree.nodes[a];
                fnv_mix(&mut h, an.id.0);
                anc = an.parent();
            }
        }
        let end = self.tree.subtree_end(vp_idx);
        fnv_mix(&mut h, (end - vp_idx) as u64);
        for n in &self.tree.nodes[(vp_idx + 1)..=end] {
            fnv_mix(&mut h, n.id.0);
            fnv_mix(&mut h, u64::from(n.epoch));
        }
        h
    }

    /// Read-only check matching `close_ineligible_memo` for an implicit auto-armed virtual
    /// scrollport so an ineligible viewport stays off the auto-pose path while its memo is live.
    fn close_ineligible_memo_for_auto(
        &self,
        vp_idx: usize,
    ) -> Option<(LayerTraits, FallbackReason)> {
        let node = self.tree.nodes.get(vp_idx)?;
        let id = super::auto_retained_layer_id(node.id);
        let st = self.scroll.scrolls.get(&node.id)?;
        let exact_f64 = st.offset + f64::from(st.slack.height());
        let (drawn_y, _) = st.drawn.draw(exact_f64, st.offset, st.pinned(), self.env.scale);
        let baked_offset = Vec2::new(0.0, drawn_y as f32);
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let hit = self
            .paint
            .keep.or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .find(|m| {
                m.id == id
                    && m.commit_gen == commit_gen
                    && m.nodes_gen == nodes_gen
                    && (baked_offset.x - m.scroll_offset[0]).abs() < m.half_span[0]
                    && (baked_offset.y - m.scroll_offset[1]).abs() < m.half_span[1]
            })
            .map(|m| (m.traits, m.reason))?;
        if let Some(saved_key) = self.chrome_memo_key_for(id)
            && saved_key != self.scroll_chrome_memo_key(vp_idx)
        {
            return None;
        }
        Some(hit)
    }

    /// Whether `vp_idx`'s subtree has recorded `HAS_UNBOXED_SHAPE` for `nodes_gen`, or on a cold
    /// generation contains an unshiftable `Shape` or unverified `ShapeBuilder` (`canvas_with`).
    fn viewport_has_unboxed_shape(&self, vp_idx: usize) -> bool {
        if let Some(recorded) = self
            .paint
            .keep.or_init()
            .recorded_unboxed_shape(vp_idx, self.tree.nodes_gen())
        {
            return recorded;
        }
        let end = self.tree.subtree_end(vp_idx);
        self.tree.nodes[vp_idx..=end].iter().any(|node| {
            node.vis.cold.get().is_some_and(|vc| {
                vc.shape
                    .as_deref()
                    .is_some_and(crate::el::shape_has_unshiftable_ops)
                    || vc
                        .shape_builder
                        .as_deref()
                        .is_some_and(|sb| sb.cached_has_unshiftable_ops() != Some(false))
            })
        })
    }

    /// Returns `true` when `vp_idx` is an eligible single vertical `El::scroll` viewport owning
    /// an eligible `virtual_rows` / `virtual_grid` list without an explicit `.retained_layer(...)`.
    fn is_auto_pose_virtual_viewport(
        &self,
        vp_idx: usize,
    ) -> bool {
        let Some(n) = self.tree.nodes.get(vp_idx) else { return false };
        if self.host.renderer_kind.is_cpu()
            || n.hidden()
            || n.inert()
            || self.subtree_exiting(vp_idx)
            || n.vis_flags.cache()
            || n.scroll.is_none()
            || n.scroll_axes != crate::el::ScrollAxes::Y
            || n.scroll_snap.is_some()
            || n.cold.get().and_then(|c| c.retained_layer.as_deref()).is_some()
            || !self.scroll.scrolls.get(&n.id).is_some_and(|st| st.max > 0.5)
            || !self.viewport_root_observers_clean(vp_idx, None)
            || self.has_continuous_pose_blocker_for(Some(n.id))
            || self.scroll_chrome_blocks_open(vp_idx)
            || self.scroll_threshold_blocks_open(vp_idx)
            || self.close_ineligible_memo_for_auto(vp_idx).is_some()
            || self.viewport_has_unboxed_shape(vp_idx)
        {
            return false;
        }
        if self.auto_pose_viewport() == Some(n.id) {
            matches!(self.structural_virtual_list_for_viewport(vp_idx), Ok(Some(_)))
        } else {
            matches!(self.eligible_virtual_list_for_viewport(vp_idx), Ok(Some(_)))
        }
    }

    /// Returns the explicit `RetainedLayerSpec` on `idx`, or synthesizes an implicit stationary
    /// vertical scrollport spec when `idx` is the active lazy auto-armed virtual scrollport.
    #[inline]
    fn retained_layer_spec_for_node(
        &self,
        idx: usize,
    ) -> Option<RetainedLayerSpec> {
        let node = self.tree.nodes.get(idx)?;
        if let Some(spec) = node.cold.get().and_then(|c| c.retained_layer.as_deref()).cloned() {
            return Some(spec);
        }
        (self.auto_pose_viewport() == Some(node.id) && self.is_auto_pose_virtual_viewport(idx))
            .then(|| {
                RetainedLayerSpec::new(super::auto_retained_layer_id(node.id))
                    .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0))
            })
    }

    /// Lazily activates an implicit retained scrollport for a single scrolling vertical
    /// `virtual_rows` / `virtual_grid` viewport (keeping stationary frames zero-overhead).
    fn sync_auto_pose_scrollport_for_paint(&mut self) {
        const RANK_LAZY_ARM: u8 = 1;
        const RANK_KEEP: u8 = 2;
        const RANK_ACTIVE: u8 = 3;
        if self.paint.is_snapshot() { return; }
        let h = self.retained_hints();
        let (cg, ng) = (self.commit.commit_gen(), self.tree.nodes_gen());
        let has_explicit = self.tree.has_retained_layer
            && (!h.auto_pose_set_tree_flag
                || ((h.auto_pose_commit_gen != cg || h.auto_pose_nodes_gen != ng)
                    && self
                        .tree
                        .nodes
                        .iter()
                        .any(|n| n.cold.get().is_some_and(|c| c.retained_layer.is_some()))));
        let clear = |this: &mut Self, reset_tree: bool| {
            let mut clear_lazy = false;
            if reset_tree {
                this.tree.has_retained_layer = false;
                match this.paint.present.as_deref_mut() {
                    Some(b) if b.armed_pose_layer().is_none() => {
                        b.clear_lazy_pose_arm();
                        clear_lazy = true;
                    }
                    None => clear_lazy = true,
                    Some(_) => {}
                }
            }
            this.update_retained_hints(|x| {
                x.auto_pose_viewport = None;
                x.auto_pose_set_tree_flag = false;
                x.auto_pose_commit_gen = cg;
                x.auto_pose_nodes_gen = ng;
                if clear_lazy {
                    x.lazy_arm = LazyArmViewport::Idle;
                }
            });
        };
        if has_explicit {
            if h.auto_pose_viewport.is_some() || h.auto_pose_set_tree_flag { clear(self, false); }
            return;
        }
        if self.commit.virtuals.is_empty() || self.host.renderer_kind.is_cpu() {
            if h.auto_pose_viewport.is_some() || h.auto_pose_set_tree_flag { clear(self, true); }
            return;
        }
        let now = self.now_clock();
        let mut chosen: Option<(NodeId, u8)> = None;
        for v in self.commit.virtuals.values() {
            let Some(&vp_id) = self.tree.path_ids.get(v.scroll_path.as_str()) else { continue };
            let Some(&vi) = self.tree.node_index.get(&vp_id) else { continue };
            if chosen.is_some_and(|(cid, _)| cid == vp_id) { continue; }
            let st_active = self.scroll.scrolls.get(&vp_id).is_some_and(|st| {
                matches!(
                    st.mode,
                    crate::runtime::scroll::mode::ScrollMode::Wheel { .. }
                        | crate::runtime::scroll::mode::ScrollMode::Glide { .. }
                        | crate::runtime::scroll::mode::ScrollMode::Momentum { .. }
                ) || st.coast_elastic[1]
                    || self.pointer.touch_scroll().is_some_and(|ts| ts.id() == vp_id)
                    || self.scroll.wheel_phased_carries(vp_id, now)
                    || (st.user_hand_moving()
                        && (st.mode.hand().source == crate::ScrollSource::Programmatic
                            || self.scroll.wheel_precise_on(vp_id, now)))
            });
            let keep = h.auto_pose_viewport == Some(vp_id)
                && self.paint.present.as_deref().is_some_and(|b| {
                    b.armed_pose_layer().is_some_and(|a| a.root_node == vp_id)
                });
            let lazy_arm = self.paint.present.as_deref().is_some_and(|b| {
                b.wants_lazy_pose_arm()
                    && matches!(
                        (h.lazy_arm, b.arm_attempt_state()),
                        (LazyArmViewport::Requested { viewport }, _)
                            | (
                                LazyArmViewport::Captured { viewport },
                                ArmAttemptState::Deferred { .. },
                            ) if viewport == vp_id
                    )
            });
            let rank = if st_active {
                RANK_ACTIVE
            } else if keep {
                RANK_KEEP
            } else if lazy_arm {
                RANK_LAZY_ARM
            } else {
                continue;
            };
            if !self.is_auto_pose_virtual_viewport(vi) {
                continue;
            }
            match chosen {
                None => chosen = Some((vp_id, rank)),
                Some((_, prev_rank)) if rank > prev_rank => chosen = Some((vp_id, rank)),
                // Fail closed on equal-rank ties (only possible for multiple active viewports,
                // since `auto_pose_viewport` and `lazy_arm` are singletons).
                Some((_, prev_rank)) if rank == prev_rank => {
                    chosen = None;
                    break;
                }
                Some(_) => {}
            }
        }
        let Some((vp_id, rank)) = chosen else {
            if h.auto_pose_viewport.is_some()
                || h.auto_pose_set_tree_flag
                || !matches!(h.lazy_arm, LazyArmViewport::Idle)
            {
                clear(self, true);
            }
            return;
        };
        self.tree.has_retained_layer = true;
        self.update_retained_hints(|x| {
            x.auto_pose_viewport = Some(vp_id);
            x.auto_pose_set_tree_flag = true;
            x.auto_pose_commit_gen = cg;
            x.auto_pose_nodes_gen = ng;
            x.lazy_arm = LazyArmViewport::Captured { viewport: vp_id };
        });
        if rank == RANK_ACTIVE {
            let bridge = self.ensure_present_bridge_inner(false);
            if bridge.armed_pose_layer().is_none()
                && !bridge.wants_lazy_pose_arm()
                && bridge.consecutive_zero_pose_arms() < PresentBridge::MAX_ZERO_YIELD_REARMS
            {
                bridge.request_lazy_pose_arm();
            }
        }
    }

    /// Returns `true` when pending `ImageAtlas` writes are either empty or strictly disjoint
    /// offscreen shelf writes that neither recreate/replace a bound page texture nor overlap any
    /// armed visible or retained instance's sampled texel slot (fail-closed otherwise).
    #[cold]
    #[inline(never)]
    fn dirty_images_safe_for_pose_only_impl(&self) -> bool {
        let rects = match self.images.dirty_images() {
            crate::pixels::DirtyImages::None => return true,
            crate::pixels::DirtyImages::Whole => return false,
            crate::pixels::DirtyImages::Rects(r) => r,
        };
        let Some(bridge) = self.paint.present.as_deref() else { return false };
        if bridge.contents.len() != 1 { return false; }
        let content = &bridge.contents[0];
        for d in &rects {
            let Some(page) = self.images.pages.get(d.page) else { return false };
            if !page.is_active()
                || page.width == 0
                || page.height == 0
                || page.block_meta().is_some()
                || page.standalone_meta().is_some()
                || page.needs_upload_retry()
            {
                return false;
            }
            let full_page = d.rect == [0, 0, page.width, page.height]
                && d.slot == [0, 0, page.width, page.height];
            if full_page && page.is_shown() { return false; }
            let mut page_sampled = false;
            for inst in bridge.base_instances.iter().chain(content.instances.iter()) {
                if inst.kind() != Some(Kind::Image) { continue; }
                let p = inst.params[0];
                if !p.is_finite() || p < 0.0 || p.fract() != 0.0 { return false; }
                if p as usize != d.page { continue; }
                page_sampled = true;
                if full_page { return false; }
                let [u0, v0, uw, vh] = inst.uv;
                if !inst.uv.iter().all(|v| v.is_finite()) || uw < 0.0 || vh < 0.0 { return false; }
                if uw == 0.0 || vh == 0.0 { continue; }
                let ([dx, dy, dw, dh], [sx, sy, sw, sh]) = (d.rect, d.slot);
                if dw == 0 || dh == 0 || sw == 0 || sh == 0 { continue; }
                let (du0, dv0) = ((dx as f32 - 1.0).max(sx as f32), (dy as f32 - 1.0).max(sy as f32));
                let (du1, dv1) = (
                    (dx.saturating_add(dw) as f32 + 1.0).min(sx.saturating_add(sw) as f32),
                    (dy.saturating_add(dh) as f32 + 1.0).min(sy.saturating_add(sh) as f32),
                );
                if u0.max(du0) < (u0 + uw).min(du1) && v0.max(dv0) < (v0 + vh).min(dv1) {
                    return false;
                }
            }
            if !full_page
                && (page_sampled || page.is_shown())
                && !self.images.page_writes_all_disjoint(d.page)
            {
                return false;
            }
        }
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedVirtualWindowAutoPoseCoreExt {
    fn scrollport_scoped_digest(&self, vp_idx: usize, list_idx: usize) -> u64;
    fn close_ineligible_memo_for_auto(&self, vp_idx: usize) -> Option<(LayerTraits, FallbackReason)>;
    fn viewport_has_unboxed_shape(&self, vp_idx: usize) -> bool;
    fn is_auto_pose_virtual_viewport(&self, vp_idx: usize) -> bool;
    fn retained_layer_spec_for_node(&self, idx: usize) -> Option<RetainedLayerSpec>;
    fn sync_auto_pose_scrollport_for_paint(&mut self);
    fn dirty_images_safe_for_pose_only_impl(&self) -> bool;
}
