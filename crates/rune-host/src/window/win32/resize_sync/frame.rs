//! Drag-frame rendering, shared-texture presentation, and presented-frame telemetry.
//!
//! Keeps the drag-only resize path in parity with `WindowFrame` + `host_step::run` for every
//! presented-frame consumer (`RUNE_FRAME_LOG` / `FrameProfile`, `SurfaceMeter`, `FrameReports`,
//! `FrameClock::presented_core`, `RuntimeCore::interaction_presented`, `Trace`,
//! `App::on_frame_drawn`, `PaintKeep` / `loop_checked`, `Renderer::damage_drawn` + `Damage`,
//! `Rest`, `frame_presented`, `gpu_events::presented`, `haptics::flush_live`, and
//! `Renderer::warm_effects`) behind [`DragSeam`] so every consumer can be tested off screen.

use super::DragResizeSync;
use super::gpu::DragSeam;
use super::present::Win32DragSeam;
use crate::frame::clock::FrameClock;
use crate::frame::encoded::FrameReports;
use crate::frame::host_step::{draw_ui, prepare_gpu_resources_with};
use crate::frame::stage::{FrameStage, HostObservability, StageGuard};
use crate::frame::surface_stats::{Pacing, SurfaceMeter};
use crate::render::{Gpu, Renderer};
use crate::time::Instant;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
use crate::window::tooling_hooks::{TraceFrameTiming, TraceHandle};
use crate::window::DriverBridge;
use crate::window::chrome::platform_sync::{sync_platform_core_without_tooltip, sync_win32_help_tooltip};
use crate::window::host::draw::display_hz;
use crate::window::host::render::FrameProfile;
use crate::window::host::stepping::FrameMove;
use crate::window::host::{CompositorFrame, Host, WindowApp};
use crate::window::state::{Rest, RestEvent, rest};
use crate::window::surface::BackoffEvent;
use crate::window::surface::damage::Damage;

/// Window-neutral presented-frame consumers driven by [`run_drag_frame`].
///
/// Borrows the exact fields `Host` owns (or test-constructed equivalents in unit tests) without
/// requiring a Win32 `HWND` or `winit::window::Window`.
#[doc(hidden)] pub struct DragFrameConsumers<'a> {
    pub app: &'a mut dyn WindowApp,
    pub clock: &'a mut FrameClock,
    pub meter: &'a mut SurfaceMeter,
    pub frame_reports: &'a mut FrameReports,
    pub observability: Option<&'a HostObservability>,
    pub rest: &'a mut Rest,
    pub rest_after: std::time::Duration,
    pub damage: &'a mut Damage,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    pub trace: &'a mut Option<TraceHandle>,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    pub trace_start: Option<Instant>,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    pub trace_frames: &'a mut usize,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    pub trace_limit: Option<usize>,
    pub frame_moving: bool,
    pub idle: &'a mut bool,
    pub refresh_hz: Option<f64>,
    pub paced_for_stats: bool,
    pub next_tick: Option<Instant>,
    pub base_format: rune_gpu::TextureFormat,
    pub damage_snapshot: Option<&'a mut crate::DamageFastPathSnapshot>,
}

/// Presentation phase of one [`run_drag_frame`] pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DragFramePhase {
    /// First drag frame (`BeginDrag`): enable `WVR_VALIDRECTS` and `WM_ERASEBKGND` suppression
    /// before `BeginPaint`, wait on the D3D11 post-present fence, keep DirectComposition
    /// attached, and sample DWM's composed frame count.
    Begin,
    /// Subsequent drag frame while DirectComposition is still attached (`DcompPhase::Priming`):
    /// present without blocking on a CPU fence and sample DWM's composed frame count.
    Priming,
    /// Steady-state drag frame after DirectComposition has been detached: present without
    /// blocking on a CPU fence and skip DWM timing queries.
    Steady,
}

/// Result of one [`run_drag_frame`] pass.
#[doc(hidden)] pub struct DragFrameOutcome {
    pub animating: bool,
    pub trace_finished: bool,
    pub dwm_frame: Option<u64>,
}

/// Whether the drag render target must match `size` exactly rather than reusing a larger capacited
/// slot in [`super::gpu::DragTargetRing`].
///
/// Active compositors drawing their own passes into `Frame::target` may assume
/// `target.texture().size() == size`. When an attached compositor reports `draws_own() == false`
/// and the frame carries no `El::effect` slots or non-zero compositor marks, it delegates straight
/// to `Frame::draw_ui`, which clips to `(0, 0)..size` via `apply_subrect_viewport` and safely
/// reuses the capacited 2-slot shared texture ring without per-step reallocation.
#[doc(hidden)] pub fn drag_target_exact(app: &dyn WindowApp) -> bool {
    app.has_compositor() && (app.compositor_draws_own() || app.rt().paint.has_compositor_markers())
}

struct DragFrameHooks<'a> {
    pre_present: &'a mut dyn FnMut(),
    post_step: &'a mut dyn FnMut(&mut crate::runtime::RuntimeCore),
}

struct DragFrameRun {
    size: (u32, u32),
    phase: DragFramePhase,
    frame_scope: crate::frame::stage::FrameStageScope,
}

/// Runs one drag-sync frame against `seam` and feeds every presented-frame consumer.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn run_drag_frame<S: DragSeam>(
    sync: &mut DragResizeSync,
    gpu: &Gpu,
    renderer: &mut Renderer,
    consumers: &mut DragFrameConsumers<'_>,
    seam: &mut S,
    size: (u32, u32),
    phase: DragFramePhase,
    pre_present: impl FnOnce(),
) -> Result<DragFrameOutcome, String> {
    let mut pre_present = Some(pre_present);
    run_drag_frame_with_post_step(
        sync,
        gpu,
        renderer,
        consumers,
        seam,
        (size, phase),
        &mut DragFrameHooks {
            pre_present: &mut || {
                if let Some(f) = pre_present.take() {
                    f();
                }
            },
            post_step: &mut |_| {},
        },
    )
}

#[inline(never)]
fn run_drag_frame_with_post_step(
    sync: &mut DragResizeSync,
    gpu: &Gpu,
    renderer: &mut Renderer,
    consumers: &mut DragFrameConsumers<'_>,
    seam: &mut dyn DragSeam,
    (size, phase): ((u32, u32), DragFramePhase),
    hooks: &mut DragFrameHooks<'_>,
) -> Result<DragFrameOutcome, String> {
    if gpu.is_lost() {
        return Err("GPU device lost during drag".into());
    }
    let frame_scope = consumers
        .observability
        .map(|o| o.enter_frame(consumers.frame_reports))
        .unwrap_or_default();
    let saved_attempt = frame_scope.saved_attempt();
    let result = run_drag_frame_inner(
        sync,
        gpu,
        renderer,
        consumers,
        seam,
        DragFrameRun { size, phase, frame_scope },
        hooks,
    );
    consumers.frame_reports.end_attempt(saved_attempt);
    result
}

#[inline(never)]
fn run_drag_frame_inner(
    sync: &mut DragResizeSync,
    gpu: &Gpu,
    renderer: &mut Renderer,
    consumers: &mut DragFrameConsumers<'_>,
    seam: &mut dyn DragSeam,
    DragFrameRun { size, phase, mut frame_scope }: DragFrameRun,
    hooks: &mut DragFrameHooks<'_>,
) -> Result<DragFrameOutcome, String> {
    let mut profile = FrameProfile::default();
    profile.mark_entry();
    profile.set_loop_why("drag resize sync");
    profile.set_whole_why("drag resize sync");
    consumers.meter.redraw(consumers.paced_for_stats);
    if consumers.frame_reports.wanted() {
        consumers.frame_reports.set_refresh(consumers.refresh_hz);
    }

    let now = crate::time::now();
    let srgb_blend = consumers.app.rt().srgb_blend();
    let target_format = crate::window::blend_target(consumers.base_format, srgb_blend);
    let exact = drag_target_exact(consumers.app);
    profile.mark_start();
    let (slot_idx, slot_release) = {
        let _acq = StageGuard::enter(FrameStage::Acquire);
        if sync.has_stale_device(&gpu.device) {
            seam.release_swap_chain();
        }
        let (_drag, slot_idx, slot) =
            sync.ensure_gpu_target(&gpu.device, size, target_format, exact)?;
        (slot_idx, slot.last_release)
    };
    profile.mark_acquired();

    let (mut animating, dt) = {
        let _rt = StageGuard::enter(FrameStage::Runtime);
        consumers.frame_reports.latch_input();
        let compositing = consumers.app.compositor_animating();
        consumers.app.rt_mut().host.window_resting = false;
        consumers
            .app
            .clock_advance(consumers.clock, now, compositing)
    };
    profile.take_loop_check(consumers.app.rt_mut());
    let update_ms = now.elapsed().as_secs_f64() * 1000.0;
    profile.mark_built();

    let srgb_after = consumers.app.rt().srgb_blend();
    let target_format = crate::window::blend_target(consumers.base_format, srgb_after);
    if renderer.format() != target_format {
        renderer
            .try_set_format(&gpu.device, target_format)
            .map_err(|e| format!("drag target format switch: {e}"))?;
        renderer.set_srgb_blend(srgb_after);
    }
    let exact_after = drag_target_exact(consumers.app);
    let (slot_idx, slot_release) = if srgb_after != srgb_blend || (exact_after && !exact) {
        let (_drag, idx, slot) =
            sync.ensure_gpu_target(&gpu.device, size, target_format, exact_after)?;
        (idx, slot.last_release)
    } else {
        (slot_idx, slot_release)
    };

    // Sync/detach the Win32 layered help tooltip slice after `clock_advance` and before upload so
    // drag-resize frames match the normal draw path and never double-paint the tooltip.
    (hooks.post_step)(consumers.app.rt_mut());

    {
        let _up = StageGuard::enter(FrameStage::Upload);
        crate::frame::encoded::begin_sampled_surfaces(&consumers.frame_reports, renderer);
        let rt = consumers.app.rt_mut();
        prepare_gpu_resources_with(renderer, gpu, rt, size, true, |renderer, _rt| {
            renderer.set_punched_surfaces(Vec::new());
        });
        renderer.next_instances(rt.paint_count(), None, &rt.instances);
    }
    profile.mark_uploaded();

    let (drag, target) = sync.borrow_slot(slot_idx)?;
    drag.wait_before_d3d12(&gpu.queue, slot_release)?;
    let mut encode_stage = StageGuard::enter(FrameStage::Encode);
    let obs_active = consumers.frame_reports.obs_fast_path_target().is_some();
    if obs_active {
        renderer.reset_frame_draw_stats();
    }
    let mut encoder = gpu
        .device
        .create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("rune drag resize frame"),
        });
    // Disarm any stray pending partial-damage rects before encoding so drag frames always render
    // whole into the capacited shared target without double-counting `RetainedState::Behind`.
    renderer.disarm_damage();
    let comp_animating = if consumers.app.has_compositor() {
        consumers.app.render_compositor(CompositorFrame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &target.view,
            format: target_format,
            size,
            dt,
            update_ms,
            ui: &mut *renderer,
        })
    } else {
        let rt = consumers.app.rt_mut();
        let clear = rt.clear_color_for([target.wgpu_texture.width() as f32, target.wgpu_texture.height() as f32]);
        draw_ui(renderer, gpu, &mut encoder, &target.view, rt, size, clear);
        false
    };
    animating |= comp_animating;
    // Always settle renderer damage state so any retained partial-damage buffer is invalidated
    // and `pixel_check` stays in sync; drag frames always draw whole so `Err("not armed")` is expected.
    let _ = renderer.damage_drawn().ok();
    target.transition_for_d3d11(&mut encoder);
    encode_stage.end();
    profile.mark_encoded();

    let ready_value = {
        let _submit = StageGuard::enter(FrameStage::Submit);
        renderer.submit(&gpu.queue, encoder);
        drag.signal_after_d3d12(&gpu.queue)?
    };
    profile.mark_submitted();
    let encoded = crate::frame::encoded::stamp_encoded(&mut consumers.frame_reports, renderer);
    let is_begin = phase == DragFramePhase::Begin;
    if is_begin {
        // Suppress `WM_ERASEBKGND` before the first `BeginPaint` runs on standard-frame windows;
        // any failure below drives `Event::DragFailed`, which clears the flag again.
        seam.set_valid_rects_active(true);
    }
    let release_value = {
        let _present = StageGuard::enter(FrameStage::Present);
        let _present_wd = crate::watchdog::enter_present();
        (hooks.pre_present)();
        seam.present_shared(drag, target, size, ready_value, is_begin)?
    };
    let present_returned = consumers.frame_reports.stamp();
    sync.note_slot_release(slot_idx, release_value);
    // Sample DWM's composed frame count strictly after `present_shared` completes while priming
    // (`Begin` and `Priming`). Steady-state frames skip the DWM query altogether.
    let dwm_frame = match phase {
        DragFramePhase::Begin | DragFramePhase::Priming => seam.dwm_frame_count(),
        DragFramePhase::Steady => None,
    };
    // Reclaim finished wgpu command allocators and staging buffers continuously during drags
    // without blocking the UI thread; any device loss surfaces via `gpu.is_lost()`.
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();

    let submitted = crate::time::now();
    crate::window::frame_presented_for(consumers.app.rt().text.async_fallbacks_unresolved());
    crate::render::gpu_events::presented();
    renderer.warm_effects(&gpu.device);
    #[cfg(feature = "frame-profile")]
    profile.build_frame_core(
        consumers.app.rt_mut(),
        consumers.damage.seen,
        animating,
        None,
        None,
    );

    consumers
        .clock
        .presented_core(consumers.app.rt_mut(), submitted);
    consumers
        .app
        .rt_mut()
        .interaction_presented(submitted, None);
    crate::haptics::flush_live(consumers.app.rt_mut(), true);
    consumers.meter.presented();
    frame_scope.end();
    let rt = consumers.app.rt();
    consumers.frame_reports.set_cache_counts(rt.cache_counts());
    consumers
        .frame_reports
        .set_exec_path(crate::frame::stage::FrameExecPath::DragResizeSync);
    consumers
        .frame_reports
        .set_pacing_code(crate::frame::stage::FramePacingCode::UnpacedAuth);
    consumers
        .frame_reports
        .set_paint_passes(rt.last_frame_paint_passes());
    if encoded.is_some()
        && let Some((gate_epoch, seq)) = consumers.frame_reports.obs_fast_path_target()
    {
        let draw_stats = renderer.take_frame_draw_stats();
        consumers.frame_reports.set_gpu_stats(crate::FrameGpuStats::new(
            None,
            draw_stats.draw_calls,
            draw_stats.render_passes,
            100,
            Some("drag resize sync"),
        ));
        let damage_snap = consumers.damage_snapshot.as_deref_mut().map(|d| {
            d.record_frame(100, Some("drag resize sync"));
            *d
        });
        let snapshot = crate::FrameFastPaths::new(
            gate_epoch,
            seq,
            rt.fast_path_remount_snapshot(),
            Some(renderer.fast_path_upload_snapshot()),
        )
        .with_damage(damage_snap)
        .with_paint_keep(Some(rt.fast_path_paint_keep_snapshot()))
        .with_pose(Some(rt.fast_path_pose_snapshot()))
        .with_spatial(Some(renderer.fast_path_spatial_snapshot(rt.spatial_nodes().len())));
        consumers.frame_reports.deliver_fast_paths(&snapshot);
    }
    let _ = consumers.frame_reports.drawn_with_present(
        encoded,
        present_returned,
        None,
        now,
        update_ms,
        false,
    );
    consumers
        .app
        .rt_mut()
        .record_presented_damage_whole("drag resize sync");
    consumers.app.inspect_frame();

    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    let trace_finished = if let Some(trace) = consumers.trace.as_mut() {
        let start = consumers.trace_start.unwrap_or(now);
        let continuous = !*consumers.idle || consumers.trace_limit.is_some();
        let timing = TraceFrameTiming {
            target_ms: None,
            drawable: None,
            continuous,
            hz: consumers.refresh_hz,
        };
        trace.frame_timed(
            consumers.app.rt_mut(),
            submitted.saturating_duration_since(start).as_secs_f64() * 1000.0,
            now.elapsed().as_secs_f64() * 1000.0,
            timing,
        );
        *consumers.trace_frames += 1;
        if consumers
            .trace_limit
            .is_some_and(|n| *consumers.trace_frames >= n)
        {
            trace.settle_presents(crate::frame::present_time::SETTLE);
            true
        } else {
            false
        }
    } else {
        false
    };
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
    let trace_finished = false;

    consumers.damage.reset();
    let _ = rest::step_with_delay(
        consumers.rest,
        RestEvent::Drew {
            now,
            low: rest::low_memory(),
        },
        consumers.rest_after,
    );
    *consumers.idle = !animating && !consumers.frame_moving;
    consumers.meter.set_pacing(if *consumers.idle {
        Pacing::Idle
    } else {
        Pacing::Vsync
    });
    profile.flush_core(
        consumers.app.rt(),
        consumers.frame_moving,
        animating,
        consumers.next_tick,
    );

    Ok(DragFrameOutcome {
        animating,
        trace_finished,
        dwm_frame,
    })
}

impl Host {
    /// Renders and presents one drag-sync frame for the live window, feeding all presented-frame
    /// consumers identically to the normal `WindowFrame` path.
    #[doc(hidden)] pub fn render_and_present_drag(
        &mut self,
        size: (u32, u32),
        phase: DragFramePhase,
    ) -> Result<DragFrameOutcome, String> {
        let now = crate::time::now();
        self.open_trace_if_needed(now);
        self.ensure_observed_gpu_telemetry();
        let trace_frames = self.has_trace_frames();
        let (Some(l), Some((gpu, renderer))) = (self.win.as_mut(), self.gpu.as_mut()) else {
            return Err("window or GPU missing during drag".into());
        };
        let Some(hwnd) = crate::platform::win32::hwnd(&l.window) else {
            return Err("window has no Win32 HWND".into());
        };
        let refresh_hz = display_hz(l);
        let paced_for_stats = l.paced_for_stats();
        let next_tick = l.next_tick(now);
        let base_format = l.config.format;
        let frame_moving = FrameMove::moving(&self.frame_move);
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let trace_limit = self.args.frames;
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let trace_start = self.trace_start;

        l.timer_frame.drawn();
        l.backoff_step(BackoffEvent::Lapsed);
        l.backoff_step(BackoffEvent::Presented);

        let minimized = l.minimized();
        let window = l.window.clone();
        let mut swap_chain = l.native.resize_sync.take_swap_chain();
        let mut dcomp_detached = l.native.resize_sync.dcomp_detached;
        let mut sync = std::mem::take(&mut l.native.resize_sync);
        let mut damage = std::mem::take(&mut l.damage);
        let mut tooltip_restored = false;
        let tooltip = &mut l.native.tooltip;
        let mut seam = Win32DragSeam {
            hwnd,
            handover: l.native.mode.handover(),
            swap_chain: &mut swap_chain,
            dcomp_detached: &mut dcomp_detached,
        };
        let result = {
            let mut consumers = DragFrameConsumers {
                app: &mut *self.app,
                clock: &mut self.clock,
                meter: &mut self.meter,
                frame_reports: &mut self.frame_reports,
                observability: Some(&self.observability),
                rest: &mut self.rest,
                rest_after: self.rest_after,
                damage: &mut damage,
                #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                trace: &mut self.trace,
                #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                trace_start,
                #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                trace_frames: &mut self.trace_frames,
                #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                trace_limit,
                frame_moving,
                idle: &mut self.idle,
                refresh_hz,
                paced_for_stats,
                next_tick,
                base_format,
                damage_snapshot: self.gpu_telemetry.as_deref_mut().map(|t| t.damage_mut()),
            };
            run_drag_frame_with_post_step(
                &mut sync,
                gpu,
                renderer,
                &mut consumers,
                &mut seam,
                (size, phase),
                &mut DragFrameHooks {
                    pre_present: &mut || window.pre_present_notify(),
                    post_step: &mut |rt| {
                        tooltip_restored = sync_win32_help_tooltip(tooltip, &window, minimized, rt);
                    },
                },
            )
        };
        sync.put_swap_chain(swap_chain);
        sync.dcomp_detached = dcomp_detached;
        l.native.resize_sync = sync;
        l.damage = damage;
        l.presented = None;
        let menu_scheme = match self.args.theme.as_deref() {
            Some("light") => crate::ColorScheme::Light,
            Some("dark") => crate::ColorScheme::Dark,
            _ => self
                .color_scheme
                .effective_for_window(crate::window::app_color_scheme()),
        };
        // Tooltip routing already ran once before upload/present (in `post_step`); do not retry
        // it post-present or a failed popup that rendered inline could appear alongside the inline copy.
        sync_platform_core_without_tooltip(
            l,
            self.app.rt_mut(),
            &mut self.secure_input,
            &mut self.ime,
            self.ime_waits,
            &self.clipboard,
            menu_scheme,
        );
        if tooltip_restored && result.is_err() {
            l.request_redraw();
        }

        let outcome = result?;
        if outcome.trace_finished {
            self.idle_inhibit.release(); self.release_shortcuts_inhibit();
            self.finish_host();
            return Ok(outcome);
        }
        if outcome.animating || trace_frames {
            l.request_redraw();
        }
        Ok(outcome)
    }
}
