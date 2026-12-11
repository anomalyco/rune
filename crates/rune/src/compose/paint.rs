//! Frame UI preparation and default draw helpers built on [`crate::Runtime::paint_buffers_mut`].

#![forbid(unsafe_code)]

use super::Frame;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::pose::{PoseArmInput, StagedPoseOp};
use crate::render::{Instance, Renderer};
use crate::runtime::RuntimeCore;

/// Reconciled default UI render pass shared by [`Frame::draw_ui`] and host `draw_ui`: consumes any
/// staged one-shot retained pose operation (validating content revision and single-layer identity
/// on the runtime side and committing the presenter arm strictly after drawing), or falls back to
/// syncing frame effects, uploading glyph atlas + instances, and encoding the full UI pass.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_default_ui(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
) {
    if try_consume_staged_pose_ui(renderer, device, queue, encoder, target, rt, size, clear) {
        return;
    }
    {
        let _upload = StageGuard::enter(FrameStage::Upload);
        renderer.set_fade_stops(rt.fade_stops());
        crate::frame::host_step::sync_effect_slices(renderer, rt);
        let (clock_before, outlines_before, caches_before) = (
            rt.text.atlas.clock(),
            rt.text.atlas.outlines.generation(),
            rt.text.atlas.resident_caches.len(),
        );
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(device, queue, paint.atlas, paint.instances, size);
        if rt.text.atlas.clock() != clock_before
            || rt.text.atlas.outlines.generation() != outlines_before
            || rt.text.atlas.resident_caches.len() < caches_before
        {
            rt.invalidate();
        }
    }
    renderer.draw(encoder, target, clear);
}

#[allow(clippy::too_many_arguments)]
fn try_consume_staged_pose_ui(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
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
            let (clock_before, outlines_before) = (rt.text.atlas.clock(), rt.text.atlas.outlines.generation());
            let armed_draw = {
                let (paint, atlas) = (&rt.paint, &mut rt.text.atlas);
                if let Some(bridge) = paint.present.as_deref()
                    && bridge.base_stream_rev() == base_stream_rev
                    && bridge.contents.len() == 1
                {
                    let z_slot = bridge.contents[0].z_slot.min(bridge.base_instances.len());
                    renderer.arm_and_draw_pose(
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
            if rt.text.atlas.clock() != clock_before || rt.text.atlas.outlines.generation() != outlines_before {
                rt.invalidate();
            }
            let Some(armed_draw) = armed_draw else {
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
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.rt.fade_stops());
        let (clock_before, outlines_before) = (
            self.rt.core().text.atlas.clock(),
            self.rt.core().text.atlas.outlines.generation(),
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
        {
            self.rt.invalidate();
        }
    }

    /// Uploads custom instance `lists` back to back into [`Self::ui`] via
    /// [`Renderer::prepare_lists`](crate::render::Renderer::prepare_lists), syncing
    /// [`Self::fade_stops`] and borrowing [`Self::rt`]'s glyph atlas through
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut).
    #[inline]
    pub fn prepare_ui_lists(&mut self, lists: &[&[Instance]]) -> Vec<std::ops::Range<u32>> {
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.rt.fade_stops());
        let (clock_before, outlines_before) = (
            self.rt.core().text.atlas.clock(),
            self.rt.core().text.atlas.outlines.generation(),
        );
        let paint = self.rt.paint_buffers_mut();
        let out = self
            .ui
            .prepare_lists(self.device, self.queue, paint.atlas, lists, self.size);
        if self.rt.core().text.atlas.clock() != clock_before
            || self.rt.core().text.atlas.outlines.generation() != outlines_before
        {
            self.rt.invalidate();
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
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::frame::stage::{FrameStage, StageBoundary, StageGuard, new_host_observability};
    use crate::render::{Gpu, OFFSCREEN_FORMAT};
    use crate::{App, AppSpec, Env, Runtime, el, text};

    #[test]
    fn draw_default_ui_brackets_prepare_ui_under_upload_stage() {
        let Some(gpu) = Gpu::test_headless_or_noop() else {
            return;
        };
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("paint-upload-stage-test"),
            size: wgpu::Extent3d { width: 64, height: 32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut rt = Runtime::new(
            (),
            |_, _| el().child(text("upload stage")),
            (64.0, 32.0),
            Env::default(),
        );
        rt.frame(0.0);

        let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
        let sink = events.clone();
        let mut app = App::new(AppSpec::new("paint-stage", (64.0, 32.0), || (), |_, _| el()))
            .on_frame_stage(move |e| sink.borrow_mut().push((e.stage(), e.boundary())));
        let obs = new_host_observability(app.observability.take(), Some("main"));

        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let _scope = obs.scope_stages(Some(1));
            let _redraw = StageGuard::enter(FrameStage::Redraw);
            let _encode = StageGuard::enter(FrameStage::Encode);
            draw_default_ui(
                &mut renderer,
                &gpu.device,
                &gpu.queue,
                &mut encoder,
                &view,
                rt.core_mut(),
                (64, 32),
                [0.0; 4],
            );
        }
        renderer.submit(&gpu.queue, encoder);

        let recorded = events.borrow();
        let mut stack = Vec::new();
        let mut upload_inside_encode = 0usize;
        for &(stage, boundary) in recorded.iter() {
            match boundary {
                StageBoundary::Begin => {
                    if stage == FrameStage::Upload && stack.last() == Some(&FrameStage::Encode) {
                        upload_inside_encode += 1;
                    }
                    if stage == FrameStage::GlyphAtlas {
                        assert_eq!(
                            stack.last(),
                            Some(&FrameStage::Upload),
                            "GlyphAtlas inside prepare_ui must nest under Upload, not Encode: {recorded:?}",
                        );
                    }
                    stack.push(stage);
                }
                StageBoundary::End => {
                    assert_eq!(stack.pop(), Some(stage), "unbalanced stage close: {recorded:?}");
                }
            }
        }
        assert!(stack.is_empty(), "unclosed stages: {stack:?}");
        assert_eq!(upload_inside_encode, 1, "draw_default_ui must bracket prepare_ui in Upload: {recorded:?}");
    }
}
