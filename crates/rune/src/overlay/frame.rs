//! An overlay frame's steps apart from its window: the animation step, the compositor or
//! default draw, whether anything asks for another frame, and the submit and present.

use super::app::OverlayApp;
use super::{Backing, Live};
use crate::window::DriverBridge;
use crate::frame::clock::FrameClock;
use crate::machine::Effects;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Presented;

/// Non-generic arguments passed to [`OverlayApp::render_compositor`], which constructs
/// [`crate::compose::Frame<'_, T>`] in place through [`crate::frame::compositor::render`].
pub(super) type OverlayRenderArgs<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// Whether nothing asks for the frame after one just presented. `next_tick` is the running
/// display link's next tick, if one paces the overlay: a timer due by then counts as asking,
/// so a poll stepping its own animation with `Tx::wake_after(Duration::ZERO)` gets every frame
/// at the display's rate instead of the link stopping after each frame. Unpaced, the timer
/// waits a frame in `wake_deadline` and never keeps the loop turning.
pub(super) fn idle_after(rt: &RuntimeCore, animating: bool, next_tick: Option<Instant>) -> bool {
    !(animating || rt.stale() || rt.live_pending() || rt.text.async_fallbacks_ready() || rt.has_pending_subtree_captures() || rt.has_pending_after_presented() || crate::window::timer_wants_frame_core(rt, next_tick))
}

/// Host conditions that allow an overlay frame woken only by its own loops to run
/// `RuntimeCore::loop_step` and `Renderer::arm_loop` instead of an ordinary full frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LoopGate {
    pub(super) dirty: bool,
    pub(super) input_waiting: bool,
    pub(super) hidden: bool,
    pub(super) prewarm: bool,
    pub(super) first_surface_frame: bool,
    pub(super) awaiting_frame: bool,
    pub(super) has_compositor: bool,
    pub(super) app_wake_pending: bool,
    pub(super) native_blocking: bool,
}

impl LoopGate {
    /// Whether this overlay frame may take the loop-only fast path.
    pub(super) fn allowed(self) -> bool {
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
pub(super) struct FrameStep {
    pub(super) animating: bool,
    pub(super) dt: f64,
    pub(super) looped: Option<Vec<u32>>,
}

/// `draw_frame`'s animation step, apart from the surface so tests can drive it.
pub(super) fn step(app: &mut dyn OverlayApp, clock: &mut FrameClock, frame_time: Instant, prewarm: bool) -> (bool, f64) {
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
pub(super) fn loop_step(clock: &mut FrameClock, rt: &mut RuntimeCore, at: Instant) -> Result<(Vec<u32>, f64), &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    let patched = rt.loop_step(dt)?;
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok((patched, dt))
}

/// `step_runtime`'s stepping decision, shared with tests: rests when only a compositor animates,
/// takes `RuntimeCore::loop_step` when `only_loops` is true (falling back to an ordinary frame on
/// `Err`), and otherwise runs an ordinary frame.
pub(super) fn step_runtime_core(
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

/// What a shown overlay's last frame drew while it rests, and whether only a due timer asked
/// for the next. That frame builds before it takes a drawable or starts the display link, and
/// draws nothing when it would draw the same pixels: a poll that wakes on a timer and changes
/// nothing on screen presents nothing.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Quiet<P = Presented> {
    /// What it presented isn't known: nothing drawn yet, or motion, a compositor or a prewarm
    /// frame drew it, or it was covered or hidden since.
    Unknown,
    /// It rests on `presented`. `timer`: only a due timer asked for the next frame, which is
    /// that frame's alone.
    Rests { presented: P, timer: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum QuietEvent<P = Presented> {
    /// A due timer asks for a frame; `resting`: nothing else does (idle, nothing dirty).
    TimerDue { resting: bool },
    /// `draw_frame` begins.
    FrameStarts,
    /// A frame presented: it rests on `Some` (recorded into what `slot` took), or its pixels
    /// are no longer known.
    Presented(Option<P>),
    /// Covered or hidden: what it last presented may not be what shows next.
    Forget,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum QuietEffect {
    /// The frame starting is a resting overlay's timer frame: it builds first, and draws
    /// nothing when it would draw `presented` again.
    TimerFrame,
}

// Not derived: that would put a `P: Default` bound on the impl, which `Quiet<Presented>` doesn't need.
#[allow(clippy::derivable_impls)]
impl<P> Default for Quiet<P> {
    fn default() -> Self { Quiet::Unknown }
}

impl<P> Quiet<P> {
    pub(super) fn step(&mut self, event: QuietEvent<P>) -> Effects<QuietEffect> {
        match (self, event) {
            (Quiet::Rests { timer, .. }, QuietEvent::TimerDue { resting: true }) => *timer = true,
            (_, QuietEvent::TimerDue { .. }) => {}
            (Quiet::Rests { timer, .. }, QuietEvent::FrameStarts) => if std::mem::take(timer) { return Effects::one(QuietEffect::TimerFrame) },
            (Quiet::Unknown, QuietEvent::FrameStarts) => {}
            (this, QuietEvent::Presented(Some(presented))) => *this = Quiet::Rests { presented, timer: false },
            (this, QuietEvent::Presented(None) | QuietEvent::Forget) => *this = Quiet::Unknown,
        }
        Effects::none()
    }

    /// The frame it rests on.
    pub(super) fn presented(&self) -> Option<&P> {
        match self {
            Quiet::Rests { presented, .. } => Some(presented),
            Quiet::Unknown => None,
        }
    }

    /// After a frame presents: it rests on that frame (`record` writes it over the last one's
    /// buffers), or its pixels are no longer known (a prewarm frame, motion, a compositor).
    pub(super) fn presented_frame(&mut self, rests: bool, record: impl FnOnce(&mut Option<P>)) {
        let presented = rests.then(|| {
            let mut slot = match std::mem::take(self) {
                Quiet::Rests { presented, .. } => Some(presented),
                Quiet::Unknown => None,
            };
            record(&mut slot);
            slot
        }).flatten();
        self.step(QuietEvent::Presented(presented));
    }
}

/// What a turn's frame does once the surface can draw, before it takes a drawable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Turn {
    /// Shown but none of it on screen (macOS): it draws nothing. `recheck`: its retry is due,
    /// or it has none, so a miss runs what the frame would have and waits again.
    Occluded { recheck: bool },
    /// Nothing changed and nothing moves.
    Rest,
    /// Waiting out a missed frame's retry, or the timer pacing unpaced motion.
    BackedOff,
    /// Waiting for a Wayland layer surface's `wl_surface.frame` callback from the last present
    /// before acquiring or presenting again.
    AwaitingFrame,
    /// A frame is due. A timer frame may still find nothing new to present (`Quiet`).
    Draw,
}

/// Whether this event-loop turn has already stepped or missed a frame for this overlay, so
/// `wake_due` + occluded recheck or a paced `DisplayTick` miss + `about_to_wait` never advance
/// the runtime twice in one turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TurnFrame {
    #[default]
    Idle,
    /// `wake_due` already stepped the runtime for a due timer this turn.
    WakeStepped,
    /// A frame missed in this turn: wait for the next turn or tick instead of retrying in
    /// `about_to_wait`.
    Missed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TurnEvent {
    NewEvents,
    WakeStepped,
    FrameMissed,
}

impl TurnFrame {
    pub(super) fn step(&mut self, event: TurnEvent) {
        *self = match (*self, event) {
            (_, TurnEvent::NewEvents) => TurnFrame::Idle,
            (TurnFrame::Idle, TurnEvent::WakeStepped) => TurnFrame::WakeStepped,
            (state, TurnEvent::WakeStepped) => state,
            (_, TurnEvent::FrameMissed) => TurnFrame::Missed,
        };
    }

    pub(super) fn stepped(self) -> bool {
        !matches!(self, TurnFrame::Idle)
    }

    pub(super) fn missed(self) -> bool {
        matches!(self, TurnFrame::Missed)
    }
}

/// What `turn` decides from. `occluded` is the panel's reading this turn (macOS);
/// `awaiting_frame` is an outstanding Wayland layer-shell `wl_surface.frame` callback.
#[derive(Clone, Copy, Debug)]
pub(super) struct Gate {
    pub(super) prewarm: bool,
    pub(super) occluded: bool,
    pub(super) awaiting_frame: bool,
    pub(super) dirty: bool,
    pub(super) idle: bool,
    pub(super) retry: Option<Instant>,
    pub(super) missed_this_turn: bool,
    pub(super) held: bool,
}

/// Until it's uncovered, only the retry (or a due timer, in `wake_due`) steps an occluded
/// overlay, however often other windows turn the loop; input waits for the retry too. While a
/// Wayland layer surface awaits its `wl_surface.frame` callback, draws are skipped until the
/// compositor answers. A prewarm frame draws regardless. `now` is read only where a retry is
/// compared.
pub(super) fn turn(gate: Gate, now: impl Fn() -> Instant) -> Turn {
    if !gate.prewarm && gate.missed_this_turn {
        return Turn::BackedOff;
    }
    if !gate.prewarm && gate.occluded {
        return Turn::Occluded { recheck: gate.retry.is_none_or(|retry| retry <= now()) };
    }
    if !gate.prewarm && gate.held { return Turn::Rest; }
    if !gate.dirty && gate.idle { return Turn::Rest; }
    if !gate.prewarm && gate.awaiting_frame { return Turn::AwaitingFrame; }
    if !gate.prewarm && gate.retry.is_some_and(|retry| retry > now()) { return Turn::BackedOff; }
    Turn::Draw
}

/// Which backoff event, if any, an unoccluded reading emits given the overlay's prior
/// `Presence` and whether this loop turn already recorded a missed frame.
///
/// Only a real shown covered-to-visible transition clears a pending occlusion retry (or pulls it
/// to an immediate next-turn wake when the miss occurred in the same loop turn). A fading-out
/// uncover keeps `BackoffEvent::Revealed` (preserving any pending deadline while resetting the
/// next occluded wait). Duplicate visible reads and hidden states leave active backoff untouched.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn uncover_backoff(
    prior: super::Presence,
    missed_this_turn: bool,
    now: Instant,
) -> Option<crate::window::BackoffEvent> {
    match prior {
        super::Presence::Shown { occluded: true } => Some(
            crate::window::BackoffEvent::OverlayUncovered {
                immediate_wake: missed_this_turn.then_some(now),
            },
        ),
        super::Presence::FadingOut { occluded: true, .. } => {
            Some(crate::window::BackoffEvent::Revealed)
        }
        super::Presence::Shown { occluded: false }
        | super::Presence::FadingOut { occluded: false, .. }
        | super::Presence::Hidden { .. } => None,
    }
}

/// Whether a Wayland layer surface must wait for its outstanding `wl_surface.frame` callback.
/// Once the GPU device is lost, nothing was committed so the callback will never arrive and the
/// surface must not wait on it.
pub(super) fn is_awaiting_frame(frame_ready: bool, device_lost: bool) -> bool {
    !frame_ready && !device_lost
}

/// Whether a non-macOS overlay asks the event loop to keep polling after presenting a frame.
/// A layer surface awaiting its `wl_surface.frame` callback wakes through its watch thread rather
/// than `ControlFlow::Poll`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) fn wants_more(idle: bool, awaiting_frame: bool) -> bool {
    !idle && !awaiting_frame
}

/// Whether no frame will come on its own to run due timers, updates, or drag ends.
pub(super) fn is_frameless(drawing: bool, occluded: bool, awaiting_frame: bool) -> bool {
    !drawing || occluded || awaiting_frame
}

/// Whether advancing a drawing overlay without pending input handlers only polls instead of
/// rebuilding the view and laying out.
pub(super) fn polls_only_when_drawing(shown: bool, occluded: bool, awaiting_frame: bool) -> bool {
    shown && (occluded || awaiting_frame)
}

/// The runtime timer deadline for an overlay: while awaiting a Wayland layer frame callback,
/// ambient visual loops pause until the compositor paints again while app timers still fire.
pub(super) fn timer_deadline(rt: &RuntimeCore, awaiting_frame: bool) -> Option<Instant> {
    if awaiting_frame {
        crate::window::poll_timer_deadline_core(rt)
    } else {
        crate::window::timer_deadline_core(rt)
    }
}

/// A resting overlay's timer frame, stepped before any drawable: `None` when it draws what
/// `presented` shows and nothing asks for the next (`next_tick`: the display link's next tick,
/// had it run), else the step's `(animating, dt)` to draw with.
#[cfg(test)]
pub(super) fn quiet_step(app: &mut dyn OverlayApp, clock: &mut FrameClock, presented: &Presented,
    config: &wgpu::SurfaceConfiguration, now: Instant, next_tick: Option<Instant>) -> Option<(bool, f64)> {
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
pub(super) fn rests(app: &dyn OverlayApp, runtime_idle: bool, dirty: bool) -> bool {
    let rt = app.rt();
    runtime_idle && !dirty && !app.has_poll() && !rt.has_playground() && rt.wake_deadline().is_none() && rt.rests()
}

/// `step` for a runtime that `rests`: its clocks (`clock`, `t`) move to the frame as a step
/// would move them, so a compositor reading them animates the same, and nothing runs or builds.
pub(super) fn rest(app: &mut dyn OverlayApp, clock: &mut FrameClock, frame_time: Instant) -> (bool, f64) {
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
pub(super) fn claim(opportunity: Option<crate::platform::display_link::Opportunity>, settle: impl FnOnce()) -> Option<Option<Instant>> {
    let target = match opportunity { Some(opportunity) => opportunity.target()?, None => None };
    settle();
    Some(target)
}

/// Both native surface frames and offscreen prewarming use the same compositor path.
pub(super) fn render_frame(app: &mut dyn OverlayApp, f: OverlayRenderArgs<'_>) -> bool {
    {
        let rt = app.rt_mut();
        f.ui.upload_images(f.device, f.queue, &mut rt.images);
        f.ui.build_surfaces(f.device, &rt.surfaces, rt.live_notifier());
        f.ui.prepare_surfaces(f.device, f.queue, &rt.surfaces, f.size);
        f.ui.set_element_shaders(rt.element_shaders());
        f.ui.set_layer_masks(rt.layer_masks());
        f.ui.set_layer_motion_blurs(rt.layer_motion_blurs());
        f.ui.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        f.ui.set_backdrop_filters(rt.backdrop_filters());
        f.ui.set_frame_wake(rt.live_wake());
    }
    if app.has_compositor() {
        app.render_compositor(f)
    } else {
        let rt = app.rt_mut();
        f.ui.set_fade_stops(rt.fade_stops());
        f.ui.set_element_shaders(rt.element_shaders());
        f.ui.set_layer_masks(rt.layer_masks());
        f.ui.set_layer_motion_blurs(rt.layer_motion_blurs());
        f.ui.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
        f.ui.set_backdrop_filters(rt.backdrop_filters());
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
pub(super) fn try_submit_on_macos_worker(
    live: &mut Live,
    renderer: &Renderer,
    gpu: &Gpu,
    rt: &RuntimeCore,
    encoder: wgpu::CommandEncoder,
    frame: wgpu::SurfaceTexture,
    prewarm: bool,
    terminal: bool,
    on_materials: &mut Option<crate::system_material::OnMaterials>,
) -> Result<(), (wgpu::CommandEncoder, wgpu::SurfaceTexture)> {
    #[cfg(target_os = "macos")]
    if !terminal && !prewarm && live.materials.presents_plainly() && live.native_views.presents_plainly() && renderer.submits_plainly() && !crate::gpu::native(&gpu.queue) {
        crate::system_material::announce(on_materials, rt);
        #[allow(irrefutable_let_patterns)]
        if let Backing::Window(w) = &live.backing {
            w.pre_present_notify();
        }
        if live.present.is_none() { live.present = crate::frame::present_worker::PresentWorker::spawn(); }
        if let Some(worker) = &mut live.present {
            let mut encoder = encoder;
            renderer.before_submit(&mut encoder);
            renderer.note_plain_submit();
            let queue = gpu.queue.clone();
            worker.run(move || {
                queue.submit([encoder.finish()]);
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
pub(super) struct PresentSubmitted {
    pub(super) materials_ok: bool,
    pub(super) after_presented_wait: Option<crate::frame::after_presented::WaitKind>,
}

/// Presents a frame whose command buffer has already been submitted on a healthy device.
#[allow(clippy::too_many_arguments)]
pub(super) fn present_submitted(
    live: &mut Live,
    gpu: &Gpu,
    rt: &RuntimeCore,
    window_backdrop: crate::WindowBackdrop,
    frame: wgpu::SurfaceTexture,
    prewarm: bool,
    want_present_feedback: bool,
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    present_input: Option<crate::window::damage::PresentInput>,
    on_materials: &mut Option<crate::system_material::OnMaterials>,
) -> PresentSubmitted {
    crate::system_material::announce(on_materials, rt);
    #[allow(irrefutable_let_patterns)]
    if let Backing::Window(w) = &live.backing {
        w.pre_present_notify();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (prewarm, window_backdrop);
        let (draws, scale) = crate::system_material::present_draws(rt);
        let (nv_draws, _) = crate::native_view::present_draws(rt);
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
                    let wl_frame = layer.request_frame();
                    if want_present_feedback {
                        after_presented_wait = crate::frame::after_presented::wayland_layer_wait(wp_seq, wl_frame);
                    }
                }
                Backing::Window(window) => {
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
                #[cfg(x11)]
                Backing::Xwayland(_) => {
                    if want_present_feedback {
                        after_presented_wait = Some(crate::frame::after_presented::WaitKind::NextTurn { ready: false });
                    }
                }
            }
        }
        #[cfg(target_os = "windows")]
        if let Some(hwnd) = live.backing.window().and_then(|w| crate::platform::win32::hwnd(w)) {
            let (nv_draws, _) = crate::native_view::present_draws(rt);
            live.native_views.sync(hwnd, nv_draws);
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let materials_ok = {
            let draws = crate::system_material::windows_present_draws(rt);
            live.materials.present(draws, rt.env.system_dark, live.handover.as_mut(), || {
                gpu.queue.present(frame);
            })
        };
        #[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
        gpu.queue.present(frame);
        #[cfg(x11)]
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
        }
        #[cfg(not(all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        let after_presented_wait = (want_present_feedback && !gpu.is_lost())
            .then_some(crate::frame::after_presented::WaitKind::NextTurn { ready: false });
        #[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
        let materials_ok = true;
        PresentSubmitted { materials_ok, after_presented_wait }
    }
}

/// Records a presented overlay frame for launch marks once it is actually shown. Prewarm frames
/// render while the panel is hidden, so they do not record `frame.first.presented`.
pub(super) fn record_presented(prewarm: bool) {
    if !prewarm {
        crate::window::frame_presented();
    }
}

/// Whether revealing a retained macOS overlay exposes an already-drawn prewarm frame without
/// scheduling another draw (so the reveal itself is the first visible present).
pub(super) fn retained_reveal_presents(retained: bool, dirty: bool, live: bool) -> bool {
    retained && !dirty && live
}

impl Live {
    /// Waits for the frame on the present thread, before the surface is touched again.
    pub(super) fn settle(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(worker) = &mut self.present { worker.wait(); }
    }

    /// Resets both loop redraw damage and Wayland incremental-present tracking.
    pub(super) fn reset_damage(&mut self) {
        self.damage.reset();
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        if let Some(present_damage) = &mut self.present_damage {
            present_damage.reset();
        }
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
