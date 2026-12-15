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
    pub(super) frame: rune_gpu::SurfaceTexture,
    pub(super) view: rune_gpu::TextureView,
    pub(super) encoder: rune_render::draw::TrackedEncoder,
    pub(super) target_format: rune_gpu::TextureFormat,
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

mod prepare;
#[cfg(test)]
pub(super) use self::prepare::is_compositor_active;
#[cfg(test)]
pub(super) use self::prepare::prepare_default_ui_for_upload;
pub(super) use self::prepare::prepare_window_render;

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
                has_alpha: l.alpha.is_some(),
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

/// Whether the frame carries no element shaders, layer masks/blurs/shadows, or backdrop filters.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn has_no_effects(rt: &crate::runtime::RuntimeCore) -> bool {
    rt.element_shaders().is_empty()
        && rt.layer_masks().is_empty()
        && rt.layer_motion_blurs().is_empty()
        && rt.layer_scroll_fade_blurs().is_empty()
        && rt.layer_drop_shadows().is_empty()
        && rt.backdrop_filters().is_empty()
        && rt.effect_backdrops().is_empty()
}

/// Fail-closed pre-lock soundness gate for the empty-damage unchanged-instances cached blit path.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct EmptyDamageBlitGate {
    pose_only: bool,
    ui_prepared: bool,
    has_alpha: bool,
    synthetic_present: bool,
    has_single_pixel_part: bool,
    loop_check_on: bool,
    dirty_images_none: bool,
    surfaces_empty: bool,
    effects_empty: bool,
    has_gpu_timer: bool,
    extra_layer_passes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl EmptyDamageBlitGate {
    #[inline]
    const fn eligible(self) -> bool {
        !self.pose_only
            && self.ui_prepared
            && !self.has_alpha
            && self.synthetic_present
            && self.has_single_pixel_part
            && !self.loop_check_on
            && self.dirty_images_none
            && self.surfaces_empty
            && self.effects_empty
            && !self.has_gpu_timer
            && self.extra_layer_passes == 0
    }
}

/// Satisfies an unchanged empty-damage `Gate::Draw` frame directly from `Renderer`'s current
/// retained-damage texture via one fullscreen exact-texel `Blit` render pass (or a single
/// whole-texture copy on non-preserving `COPY_DST` targets), skipping the redundant
/// `"frame (damage)"` render pass on `kept_view` and all instance/clear-quad encoding.
///
/// Fails closed (returning `false`) on any state, size, format, purge, hazard, or target mismatch
/// so the caller falls back cleanly to normal `renderer.draw(...)`.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn try_draw_empty_damage_blit_core(
    renderer: &crate::render::Renderer,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    surface_format: rune_gpu::TextureFormat,
    target_format: rune_gpu::TextureFormat,
    size: (u32, u32),
    clear: [f32; 4],
) -> bool {
    if target_format != renderer.format()
        || !rune_render::damaged::supports_clear(clear)
        || renderer.core.redraws_in_place(false).is_err()
    {
        return false;
    }
    let dst = target.texture();
    if (dst.width(), dst.height()) != size {
        return false;
    }
    let mut guard = renderer.core.lock_damage();
    let d = &mut *guard;
    if d.loop_armed
        || d.looped
        || d.scroll_blit.is_some()
        || d.pixel.is_some()
        || d.slots != rune_render::damaged::Slots::Off
        || d.clear != clear
        || d.armed.as_slice() != [[0u32, 0, 1, 1]].as_slice()
        || !d.retained.is_current()
    {
        return false;
    }
    let can_copy = d.use_copy
        && d.copy_ring_target == rune_render::damaged::CopyRingTarget::NonPreserving
        && dst.usage().contains(rune_gpu::TextureUsages::COPY_DST)
        && d.retained
            .as_allocated()
            .is_some_and(|k| k.texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC));
    let can_blit = !d.use_copy
        && d.blit.as_ref().is_some_and(|b| b.format == target_format)
        && d.retained
            .as_allocated()
            .is_some_and(|k| k.blit_bind.is_some());
    if !can_copy && !can_blit {
        return false;
    }
    let format_ok = d.retained.as_allocated().is_some_and(|k| {
        (k.texture.width(), k.texture.height()) == size
            && k.texture.format() == surface_format
            && k.view_format == target_format
    });
    if !format_ok {
        return false;
    }
    if renderer.core.check_armed_in_place(d, false, dst).is_err() {
        return false;
    }
    let runs = d.runs.take();
    if let Some(retired) = d.retained.promote_non_volatile_or_invalidate() {
        d.armed.clear();
        d.loop_armed = false;
        d.copy_ring.reset();
        d.scratch.stash_runs(runs);
        d.drawn = Some(Err("purged"));
        d.sync_gauge();
        drop(guard);
        drop(retired);
        return false;
    }
    let Some(kept) = d.retained.as_allocated() else {
        d.scratch.stash_runs(runs);
        return false;
    };
    let kept_texture = kept.texture.clone_handle();
    let blit_bind = can_blit.then(|| kept.blit_bind.as_ref().expect("checked").clone());
    let blit_pipeline = can_blit.then(|| d.blit.as_ref().expect("checked").pipeline.clone());
    d.copy_ring.reset();
    d.armed.clear();
    d.loop_armed = false;
    let policy = d.policy;
    d.retained
        .step_with_policy(rune_render::damaged::RetainedEvent::BeginDraw, policy);
    drop(guard);

    renderer.core.flush_uploads(encoder);
    if can_copy {
        encoder.copy_texture_to_texture(
            kept_texture.as_image_copy(),
            dst.as_image_copy(),
            rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
    } else {
        let pipeline = blit_pipeline.as_ref().expect("checked");
        let bind = blit_bind.as_ref().expect("checked");
        renderer.core.note_extra_draw_pass(1, 1);
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("damage blit"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
    }

    let mut d = renderer.core.lock_damage();
    let retired_scroll = d.retained.tick_scroll_back_idle();
    let policy = d.policy;
    d.retained.step_with_policy(
        rune_render::damaged::RetainedEvent::FinishDraw { partial: true },
        policy,
    );
    d.scratch.stash_runs(runs);
    d.sync_gauge();
    d.last_restore.record(can_copy);
    if can_copy {
        d.last_copy_plan.record(rune_render::damaged::CopyPlan::Whole);
    }
    d.drawn = Some(Ok(crate::render::KeptDraw::Partial));
    drop(d);
    drop(retired_scroll);
    true
}

#[cfg(test)]
pub(super) use self::submit::FrameIdleWait;
#[cfg(test)]
pub(super) use super::draw::settle::should_commit_rebind;
pub(super) use super::draw::settle::finalize_present_retries;
pub(in crate::window) use super::draw::{poll_subtree_captures, submit_gpu_subtree_captures};

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "render/quiet_blit_tests.rs"]
mod quiet_blit_tests;
