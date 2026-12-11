//! GPU resource preparation, partial damage planning, compositor/UI encoding,
//! presentation and `frame-profile` live-log stamping for [`super::Host`].

#[cfg(any(target_os = "macos", feature = "frame-profile"))]
use super::stepping::FrameMove;
use super::{CompositorFrame, Host};
use crate::frame::host_step::{
    RenderPrep, StepInfo, create_frame_encoder, draw_ui, prepare_gpu_resources_with,
};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::time::Instant;
use crate::window::surface::damage;
#[cfg(target_os = "windows")]
use crate::window::win32::handover;

/// First frame encoded mark (`crate::marks`).
static FIRST_ENCODED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) struct PreparedWindowFrame {
    pub(super) frame: wgpu::SurfaceTexture,
    pub(super) view: wgpu::TextureView,
    pub(super) encoder: wgpu::CommandEncoder,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) size: (u32, u32),
    pub(super) part: Option<damage::RectList<[i32; 4]>>,
    pub(super) whole_why: Option<&'static str>,
    pub(super) present_rect: Option<damage::RectList<[i32; 4]>>,
    pub(super) capture: Option<crate::frame::capture::GpuCaptureBatch>,
    pub(super) encoded_present_frame_id: Option<crate::present::FrameId>,
    pub(super) pose_only: bool,
    pub(super) ui_prepared: bool,
}

/// Optional `frame-profile` timestamps and diagnostics carried across one window frame.
#[derive(Default)]
pub(in crate::window) struct FrameProfile {
    #[cfg(feature = "frame-profile")]
    pub(super) loop_why: Option<&'static str>,
    #[cfg(feature = "frame-profile")]
    pub(super) whole_why: Option<&'static str>,
    #[cfg(feature = "frame-profile")]
    pub(super) loop_check: Option<(usize, f32)>,
    #[cfg(feature = "frame-profile")]
    pub(super) forced_miss_checked: bool,
    #[cfg(feature = "frame-profile")]
    pub(super) entry: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) start: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) acquired: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) built: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) uploaded: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) encoded: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) submitted: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    pub(super) frame: Option<crate::frame::live_log::Frame>,
}

impl FrameProfile {
    #[inline]
    pub(in crate::window) fn mark_entry(&mut self) {
        #[cfg(feature = "frame-profile")]
        { self.entry = crate::frame::live_log::on().then(crate::frame::live_log::Stamp::now); }
    }

    #[inline]
    pub(in crate::window) fn mark_start(&mut self) {
        #[cfg(feature = "frame-profile")]
        if self.start.is_none() {
            self.start = crate::frame::live_log::on().then(crate::frame::live_log::Stamp::now);
        }
    }

    #[inline]
    pub(in crate::window) fn mark_acquired(&mut self) {
        #[cfg(feature = "frame-profile")]
        if self.acquired.is_none() {
            self.acquired = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    pub(in crate::window) fn mark_built(&mut self) {
        #[cfg(feature = "frame-profile")]
        { self.built = self.start.map(|_| crate::frame::live_log::Stamp::now()); }
    }

    #[inline]
    pub(in crate::window) fn mark_uploaded(&mut self) {
        #[cfg(feature = "frame-profile")]
        { self.uploaded = self.start.map(|_| crate::frame::live_log::Stamp::now()); }
    }

    #[inline]
    pub(in crate::window) fn mark_encoded(&mut self) {
        #[cfg(feature = "frame-profile")]
        { self.encoded = self.start.map(|_| crate::frame::live_log::Stamp::now()); }
    }

    #[inline]
    pub(in crate::window) fn mark_submitted(&mut self) {
        #[cfg(feature = "frame-profile")]
        { self.submitted = self.start.map(|_| crate::frame::live_log::Stamp::now()); }
    }

    #[inline]
    pub(in crate::window) fn set_loop_why(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        { self.loop_why = Some(why); }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    pub(in crate::window) fn set_loop_why_if_none(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        if self.loop_why.is_none() { self.loop_why = Some(why); }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    pub(in crate::window) fn set_whole_why(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        { self.whole_why = Some(why); }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    pub(in crate::window) fn take_loop_check(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(feature = "frame-profile")]
        { self.loop_check = rt.loop_checked(); }
        #[cfg(not(feature = "frame-profile"))]
        { let _ = rt.loop_checked(); }
    }

    #[cfg(feature = "frame-profile")]
    pub(in crate::window) fn build_frame(
        &mut self,
        host: &mut Host,
        animating: bool,
        looped: Option<&Vec<u32>>,
        damage: Option<Vec<[i32; 4]>>,
    ) {
        let damage_seen = host.win.as_ref().and_then(|l| l.damage.seen);
        self.build_frame_core(host.app.rt_mut(), damage_seen, animating, looped, damage);
    }

    #[cfg(feature = "frame-profile")]
    pub(in crate::window) fn build_frame_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        damage_seen: Option<[u32; 4]>,
        animating: bool,
        looped: Option<&Vec<u32>>,
        damage: Option<Vec<[i32; 4]>>,
    ) {
        self.frame = match (self.start, self.acquired, self.built, self.uploaded, self.encoded, self.submitted) {
            (Some(start), Some(acquired), Some(built), Some(uploaded), Some(encoded), Some(submitted)) => {
                Some(crate::frame::live_log::Frame {
                    entry: self.entry.unwrap_or(start),
                    start, acquired, built, uploaded, encoded, submitted,
                    presented: crate::frame::live_log::Stamp::now(),
                    phases: crate::frame::profile::take(),
                    nodes: rt.semantic_view().nodes().len(),
                    shaped: rt.stats.shaped,
                    instances: rt.instances.len(),
                    animating,
                    why: rt.take_commit_why(),
                    next: 0,
                    poll_due: None,
                    loop_due: None,
                    loops: Vec::new(),
                    damage,
                    whole: self.whole_why,
                    change: damage_seen,
                    looped: looped.map(Vec::len),
                    loop_why: self.loop_why,
                    loop_check: self.loop_check.take(),
                })
            }
            _ => None,
        };
    }

    #[inline]
    pub(in crate::window) fn flush(&mut self, host: &Host, animating: bool, next_tick: Option<Instant>) {
        #[cfg(feature = "frame-profile")]
        self.flush_core(host.app.rt(), FrameMove::moving(&host.frame_move), animating, next_tick);
        #[cfg(not(feature = "frame-profile"))]
        let _ = (host, animating, next_tick);
    }

    #[cfg(any(target_os = "windows", feature = "frame-profile"))]
    #[inline]
    pub(in crate::window) fn flush_core(
        &mut self,
        rt: &crate::runtime::RuntimeCore,
        frame_moving: bool,
        animating: bool,
        next_tick: Option<Instant>,
    ) {
        #[cfg(feature = "frame-profile")]
        if let Some(mut f) = self.frame.take() {
            f.next = [
                animating,
                frame_moving,
                rt.needs_commit(),
                rt.stale() && !rt.needs_commit(),
                rt.has_pending_input(),
                rt.live_pending(),
                rt.host.window_frame.is_some(),
                crate::window::surface::timer_wants_frame_core(rt, next_tick),
            ]
            .iter()
            .enumerate()
            .fold(0u16, |bits, (i, on)| bits | (u16::from(*on) << i));
            f.poll_due = rt.poll_wake_deadline().map(|d| d - rt.polled_at());
            f.loop_due = rt.motion_wake_deadline().map(|d| d - rt.polled_at());
            if f.loop_due.is_some() { f.loops = rt.fp_loops(); }
            crate::frame::live_log::frame(f);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = (rt, frame_moving, animating, next_tick);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_window_render(
    host: &mut Host, drawable: wgpu::SurfaceTexture, corners: f32, looped: Option<&Vec<u32>>,
    pose_plan: Option<crate::present::PosePlan>, profile: &mut FrameProfile, info: &mut StepInfo,
) -> RenderPrep<PreparedWindowFrame> {
    let _upload = StageGuard::enter(FrameStage::Upload);
    let (size, has_alpha) = match host.win.as_ref() {
        Some(l) => ((l.config.width, l.config.height), l.alpha.is_some()),
        None => unreachable!("window lives across frame"),
    };
    let (encoded_present_frame_id, pose_only) = host.prepare_retained_pose_for_render(pose_plan, size, has_alpha);
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        unreachable!("window and gpu live across frame");
    };
    let target_format = crate::window::blend_target(l.config.format, host.app.rt().srgb_blend());
    let view = drawable.texture.create_view(&wgpu::TextureViewDescriptor {
        format: (target_format != l.config.format).then_some(target_format),
        ..Default::default()
    });
    // A client-side frame's rounded bottom corners: the content outside them is cleared off
    // this drawable, right after everything else that draws there.
    if corners > 0. {
        crate::window::surface::corners::prepare(&mut l.corners, &gpu.device, &gpu.queue, size, target_format, corners);
    }
    if pose_only {
        l.damage.reset();
        profile.mark_uploaded();
        let encoder = create_frame_encoder(gpu);
        profile.set_whole_why("retained pose");
        return RenderPrep::Ready(PreparedWindowFrame {
            frame: drawable, view, encoder, target_format, size, part: None,
            whole_why: Some("retained pose"), present_rect: None, capture: None,
            encoded_present_frame_id, pose_only: true, ui_prepared: false,
        });
    }
    // Pending image atlas writes: in-place slot updates route to partial damage; full-page uploads draw whole.
    let dirty_images = host.app.rt().images.dirty_images();
    {
        let rt = host.app.rt_mut();
        #[cfg(all(target_os = "windows", feature = "media"))]
        let (fixed_alpha, mut layers_again) = (host.options.transparent, false);
        prepare_gpu_resources_with(renderer, gpu, rt, size, true, |renderer, rt| {
            // Playing clips on their own layer (`video_layer`): the surfaces this frame punches out.
            #[cfg(all(target_os = "windows", feature = "media"))]
            {
                let premultiplied = l.config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
                let punch_ready = renderer.surface_punch_ready();
                let native = &mut l.native;
                let layers = native.video_layers.frame(&rt.surfaces, &rt.instances, native.mode.handover(), premultiplied, punch_ready, fixed_alpha);
                renderer.set_punched_surfaces(layers.punched);
                layers_again = layers.again;
            }
            #[cfg(not(all(target_os = "windows", feature = "media")))]
            let _ = (renderer, rt);
        });
        #[cfg(all(target_os = "windows", feature = "media"))]
        { info.animating |= layers_again; }
        #[cfg(not(all(target_os = "windows", feature = "media")))]
        let _ = info;
        // The paint the instances come from, and on a loop-only frame the only ones it changed.
        renderer.next_instances_with_prefix(rt.paint_count(), looped.cloned(), rt.upload_prefix_proof(looped.is_some()), &rt.instances);
    }
    let encoder = create_frame_encoder(gpu);
    // Check retained pose arming BEFORE damage planning so an arming frame neither wastes
    // partial-damage work nor leaves stale armed damage rects behind on the renderer.
    let pose_arming = host.maybe_stage_arm_retained_pose(size, has_alpha, !dirty_images.is_none(), looped.is_some());
    let (part, whole_why) = if pose_arming {
        if let Some(l) = host.win.as_mut() { l.damage.reset(); }
        profile.set_whole_why("retained pose arm");
        (None, Some("retained pose arm"))
    } else {
        let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
            unreachable!("window and gpu live across frame");
        };
        let rt = host.app.rt();
        let copy_dst = crate::render::damage_restore_via_copy(l.config.usage, gpu.backend());
        let whole = if l.alpha.is_some() {
            Some("alpha")
        } else if dirty_images.is_whole() {
            Some("image")
        } else if host.app.compositor_draws_own() && !host.app.compositor_partial_frames() {
            Some("compositor")
        } else {
            gpu.whole_frames_reason()
        };
        // A compositor that opted in to partial frames: its `draw_with` takes what's armed, and
        // its effect slots, unchanged (`Frame::effects_unchanged`), don't stop the arming.
        renderer.arm_for_compositor(whole.is_none() && host.app.compositor_partial_frames());
        // A new swap chain (`rebind_alpha`, a replaced surface, any configure: a resize, a blend
        // switch, `acquire` retrying an outdated surface) draws its first frame whole, through
        // `plan`, even when only a loop asked for it (the step has run; the frame draws it whole).
        let swap = l.swap_generation();
        renderer.set_damage_copy_target(damage::copy_ring_target(l.surface.as_ref(), swap, whole.is_none() && corners == 0.0 && !host.app.has_compositor()));
        let atlas = damage::GlyphAtlas::of(&rt.text.atlas);
        let fade_stops = rt.fade_stops();
        let loop_ok = looped.is_none_or(|p| match l.damage.can_patch_loop(renderer.last_instances(), &rt.instances, p, size, rt.clear_color_for([size.0 as f32, size.1 as f32]), swap, atlas, fade_stops) {
            Ok(()) => true,
            Err(why) => { profile.set_loop_why(why); false }
        });
        let armed = looped.map(Vec::as_slice).filter(|_| whole.is_none() && loop_ok && dirty_images.is_none()).and_then(|p| {
            match renderer.core.arm_loop_inline(&gpu.device, &gpu.queue, rt.paint_count(), &rt.instances, p, rt.clear_color_for([size.0 as f32, size.1 as f32]), size, l.config.format, copy_dst) {
                Ok(rects) => Some(rects),
                Err(why) => { profile.set_loop_why(why); None }
            }
        });
        if let Some(present) = armed {
            (Some(present), None)
        } else {
            let skip_prefix = renderer.damage_skip_prefix(rt.upload_prefix_proof(looped.is_some()), &rt.instances);
            let allow_scroll = copy_dst && !host.app.has_compositor() && crate::render::scroll_blit_fits(size, l.config.format);
            let planned = l.damage.plan_with_images_inline(renderer.last_instances(), &rt.instances, size, rt.clear_color_for([size.0 as f32, size.1 as f32]), swap, atlas, fade_stops, whole.is_none(), dirty_images.as_rects(), skip_prefix, allow_scroll);
            match planned.plan {
                damage::InlinePlan::All(why) => { let r = whole.unwrap_or(why); profile.set_whole_why(r); (None, Some(r)) }
                damage::InlinePlan::Part { draw, present } => {
                    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, rt.clear_color_for([size.0 as f32, size.1 as f32]), size, l.config.format, copy_dst);
                    renderer.note_armed_dirty_image(&rt.instances, planned.first_dirty_image);
                    (Some(present), None)
                }
                damage::InlinePlan::ScrollBlit { blit, draw, present } => {
                    if !host.app.has_compositor()
                        && renderer.arm_damage_scroll_culled(&gpu.device, &gpu.queue, &rt.instances, blit, &draw, rt.clear_color(), size, l.config.format, copy_dst)
                    { (Some(present), None) } else { let r = whole.unwrap_or("scroll"); profile.set_whole_why(r); (None, Some(r)) }
                }
            }
        }
    };
    // Run default-UI `prepare_ui` inside `FrameStage::Upload` so shadow diffing, compact glyph
    // repacking, and staging writes are not misattributed to `FrameStage::Encode`.
    let ui_prepared = if !host.app.has_compositor() && !pose_arming && !host.poll_gpu_loss()
        && let Some((gpu, renderer)) = host.gpu.as_mut()
    {
        let rt = host.app.rt_mut();
        renderer.set_fade_stops(rt.fade_stops());
        let before = (rt.text.atlas.clock(), rt.text.atlas.outlines.generation(), rt.text.atlas.resident_caches.len());
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, size);
        if rt.text.atlas.clock() != before.0 || rt.text.atlas.outlines.generation() != before.1 || rt.text.atlas.resident_caches.len() < before.2 {
            rt.invalidate();
        }
        true
    } else { false };
    profile.mark_uploaded();
    RenderPrep::Ready(PreparedWindowFrame {
        frame: drawable, view, encoder, target_format, size, part, whole_why,
        present_rect: None, capture: None, encoded_present_frame_id, pose_only: false, ui_prepared,
    })
}

/// Outcome of encoding one window frame, separating compositor animation from actual GPU loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct RenderFrameOutcome {
    pub(in crate::window) comp_animating: bool,
    pub(in crate::window) gpu_failed: bool,
}

pub(super) fn render_window_frame(
    host: &mut Host, prepared: &mut PreparedWindowFrame, corners: f32, profile: &mut FrameProfile, info: &StepInfo,
) -> RenderFrameOutcome {
    let _encode = StageGuard::enter(FrameStage::Encode);
    if host.poll_gpu_loss() { return RenderFrameOutcome { comp_animating: false, gpu_failed: true }; }
    let (has_corners, has_alpha) = host.win.as_ref().map_or((false, false), |l| {
        (l.corners.as_ref().is_some_and(|c| c.is_prepared()) && corners > 0.0, l.alpha.is_some())
    });
    super::draw::gpu_telemetry::begin_gpu_frame_telemetry(host, has_corners || has_alpha);
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        return RenderFrameOutcome { comp_animating: false, gpu_failed: true };
    };
    let target = l.alpha.as_ref().map_or(&prepared.view, |a| &a.view);
    let comp_animating = if host.app.has_compositor() {
        host.app.render_compositor(CompositorFrame {
            device: &gpu.device, queue: &gpu.queue, encoder: &mut prepared.encoder, target,
            format: prepared.target_format, size: prepared.size, dt: info.dt, update_ms: info.update_ms, ui: &mut *renderer,
        })
    } else if prepared.ui_prepared {
        renderer.draw(&mut prepared.encoder, target, host.app.rt().clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]));
        false
    } else {
        let rt = host.app.rt_mut();
        let clear = rt.clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        draw_ui(renderer, gpu, &mut prepared.encoder, target, rt, prepared.size, clear);
        false
    };
    // Every frame, so a frame drawn whole leaves the kept frame behind; catch-up (`KeptDraw::Whole`)
    // presents whole, while unchanged contained `effect_backdrop` fallbacks keep dirty rects.
    let preserve_present = prepared.part.as_deref().is_some_and(|part| renderer.can_present_whole_as_partial(part, prepared.size));
    match (renderer.damage_drawn(), prepared.part.take()) {
        (Ok(crate::render::KeptDraw::Partial), part) => prepared.present_rect = part,
        (Ok(crate::render::KeptDraw::Whole), Some(_)) => { prepared.whole_why = Some("kept behind"); profile.set_whole_why("kept behind"); }
        (Err(why), Some(part)) if preserve_present => { prepared.present_rect = Some(part); prepared.whole_why = Some(why); profile.set_whole_why(why); }
        (Err(why), Some(_)) => { prepared.whole_why = Some(why); profile.set_whole_why(why); }
        (Ok(crate::render::KeptDraw::Whole) | Err(_), None) => {}
    }
    // A client-side frame's rounded bottom corners: faded off the premultiplied composition,
    // before a surface that takes straight alpha converts it.
    let corners_ts = (!has_alpha)
        .then(|| renderer.active_gpu_post_pass_end_writes())
        .flatten();
    crate::window::surface::corners::draw_timed(
        l.corners.as_ref(),
        &mut prepared.encoder,
        target,
        corners,
        corners_ts,
    );
    let captures = host.app.rt_mut().take_frame_captures();
    if !captures.is_empty() {
        let (src_texture, can_copy) = match &l.alpha {
            Some(alpha) => (alpha.texture(), true),
            None => (&prepared.frame.texture, l.config.usage.contains(wgpu::TextureUsages::COPY_SRC)),
        };
        let scale = host.app.rt().env.scale;
        prepared.capture = crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            &mut prepared.encoder,
            src_texture,
            can_copy,
            prepared.target_format, host.app.rt().srgb_blend(),
            prepared.size,
            scale,
            captures,
            &mut |id, res| host.frame_capture.send(id, res),
        );
    }
    if let Some(alpha) = &l.alpha {
        let alpha_ts = renderer.active_gpu_post_pass_end_writes();
        alpha.draw_timed(&mut prepared.encoder, &prepared.view, alpha_ts);
    }
    super::draw::gpu_telemetry::finish_gpu_encode_telemetry(host, &mut prepared.encoder, has_corners, has_alpha);
    profile.mark_encoded();
    if host.poll_device_for_terminal_loss() {
        super::draw::gpu_telemetry::on_gpu_submit_aborted(host);
        return RenderFrameOutcome { comp_animating: false, gpu_failed: true };
    }
    RenderFrameOutcome { comp_animating, gpu_failed: false }
}

#[allow(unsafe_code)]
#[allow(clippy::too_many_arguments)]
pub(super) fn submit_and_present_window(
    host: &mut Host,
    prepared: PreparedWindowFrame,
    looped: Option<&Vec<u32>>,
    profile: &mut FrameProfile,
    encoded: &mut Option<Instant>,
    drawable: &mut Option<u64>,
    present_returned: &mut Option<Instant>,
    encoded_present_frame_id_out: &mut Option<crate::present::FrameId>,
    #[cfg(target_os = "macos")] transactional: bool, info: &StepInfo,
) -> Instant {
    // macOS: the first frame of a window already on screen is taken as finished when it is
    // presented. The GPU takes 9,000 to 18,000 µs over it (an M4's, by the command buffer's own
    // GPU times), and the UI thread has AppKit's launch work, the next frame and input to get
    // to meanwhile. A frame a hidden window prepares still waits for the GPU: a reveal shows it.
    #[cfg(target_os = "macos")]
    let waits = host.launcher() || !host.life.shown() || std::env::var_os("RUNE_FIRST_FRAME_WAITS").is_some();
    #[cfg(not(target_os = "macos"))]
    let waits = true;
    // Unpack so `frame` (the live `wgpu::SurfaceTexture`) can always be dropped BEFORE any
    // terminal surface/GPU teardown runs (`note_frame_texture_released`).
    let PreparedWindowFrame {
        frame,
        view,
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        mut encoder,
        size,
        whole_why,
        present_rect,
        mut capture,
        encoded_present_frame_id,
        pose_only,
        ..
    } = prepared;
    if host.poll_device_for_terminal_loss() || host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost()) {
        super::draw::gpu_telemetry::on_gpu_submit_aborted(host);
        if let Some(fid) = encoded_present_frame_id {
            host.retire_failed_retained_frame(fid, pose_only, crate::present::PoseRejectReason::SurfaceOrDeviceLost);
        }
        *encoded_present_frame_id_out = None;
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| host.frame_capture.send(id, res));
        }
        drop((encoder, view, frame));
        host.note_frame_texture_released();
        return crate::time::now();
    }
    #[cfg(target_os = "linux")]
    let readback = {
        let (Some(l), Some((gpu, _))) = (host.win.as_mut(), host.gpu.as_mut()) else {
            super::draw::gpu_telemetry::on_gpu_submit_aborted(host);
            if let Some(batch) = capture.take() {
                batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| host.frame_capture.send(id, res));
            }
            drop((encoder, view, frame));
            host.note_frame_texture_released();
            return crate::time::now();
        };
        crate::window::linux::handover::readback(l, gpu, &mut encoder, &frame)
    };
    let Some((gpu, renderer)) = host.gpu.as_mut() else {
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| host.frame_capture.send(id, res));
        }
        drop((encoder, view, frame));
        host.note_frame_texture_released();
        return crate::time::now();
    };
    {
        let _submit = StageGuard::enter(FrameStage::Submit);
        renderer.submit(&gpu.queue, encoder);
    }
    renderer.finish_gpu_timer_submit(&gpu.queue);
    // Drop the view before checking/presenting; never call `pre_present_notify()` (which arms an
    // unfulfillable Wayland frame callback) or `queue.present()` on a lost/latched device under
    // either `Terminal` or `Recover`.
    drop(view);
    let terminal_lost = host.poll_device_for_terminal_loss();
    let gpu_lost = host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost());
    if !crate::render::loss_latch::should_present_after_submit(gpu_lost, terminal_lost) {
        if let Some(fid) = encoded_present_frame_id {
            host.retire_failed_retained_frame(fid, pose_only, crate::present::PoseRejectReason::SurfaceOrDeviceLost);
        }
        *encoded_present_frame_id_out = None;
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| host.frame_capture.send(id, res));
        }
        drop(frame);
        host.note_frame_texture_released();
        return crate::time::now();
    }
    let (Some(l), Some((gpu, _))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| host.frame_capture.send(id, res));
        }
        drop(frame);
        host.note_frame_texture_released();
        return crate::time::now();
    };
    if let Some(batch) = capture.take() {
        batch.spawn_native(gpu.clone(), host.frame_capture.sink());
    }
    profile.mark_submitted();
    crate::marks::mark_once(&FIRST_ENCODED, "frame.first.encoded");
    *encoded = host.frame_reports.stamp();
    let mut present_stage = StageGuard::enter(FrameStage::Present);
    l.window.pre_present_notify();
    #[cfg(target_os = "macos")]
    {
        let rt = host.app.rt();
        let (draws, scale) = crate::system_material::present_draws(rt);
        let (nv_draws, _) = crate::native_view::present_draws(rt);
        let (dc_draws, rt_clock) = (rt.paint.host_dot_cycles(), rt.clock);
        let native = &mut l.native;
        native.dot_cycles.present(dc_draws, scale, rt_clock, || native.native_views.present(nv_draws, scale, || native.materials.present(draws, scale, || gpu.queue.present(frame))));
    }
    #[cfg(target_os = "windows")]
    if !gpu.forces_whole_frames()
        && let (Some(rects), Some(surface)) = (&present_rect, l.surface.as_ref())
        // SAFETY: only names the rectangles the next present changed.
        && let Some(hal) = unsafe { surface.as_hal::<wgpu::hal::api::Dx12>() } {
        let mut buf = [windows::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 }; crate::render::MAX_RECTS];
        for (d, &[left, top, right, bottom]) in buf.iter_mut().zip(rects.as_slice()) {
            *d = windows::Win32::Foundation::RECT { left, top, right, bottom };
        }
        hal.set_present_rects(&buf[..rects.len()]);
    }
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    if host.wayland
        && let (Some(rects), Some(surface)) = (&present_rect, l.surface.as_ref())
    {
        damage::vulkan_present::set_present_rects(surface, rects);
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if host.wayland && let Some(blur) = l.native.wayland_backdrop.as_mut() {
        let rt = host.app.rt();
        blur.sync_frame_materials(
            host.window_backdrop,
            host.options.transparent,
            l.surface.is_some().then_some(l.config.alpha_mode),
            false,
            (l.config.width, l.config.height),
            rt.window_scale(),
            rt.paint.wayland_material_blurs(),
            rt.paint.has_materials(),
            false,
        );
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if host.wayland && (host.frame_presented.wanted() || host.app.rt().has_pending_after_presented() || host.after_presented.has_pending_wayland_presentation() || host.app.rt().wants_present_feedback()) {
        if l.native.wayland_present.is_none() && !l.native.wayland_present_probed {
            l.native.wayland_present_probed = true;
            l.native.wayland_present = crate::platform::wayland::presentation::SurfacePresentation::for_window(&l.window);
        }
        if let Some(wp) = l.native.wayland_present.as_mut() { *drawable = wp.request_feedback(); }
    }
    #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    let _ = drawable;
    #[cfg(target_os = "windows")]
    if let Some(hwnd) = crate::platform::win32::hwnd(&l.window) {
        let (nv_draws, _) = crate::native_view::present_draws(host.app.rt());
        l.native.native_views.sync(hwnd, nv_draws);
    }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    let materials_ok = {
        let rt = host.app.rt();
        let draws = crate::system_material::windows_present_draws(rt);
        let dark = rt.env.system_dark;
        let native = &mut l.native;
        native.materials.present(draws, dark, native.mode.handover_mut(), || {
            gpu.queue.present(frame);
        })
    };
    #[cfg(not(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))))]
    gpu.queue.present(frame);
    present_stage.end();
    // `frame` has been consumed by `queue.present`: mark released before any post-present polls.
    host.note_frame_texture_released();
    *present_returned = host.frame_reports.stamp();
    let (Some(l), Some((gpu, _))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        return crate::time::now();
    };
    #[cfg(x11)]
    if !host.wayland { crate::platform::x11::resize_sync::ack_after_present(&l.window); }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    if !materials_ok {
        host.app.rt_mut().paint.set_windows_acrylic_materials(false);
        l.request_redraw();
    }
    // A window that opened on the CPU is the GPU's from this frame (`linux::handover`).
    #[cfg(target_os = "linux")]
    crate::window::linux::handover::handed(l, gpu, readback);
    #[cfg(target_os = "windows")]
    l.native.slot.presented_surface(l.surface.as_ref());
    #[cfg(target_os = "windows")]
    if (host.frame_presented.wanted() || host.app.rt().has_pending_after_presented() || host.app.rt().wants_present_feedback())
        && !gpu.is_lost()
        && let Some(surface) = l.surface.as_ref()
    {
        let hz = super::draw::display_hz(l);
        *drawable = l.native.dxgi_present.record_present(surface, crate::time::now(), hz);
    }
    let mut idle_wait = FrameIdleWait::default();
    #[cfg(target_os = "windows")]
    let mut terminal_commit_error = None;
    // A swap chain made again on a handed-over window's visual takes over now (`cpu_frame`).
    #[cfg(target_os = "windows")]
    if matches!(l.native.mode, handover::SurfaceMode::Rebinding { .. })
        && idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        )
        && let handover::SurfaceMode::Rebinding { handover } = std::mem::take(&mut l.native.mode)
    {
        if let Err(error) = handover.commit() {
            let msg = format!("the window's new swap chain couldn't take over: {error}");
            terminal_commit_error = super::create::handle_rebind_commit_failure(l, handover, host.terminal_loss.is_terminal(), error);
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback, Some(host.native_handle.key()), &msg);
        } else {
            l.native.mode = handover::SurfaceMode::Handed { handover };
        }
    }
    // Synchronized drag resize exit (`RUNE_RESIZE_SYNC=1`): once this normal flip-model frame
    // finishes on the GPU, re-attach DirectComposition and free drag resources.
    #[cfg(target_os = "windows")]
    let drag_exit_completed = if l.native.resize_sync.is_leaving() {
        Some(idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        ))
    } else {
        None
    };
    // The frame landed with this present; later ones needn't wait for a transaction.
    #[cfg(target_os = "macos")]
    if !FrameMove::moving(&host.frame_move) { l.present_with_transaction(false); }
    if !l.first_frame.ready() && !waits && l.first_frame.deadline().is_none() {
        if !gpu.is_lost() {
            l.first_frame.gpu_done();
            gpu.queue.on_submitted_work_done(|| crate::marks::mark("frame.first.gpu_done"));
        }
    } else if !l.first_frame.ready()
        && idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        )
    {
        l.first_frame.gpu_done();
        crate::marks::mark("frame.first.gpu_done");
        #[cfg(target_os = "windows")]
        crate::platform::win32::unidle_d3d_threads_soon();
    }
    // The window shows once the GPU has finished a frame matching its current size.
    #[cfg(target_os = "windows")]
    if l.surface_ok && l.native.cloak.held() && {
        let inner = l.window.inner_size();
        crate::platform::win32::Cloak::size_matches(
            (l.config.width, l.config.height),
            (inner.width, inner.height),
            crate::window::surface::max_surface_dim(Some(gpu)),
        )
    } && idle_wait.wait_live(
        || rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()),
        || gpu.is_lost(),
    ) {
        l.native.cloak.lift(&l.window, host.native_handle.is_concealed());
        crate::marks::mark("window.shown");
    }
    // The frame reached the screen only if the device stayed alive through submit, present, and
    // any synchronous wait above; a lost frame must keep `surface_retries` moving toward GiveUp.
    let present_ok = finalize_present_retries(gpu.is_lost() || !l.surface_ok, &mut l.surface_retries);
    if present_ok {
        if pose_only && let Some(fid) = encoded_present_frame_id {
            host.note_retained_pose_submit_succeeded(fid);
        }
        *encoded_present_frame_id_out = encoded_present_frame_id;
    } else {
        if let Some(fid) = encoded_present_frame_id {
            host.retire_failed_retained_frame(fid, pose_only, crate::present::PoseRejectReason::SurfaceOrDeviceLost);
        }
        *encoded_present_frame_id_out = None;
    }
    #[cfg(target_os = "windows")]
    if let Some(reason) = terminal_commit_error {
        host.fail_terminal_rebind_commit(reason);
        return crate::time::now();
    }
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else { return crate::time::now(); };
    if present_ok {
        #[cfg(all(target_os = "windows", feature = "media"))]
        l.native.video_layers.drawn(l.native.mode.handover(), |key| renderer.surface_drew_isolated(key));
        l.note_gpu_frame_presented();
        #[cfg(target_os = "macos")]
        if let Some(shadow) = &l.native.shadow { shadow.presented(transactional); }
        renderer.warm_effects(&gpu.device);
        #[cfg(target_os = "linux")] crate::render::flush_pipeline_cache_async(&gpu.device);
        submit_gpu_subtree_captures(host);
        host.app.rt_mut().record_gpu_present_damage(present_rect.as_deref(), whole_why);
        super::draw::gpu_telemetry::on_gpu_frame_presented(host, present_rect.as_deref(), whole_why, size);
    } else {
        host.app.rt_mut().fail_gpu_subtree_captures(&mut host.subtree_readbacks, "GPU device lost");
    }
    #[cfg(feature = "frame-profile")]
    profile.build_frame(
        host,
        info.animating,
        looped,
        present_rect.map(|r| r.to_vec()),
    );
    #[cfg(not(feature = "frame-profile"))]
    let _ = (looped, info);
    #[cfg(target_os = "windows")]
    if let Some(completed) = drag_exit_completed {
        host.finish_resize_sync_exit_frame(completed);
    }
    crate::time::now()
}

pub(super) use super::draw::settle::{FrameIdleWait, finalize_present_retries};
#[cfg(test)]
pub(super) use super::draw::settle::should_commit_rebind;
pub(in crate::window) use super::draw::{poll_subtree_captures, submit_gpu_subtree_captures};
