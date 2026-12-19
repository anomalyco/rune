//! DirectComposition under-visual hosting for Windows [`El::native_view_under`](crate::El::native_view_under).
//!
//! Each visible [`NativeViewPlacement::Under`](super::super::NativeViewPlacement::Under) slot
//! owns a lightweight DirectComposition subtree on the window's active
//! [`Handover`](crate::platform::win32::dcomp_handover::Handover) device:
//! - `clip_visual` (attached to `Handover`'s root strictly beneath the UI swap-chain visual),
//!   positioned at `clip_origin` with rectangular `outer_clip` (`[0, 0, clip_w, clip_h]`),
//!   `DCOMPOSITION_BORDER_MODE_SOFT`, and an optional lazy `IDCompositionEffectGroup` when
//!   `opacity < 0.999`;
//! - `round_visual` (child of `clip_visual` at offset `(0, 0)`), holding a lazy rounded
//!   `IDCompositionRectangleClip` (`round_clip`) when an enclosing rounded ancestor clip cuts into
//!   the slot's corners (intersecting cleanly with both `outer_clip` and `inner_clip` without
//!   reparenting `container_visual`);
//! - `container_visual` (child of `round_visual`), positioned at `inner_offset = rect.xy - clip.xy`
//!   with rounded `inner_clip` (`[0, 0, inner_w, inner_h]`, clamped `radius`) and
//!   `DCOMPOSITION_BORDER_MODE_SOFT`, exposed to embedders via
//!   [`NativeView::dcomp_visual`](super::super::NativeView::dcomp_visual).
//!
//! Unmounted slots are detached from `Handover`'s root (parked) while retaining their
//! `container_visual` and monotonic per-visual [`NativeView::dcomp_generation`](super::super::NativeView::dcomp_generation)
//! so embedders such as WebView2 survive conditional unmounts and modal overlays without recreating
//! their composition tree. Device loss, `Handover` generation change, `handover == None`, or window
//! close clears every visual and resets only bindings matching that visual's generation so
//! reparenting across windows never clobbers a newer host's binding.

#![allow(unsafe_code)]

use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_gpu::win_com::{
    ComResult, DCOMPOSITION_BORDER_MODE_SOFT, DxWrapper, IDCompositionDevice, IDCompositionEffect,
    IDCompositionEffectGroup, IDCompositionRectangleClip, IDCompositionVisual,
};

use crate::platform::win32::dcomp_handover::Handover;

use super::super::{NativeViewDraw, NativeViewId, NativeViewInner, upgrade_inner};
use super::plan::{DcompUnderState, dcomp_needs_opacity_effect, dcomp_under_plan_from_draws};

static NEXT_DCOMP_GEN: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_dcomp_gen() -> u64 {
    NEXT_DCOMP_GEN.fetch_add(1, Ordering::Relaxed)
}

struct UnderSlot {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    /// Monotonic process-unique generation allocated when `container_visual` was created.
    bound_gen: u64,
    clip_visual: IDCompositionVisual,
    outer_clip: IDCompositionRectangleClip,
    round_visual: IDCompositionVisual,
    round_clip: Option<IDCompositionRectangleClip>,
    container_visual: IDCompositionVisual,
    inner_clip: IDCompositionRectangleClip,
    effect: Option<IDCompositionEffectGroup>,
    attached: bool,
    applied: Option<DcompUnderState>,
}

/// Per-window DirectComposition host for [`NativeViewPlacement::Under`](super::super::NativeViewPlacement::Under)
/// slots attached beneath [`Handover`]'s UI swap-chain visual.
#[derive(Default)]
#[doc(hidden)] pub struct UnderVisualHost {
    handover_generation: u64,
    slots: Vec<UnderSlot>,
    shown_order: Vec<NativeViewId>,
}

impl UnderVisualHost {
    /// Whether at least one DirectComposition under-visual is currently attached under the UI visual.
    #[inline]
    #[doc(hidden)] pub fn has_active(&self) -> bool {
        !self.shown_order.is_empty()
    }

    /// Removes all attached under-visuals from `handover` (when supplied and valid), clears each
    /// tracked slot's DirectComposition binding only if its generation still matches this host's
    /// slot, and releases all COM objects owned by this host.
    #[doc(hidden)] pub fn clear(&mut self, handover: Option<&Handover>) {
        if self.slots.is_empty() && self.shown_order.is_empty() && self.handover_generation == 0 {
            return;
        }
        let valid_handover = handover.filter(|h| h.is_device_valid());
        let mut removed_any = false;
        for slot in self.slots.drain(..) {
            if slot.attached
                && let Some(h) = valid_handover
            {
                h.remove(&slot.clip_visual);
                removed_any = true;
            }
            // SAFETY: COM calls on our own visuals before dropping them; `DxWrapper` releases
            // every attached clip/visual COM reference on drop.
            unsafe {
                slot.round_visual.RemoveAllVisuals().ok();
                slot.clip_visual.RemoveAllVisuals().ok();
            }
            if let Some(inner) = slot.weak.upgrade() {
                inner.backend.clear_dcomp_binding_if_gen(slot.bound_gen);
            }
        }
        self.shown_order.clear();
        self.handover_generation = 0;
        if removed_any
            && let Some(h) = valid_handover
        {
            h.commit().ok();
        }
    }

    /// Synchronizes DirectComposition under-visuals to match the `Under` entries in `draws`,
    /// preserving back-to-front painter's Z-order beneath `handover`'s UI visual.
    ///
    /// When `defer_commit` is `true`, leaves uncommitted DirectComposition mutations batched on
    /// `handover` and returns `true` if any change was made so the caller can commit after
    /// `queue.present()` (merging cleanly with `SurfaceMode::Rebinding`'s commit to avoid
    /// pre-present flashes). When `defer_commit` is `false`, commits immediately and returns
    /// `false`.
    #[doc(hidden)] pub fn sync(
        &mut self,
        draws: &[NativeViewDraw],
        handover: Option<&Handover>,
        defer_commit: bool,
    ) -> bool {
        let Some(handover) = handover else {
            self.clear(None);
            return false;
        };
        if !handover.is_device_valid() {
            self.clear(None);
            return false;
        }
        let handover_gen = handover.generation();
        if self.handover_generation != 0 && self.handover_generation != handover_gen {
            self.clear(None);
        }

        let mut dirty = self.prune_dead_slots(handover);
        let plan = dcomp_under_plan_from_draws(draws);

        if plan.is_empty() && self.shown_order.is_empty() {
            return finish_commit(handover, dirty, defer_commit);
        }

        if !dirty && self.matches_plan(&plan, handover_gen) {
            return false;
        }

        self.handover_generation = handover_gen;
        let device = handover.device();
        let device_raw = handover.device_raw();
        let mut next_order = Vec::with_capacity(plan.len());

        for state in &plan {
            let Some(draw) = draws.iter().rev().find(|d| d.view_id == state.view_id) else {
                continue;
            };
            let Some(inner) = upgrade_inner(draw) else {
                continue;
            };
            let slot_idx = if let Some(idx) = self.slots.iter().position(|s| s.id == state.view_id) {
                idx
            } else {
                let Ok(slot) = create_slot(state.view_id, Rc::downgrade(&inner), device) else {
                    continue;
                };
                if !inner.backend.set_dcomp_binding(
                    slot.container_visual.as_raw(),
                    device_raw,
                    slot.bound_gen,
                ) {
                    continue;
                }
                self.slots.push(slot);
                self.slots.len() - 1
            };

            let slot = &mut self.slots[slot_idx];
            if inner.backend.dcomp_generation() != slot.bound_gen {
                // Reclaiming a parked slot after the view was bound to another window (e.g.
                // A -> B -> A) must advance `dcomp_generation()` monotonically rather than
                // rolling back to an older generation.
                let next_gen = next_dcomp_gen();
                if !inner.backend.set_dcomp_binding(
                    slot.container_visual.as_raw(),
                    device_raw,
                    next_gen,
                ) {
                    continue;
                }
                slot.bound_gen = next_gen;
            }
            if slot.applied.as_ref() != Some(state) {
                if apply_slot_state(slot, device, *state).is_ok() {
                    slot.applied = Some(*state);
                    dirty = true;
                } else {
                    continue;
                }
            }
            next_order.push(state.view_id);
        }

        // Park previously attached slots absent from this frame's `Under` plan while keeping their
        // `container_visual` and `bound_gen` alive across conditional unmounts and modals.
        for slot in &mut self.slots {
            if slot.attached && !next_order.contains(&slot.id) {
                handover.remove(&slot.clip_visual);
                slot.attached = false;
                slot.applied = None;
                dirty = true;
            }
        }

        let all_attached = next_order.iter().all(|id| {
            self.slots
                .iter()
                .find(|s| s.id == *id)
                .is_some_and(|s| s.attached)
        });
        if self.shown_order != next_order || !all_attached {
            for &id in &next_order {
                if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id)
                    && slot.attached
                {
                    handover.remove(&slot.clip_visual);
                    slot.attached = false;
                }
            }
            let mut ref_above: Option<IDCompositionVisual> = None;
            let mut attached_rev = Vec::with_capacity(next_order.len());
            for &id in next_order.iter().rev() {
                if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id)
                    && handover
                        .insert_under_visual(&slot.clip_visual, ref_above.as_ref())
                        .is_ok()
                {
                    slot.attached = true;
                    ref_above = Some(slot.clip_visual.clone());
                    attached_rev.push(id);
                }
            }
            attached_rev.reverse();
            self.shown_order = attached_rev;
            dirty = true;
        }

        finish_commit(handover, dirty, defer_commit)
    }

    fn prune_dead_slots(&mut self, handover: &Handover) -> bool {
        let mut removed = false;
        let mut idx = 0;
        while idx < self.slots.len() {
            if self.slots[idx].weak.strong_count() == 0 {
                let dead = self.slots.swap_remove(idx);
                if dead.attached {
                    handover.remove(&dead.clip_visual);
                    self.shown_order.retain(|id| *id != dead.id);
                    removed = true;
                }
                // SAFETY: COM calls on our own visuals before dropping them; `DxWrapper` releases
                // every attached clip/visual COM reference on drop.
                unsafe {
                    dead.round_visual.RemoveAllVisuals().ok();
                    dead.clip_visual.RemoveAllVisuals().ok();
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    fn matches_plan(&self, plan: &[DcompUnderState], handover_gen: u64) -> bool {
        if self.handover_generation != handover_gen || self.shown_order.len() != plan.len() {
            return false;
        }
        plan.iter().zip(&self.shown_order).all(|(state, shown_id)| {
            *shown_id == state.view_id
                && self.slots.iter().find(|s| s.id == state.view_id).is_some_and(|slot| {
                    slot.attached
                        && slot.applied.as_ref() == Some(state)
                        && slot
                            .weak
                            .upgrade()
                            .is_some_and(|inner| inner.backend.dcomp_generation() == slot.bound_gen)
                })
        })
    }
}

impl Drop for UnderVisualHost {
    fn drop(&mut self) {
        self.clear(None);
    }
}

#[inline]
fn finish_commit(handover: &Handover, dirty: bool, defer_commit: bool) -> bool {
    if !dirty {
        return false;
    }
    if defer_commit {
        return true;
    }
    handover.commit().ok();
    false
}

fn create_slot(
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    device: &IDCompositionDevice,
) -> ComResult<UnderSlot> {
    // SAFETY: COM calls on our live `IDCompositionDevice` and freshly created visuals/clips.
    unsafe {
        let clip_visual = device.CreateVisual()?;
        let outer_clip = device.CreateRectangleClip()?;
        let round_visual = device.CreateVisual()?;
        let container_visual = device.CreateVisual()?;
        let inner_clip = device.CreateRectangleClip()?;
        clip_visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
        round_visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
        container_visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
        clip_visual.SetClip(&outer_clip)?;
        container_visual.SetClip(&inner_clip)?;
        round_visual.AddVisual(&container_visual, true, None)?;
        clip_visual.AddVisual(&round_visual, true, None)?;
        Ok(UnderSlot {
            id,
            weak,
            bound_gen: next_dcomp_gen(),
            clip_visual,
            outer_clip,
            round_visual,
            round_clip: None,
            container_visual,
            inner_clip,
            effect: None,
            attached: false,
            applied: None,
        })
    }
}

fn apply_slot_state(
    slot: &mut UnderSlot,
    device: &IDCompositionDevice,
    state: DcompUnderState,
) -> ComResult<()> {
    // SAFETY: COM calls on live visuals, rectangle clips, and optional effect group owned by
    // `slot` on `device`.
    unsafe {
        slot.clip_visual.SetOffsetX2(state.clip_origin[0])?;
        slot.clip_visual.SetOffsetY2(state.clip_origin[1])?;
        slot.outer_clip.SetLeft2(0.0)?;
        slot.outer_clip.SetTop2(0.0)?;
        slot.outer_clip.SetRight2(state.clip_size[0])?;
        slot.outer_clip.SetBottom2(state.clip_size[1])?;

        if let Some(rc) = state.rounded_clip {
            if slot.round_clip.is_none() {
                let created = device.CreateRectangleClip()?;
                slot.round_visual.SetClip(&created)?;
                slot.round_clip = Some(created);
            }
            if let Some(clip) = slot.round_clip.as_ref() {
                let [tl, tr, br, bl] = rc.radii;
                clip.SetLeft2(rc.left)?;
                clip.SetTop2(rc.top)?;
                clip.SetRight2(rc.right)?;
                clip.SetBottom2(rc.bottom)?;
                clip.SetTopLeftRadiusX2(tl)?;
                clip.SetTopLeftRadiusY2(tl)?;
                clip.SetTopRightRadiusX2(tr)?;
                clip.SetTopRightRadiusY2(tr)?;
                clip.SetBottomRightRadiusX2(br)?;
                clip.SetBottomRightRadiusY2(br)?;
                clip.SetBottomLeftRadiusX2(bl)?;
                clip.SetBottomLeftRadiusY2(bl)?;
            }
        } else if slot.round_clip.is_some() {
            slot.round_visual.SetClip(None::<&IDCompositionRectangleClip>)?;
            slot.round_clip = None;
        }

        slot.container_visual.SetOffsetX2(state.inner_offset[0])?;
        slot.container_visual.SetOffsetY2(state.inner_offset[1])?;
        slot.inner_clip.SetLeft2(0.0)?;
        slot.inner_clip.SetTop2(0.0)?;
        slot.inner_clip.SetRight2(state.inner_size[0])?;
        slot.inner_clip.SetBottom2(state.inner_size[1])?;

        let r = state.radius;
        slot.inner_clip.SetTopLeftRadiusX2(r)?;
        slot.inner_clip.SetTopLeftRadiusY2(r)?;
        slot.inner_clip.SetTopRightRadiusX2(r)?;
        slot.inner_clip.SetTopRightRadiusY2(r)?;
        slot.inner_clip.SetBottomLeftRadiusX2(r)?;
        slot.inner_clip.SetBottomLeftRadiusY2(r)?;
        slot.inner_clip.SetBottomRightRadiusX2(r)?;
        slot.inner_clip.SetBottomRightRadiusY2(r)?;

        if dcomp_needs_opacity_effect(state.opacity) {
            if slot.effect.is_none() {
                let created = device.CreateEffectGroup()?;
                slot.clip_visual.SetEffect(&created)?;
                slot.effect = Some(created);
            }
            if let Some(effect) = slot.effect.as_ref() {
                effect.SetOpacity2(state.opacity)?;
            }
        } else if slot.effect.take().is_some() {
            slot.clip_visual.SetEffect(None::<&IDCompositionEffect>)?;
        }
        Ok(())
    }
}
