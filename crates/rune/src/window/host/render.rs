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
        {
            self.entry = crate::frame::live_log::on().then(crate::frame::live_log::Stamp::now);
        }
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
        {
            self.built = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    pub(in crate::window) fn mark_uploaded(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.uploaded = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    pub(in crate::window) fn mark_encoded(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.encoded = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    pub(in crate::window) fn mark_submitted(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.submitted = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    pub(in crate::window) fn set_loop_why(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        {
            self.loop_why = Some(why);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    pub(in crate::window) fn set_loop_why_if_none(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        if self.loop_why.is_none() {
            self.loop_why = Some(why);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    pub(in crate::window) fn set_whole_why(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        {
            self.whole_why = Some(why);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    pub(in crate::window) fn take_loop_check(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(feature = "frame-profile")]
        {
            self.loop_check = rt.loop_checked();
        }
        #[cfg(not(feature = "frame-profile"))]
        {
            let _ = rt.loop_checked();
        }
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
        self.frame = match (
            self.start,
            self.acquired,
            self.built,
            self.uploaded,
            self.encoded,
            self.submitted,
        ) {
            (
                Some(start),
                Some(acquired),
                Some(built),
                Some(uploaded),
                Some(encoded),
                Some(submitted),
            ) => Some(crate::frame::live_log::Frame {
                entry: self.entry.unwrap_or(start),
                start,
                acquired,
                built,
                uploaded,
                encoded,
                submitted,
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
            }),
            _ => None,
        };
    }

    #[inline]
    pub(in crate::window) fn flush(
        &mut self,
        host: &Host,
        animating: bool,
        next_tick: Option<Instant>,
    ) {
        #[cfg(feature = "frame-profile")]
        self.flush_core(
            host.app.rt(),
            FrameMove::moving(&host.frame_move),
            animating,
            next_tick,
        );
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
            if f.loop_due.is_some() {
                f.loops = rt.fp_loops();
            }
            crate::frame::live_log::frame(f);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = (rt, frame_moving, animating, next_tick);
    }
}

/// Whether the attached compositor may paint custom passes or effect slots on this frame.
///
/// Mirrors `window::win32::resize_sync::frame::drag_target_exact`: when an attached compositor
/// reports `draws_own() == false` and the frame carries no `El::effect` slots or non-zero
/// `El::mark`s, it delegates straight to `Frame::draw_ui` and can share the preserving copy-ring,
/// GPU `ScrollBlit`, and pre-encode `prepare_ui` fast paths.
#[inline]
pub(super) fn is_compositor_active(app: &dyn super::WindowApp) -> bool {
    app.has_compositor()
        && (app.compositor_draws_own() || app.rt().paint.has_compositor_markers())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_window_render(
    host: &mut Host,
    drawable: wgpu::SurfaceTexture,
    corners: f32,
    looped: Option<&Vec<u32>>,
    pose_plan: Option<crate::present::PosePlan>,
    profile: &mut FrameProfile,
    info: &mut StepInfo,
) -> RenderPrep<PreparedWindowFrame> {
    let _upload = StageGuard::enter(FrameStage::Upload);
    host.app.rt_mut().frame.clear_default_ui_prepared();
    let (size, has_alpha) = match host.win.as_ref() {
        Some(l) => ((l.config.width, l.config.height), l.alpha.is_some()),
        None => unreachable!("window lives across frame"),
    };
    let (encoded_present_frame_id, pose_only) =
        host.prepare_retained_pose_for_render(pose_plan, size, has_alpha);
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
        crate::window::surface::corners::prepare(
            &mut l.corners,
            &gpu.device,
            &gpu.queue,
            size,
            target_format,
            corners,
        );
    }
    if pose_only {
        l.damage.reset();
        profile.mark_uploaded();
        let encoder = create_frame_encoder(gpu);
        profile.set_whole_why("retained pose");
        return RenderPrep::Ready(PreparedWindowFrame {
            frame: drawable,
            view,
            encoder,
            target_format,
            size,
            part: None,
            whole_why: Some("retained pose"),
            present_rect: None,
            capture: None,
            encoded_present_frame_id,
            pose_only: true,
            ui_prepared: false,
        });
    }
    // Pending image atlas writes: in-place slot updates route to partial damage; full-page uploads draw whole.
    let dirty_images = host.app.rt().images.dirty_images();
    {
        let rt = host.app.rt_mut();
        #[cfg(all(any(target_os = "windows", target_os = "macos"), feature = "media"))]
        let mut layers_again = false;
        #[cfg(all(target_os = "windows", feature = "media"))]
        let fixed_alpha = host.options.transparent;
        prepare_gpu_resources_with(renderer, gpu, rt, size, true, |renderer, rt| {
            // Playing clips on their own layer (`video_layer`): the surfaces this frame punches out.
            #[cfg(all(target_os = "windows", feature = "media"))]
            {
                let premultiplied = l.config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
                let punch_ready = renderer.surface_punch_ready();
                let native = &mut l.native;
                let layers = native.video_layers.frame(
                    &rt.surfaces,
                    &rt.instances,
                    native.mode.handover(),
                    premultiplied,
                    punch_ready,
                    fixed_alpha,
                );
                renderer.set_punched_surfaces(layers.punched);
                layers_again = layers.again;
            }
            #[cfg(all(target_os = "macos", feature = "media"))]
            {
                let _ = rt;
                let _ = renderer.surface_punch_ready();
                renderer.set_punched_surfaces(l.native.video_layers.punched_keys());
                renderer.set_skipped_surfaces(l.native.video_layers.skipped_keys());
                layers_again = l.native.video_layers.take_again();
            }
            #[cfg(not(all(any(target_os = "windows", target_os = "macos"), feature = "media")))]
            let _ = (renderer, rt);
        });
        #[cfg(all(any(target_os = "windows", target_os = "macos"), feature = "media"))]
        {
            info.animating |= layers_again;
        }
        #[cfg(not(all(any(target_os = "windows", target_os = "macos"), feature = "media")))]
        let _ = info;
        // The paint the instances come from, and on a loop-only frame the only ones it changed.
        renderer.next_instances_with_prefix(
            rt.paint_count(),
            looped.cloned(),
            rt.upload_prefix_proof(looped.is_some()),
            &rt.instances,
        );
    }
    let encoder = create_frame_encoder(gpu);
    // Check retained pose arming BEFORE damage planning so an arming frame neither wastes
    // partial-damage work nor leaves stale armed damage rects behind on the renderer.
    let pose_arming = host.maybe_stage_arm_retained_pose(
        size,
        has_alpha,
        !dirty_images.is_none(),
        looped.is_some(),
    );
    let compositor_active = is_compositor_active(host.app.as_ref());
    let (part, whole_why) = if pose_arming {
        if let Some(l) = host.win.as_mut() {
            l.damage.reset();
        }
        profile.set_whole_why("retained pose arm");
        (None, Some("retained pose arm"))
    } else {
        let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
            unreachable!("window and gpu live across frame");
        };
        let rt = host.app.rt();
        let surface_damage = renderer.core.plan_surface_damage(&rt.instances, size);
        let (surface_whole, surface_rects): (bool, &[[u32; 4]]) = match &surface_damage {
            rune_render::upload::surfaces::SurfaceDamagePlan::Unchanged => (false, &[]),
            rune_render::upload::surfaces::SurfaceDamagePlan::Rects(r) => (false, r.as_slice()),
            rune_render::upload::surfaces::SurfaceDamagePlan::Whole => (true, &[]),
        };
        let copy_dst = crate::render::damage_restore_via_copy(l.config.usage, gpu.backend());
        let whole = if l.alpha.is_some() {
            Some("alpha")
        } else if dirty_images.is_whole() {
            Some("image")
        } else if surface_whole {
            Some("surface")
        } else if compositor_active && !host.app.compositor_partial_frames() {
            Some("compositor")
        } else {
            gpu.whole_frames_reason()
        };
        // A compositor that opted in to partial frames: its `draw_with` takes what's armed, and
        // its effect slots, unchanged (`Frame::effects_unchanged`), don't stop the arming.
        // Keep `Slots::Off` while the compositor is quiet so `ScrollBlit` stays eligible.
        renderer.arm_for_compositor(
            whole.is_none() && compositor_active && host.app.compositor_partial_frames(),
        );
        // A new swap chain (`rebind_alpha`, a replaced surface, any configure: a resize, a blend
        // switch, `acquire` retrying an outdated surface) draws its first frame whole, through
        // `plan`, even when only a loop asked for it (the step has run; the frame draws it whole).
        let swap = l.swap_generation();
        renderer.set_damage_copy_target(damage::copy_ring_target(
            l.surface.as_ref(),
            swap,
            whole.is_none() && corners == 0.0 && !compositor_active,
        ));
        let atlas = damage::GlyphAtlas::of(&rt.text.atlas);
        let fade_stops = rt.fade_stops();
        let loop_ok = looped.is_none_or(|p| {
            match l.damage.can_patch_loop(
                renderer.last_instances(),
                &rt.instances,
                p,
                size,
                rt.clear_color_for([size.0 as f32, size.1 as f32]),
                swap,
                atlas,
                fade_stops,
            ) {
                Ok(()) => true,
                Err(why) => {
                    profile.set_loop_why(why);
                    false
                }
            }
        });
        let armed = looped
            .map(Vec::as_slice)
            .filter(|_| {
                whole.is_none() && loop_ok && dirty_images.is_none() && surface_rects.is_empty()
            })
            .and_then(|p| {
                match renderer.core.arm_loop_inline_damage(
                    &gpu.device,
                    &gpu.queue,
                    rt.paint_count(),
                    &rt.instances,
                    p,
                    rt.clear_color_for([size.0 as f32, size.1 as f32]),
                    size,
                    l.config.format,
                    copy_dst,
                ) {
                    Ok(rects) => Some(rects),
                    Err(why) => {
                        profile.set_loop_why(why);
                        None
                    }
                }
            });
        if let Some((present, synthetic_present)) = armed {
            l.damage.synthetic_present = synthetic_present;
            (Some(present), None)
        } else {
            let skip_prefix = renderer
                .damage_skip_prefix(rt.upload_prefix_proof(looped.is_some()), &rt.instances);
            let allow_scroll = copy_dst
                && !compositor_active
                && crate::render::scroll_blit_fits(size, l.config.format);
            let planned = l.damage.plan_with_images_and_surfaces_inline(
                renderer.last_instances(),
                &rt.instances,
                size,
                rt.clear_color_for([size.0 as f32, size.1 as f32]),
                swap,
                atlas,
                fade_stops,
                whole.is_none(),
                dirty_images.as_rects(),
                surface_rects,
                skip_prefix,
                allow_scroll,
            );
            match planned.plan {
                damage::InlinePlan::All(why) => {
                    let r = whole.unwrap_or(why);
                    profile.set_whole_why(r);
                    (None, Some(r))
                }
                damage::InlinePlan::Part { draw, present } => {
                    renderer.arm_damage_culled(
                        &gpu.device,
                        &gpu.queue,
                        &rt.instances,
                        &draw,
                        rt.clear_color_for([size.0 as f32, size.1 as f32]),
                        size,
                        l.config.format,
                        copy_dst,
                    );
                    let first_dirty = match (
                        planned.first_dirty_image,
                        renderer.core.first_changed_surface_before(),
                    ) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                    renderer.note_armed_dirty_image(&rt.instances, first_dirty);
                    (Some(present), None)
                }
                damage::InlinePlan::ScrollBlit {
                    blit,
                    draw,
                    present,
                } => {
                    if !compositor_active
                        && renderer.arm_damage_scroll_culled(
                            &gpu.device,
                            &gpu.queue,
                            &rt.instances,
                            blit,
                            &draw,
                            rt.clear_color(),
                            size,
                            l.config.format,
                            copy_dst,
                        )
                    {
                        (Some(present), None)
                    } else {
                        let r = whole.unwrap_or("scroll");
                        profile.set_whole_why(r);
                        (None, Some(r))
                    }
                }
            }
        }
    };
    // Run default-UI `prepare_ui` inside `FrameStage::Upload` so shadow diffing, compact glyph
    // repacking, and staging writes are not misattributed to `FrameStage::Encode`.
    let ui_prepared = if !compositor_active
        && !pose_arming
        && !host.poll_gpu_loss()
        && let Some((gpu, renderer)) = host.gpu.as_mut()
    {
        let rt = host.app.rt_mut();
        renderer.set_fade_stops(rt.fade_stops());
        crate::frame::host_step::sync_effect_slices(renderer, rt);
        let before = (
            rt.text.atlas.clock(),
            rt.text.atlas.outlines.generation(),
            rt.text.atlas.resident_caches.len(),
        );
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, size);
        let invalidated = rt.text.atlas.clock() != before.0
            || rt.text.atlas.outlines.generation() != before.1
            || rt.text.atlas.resident_caches.len() < before.2;
        if invalidated {
            rt.invalidate();
        }
        let has_shadow = !invalidated
            && renderer
                .core
                .held_instances(rt.paint_count(), rt.instances.len())
                .is_some();
        if has_shadow {
            let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
            rt.frame.latch_default_ui_prepared(
                renderer.core.prepare_seq(),
                size,
                clear,
                renderer.fade_stops(),
                renderer.srgb_blend(),
                rt.paint_count(),
                rt.instances.len(),
            );
        } else {
            rt.frame.clear_default_ui_prepared();
        }
        !invalidated
    } else {
        false
    };
    profile.mark_uploaded();
    RenderPrep::Ready(PreparedWindowFrame {
        frame: drawable,
        view,
        encoder,
        target_format,
        size,
        part,
        whole_why,
        present_rect: None,
        capture: None,
        encoded_present_frame_id,
        pose_only: false,
        ui_prepared,
    })
}

/// Outcome of encoding one window frame, separating compositor animation from actual GPU loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct RenderFrameOutcome {
    pub(in crate::window) comp_animating: bool,
    pub(in crate::window) gpu_failed: bool,
}

pub(super) fn render_window_frame(
    host: &mut Host,
    prepared: &mut PreparedWindowFrame,
    corners: f32,
    profile: &mut FrameProfile,
    info: &StepInfo,
) -> RenderFrameOutcome {
    let _encode = StageGuard::enter(FrameStage::Encode);
    if host.poll_gpu_loss() {
        host.app.rt_mut().frame.clear_default_ui_prepared();
        return RenderFrameOutcome {
            comp_animating: false,
            gpu_failed: true,
        };
    }
    let (has_corners, has_alpha) = host.win.as_ref().map_or((false, false), |l| {
        (
            l.corners.as_ref().is_some_and(|c| c.is_prepared()) && corners > 0.0,
            l.alpha.is_some(),
        )
    });
    super::draw::gpu_telemetry::begin_gpu_frame_telemetry(host, has_corners || has_alpha);
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        host.app.rt_mut().frame.clear_default_ui_prepared();
        return RenderFrameOutcome {
            comp_animating: false,
            gpu_failed: true,
        };
    };
    let target = l.alpha.as_ref().map_or(&prepared.view, |a| &a.view);
    let comp_animating = if host.app.has_compositor() {
        let animating = host.app.render_compositor(CompositorFrame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut prepared.encoder,
            target,
            format: prepared.target_format,
            size: prepared.size,
            dt: info.dt,
            update_ms: info.update_ms,
            ui: &mut *renderer,
        });
        host.app.rt_mut().frame.clear_default_ui_prepared();
        animating
    } else if prepared.ui_prepared {
        host.app.rt_mut().frame.clear_default_ui_prepared();
        renderer.draw(
            &mut prepared.encoder,
            target,
            host.app
                .rt()
                .clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]),
        );
        false
    } else {
        let rt = host.app.rt_mut();
        let clear = rt.clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        draw_ui(
            renderer,
            gpu,
            &mut prepared.encoder,
            target,
            rt,
            prepared.size,
            clear,
        );
        false
    };
    // Every frame, so a frame drawn whole leaves the kept frame behind; catch-up (`KeptDraw::Whole`)
    // presents whole, while unchanged contained `effect_backdrop` fallbacks keep dirty rects.
    let preserve_present = prepared
        .part
        .as_deref()
        .is_some_and(|part| renderer.can_present_whole_as_partial(part, prepared.size));
    match (renderer.damage_drawn(), prepared.part.take()) {
        (Ok(crate::render::KeptDraw::Partial), part) => prepared.present_rect = part,
        (Ok(crate::render::KeptDraw::Whole), Some(_)) => {
            prepared.whole_why = Some("kept behind");
            profile.set_whole_why("kept behind");
        }
        (Err(why), Some(part)) if preserve_present => {
            prepared.present_rect = Some(part);
            prepared.whole_why = Some(why);
            profile.set_whole_why(why);
        }
        (Err(why), Some(_)) => {
            prepared.whole_why = Some(why);
            profile.set_whole_why(why);
        }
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
            None => (
                &prepared.frame.texture,
                l.config.usage.contains(wgpu::TextureUsages::COPY_SRC),
            ),
        };
        let scale = host.app.rt().env.scale;
        prepared.capture = crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            &mut prepared.encoder,
            src_texture,
            can_copy,
            prepared.target_format,
            host.app.rt().srgb_blend(),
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
    super::draw::gpu_telemetry::finish_gpu_encode_telemetry(
        host,
        &mut prepared.encoder,
        has_corners,
        has_alpha,
    );
    profile.mark_encoded();
    if host.poll_device_for_terminal_loss() {
        super::draw::gpu_telemetry::on_gpu_submit_aborted(host);
        return RenderFrameOutcome {
            comp_animating: false,
            gpu_failed: true,
        };
    }
    RenderFrameOutcome {
        comp_animating,
        gpu_failed: false,
    }
}

mod submit;
pub(super) use submit::submit_and_present_window;

#[cfg(test)]
pub(super) use super::draw::settle::should_commit_rebind;
pub(super) use super::draw::settle::{FrameIdleWait, finalize_present_retries};
pub(in crate::window) use super::draw::{poll_subtree_captures, submit_gpu_subtree_captures};
