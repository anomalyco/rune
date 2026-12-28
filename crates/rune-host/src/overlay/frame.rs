//! An overlay frame's steps apart from its window: the animation step, the compositor or
//! default draw, whether anything asks for another frame, and the submit and present.

#[path = "frame/pacing.rs"]
mod pacing;
#[doc(hidden)] pub use pacing::*;

use super::app::OverlayApp;
use super::{Backing, Live};
use crate::window::DriverBridge;
use crate::frame::clock::FrameClock;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
#[cfg(any(test, feature = "test-hooks"))]
use crate::window::Presented;

/// Non-generic arguments passed to [`OverlayApp::render_compositor`], which constructs
/// [`crate::compose::Frame<'_, T>`] in place through [`crate::frame::compositor::render`].
#[doc(hidden)] pub type OverlayRenderArgs<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// Whether nothing asks for the frame after one just presented. `next_tick` is the running
/// display link's next tick, if one paces the overlay: a timer due by then counts as asking,
/// so a poll stepping its own animation with `Tx::wake_after(Duration::ZERO)` gets every frame
/// at the display's rate instead of the link stopping after each frame. Unpaced, the timer
/// waits a frame in `wake_deadline` and never keeps the loop turning.
#[doc(hidden)] pub fn idle_after(rt: &RuntimeCore, animating: bool, next_tick: Option<Instant>) -> bool {
    !(animating || rt.tooltip_fading() || rt.stale() || rt.live_pending() || rt.text.async_fallbacks_ready() || rt.has_pending_subtree_captures() || rt.has_pending_after_presented() || crate::window::timer_wants_frame_core(rt, next_tick))
}

/// Host conditions that allow an overlay frame woken only by its own loops to run
/// `RuntimeCore::loop_step` and `Renderer::arm_loop` instead of an ordinary full frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LoopGate {
    #[doc(hidden)] pub dirty: bool,
    #[doc(hidden)] pub input_waiting: bool,
    #[doc(hidden)] pub hidden: bool,
    #[doc(hidden)] pub prewarm: bool,
    #[doc(hidden)] pub first_surface_frame: bool,
    #[doc(hidden)] pub awaiting_frame: bool,
    #[doc(hidden)] pub has_compositor: bool,
    #[doc(hidden)] pub app_wake_pending: bool,
    #[doc(hidden)] pub native_blocking: bool,
}

impl LoopGate {
    /// Whether this overlay frame may take the loop-only fast path.
    #[doc(hidden)] pub fn allowed(self) -> bool {
        !self.dirty
            && !self.input_waiting
            && !self.hidden
            && !self.prewarm
            && !self.first_surface_frame
            && !self.awaiting_frame
            && !self.has_compositor
            && !self.app_wake_pending
            && !self.native_blocking
    }
}

/// Outcome of one overlay runtime step: whether motion continues, seconds stepped, and the
/// patched instance indices when a loop-only step ran.
#[doc(hidden)] pub struct FrameStep {
    #[doc(hidden)] pub animating: bool,
    #[doc(hidden)] pub dt: f64,
    #[doc(hidden)] pub looped: Option<Vec<u32>>,
}

/// `draw_frame`'s animation step, apart from the surface so tests can drive it.
#[doc(hidden)] pub fn step(app: &mut dyn OverlayApp, clock: &mut FrameClock, frame_time: Instant, prewarm: bool) -> (bool, f64) {
    if prewarm {
        clock.hold(frame_time);
        return (app.frame(0.0), 0.0);
    }
    let animating = app.compositor_animating();
    app.clock_advance(clock, frame_time, animating)
}

/// A loop-only step for an overlay frame presented at `at` (`RuntimeCore::loop_step`): the
/// instances it wrote and the seconds it stepped, or why it takes an ordinary frame. The frame
/// clock advances only when the runtime takes the step.
#[doc(hidden)] pub fn loop_step(clock: &mut FrameClock, rt: &mut RuntimeCore, at: Instant) -> Result<(Vec<u32>, f64), &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    let patched = rt.loop_step(dt)?;
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok((patched, dt))
}

/// `step_runtime`'s stepping decision, shared with tests: rests when only a compositor animates,
/// takes `RuntimeCore::loop_step` when `only_loops` is true (falling back to an ordinary frame on
/// `Err`), and otherwise runs an ordinary frame.
#[doc(hidden)] pub fn step_runtime_core(
    app: &mut dyn OverlayApp,
    clock: &mut FrameClock,
    frame_time: Instant,
    prewarm: bool,
    runtime_idle: bool,
    dirty: bool,
    only_loops: bool,
) -> FrameStep {
    let mut looped = None;
    let (animating, dt) = if !prewarm && rests(app, runtime_idle, dirty) {
        rest(app, clock, frame_time)
    } else if only_loops
        && let Ok((patched, dt)) = loop_step(clock, app.rt_mut(), frame_time)
    {
        if !patched.is_empty() {
            looped = Some(patched);
        }
        (app.rt().animating, dt)
    } else {
        step(app, clock, frame_time, prewarm)
    };
    let _ = app.rt_mut().loop_checked();
    FrameStep { animating, dt, looped }
}

/// A resting overlay's timer frame, stepped before any drawable: `None` when it draws what
/// `presented` shows and nothing asks for the next (`next_tick`: the display link's next tick,
/// had it run), else the step's `(animating, dt)` to draw with.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn quiet_step(app: &mut dyn OverlayApp, clock: &mut FrameClock, presented: &Presented,
    config: &rune_gpu::SurfaceConfiguration, now: Instant, next_tick: Option<Instant>) -> Option<(bool, f64)> {
    let (animating, dt) = crate::runtime::RuntimeCore::with_passive_shape_mode_in(
        app,
        OverlayApp::rt_mut,
        crate::el::PassiveShapeMode::Hold,
        |a| a.clock_advance(clock, now, false),
    );
    if presented.unchanged_core(app.rt(), config, animating, next_tick) {
        return None;
    }
    app.rt_mut().repaint_dirty_versioned_shapes();
    Some((animating, dt))
}

/// Whether a frame can leave the runtime as it is, drawing its last build again: after the
/// last frame it asked for no other (`runtime_idle`: only the compositor animates), nothing
/// marked the overlay dirty since, and no input, live value, timer, playground or poll (which
/// runs on every frame drawn) waits. An overlay without a compositor draws nothing then.
#[doc(hidden)] pub fn rests(app: &dyn OverlayApp, runtime_idle: bool, dirty: bool) -> bool {
    let rt = app.rt();
    runtime_idle && !dirty && !app.has_poll() && !rt.has_playground() && rt.wake_deadline().is_none() && rt.rests()
}

/// `step` for a runtime that `rests`: its clocks (`clock`, `t`) move to the frame as a step
/// would move them, so a compositor reading them animates the same, and nothing runs or builds.
#[doc(hidden)] pub fn rest(app: &mut dyn OverlayApp, clock: &mut FrameClock, frame_time: Instant) -> (bool, f64) {
    let elapsed = clock.frame_step(frame_time, app.compositor_animating()).total();
    let rt = app.rt_mut();
    rt.frame.set_frame_target(frame_time);
    rt.clock = rt.wall_start.map_or(rt.clock + elapsed, |t0| t0.elapsed().as_secs_f64());
    rt.t += elapsed * rt.time_scale as f64;
    rt.scene.set_time(rt.t);
    (false, elapsed)
}

/// A due frame's target presentation time, or `None` when the display link says wait. The
/// opportunity is claimed before `settle` waits for the frame still on the present thread, so
/// a turn that draws nothing (the loop's second look after a tick drew) never blocks on it.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn claim(opportunity: Option<crate::platform::display_link::Opportunity>, settle: impl FnOnce()) -> Option<Option<Instant>> {
    let target = match opportunity { Some(opportunity) => opportunity.target()?, None => None };
    settle();
    Some(target)
}

/// Both native surface frames and offscreen prewarming use the same compositor path.
#[doc(hidden)] pub fn render_frame(app: &mut dyn OverlayApp, f: OverlayRenderArgs<'_>) -> bool {
    {
        let rt = app.rt_mut();
        f.ui.upload_images(f.device, f.queue, &mut rt.images);
        #[cfg(feature = "native-surface")]
        {
            crate::render::runtime_hooks::build_gpu_surfaces(f.ui, f.device, rt);
            crate::render::runtime_hooks::prepare_gpu_surfaces(f.ui, f.device, f.queue, rt, f.size);
        }
        f.ui.set_element_shaders(rt.element_shaders());
        f.ui.set_layer_masks(rt.layer_masks());
        f.ui.set_layer_motion_blurs(rt.layer_motion_blurs());
        f.ui.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        f.ui.set_layer_drop_shadows(rt.layer_drop_shadows());
        f.ui.set_layer_render_effects(rt.layer_render_effects());
        f.ui.set_backdrop_filters(rt.backdrop_filters());
        f.ui.set_backdrop_blur_batching(rt.backdrop_blur_batching());
        f.ui.set_effect_backdrops(rt.effect_backdrops());
        f.ui.set_frame_wake(rt.live_wake());
    }
    if app.has_compositor() {
        app.render_compositor(f)
    } else {
        let rt = app.rt_mut();
        f.ui.set_fade_stops(rt.fade_stops());
        f.ui.set_dither(rt.dither());
        f.ui.set_element_shaders(rt.element_shaders());
        f.ui.set_layer_masks(rt.layer_masks());
        f.ui.set_layer_motion_blurs(rt.layer_motion_blurs());
        f.ui.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        f.ui.set_layer_drop_shadows(rt.layer_drop_shadows());
        f.ui.set_layer_render_effects(rt.layer_render_effects());
        f.ui.set_backdrop_filters(rt.backdrop_filters());
        f.ui.set_backdrop_blur_batching(rt.backdrop_blur_batching());
        f.ui.set_effect_backdrops(rt.effect_backdrops());
        f.ui.set_spatial_nodes(crate::frame::host_step::flat_fallback_spatial_nodes(rt));
        f.ui.prepare_ui(f.device, f.queue, &mut rt.text.atlas, &rt.instances, f.size);
        f.ui.draw(f.encoder, f.target, [0.0; 4]);
        false
    }
}

/// Submits the frame's commands and presents its drawable. On macOS a plain frame (no material
/// views to move with the drawable, no transaction, no native video surface waiting on the
/// submission) is finished, submitted and presented on the overlay's present thread, so the
/// event loop's thread spends none of wgpu's encode, submit and present on it. Prewarm frames
/// present here, before the window is revealed.
/// On macOS, hands a plain non-terminal frame off to the overlay's present worker thread.
/// Returns `Ok(())` when the worker took ownership of `encoder` and `frame`, or `Err((encoder, frame))`
/// when the caller should submit synchronously on this thread (all non-macOS platforms, prewarm,
/// native materials, or `GpuLossPolicy::Terminal`).
#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err, reason = "the encoder and surface texture must come back to be dropped, not boxed on a failure")]
#[doc(hidden)] pub fn try_submit_on_macos_worker(
    live: &mut Live,
    renderer: &Renderer,
    gpu: &Gpu,
    rt: &RuntimeCore,
    encoder: rune_gpu::CommandEncoder,
    frame: rune_gpu::SurfaceTexture,
    prewarm: bool,
    terminal: bool,
    on_materials: &mut Option<crate::window::shell_hooks::OnMaterials>,
) -> Result<(), (rune_gpu::CommandEncoder, rune_gpu::SurfaceTexture)> {
    #[cfg(target_os = "macos")]
    if !terminal && !prewarm && live.materials.presents_plainly() && live.native_views.presents_plainly() && renderer.submits_plainly() && !crate::gpu::native(&gpu.queue) {
        crate::window::shell_hooks::system_material_announce(on_materials, rt);
        #[allow(irrefutable_let_patterns)]
        if let Backing::Window(w) = &live.backing {
            w.pre_present_notify();
        }
        if live.present.is_none() { live.present = crate::frame::present_worker::PresentWorker::spawn(); }
        if let Some(worker) = &mut live.present {
            let mut encoder = encoder;
            renderer.before_submit(&mut encoder);
            let submit_pins = renderer.note_plain_submit();
            let queue = gpu.queue.clone();
            worker.run(move || {
                queue.submit([encoder.finish()]);
                drop(submit_pins);
                queue.present(frame);
            });
            return Ok(());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (live, renderer, gpu, rt, prewarm, terminal, on_materials);
    Err((encoder, frame))
}

/// Outcome of [`present_submitted`]: whether native material presentation succeeded, plus
/// the [`WaitKind`](crate::frame::after_presented::WaitKind) to await when the frame had queued
/// `after_presented` callbacks (`None` when none were requested or presentation failed).
#[doc(hidden)] pub struct PresentSubmitted {
    #[doc(hidden)] pub materials_ok: bool,
    #[doc(hidden)] pub after_presented_wait: Option<crate::frame::after_presented::WaitKind>,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub wayland_frame_id: Option<u64>,
}

/// Presents a frame whose command buffer has already been submitted on a healthy device.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn present_submitted(
    live: &mut Live,
    gpu: &Gpu,
    rt: &RuntimeCore,
    window_backdrop: crate::WindowBackdrop,
    frame: rune_gpu::SurfaceTexture,
    prewarm: bool,
    want_present_feedback: bool,
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    present_input: Option<crate::window::damage::PresentInput>,
    #[cfg(target_os = "windows")]
    present_rect: Option<crate::window::damage::RectList<[i32; 4]>>,
    on_materials: &mut Option<crate::window::shell_hooks::OnMaterials>,
) -> PresentSubmitted {
    crate::window::shell_hooks::system_material_announce(on_materials, rt);
    #[allow(irrefutable_let_patterns)]
    if let Backing::Window(w) = &live.backing {
        w.pre_present_notify();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (prewarm, window_backdrop);
        let (draws, scale) = crate::window::shell_hooks::system_material_present_draws(rt);
        let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(rt);
        live.native_views.present(nv_draws, scale, || live.materials.present(draws, scale, || gpu.queue.present(frame)));
        let after_presented_wait = (want_present_feedback && !gpu.is_lost())
            .then_some(crate::frame::after_presented::WaitKind::NextTurn { ready: false });
        PresentSubmitted { materials_ok: true, after_presented_wait }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (prewarm, window_backdrop);
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
        let _ = rt;
        #[cfg(all(unix, not(target_os = "ios"), not(target_os = "android")))]
        let mut after_presented_wait = None;
        #[cfg(all(unix, not(target_os = "ios"), not(target_os = "android")))]
        let mut wayland_frame_id = None;
        #[cfg(all(unix, not(target_os = "ios"), not(target_os = "android")))]
        if !gpu.is_lost() {
            if let Some(blur) = live.wayland_backdrop.as_mut() {
                blur.sync_frame_materials(
                    window_backdrop,
                    true,
                    Some(live.config.alpha_mode),
                    false,
                    (live.config.width, live.config.height),
                    if live.scale > 0.0 { live.scale } else { rt.window_scale() },
                    rt.paint.wayland_material_blurs(),
                    rt.paint.has_materials(),
                    true,
                );
            }
            match &mut live.backing {
                Backing::Layer(layer) => {
                    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
                    if let (Some(planner), Some(input)) = (live.present_damage.as_mut(), present_input) {
                        if let Some(rects) = planner.plan_and_commit(&rt.instances, input) {
                            crate::window::damage::vulkan_present::set_present_rects(&live.surface, &rects);
                        }
                    } else if let Some(planner) = live.present_damage.as_mut() {
                        planner.reset();
                    }
                    let wp_seq = if want_present_feedback {
                        if !live.wayland_present_probed {
                            live.wayland_present_probed = true;
                            let (display, window) = layer.raw_handles();
                            live.wayland_present = crate::platform::wayland::presentation::SurfacePresentation::from_raw_handles(display, window);
                        }
                        live.wayland_present.as_mut().and_then(crate::platform::wayland::presentation::SurfacePresentation::request_feedback)
                    } else {
                        None
                    };
                    let (nv_draws, nv_scale) = crate::window::shell_hooks::native_view_present_draws(rt);
                    if let (
                        winit::raw_window_handle::RawDisplayHandle::Wayland(display),
                        winit::raw_window_handle::RawWindowHandle::Wayland(window),
                    ) = layer.raw_handles()
                    {
                        live.native_views.sync_wayland(display, window, nv_draws, nv_scale);
                    }
                    let wl_frame = layer.request_frame();
                    wayland_frame_id = wl_frame;
                    if want_present_feedback {
                        after_presented_wait = crate::frame::after_presented::wayland_layer_wait(wp_seq, wl_frame);
                    }
                    if layer.flush_staged() {
                        layer.flush_checked();
                    }
                }
                Backing::Window(window) => {
                    if super::toplevel::is_toplevel(window) {
                        let (nv_draws, nv_scale) = crate::window::shell_hooks::native_view_present_draws(rt);
                        live.native_views.sync(window, nv_draws, nv_scale);
                    }
                    if want_present_feedback {
                        let wp_seq = if super::toplevel::is_toplevel(window) {
                            if !live.wayland_present_probed {
                                live.wayland_present_probed = true;
                                live.wayland_present = crate::platform::wayland::presentation::SurfacePresentation::for_window(window);
                            }
                            live.wayland_present.as_mut().and_then(crate::platform::wayland::presentation::SurfacePresentation::request_feedback)
                        } else {
                            None
                        };
                        after_presented_wait = Some(wp_seq.map_or(
                            crate::frame::after_presented::WaitKind::NextTurn { ready: false },
                            crate::frame::after_presented::WaitKind::WaylandPresentation,
                        ));
                    }
                }
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                Backing::Xwayland(_) => {
                    if want_present_feedback {
                        after_presented_wait = Some(crate::frame::after_presented::WaitKind::NextTurn { ready: false });
                    }
                }
            }
        }
        #[cfg(target_os = "windows")]
        if let Some(hwnd) = live.backing.window().and_then(|w| crate::platform::win32::hwnd(w)) {
            let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(rt);
            live.native_views.sync(hwnd, nv_draws);
        }
        #[cfg(target_os = "windows")]
        if super::draw::should_set_windows_overlay_present_rects(
            prewarm,
            gpu.is_lost(),
            gpu.forces_whole_frames(),
            live.compositor_pace.forces_whole_present(),
            live.config.alpha_mode,
            present_rect.as_ref().is_some_and(|r| !r.is_empty()),
        ) && let Some(rects) = present_rect.as_ref()
        {
            super::draw::set_dx12_overlay_present_rects(&live.surface, rects.as_slice());
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let materials_ok = {
            let draws = crate::window::shell_hooks::system_material_windows_present_draws(rt);
            live.materials.present(draws, rt.env.system_dark, live.handover.as_mut(), || {
                gpu.queue.present(frame);
            })
        };
        #[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
        gpu.queue.present(frame);
        #[cfg(target_os = "windows")]
        if gpu.is_lost() || live.surface.take_present_count_untracked() {
            // A non-S_OK Present1 (for example DXGI_STATUS_OCCLUDED) did not advance the flip ring;
            // force the next frame whole so CopyRing reseeds every back buffer in lockstep.
            live.reset_damage();
        }
        let uncommitted = live.surface.take_present_uncommitted();
        #[cfg(all(unix, not(target_os = "ios"), not(target_os = "android")))]
        if !uncommitted && !gpu.is_lost() {
            live.native_views.after_present();
        }
        #[allow(irrefutable_let_patterns)]
        if let Backing::Window(w) = &live.backing {
            if uncommitted {
                w.cancel_present_notify();
                w.request_redraw();
            } else if gpu.is_lost() {
                w.cancel_present_notify();
            }
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Backing::Window(w) = &live.backing {
            crate::platform::x11::resize_sync::ack_after_present(w);
        }
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        if gpu.is_lost() && let Some(planner) = live.present_damage.as_mut() {
            planner.reset();
        }
        #[cfg(all(unix, not(target_os = "ios"), not(target_os = "android")))]
        if gpu.is_lost() {
            after_presented_wait = None;
            wayland_frame_id = None;
        }
        #[cfg(not(all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        let after_presented_wait = (want_present_feedback && !gpu.is_lost())
            .then_some(crate::frame::after_presented::WaitKind::NextTurn { ready: false });
        #[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
        let materials_ok = true;
        PresentSubmitted {
            materials_ok,
            after_presented_wait,
            #[cfg(all(unix, not(target_os = "ios"), not(target_os = "android")))]
            wayland_frame_id,
        }
    }
}

/// Records a presented overlay frame for launch marks once it is actually shown. Prewarm frames
/// render while the panel is hidden, so they do not record `frame.first.presented`.
#[doc(hidden)] pub fn record_presented(prewarm: bool, text_unresolved: bool) {
    if !prewarm {
        crate::window::frame_presented_for(text_unresolved);
    }
}

/// Whether revealing a retained macOS overlay exposes an already-drawn prewarm frame without
/// scheduling another draw (so the reveal itself is the first visible present).
#[doc(hidden)] pub fn retained_reveal_presents(retained: bool, dirty: bool, live: bool) -> bool {
    retained && !dirty && live
}

impl Live {
    /// Waits for the frame on the present thread, before the surface is touched again.
    #[doc(hidden)] pub fn settle(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(worker) = &mut self.present { worker.wait(); }
    }

    /// Resets both loop redraw damage and Wayland incremental-present tracking.
    #[doc(hidden)] pub fn reset_damage(&mut self) {
        self.damage.reset();
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        if let Some(present_damage) = &mut self.present_damage {
            present_damage.reset();
        }
    }
}
