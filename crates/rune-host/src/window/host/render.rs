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

#[doc(hidden)] pub struct PreparedWindowFrame {
    #[doc(hidden)] pub frame: rune_gpu::SurfaceTexture,
    #[doc(hidden)] pub view: rune_gpu::TextureView,
    #[doc(hidden)] pub encoder: rune_render_core::draw::TrackedEncoder,
    #[doc(hidden)] pub target_format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub part: Option<damage::RectList<[i32; 4]>>,
    #[doc(hidden)] pub whole_why: Option<&'static str>,
    #[doc(hidden)] pub present_rect: Option<damage::RectList<[i32; 4]>>,
    #[doc(hidden)] pub capture: Option<crate::frame::capture::GpuCaptureBatch>,
    #[doc(hidden)] pub encoded_present_frame_id: Option<crate::present::FrameId>,
    #[doc(hidden)] pub pose_only: bool,
    #[doc(hidden)] pub ui_prepared: bool,
    #[doc(hidden)] pub unchanged_present_blit: bool,
}

/// Optional `frame-profile` timestamps and diagnostics carried across one window frame.
#[derive(Default)]
#[doc(hidden)] pub struct FrameProfile {
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub loop_why: Option<&'static str>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub whole_why: Option<&'static str>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub loop_check: Option<(usize, f32)>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub forced_miss_checked: bool,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub entry: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub start: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub acquired: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub built: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub uploaded: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub encoded: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub submitted: Option<crate::frame::live_log::Stamp>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub frame: Option<crate::frame::live_log::Frame>,
}

impl FrameProfile {
    #[inline]
    #[doc(hidden)] pub fn mark_entry(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.entry = crate::frame::live_log::on().then(crate::frame::live_log::Stamp::now);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_start(&mut self) {
        #[cfg(feature = "frame-profile")]
        if self.start.is_none() {
            self.start = crate::frame::live_log::on().then(crate::frame::live_log::Stamp::now);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_acquired(&mut self) {
        #[cfg(feature = "frame-profile")]
        if self.acquired.is_none() {
            self.acquired = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_built(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.built = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_uploaded(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.uploaded = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_encoded(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.encoded = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_submitted(&mut self) {
        #[cfg(feature = "frame-profile")]
        {
            self.submitted = self.start.map(|_| crate::frame::live_log::Stamp::now());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_loop_why(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        {
            self.loop_why = Some(why);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    #[doc(hidden)] pub fn set_loop_why_if_none(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        if self.loop_why.is_none() {
            self.loop_why = Some(why);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    #[doc(hidden)] pub fn set_whole_why(&mut self, why: &'static str) {
        #[cfg(feature = "frame-profile")]
        {
            self.whole_why = Some(why);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = why;
    }

    #[inline]
    #[doc(hidden)] pub fn take_loop_check(&mut self, rt: &mut crate::runtime::RuntimeCore) {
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
    #[doc(hidden)] pub fn build_frame(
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
    #[doc(hidden)] pub fn build_frame_core(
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
    #[doc(hidden)] pub fn flush(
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
    #[doc(hidden)] pub fn flush_core(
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

#[doc(hidden)] pub mod prepare;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod quiet_blit;
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[doc(hidden)] pub use self::prepare::is_compositor_active;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use self::prepare::prepare_default_ui_for_upload;
#[doc(hidden)] pub use self::prepare::prepare_window_render;
#[cfg(not(target_arch = "wasm32"))]
use self::quiet_blit::{
    EmptyDamageBlitGate, can_prepare_unchanged_present_blit, has_no_effects,
    reset_unchanged_blit_fallback_present, try_draw_empty_damage_blit_core,
    try_draw_unchanged_present_blit_core, ui_baseline_ready_for_unchanged_draw,
};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use self::quiet_blit::retained_ready_for_unchanged_blit;

/// Outcome of encoding one window frame, separating compositor animation from actual GPU loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RenderFrameOutcome {
    #[doc(hidden)] pub comp_animating: bool,
    #[doc(hidden)] pub gpu_failed: bool,
}

#[doc(hidden)] pub fn render_window_frame(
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
            l.has_offscreen_pass(),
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
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
    let hdr_view = l.native.wayland_hdr10.compose_view();
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10")))]
    let hdr_view: Option<&rune_gpu::TextureView> = None;
    let target = l.alpha.as_ref().map_or_else(|| hdr_view.unwrap_or(&prepared.view), |a| &a.view);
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
    } else if prepared.unchanged_present_blit {
        host.app.rt_mut().frame.clear_default_ui_prepared();
        let clear = host
            .app
            .rt()
            .clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        #[cfg(not(target_arch = "wasm32"))]
        let fast_blitted = try_draw_unchanged_present_blit_core(
            renderer,
            &mut prepared.encoder,
            target,
            l.config.format,
            prepared.target_format,
            prepared.size,
            clear,
        );
        #[cfg(target_arch = "wasm32")]
        let fast_blitted = false;
        if !fast_blitted {
            // UnchangedPresentBlit does not arm damage, so the fallback draws whole without
            // updating `d.drawn`; clear the synthetic 1x1 rect and flag so Present1 presents whole.
            #[cfg(not(target_arch = "wasm32"))]
            reset_unchanged_blit_fallback_present(
                &mut prepared.part,
                &mut l.damage.synthetic_present,
            );
            #[cfg(target_arch = "wasm32")]
            {
                prepared.part = None;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let baseline_ready = ui_baseline_ready_for_unchanged_draw(
                host.app.rt(),
                renderer,
                prepared.target_format,
            );
            #[cfg(target_arch = "wasm32")]
            let baseline_ready = false;
            if baseline_ready {
                renderer.set_spatial_nodes(host.app.rt().spatial_nodes());
                renderer.draw(&mut prepared.encoder, target, clear);
            } else {
                let rt = host.app.rt_mut();
                prepare_gpu_resources_with(renderer, gpu, rt, prepared.size, true, |_, _| {});
                let proof = rt.upload_prefix_proof(false);
                let upload_paint = rt.upload_baseline_paint(false);
                rt.note_upload_prefix_submitted(upload_paint, proof, rt.instances.len());
                renderer.next_instances_with_prefix(upload_paint, None, proof, &rt.instances);
                draw_ui(renderer, gpu, &mut prepared.encoder, target, rt, prepared.size, clear);
            }
        }
        false
    } else if prepared.ui_prepared {
        host.app.rt_mut().frame.clear_default_ui_prepared();
        let clear = host
            .app
            .rt()
            .clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        #[cfg(not(target_arch = "wasm32"))]
        let fast_blitted = {
            let rt = host.app.rt();
            let gate = EmptyDamageBlitGate {
                pose_only: prepared.pose_only,
                ui_prepared: prepared.ui_prepared,
                has_alpha: l.alpha.is_some() || hdr_view.is_some(),
                synthetic_present: l.damage.synthetic_present,
                has_single_pixel_part: prepared.part.as_deref() == Some(&[[0, 0, 1, 1]][..]),
                loop_check_on: rt.loop_check_on(),
                dirty_images_none: rt.images.dirty_images().is_none(),
                surfaces_empty: rt.surfaces.is_empty(),
                effects_empty: has_no_effects(rt),
                has_gpu_timer: renderer.has_gpu_timer(),
                extra_layer_passes: renderer.layer_stats().extra_passes,
            };
            gate.eligible()
                && try_draw_empty_damage_blit_core(
                    renderer,
                    &mut prepared.encoder,
                    target,
                    l.config.format,
                    prepared.target_format,
                    prepared.size,
                    clear,
                )
        };
        #[cfg(target_arch = "wasm32")]
        let fast_blitted = false;
        if !fast_blitted {
            renderer.draw(&mut prepared.encoder, target, clear);
        }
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
    // and preserving whole-copy restores (`KeptDraw::PartialWholePresent`) both present whole,
    // while unchanged contained `effect_backdrop` fallbacks keep dirty rects.
    let preserve_present = prepared
        .part
        .as_deref()
        .is_some_and(|part| renderer.can_present_whole_as_partial(part, prepared.size));
    let (present_rect, whole_why) = resolve_kept_draw_present(
        renderer.damage_drawn(),
        prepared.part.take(),
        preserve_present,
        prepared.whole_why,
    );
    prepared.present_rect = present_rect;
    if whole_why != prepared.whole_why {
        prepared.whole_why = whole_why;
        if let Some(why) = whole_why {
            profile.set_whole_why(why);
        }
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
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        let hdr_tex = l.native.wayland_hdr10.compose_texture();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10")))]
        let hdr_tex: Option<&rune_gpu::Texture> = None;
        let (src_texture, can_copy) = match (&l.alpha, hdr_tex) {
            (Some(alpha), _) => (alpha.texture(), true),
            (None, Some(tex)) => (tex, true),
            (None, None) => (
                &prepared.frame.texture,
                l.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC),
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
        let alpha_ts = hdr_view
            .is_none()
            .then(|| renderer.active_gpu_post_pass_end_writes())
            .flatten();
        alpha.draw_timed(&mut prepared.encoder, hdr_view.unwrap_or(&prepared.view), alpha_ts);
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
    if let Some(hdr) = l.native.wayland_hdr10.active_pass() {
        let hdr_ts = renderer.active_gpu_post_pass_end_writes();
        hdr.encode_timed(&mut prepared.encoder, &prepared.view, hdr_ts);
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

/// Resolves `(present_rect, whole_why)` from `renderer.damage_drawn()` and the planned partial
/// present rectangles. [`crate::render::KeptDraw::PartialWholePresent`] clears `present_rect` so
/// preserving swap chains (e.g. DX12 `Present1`) still present the full frame after
/// `CopyPlan::Whole`, while labeling it `"whole present"` instead of `"kept behind"`.
#[inline]
#[doc(hidden)]
pub fn resolve_kept_draw_present(
    drawn: Result<crate::render::KeptDraw, &'static str>,
    part: Option<damage::RectList<[i32; 4]>>,
    preserve_present: bool,
    prior_whole_why: Option<&'static str>,
) -> (Option<damage::RectList<[i32; 4]>>, Option<&'static str>) {
    match (drawn, part) {
        (Ok(crate::render::KeptDraw::Partial), part) => (part, prior_whole_why),
        (Ok(crate::render::KeptDraw::PartialWholePresent), Some(_)) => {
            (None, Some("whole present"))
        }
        (Ok(crate::render::KeptDraw::Whole), Some(_)) => (None, Some("kept behind")),
        (Err(why), Some(part)) if preserve_present => (Some(part), Some(why)),
        (Err(why), Some(_)) => (None, Some(why)),
        (
            Ok(crate::render::KeptDraw::PartialWholePresent | crate::render::KeptDraw::Whole)
            | Err(_),
            None,
        ) => (None, prior_whole_why),
    }
}

#[doc(hidden)] pub mod submit;
#[doc(hidden)] pub use submit::submit_and_present_window;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use self::submit::FrameIdleWait;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use super::draw::settle::should_commit_rebind;
#[doc(hidden)] pub use super::draw::settle::finalize_present_retries;
#[doc(hidden)] pub use super::draw::{poll_subtree_captures, submit_gpu_subtree_captures};
