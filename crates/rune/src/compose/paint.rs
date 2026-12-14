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
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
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
    let shadow_matches = renderer
        .core
        .held_instances(ui_paint, rt.instances.len())
        .is_some();
    match rt.frame.take_default_ui_prepared(
        renderer.core.prepare_seq(),
        size,
        clear,
        renderer.fade_stops(),
        renderer.srgb_blend(),
        ui_paint,
        rt.instances.len(),
        shadow_matches,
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
                if let Some(bridge) = rt.paint.present.as_deref_mut() {
                    bridge.record_pose_rejection(
                        crate::present::PoseRejectReason::CompositorOrEffectPass,
                    );
                }
                return false;
            };
            let armed_committed = if let Some(bridge) = rt.paint.present.as_deref_mut()
                && let Some(frame) = bridge.latest_frame()
                && let Ok((armed, _)) = bridge.plan_arm_single_layer(
                    &frame,
                    [size.0, size.1],
                    armed_draw.atlas_epoch,
                    armed_draw.binding_epoch,
                )
            {
                let _ = bridge.commit_armed_pose(armed);
                bridge.armed_pose_layer().is_some()
            } else {
                false
            };
            if armed_committed {
                rt.record_pose_arm_committed();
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
        self.rt.core_mut().frame.clear_default_ui_prepared();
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

    fn test_target(device: &wgpu::Device, size: (u32, u32)) -> (wgpu::Texture, wgpu::TextureView) {
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("paint-handover-test"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        (target, view)
    }

    fn quad_has_ink(atlas: &crate::text::Atlas, q: &crate::text::GlyphQuad) -> bool {
        let w = q.rect[2].round() as u32;
        let h = q.rect[3].round() as u32;
        if w == 0 || h == 0 {
            return true;
        }
        let texel_w = if q.lcd { w * 3 } else { w };
        let [ux, uy] = q.atlas_uv();
        let data = atlas
            .page_data(q.atlas_page())
            .expect("CPU atlas page must stay retained during handover");
        let stride = crate::text::ATLAS_SIZE as usize;
        (0..h).any(|row| {
            let start = (uy as u32 + row) as usize * stride + ux as usize;
            data[start..start + texel_w as usize].iter().any(|&b| b > 0)
        })
    }

    #[test]
    fn handover_compositor_draw_ui_retains_cpu_outlines_and_releases_after_commit() {
        use crate::FontSmoothing;
        use crate::render::cpu_boot;
        use crate::text::{AtlasBacking, OutlineBacking, outline::Support};

        let Some(gpu) = Gpu::test_headless_or_noop() else {
            return;
        };
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let size = (400, 120);
        let (_target, view) = test_target(&gpu.device, size);
        let mut rt = Runtime::new(
            (),
            |_, _| el().child(text("General Worktree Tab position Default worktree")),
            (320.0, 96.0),
            Env::new(true, 1.25),
        );
        rt.core_mut().text.set_respect_user_font_smoothing(false);
        rt.core_mut().text.set_font_smoothing(FontSmoothing::WindfoilChromium);
        cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
        rt.frame(0.0);
        let rep0 = cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1);
        assert!(rep0.masks > 0);
        assert!(rt.core().text.atlas.outlines.has_records());
        assert!(rt.core().text.atlas.outlines.has_full_cpu_texels());

        // Entering handover keeps Support::MasksOnly across attach_text and retains full CPU
        // outlines & atlas pages across BOTH Frame::draw_ui() and Frame::prepare_ui().
        renderer.set_retain_cpu_for_handover(true);
        renderer.attach_text(&mut rt.core_mut().text.atlas);
        assert_eq!(rt.core().text.atlas.outlines.support(), Support::MasksOnly);

        for use_draw_ui in [true, false] {
            let mut guard = renderer.retain_cpu_for_handover_guard();
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let mut frame = Frame {
                    device: &gpu.device,
                    queue: &gpu.queue,
                    encoder: &mut encoder,
                    target: &view,
                    format: OFFSCREEN_FORMAT,
                    size,
                    dt: 0.0,
                    update_ms: 0.0,
                    rt: &mut rt,
                    ui: &mut guard,
                };
                if use_draw_ui {
                    frame.draw_ui();
                } else {
                    frame.prepare_ui();
                    frame.ui.draw(frame.encoder, frame.target, [0.0; 4]);
                }
            }
            guard.submit(&gpu.queue, encoder);
            assert!(rt.core().text.atlas.outlines.has_full_cpu_texels());
            assert_eq!(rt.core().text.atlas.outlines.backing(), OutlineBacking::Cpu);
            assert_eq!(rt.core().text.atlas.outlines.support(), Support::MasksOnly);
            assert_eq!(rt.core().text.atlas.backing(), AtlasBacking::Cpu);
        }

        // After handover commits, attach_text promotes Support::Drawn and the first GPU frame
        // releases CPU atlas pages and drops CPU outline texels to 0 B on non-Apple backends.
        renderer.set_retain_cpu_for_handover(false);
        renderer.attach_text(&mut rt.core_mut().text.atlas);
        assert_eq!(rt.core().text.atlas.outlines.support(), Support::Drawn);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut frame = Frame {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut encoder,
                target: &view,
                format: OFFSCREEN_FORMAT,
                size,
                dt: 0.0,
                update_ms: 0.0,
                rt: &mut rt,
                ui: &mut renderer,
            };
            frame.draw_ui();
        }
        renderer.submit(&gpu.queue, encoder);
        assert_eq!(rt.core().text.atlas.outlines.support(), Support::Drawn);
        assert_eq!(rt.core().text.atlas.backing(), AtlasBacking::Gpu);
        if !cfg!(target_vendor = "apple") && !renderer.core.is_software_adapter() {
            assert_eq!(rt.core().text.atlas.outlines.backing(), OutlineBacking::Gpu);
            assert_eq!(rt.core().text.atlas.outlines.cpu_texel_bytes(), 0);
        } else if renderer.core.is_software_adapter() {
            assert_eq!(rt.core().text.atlas.outlines.backing(), OutlineBacking::Cpu);
        }
    }

    #[test]
    fn handover_compositor_125_scale_new_subpx_bins_have_zero_dropped_letters() {
        use crate::FontSmoothing;
        use crate::render::cpu_boot;
        use crate::text::outline::Support;
        use crate::tok::TextStyle;

        let Some(gpu) = Gpu::test_headless_or_noop() else {
            return;
        };
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let size = (480, 120);
        let (_target, view) = test_target(&gpu.device, size);
        let mut rt = Runtime::new(
            (),
            |_, _| el().child(text("General Worktree Tab position Default worktree")),
            (384.0, 96.0),
            Env::new(true, 1.25),
        );
        rt.core_mut().text.set_respect_user_font_smoothing(false);
        rt.core_mut().text.set_font_smoothing(FontSmoothing::WindfoilChromium);
        cpu_boot::attach_text(&mut rt.core_mut().text.atlas);

        // Frame 0 on CPU populates outline records for 'e', 'r', 'a', 't', etc. at 1.25x scale.
        let labels = ["General", "Worktree", "Tab position", "Default worktree"];
        let style = TextStyle::new(14.0, 400.0);
        rt.frame(0.0);
        {
            let ts = &mut rt.core_mut().text;
            let mut f0_quads = Vec::new();
            for (li, label) in labels.iter().enumerate() {
                let layout = ts.layout_rich(label, &[], style, 1.25, None);
                ts.glyphs_for_layout(&layout, 1.25, [0.0, 12.0 + li as f32 * 22.0], true, &mut f0_quads);
            }
            assert!(!f0_quads.is_empty());
        }
        assert!(cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1).masks > 0);

        // Handover frame drawn through Compositor Frame::draw_ui() with retain_cpu guard.
        renderer.set_retain_cpu_for_handover(true);
        renderer.attach_text(&mut rt.core_mut().text.atlas);
        {
            let mut guard = renderer.retain_cpu_for_handover_guard();
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let mut frame = Frame {
                    device: &gpu.device,
                    queue: &gpu.queue,
                    encoder: &mut encoder,
                    target: &view,
                    format: OFFSCREEN_FORMAT,
                    size,
                    dt: 0.0,
                    update_ms: 0.0,
                    rt: &mut rt,
                    ui: &mut guard,
                };
                frame.draw_ui();
            }
            guard.submit(&gpu.queue, encoder);
        }
        assert!(rt.core().text.atlas.outlines.has_full_cpu_texels());
        assert_eq!(rt.core().text.atlas.outlines.support(), Support::MasksOnly);

        // Subsequent paused-handover CPU redraw lays out the same Frame-0 letters at new
        // fractional x positions (new subpx bins) reusing Frame-0 outline records at 1.25x scale.
        let mut all_quads = Vec::new();
        {
            let ts = &mut rt.core_mut().text;
            ts.begin_frame();
            for (li, label) in labels.iter().enumerate() {
                let layout = ts.layout_rich(label, &[], style, 1.25, None);
                for phase in 1..8u32 {
                    let x = phase as f32 * 0.2;
                    ts.glyphs_for_layout(&layout, 1.25, [x, 12.0 + li as f32 * 22.0], true, &mut all_quads);
                }
            }
        }
        assert!(!all_quads.is_empty());
        assert!(
            rt.core().text.atlas.has_pending_fills(),
            "new subpx bins at 1.25x scale must queue fresh CPU fills reusing Frame-0 outlines",
        );
        let rep = cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1);
        assert!(rep.masks > 0);
        assert!(!rt.core().text.atlas.has_pending_fills());

        let dropped = all_quads
            .iter()
            .filter(|q| !quad_has_ink(&rt.core().text.atlas, q))
            .count();
        assert_eq!(dropped, 0, "every new subpx glyph bin during paused handover must have ink");
    }
}
