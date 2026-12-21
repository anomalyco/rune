//! Frame UI preparation and default draw helpers built on [`crate::Runtime::paint_buffers_mut`].

#![forbid(unsafe_code)]

use rune_paint::Kind;

use super::Frame;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::present::PoseRejectReason;
use crate::render::pose::{PoseArmInput, StagedPoseOp};
use crate::render::{Instance, LAYER_SCROLL_FADE_BLUR_PARAM, Renderer};
use crate::runtime::{PreparedUiConsume, RuntimeCore};

/// Glyph-atlas and cached-layer residency counters captured before an upload call so a mid-prepare
/// eviction invalidates retained text/paint caches before the next frame.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct AtlasPrepareBefore {
    #[doc(hidden)] pub clock: u64,
    #[doc(hidden)] pub outlines: u64,
    #[doc(hidden)] pub resets: u64,
    #[doc(hidden)] pub caches: usize,
}

impl AtlasPrepareBefore {
    #[inline]
    #[doc(hidden)] pub fn capture(rt: &RuntimeCore) -> Self {
        Self {
            clock: rt.text.atlas.clock(),
            outlines: rt.text.atlas.outlines.generation(),
            resets: rt.text.atlas.resets(),
            caches: rt.text.atlas.resident_caches.len(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_if_evicted(self, rt: &mut RuntimeCore) {
        if rt.text.atlas.clock() != self.clock
            || rt.text.atlas.outlines.generation() != self.outlines
            || rt.text.atlas.resets() != self.resets
            || rt.text.atlas.resident_caches.len() < self.caches
        {
            rt.invalidate_rendered_text();
        }
    }
}

/// Pre-checks `[prefix, retained, suffix]` before staging `StagedPoseOp::ArmAndDraw` (shared by
/// native and web hosts) so frames carrying pose-incompatible effects, backdrop blurs, scroll-fade
/// blurs, or layers overlapping/enclosing the retained range stay on normal partial damage instead
/// of forcing a wasted whole-frame arm + double upload.
#[doc(hidden)] pub fn precheck_pose_arm_stream(
    prefix: &[Instance],
    retained: &[Instance],
    suffix: &[Instance],
) -> Result<(), PoseRejectReason> {
    precheck_pose_arm_stream_for_scissor(prefix, retained, suffix, None)
}

/// Like [`precheck_pose_arm_stream`], allowing root-pass `Kind::BackdropBlur` markers in `prefix`
/// and `suffix` whose expanded blur reach stays strictly disjoint from `scissor_px`.
#[doc(hidden)] pub fn precheck_pose_arm_stream_for_scissor(
    prefix: &[Instance],
    retained: &[Instance],
    suffix: &[Instance],
    scissor_px: Option<[u32; 4]>,
) -> Result<(), PoseRejectReason> {
    let scissor = scissor_px.map(|s| {
        [
            s[0] as f32,
            s[1] as f32,
            s[0].saturating_add(s[2]) as f32,
            s[1].saturating_add(s[3]) as f32,
        ]
    });
    let check_chrome_slice = |slice: &[Instance], unclosed: PoseRejectReason| {
        let mut depth = 0usize;
        for inst in slice {
            match inst.kind() {
                Some(Kind::Effect) => return Err(PoseRejectReason::CompositorOrEffectPass),
                Some(Kind::BackdropBlur) => {
                    let disjoint = depth == 0
                        && scissor.zip(rune_paint::backdrop_math::blur_source_reach(inst)).is_some_and(
                            |(sc, reach)| {
                                reach[2] <= sc[0]
                                    || reach[0] >= sc[2]
                                    || reach[3] <= sc[1]
                                    || reach[1] >= sc[3]
                            },
                        );
                    if !disjoint {
                        return Err(PoseRejectReason::CompositorOrEffectPass);
                    }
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
        if depth != 0 { Err(unclosed) } else { Ok(()) }
    };
    check_chrome_slice(prefix, PoseRejectReason::EnclosingLayer)?;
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
    check_chrome_slice(suffix, PoseRejectReason::CompositorOrEffectPass)
}

/// Reconciled default UI render pass shared by [`Frame::draw_ui`] and host `draw_ui`: consumes any
/// staged one-shot retained pose operation (validating content revision and single-layer identity
/// on the runtime side and committing the presenter arm strictly after drawing), or falls back to
/// syncing frame effects, uploading glyph atlas + instances, and encoding the full UI pass.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn draw_default_ui(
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
            renderer.set_spatial_nodes(rt.spatial_nodes());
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
        renderer.set_spatial_nodes(crate::frame::host_step::flat_fallback_spatial_nodes(rt));
        let before = AtlasPrepareBefore::capture(rt);
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(device, queue, paint.atlas, paint.instances, size);
        before.invalidate_if_evicted(rt);
    }
    renderer.draw(encoder, target, clear);
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_consume_staged_pose_ui(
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
            let before = AtlasPrepareBefore::capture(rt);
            let armed_draw = {
                let (paint, atlas) = (&rt.paint, &mut rt.text.atlas);
                if let Some(bridge) = paint.present.as_deref()
                    && bridge.base_stream_rev() == base_stream_rev
                    && bridge.contents.len() == 1
                {
                    let z_slot = bridge.contents[0].z_slot.min(bridge.base_instances.len());
                    renderer.arm_and_draw_pose_with_backdrop_filters_if_latched(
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
                        paint.backdrop_filters(),
                    )
                } else {
                    renderer.disarm_pose();
                    None
                }
            };
            before.invalidate_if_evicted(rt);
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
    /// Syncs [`Self::fade_stops`] and `effect_backdrops`, and uploads this frame's laid-out UI
    /// instances and glyph atlas into [`Self::ui`] via [`Renderer::prepare`](crate::render::Renderer::prepare).
    ///
    /// Every host (including native, web, overlay, mobile, and headless) syncs the frame's effect
    /// slices (element shaders, layer masks, layer motion blurs, scroll-fade blurs, drop shadows,
    /// backdrop filters, presence blur cohort, and effect backdrops) into [`Self::ui`] before
    /// invoking [`Compositor::render`](crate::Compositor::render). Calling `f.prepare_ui()`
    /// followed by [`Renderer::draw_with`](crate::render::Renderer::draw_with) or
    /// [`Renderer::draw_with_backdrop`](crate::render::Renderer::draw_with_backdrop) is therefore
    /// the supported way to paint `El::effect` slots while keeping `El::shader` and other layer
    /// effects active across platforms without reading `#[doc(hidden)]` slices from [`Self::rt`].
    ///
    /// Unlike [`Self::draw_ui`], `prepare_ui` itself does not re-sync element shaders, layer
    /// masks, or layer motion blurs (preserving any explicit override set on [`Self::ui`] inside
    /// [`Compositor::render`](crate::Compositor::render)), does not run the default-pass
    /// `Renderer::prepare_ui` path, and does not encode a render pass. Call [`Self::draw_ui`] when
    /// you want Rune's full default pass (or after mutating [`Self::rt`] inside
    /// [`Compositor::render`](crate::Compositor::render) or constructing a [`Frame`] directly).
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
        self.ui.set_spatial_nodes(self.rt.spatial_nodes());
        let before = AtlasPrepareBefore::capture(self.rt.core());
        let paint = self.rt.paint_buffers_mut();
        self.ui.prepare(
            self.device,
            self.queue,
            paint.atlas,
            paint.instances,
            self.size,
        );
        before.invalidate_if_evicted(self.rt.core_mut());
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
        self.ui.set_spatial_nodes(self.rt.spatial_nodes());
        let before = AtlasPrepareBefore::capture(self.rt.core());
        let paint = self.rt.paint_buffers_mut();
        let out = self
            .ui
            .prepare_lists(self.device, self.queue, paint.atlas, lists, self.size);
        before.invalidate_if_evicted(self.rt.core_mut());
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
