//! Frame UI preparation and default draw helpers built on [`crate::Runtime::paint_buffers_mut`].

#![forbid(unsafe_code)]

use rune_paint::Kind;

use super::Frame;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::present::PoseRejectReason;
use crate::render::pose::{PoseArmInput, StagedPoseOp};
use crate::render::{Instance, LAYER_SCROLL_FADE_BLUR_PARAM, Renderer};
use crate::runtime::{PreparedUiConsume, RuntimeCore};

/// Pre-checks `[prefix, retained, suffix]` before staging `StagedPoseOp::ArmAndDraw` (shared by
/// native and web hosts) so frames carrying pose-incompatible effects, backdrop blurs, scroll-fade
/// blurs, or layers overlapping/enclosing the retained range stay on normal partial damage instead
/// of forcing a wasted whole-frame arm + double upload.
pub(crate) fn precheck_pose_arm_stream(
    prefix: &[Instance],
    retained: &[Instance],
    suffix: &[Instance],
) -> Result<(), PoseRejectReason> {
    let mut depth = 0usize;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Effect | Kind::BackdropBlur) => {
                return Err(PoseRejectReason::CompositorOrEffectPass);
            }
            Some(Kind::Layer) if inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM => {
                return Err(PoseRejectReason::CompositorOrEffectPass);
            }
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                depth = depth
                    .checked_sub(1)
                    .ok_or(PoseRejectReason::CompositorOrEffectPass)?;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(PoseRejectReason::EnclosingLayer);
    }
    for inst in retained {
        match inst.kind() {
            Some(Kind::Effect | Kind::BackdropBlur) => {
                return Err(PoseRejectReason::CompositorOrEffectPass);
            }
            Some(Kind::Layer | Kind::LayerEnd) => {
                return Err(PoseRejectReason::InnerLayersOrEffects);
            }
            _ => {}
        }
    }
    for inst in suffix {
        match inst.kind() {
            Some(Kind::Effect | Kind::BackdropBlur) => {
                return Err(PoseRejectReason::CompositorOrEffectPass);
            }
            Some(Kind::Layer) if inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM => {
                return Err(PoseRejectReason::CompositorOrEffectPass);
            }
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                depth = depth
                    .checked_sub(1)
                    .ok_or(PoseRejectReason::CompositorOrEffectPass)?;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(PoseRejectReason::CompositorOrEffectPass);
    }
    Ok(())
}

/// Reconciled default UI render pass shared by [`Frame::draw_ui`] and host `draw_ui`: consumes any
/// staged one-shot retained pose operation (validating content revision and single-layer identity
/// on the runtime side and committing the presenter arm strictly after drawing), or falls back to
/// syncing frame effects, uploading glyph atlas + instances, and encoding the full UI pass.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_default_ui(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
) {
    if try_consume_staged_pose_ui(renderer, device, queue, encoder, target, rt, size, clear) {
        rt.frame.clear_default_ui_prepared();
        return;
    }
    renderer.core.disarm_damage_if_target_differs(size, clear);
    let ui_paint = rt.upload_baseline_paint(true);
    let len = rt.instances.len();
    match rt.frame.take_default_ui_prepared(
        renderer.core.prepare_seq(),
        size,
        clear,
        renderer.fade_stops(),
        renderer.srgb_blend(),
        ui_paint,
        len,
        |baseline_paint| renderer.core.matches_prepared_ui_baseline(baseline_paint, len),
    ) {
        PreparedUiConsume::Ready => {
            renderer.draw(encoder, target, clear);
            return;
        }
        PreparedUiConsume::TargetMismatch => {
            renderer.core.disarm_damage();
        }
        PreparedUiConsume::NotPrepared | PreparedUiConsume::UploadChanged => {}
    }
    {
        let _upload = StageGuard::enter(FrameStage::Upload);
        renderer.set_fade_stops(rt.fade_stops());
        crate::frame::host_step::sync_effect_slices(renderer, rt);
        let (clock_before, outlines_before, resets_before, caches_before) = (
            rt.text.atlas.clock(),
            rt.text.atlas.outlines.generation(),
            rt.text.atlas.resets(),
            rt.text.atlas.resident_caches.len(),
        );
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(device, queue, paint.atlas, paint.instances, size);
        if rt.text.atlas.clock() != clock_before
            || rt.text.atlas.outlines.generation() != outlines_before
            || rt.text.atlas.resets() != resets_before
            || rt.text.atlas.resident_caches.len() < caches_before
        {
            rt.invalidate_rendered_text();
        }
    }
    renderer.draw(encoder, target, clear);
}

#[allow(clippy::too_many_arguments)]
fn try_consume_staged_pose_ui(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
) -> bool {
    let Some(op) = renderer.take_staged_pose_op() else {
        return false;
    };
    match op {
        StagedPoseOp::PoseOnly(plan) => {
            if renderer
                .try_draw_staged_pose_only_with_stats(device, queue, encoder, target, clear, plan)
                .is_some()
            {
                true
            } else {
                rt.retire_and_reconcile_failed_pose(
                    plan.encoded_frame_id,
                    crate::present::PoseRejectReason::AtlasOrBindingChanged,
                );
                false
            }
        }
        StagedPoseOp::ArmAndDraw {
            plan,
            base_stream_rev,
        } => {
            let fade_stops = rt.fade_stops();
            let (clock_before, outlines_before, resets_before) = (
                rt.text.atlas.clock(),
                rt.text.atlas.outlines.generation(),
                rt.text.atlas.resets(),
            );
            let armed_draw = {
                let (paint, atlas) = (&rt.paint, &mut rt.text.atlas);
                if let Some(bridge) = paint.present.as_deref()
                    && bridge.base_stream_rev() == base_stream_rev
                    && bridge.contents.len() == 1
                {
                    let z_slot = bridge.contents[0].z_slot.min(bridge.base_instances.len());
                    renderer.arm_and_draw_pose_if_latched(
                        device,
                        queue,
                        encoder,
                        target,
                        clear,
                        PoseArmInput {
                            atlas,
                            prefix: &bridge.base_instances[..z_slot],
                            retained: &bridge.contents[0].instances,
                            suffix: &bridge.base_instances[z_slot..],
                            fade_stops,
                            element_shaders: paint.element_shaders(),
                            layer_masks: paint.layer_masks(),
                            layer_motion_blurs: paint.layer_motion_blurs(),
                            layer_drop_shadows: paint.layer_drop_shadows(),
                            viewport: size,
                            plan,
                            base_stream_rev,
                        },
                    )
                } else {
                    renderer.disarm_pose();
                    None
                }
            };
            if rt.text.atlas.clock() != clock_before
                || rt.text.atlas.outlines.generation() != outlines_before
                || rt.text.atlas.resets() != resets_before
            {
                rt.invalidate_rendered_text();
            }
            let Some(armed_draw) = armed_draw else {
                if let Some(bridge) = rt.paint.present.as_deref_mut() {
                    bridge.record_pose_rejection(
                        crate::present::PoseRejectReason::CompositorOrEffectPass,
                    );
                }
                return false;
            };
            if let Some(bridge) = rt.paint.present.as_deref_mut()
                && let Some(frame) = bridge.latest_frame()
                && let Ok((armed, _)) = bridge.plan_arm_single_layer(
                    &frame,
                    [size.0, size.1],
                    armed_draw.atlas_epoch,
                    armed_draw.binding_epoch,
                )
            {
                let _ = bridge.commit_armed_pose(armed);
            }
            true
        }
    }
}

impl<S: 'static> Frame<'_, S> {
    /// Syncs [`Self::fade_stops`] and uploads this frame's laid-out UI instances and glyph atlas
    /// into [`Self::ui`] via [`Renderer::prepare`](crate::render::Renderer::prepare).
    ///
    /// Use this before [`Renderer::draw`](crate::render::Renderer::draw),
    /// [`Renderer::draw_with`](crate::render::Renderer::draw_with), or
    /// [`Renderer::draw_with_backdrop`](crate::render::Renderer::draw_with_backdrop) in custom
    /// [`Compositor::render`](crate::Compositor::render) implementations instead of splitting
    /// `&mut f.rt.text.atlas` and `&f.rt.instances` directly.
    ///
    /// Unlike [`Self::draw_ui`], this does not sync element shaders, layer masks, or layer motion
    /// blurs, does not run the default-pass `Renderer::prepare_ui` path, and does not encode a
    /// render pass; call [`Self::draw_ui`] when you want Rune's full default pass.
    ///
    /// When you also need simultaneous access to `f.rt.state`, `marks`, `surfaces`, or `images`
    /// alongside `f.ui` or `f.encoder`, call
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut) or
    /// [`Runtime::split_state_and_paint_mut`](crate::Runtime::split_state_and_paint_mut) on `f.rt`
    /// directly so only `f.rt` is borrowed.
    #[inline]
    pub fn prepare_ui(&mut self) {
        self.rt.core_mut().frame.clear_default_ui_prepared();
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.rt.fade_stops());
        self.ui.set_effect_backdrops(self.rt.effect_backdrops());
        let (clock_before, outlines_before, resets_before) = (
            self.rt.core().text.atlas.clock(),
            self.rt.core().text.atlas.outlines.generation(),
            self.rt.core().text.atlas.resets(),
        );
        let paint = self.rt.paint_buffers_mut();
        self.ui.prepare(
            self.device,
            self.queue,
            paint.atlas,
            paint.instances,
            self.size,
        );
        if self.rt.core().text.atlas.clock() != clock_before
            || self.rt.core().text.atlas.outlines.generation() != outlines_before
            || self.rt.core().text.atlas.resets() != resets_before
        {
            self.rt.core_mut().invalidate_rendered_text();
        }
    }

    /// Uploads custom instance `lists` back to back into [`Self::ui`] via
    /// [`Renderer::prepare_lists`](crate::render::Renderer::prepare_lists), syncing
    /// [`Self::fade_stops`] and borrowing [`Self::rt`]'s glyph atlas through
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut).
    #[inline]
    pub fn prepare_ui_lists(&mut self, lists: &[&[Instance]]) -> Vec<std::ops::Range<u32>> {
        self.rt.core_mut().frame.clear_default_ui_prepared();
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.rt.fade_stops());
        self.ui.set_effect_backdrops(&[]);
        let (clock_before, outlines_before, resets_before) = (
            self.rt.core().text.atlas.clock(),
            self.rt.core().text.atlas.outlines.generation(),
            self.rt.core().text.atlas.resets(),
        );
        let paint = self.rt.paint_buffers_mut();
        let out = self
            .ui
            .prepare_lists(self.device, self.queue, paint.atlas, lists, self.size);
        if self.rt.core().text.atlas.clock() != clock_before
            || self.rt.core().text.atlas.outlines.generation() != outlines_before
            || self.rt.core().text.atlas.resets() != resets_before
        {
            self.rt.core_mut().invalidate_rendered_text();
        }
        out
    }

    /// The default frame: every instance into the target, cleared to the window colour.
    #[inline]
    pub fn draw_ui(&mut self) {
        let clear = self.rt.core().clear_color_for([self.size.0 as f32, self.size.1 as f32]);
        draw_default_ui(
            self.ui,
            self.device,
            self.queue,
            self.encoder,
            self.target,
            self.rt.core_mut(),
            self.size,
            clear,
        );
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "paint_tests.rs"]
mod tests;
