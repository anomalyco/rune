//! Pacing for frames no display tick drives: timer deadlines, a hidden host's refresh pace,
//! and what follows a frame whose drawable never came.

use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::frame::surface_stats::SurfaceMeter;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::Gpu;
#[cfg(any(test, feature = "test-hooks"))]
use crate::runtime::Runtime;
use crate::runtime::RuntimeCore;
#[cfg(not(target_arch = "wasm32"))]
use crate::machine::Effects;
use crate::time::Instant;

/// The runtime's next timer, on the wall clock that started with the host.
#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn wall_wake_deadline<S>(rt: &Runtime<S>) -> Option<Instant> {
    wall_wake_deadline_core(rt.core())
}

#[doc(hidden)] pub fn wall_wake_deadline_core(rt: &RuntimeCore) -> Option<Instant> {
    rt.wall_start?.checked_add(Duration::try_from_secs_f64(rt.wake_deadline()?).ok()?)
}

/// The runtime's next timer as a host with no display link to take it waits for it: hidden,
/// covered, faded out or unpaced. A timer due within a frame interval of the last poll
/// (`Tx::wake_after(Duration::ZERO)` asks for the next frame) waits for that interval, so a
/// poll that keeps asking steps at most once per `TIMER_FRAME` and never spins the loop.
/// Motion's own frames (a loop's step, a video's next picture) come when due: held a frame
/// after each poll, they'd drift later every frame and drop one every half second.
#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn timer_deadline<S>(rt: &Runtime<S>) -> Option<Instant> {
    timer_deadline_core(rt.core())
}

/// The runtime's next poll wake and when `poll` last ran, both on the host's wall clock.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn poll_wake_wall_core(rt: &RuntimeCore) -> Option<(Option<Instant>, Instant)> {
    let wall = |t: f64| rt.wall_start?.checked_add(Duration::try_from_secs_f64(t).ok()?);
    let due = rt.poll_wake_deadline().and_then(wall)?;
    Some((wall(rt.polled_at()), due))
}

/// The runtime's next motion-owned wake (loop step, video frame), on the host's wall clock.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn motion_wake_wall_core(rt: &RuntimeCore) -> Option<Instant> {
    let wall = |t: f64| rt.wall_start?.checked_add(Duration::try_from_secs_f64(t).ok()?);
    rt.motion_wake_deadline().and_then(wall)
}

/// Like [`timer_deadline_core`], omitting `motion_wake_deadline` so ambient visual loops pause
/// while a Wayland layer surface awaits its `wl_surface.frame` callback, while app timers
/// (`Tx::wake_after`) still fire on schedule.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn poll_timer_deadline_core(rt: &RuntimeCore) -> Option<Instant> {
    let (polled, due) = poll_wake_wall_core(rt)?;
    Some(polled.map_or(due, |polled| due.max(polled + TIMER_FRAME)))
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn timer_deadline_core(rt: &RuntimeCore) -> Option<Instant> {
    poll_timer_deadline_core(rt).into_iter().chain(motion_wake_wall_core(rt)).min()
}

/// Paces the frame a hidden host keeps ready to show (a launcher's cached pixels, a retained
/// overlay's commit). A change after a quiet spell renders at once; later ones wait until
/// `HIDDEN_REFRESH` has passed since the last render, so state that changes many times a
/// second costs a few builds a second while nobody sees them.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HiddenPace {
    /// Nothing rendered since it was hidden: a change renders at once.
    #[default]
    Fresh,
    /// The last hidden render was `at`, and nothing waits.
    Rendered { at: Instant },
    /// A change waits for `HIDDEN_REFRESH` after the render at `at`.
    Waiting { at: Instant },
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const HIDDEN_REFRESH: Duration = Duration::from_millis(250);

/// What happens to a hidden host's pace.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum PaceEvent {
    /// Its state changed at `now`.
    Changed(Instant),
    /// It checks, at `now`, whether the change that waits is due.
    Due(Instant),
    /// A hidden frame rendered what had changed, at `now`.
    Rendered(Instant),
    /// It showed, or hid again: the host draws its own frames until the next change.
    Reset,
}

#[cfg(not(target_arch = "wasm32"))]
impl HiddenPace {
    /// The pace after `event`, and whether a change renders now.
    #[doc(hidden)] pub fn step(self, event: PaceEvent) -> (HiddenPace, bool) {
        match (self, event) {
            (pace, PaceEvent::Changed(now)) if pace.ready(now) => (pace.settled(), true),
            (HiddenPace::Rendered { at } | HiddenPace::Waiting { at }, PaceEvent::Changed(_)) => (HiddenPace::Waiting { at }, false),
            (HiddenPace::Waiting { at }, PaceEvent::Due(now)) if at + HIDDEN_REFRESH <= now => (HiddenPace::Rendered { at }, true),
            (_, PaceEvent::Rendered(now)) => (HiddenPace::Rendered { at: now }, false),
            (_, PaceEvent::Reset) => (HiddenPace::Fresh, false),
            (pace, PaceEvent::Changed(_) | PaceEvent::Due(_)) => (pace, false),
        }
    }

    /// A change that renders now stops any waiting.
    fn settled(self) -> HiddenPace {
        match self {
            HiddenPace::Waiting { at } => HiddenPace::Rendered { at },
            pace => pace,
        }
    }

    /// Whether a change at `now` renders now. Otherwise it waits for `deadline`.
    #[doc(hidden)] pub fn changed(&mut self, now: Instant) -> bool { self.apply(PaceEvent::Changed(now)) }
    /// Whether a change at `now` would render at once.
    #[doc(hidden)] pub fn ready(&self, now: Instant) -> bool {
        match *self {
            HiddenPace::Fresh => true,
            HiddenPace::Rendered { at } | HiddenPace::Waiting { at } => now >= at + HIDDEN_REFRESH,
        }
    }
    /// When the change that waits renders.
    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        match *self {
            HiddenPace::Waiting { at } => Some(at + HIDDEN_REFRESH),
            _ => None,
        }
    }
    /// Whether the change that waits is due at `now`; it stops waiting either way it renders.
    #[doc(hidden)] pub fn take_due(&mut self, now: Instant) -> bool { self.apply(PaceEvent::Due(now)) }
    /// A hidden frame rendered what had changed.
    #[doc(hidden)] pub fn rendered(&mut self, now: Instant) { self.apply(PaceEvent::Rendered(now)); }
    /// Shown, the host draws its own frames; hidden again, the first change renders at once.
    #[doc(hidden)] pub fn reset(&mut self) { self.apply(PaceEvent::Reset); }

    fn apply(&mut self, event: PaceEvent) -> bool {
        let (next, render) = self.step(event);
        *self = next;
        render
    }
}

/// Whether a timer asks for the frame after one just presented. Only a surface whose display
/// link paces it (`next_frame` is its next tick) takes a timer due by then as a frame request;
/// anywhere else the timer waits in `timer_deadline`, so it never turns the loop by itself.
#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn timer_wants_frame<S>(rt: &Runtime<S>, next_frame: Option<Instant>) -> bool {
    timer_wants_frame_core(rt.core(), next_frame)
}

/// Sub-millisecond tolerance so display-rate timers (such as 60 fps loops computed in f32 as
/// `1.0 / 60.0 = 16.666668 ms` against a `16.666666 ms` display period, or 59.94 Hz panels)
/// stay locked to the display link instead of coasting into coalesced OS timers.
#[doc(hidden)] pub const TIMER_TICK_SLACK: Duration = Duration::from_micros(500);

#[doc(hidden)] pub fn timer_wants_frame_core(rt: &RuntimeCore, next_frame: Option<Instant>) -> bool {
    next_frame.is_some_and(|next| wall_wake_deadline_core(rt).is_some_and(|due| due <= next + TIMER_TICK_SLACK))
}

/// How long a frame a due timer asked for may wait for the window to draw it. Wayland withholds
/// `RedrawRequested` while a surface frame callback is outstanding, and a compositor may not send
/// one for a fully covered surface for a long time; the wait is an occluded surface's first
/// re-check.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const TIMER_FRAME_STALL: Duration = OCCLUDED_RETRY;

/// Why a resting frame is eligible to step before acquiring a swap-chain drawable.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum QuietOrigin {
    /// Only a due timer woke the resting window ([`TimerFrame::asked_quiet`]).
    Timer,
    /// Only an ordinary, non-input, non-urgent producer app invalidation woke the resting window
    /// ([`TimerFrame::asked_quiet_app`]).
    App,
}

/// The frame a due timer asked a shown window for, until it draws it, and whether only that timer
/// asked for it. An overdue timer whose frame never comes would otherwise keep turning the loop
/// (`new_events` asks again, no frame arrives, and `wake_deadline` returns the past timer), so
/// after `TIMER_FRAME_STALL` the timer runs covered instead and the next ask starts over.
///
/// Only a timer or resting producer-only app invalidation lets the frame draw what is already on
/// screen instead of taking a drawable; a window event, or any wake but the display tick, says
/// otherwise. That outlives the frame being drawn: a draw that returns before its decision leaves
/// the frame for a later one ([`TimerFrame::QuietLatched`] / [`TimerFrame::QuietApp`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum TimerFrame {
    /// No frame is owed, and the next one draws in full.
    #[default]
    Idle,
    /// A due timer asked at `asked` for a frame the window hasn't drawn yet, and only a timer has.
    QuietPending { asked: Instant },
    /// A frame asked for at `asked` is outstanding, and something other than a timer asked since:
    /// it draws in full.
    Owed { asked: Instant },
    /// The frame came, or ran covered, before its draw decision: nothing waits for it, and the
    /// next frame to decide is still only a timer's.
    QuietLatched,
    /// Only a proven resting, producer-only app invalidation asked for the next frame; no timer
    /// stall is owed, and any other event immediately drops back to `Idle`.
    QuietApp,
}

/// What happens to a [`TimerFrame`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TimerFrameEvent {
    /// A due timer asked for a frame at `now`.
    AskedQuiet(Instant),
    /// A proven resting, producer-only app invalidation asked for a frame.
    AskedQuietApp,
    /// The frame asked for at the stall bound ran covered in its place, and the next is asked
    /// for from `now`.
    StalledAgain(Instant),
    /// The frame came, or ran covered in its place.
    Drawn,
    /// Something other than a timer or resting app wake asked for a frame.
    NoLongerQuiet,
    /// The frame reaches its draw decision.
    Decide,
}

/// What a [`TimerFrame`] step asks of its host.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TimerFrameEffect {
    /// Only a due timer or resting producer-only app wake asked for the frame deciding now.
    DrawQuiet(QuietOrigin),
}

/// Steps a timer's frame through `event`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn step_timer_frame(state: &mut TimerFrame, event: TimerFrameEvent) -> Effects<TimerFrameEffect> {
    use TimerFrame::{Idle, Owed, QuietApp, QuietLatched, QuietPending};
    use TimerFrameEvent::{AskedQuiet, AskedQuietApp, Decide, Drawn, NoLongerQuiet, StalledAgain};
    let (next, effects) = match (*state, event) {
        (Idle | QuietLatched, AskedQuiet(now)) => (QuietPending { asked: now }, Effects::none()),
        (QuietPending { asked } | Owed { asked }, AskedQuiet(_)) => (QuietPending { asked }, Effects::none()),
        // Mixed wake (resting app wake + due timer): preserve timer stall bound, fail closed.
        (QuietApp, AskedQuiet(now)) => (Owed { asked: now }, Effects::none()),
        // Only an idle resting window can arm a quiet app wake; any existing state fails closed.
        (Idle, AskedQuietApp) => (QuietApp, Effects::none()),
        (QuietPending { asked } | Owed { asked }, AskedQuietApp) => (Owed { asked }, Effects::none()),
        (QuietLatched | QuietApp, AskedQuietApp) => (Idle, Effects::none()),
        (Idle | Owed { .. } | QuietApp, StalledAgain(now)) => (Owed { asked: now }, Effects::none()),
        (QuietPending { .. } | QuietLatched, StalledAgain(now)) => (QuietPending { asked: now }, Effects::none()),
        (Idle | Owed { .. }, Drawn) => (Idle, Effects::none()),
        (QuietPending { .. } | QuietLatched, Drawn) => (QuietLatched, Effects::none()),
        (QuietApp, Drawn) => (QuietApp, Effects::none()),
        (Idle | QuietLatched | QuietApp, NoLongerQuiet) => (Idle, Effects::none()),
        (QuietPending { asked } | Owed { asked }, NoLongerQuiet) => (Owed { asked }, Effects::none()),
        (Idle, Decide) => (Idle, Effects::none()),
        (Owed { asked }, Decide) => (Owed { asked }, Effects::none()),
        (QuietLatched, Decide) => (Idle, Effects::one(TimerFrameEffect::DrawQuiet(QuietOrigin::Timer))),
        (QuietPending { asked }, Decide) => (Owed { asked }, Effects::one(TimerFrameEffect::DrawQuiet(QuietOrigin::Timer))),
        (QuietApp, Decide) => (Idle, Effects::one(TimerFrameEffect::DrawQuiet(QuietOrigin::App))),
    };
    *state = next;
    effects
}

#[cfg(not(target_arch = "wasm32"))]
impl TimerFrame {
    /// A due timer asked for a frame: only it did, if nothing else has since the last frame.
    #[doc(hidden)] pub fn asked_quiet(&mut self, now: Instant) { step_timer_frame(self, TimerFrameEvent::AskedQuiet(now)); }

    /// A proven resting, producer-only app wake asked for a frame; fails closed if anything else
    /// is already pending.
    #[doc(hidden)] pub fn asked_quiet_app(&mut self) { step_timer_frame(self, TimerFrameEvent::AskedQuietApp); }

    /// The frame asked for at the stall bound ran covered in its place, and the next is asked for
    /// from `now`; only a timer asking still holds.
    #[doc(hidden)] pub fn stalled_again(&mut self, now: Instant) { step_timer_frame(self, TimerFrameEvent::StalledAgain(now)); }

    /// The frame came, or ran covered in its place: nothing waits for it now.
    #[doc(hidden)] pub fn drawn(&mut self) { step_timer_frame(self, TimerFrameEvent::Drawn); }

    /// Something other than a timer or resting app wake asked for a frame: draw in full.
    #[doc(hidden)] pub fn no_longer_quiet(&mut self) { step_timer_frame(self, TimerFrameEvent::NoLongerQuiet); }

    /// No timer or quiet frame is currently owed or latched.
    #[inline]
    #[doc(hidden)] pub fn is_idle(&self) -> bool { matches!(self, TimerFrame::Idle) }

    /// Only a timer or resting app wake asked for the frame that is next to draw.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    #[doc(hidden)] pub fn quiet(&self) -> bool {
        matches!(self, TimerFrame::QuietPending { .. } | TimerFrame::QuietLatched | TimerFrame::QuietApp)
    }

    /// The frame reaches its draw decision: why it is eligible to check before acquire, if at all.
    #[doc(hidden)] pub fn take_quiet_origin(&mut self) -> Option<QuietOrigin> {
        match step_timer_frame(self, TimerFrameEvent::Decide) {
            Effects::One(TimerFrameEffect::DrawQuiet(origin)) => Some(origin),
            _ => None,
        }
    }

    /// The frame reaches its draw decision: whether it is eligible to check before acquire.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_quiet(&mut self) -> bool { self.take_quiet_origin().is_some() }

    /// When the frame still outstanding was asked for.
    #[doc(hidden)] pub fn asked(&self) -> Option<Instant> {
        match *self {
            TimerFrame::QuietPending { asked } | TimerFrame::Owed { asked } => Some(asked),
            TimerFrame::Idle | TimerFrame::QuietLatched | TimerFrame::QuietApp => None,
        }
    }

    /// Whether the frame asked for is still outstanding after the stall bound.
    #[doc(hidden)] pub fn stalled(&self, now: Instant) -> bool {
        self.asked().is_some_and(|asked| now >= asked + TIMER_FRAME_STALL)
    }

    /// The runtime's next timer as the host waits for it: one already due while its frame is
    /// outstanding waits out the stall instead, so the loop sleeps rather than waking at once
    /// for a frame that can't come.
    #[doc(hidden)] pub fn wait(&self, due: Option<Instant>, now: Instant) -> Option<Instant> {
        match (due, self.asked()) {
            (Some(due), Some(asked)) if due <= now => Some(asked + TIMER_FRAME_STALL),
            (due, _) => due,
        }
    }
}

/// Why a surface gave no drawable this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Missed {
    /// Nothing of the window is on screen (covered, or its displays asleep).
    Occluded,
    /// No drawable was free, or acquisition failed some other passing way.
    Timeout,
    /// Outdated or lost, and reconfiguring didn't bring it back.
    #[cfg(not(target_arch = "wasm32"))]
    Outdated,
    /// The surface refused its configuration. wgpu panics on its next drawable, so its owner
    /// must drop it.
    Unconfigured,
}

/// The first re-check of an occluded surface. Its occlusion notification usually redraws it
/// first; this catches one that never arrives. Consecutive misses back off to `OCCLUDED_MAX`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const OCCLUDED_RETRY: Duration = Duration::from_millis(250);
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const OCCLUDED_MAX: Duration = Duration::from_secs(2);
/// An unpaced surface's retry after a drawable timeout: about one frame.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const TIMEOUT_RETRY: Duration = Duration::from_millis(16);
#[doc(hidden)] pub use rune_core::runtime_pods::pacing::TIMER_FRAME;

#[cfg(not(target_arch = "wasm32"))]
impl Missed {
    #[doc(hidden)] pub fn of(status: rune_gpu::CurrentSurfaceTexture) -> Result<rune_gpu::SurfaceTexture, Missed> {
        use rune_gpu::CurrentSurfaceTexture as S;
        match status {
            S::Success(f) | S::Suboptimal(f) => Ok(f),
            S::Occluded => Err(Missed::Occluded),
            S::Outdated | S::Lost => Err(Missed::Outdated),
            S::Timeout | S::Validation => Err(Missed::Timeout),
        }
    }

    /// When to try again after a frame this surface couldn't draw, or `None` to sleep until an
    /// event (a display tick, a notification, input or a timer). There is no `ControlFlow::Poll`
    /// here: retrying at once is what spins a core while a window is occluded or its displays
    /// sleep. A display link that is still running retries a timeout on its next tick.
    /// `occluded_wait` is the caller's backoff (`Backoff`), held to
    /// `OCCLUDED_RETRY..=OCCLUDED_MAX`; an occluded miss waits it out, then doubles it.
    #[doc(hidden)] pub fn retry(self, paced: bool, now: Instant, occluded_wait: &mut Duration) -> Option<Instant> {
        match self {
            Missed::Occluded => {
                let at = now + (*occluded_wait).clamp(OCCLUDED_RETRY, OCCLUDED_MAX);
                *occluded_wait = (*occluded_wait * 2).min(OCCLUDED_MAX);
                Some(at)
            }
            Missed::Timeout if paced => None,
            Missed::Timeout => Some(now + TIMEOUT_RETRY),
            Missed::Outdated | Missed::Unconfigured => Some(now + OCCLUDED_RETRY),
        }
    }
}

/// Attribution for a `Missed::Timeout` returned by native Metal `acquire`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TimeoutCause {
    /// Expected per-surface in-flight GPU-slot backpressure (`try_pace_surface` full); a
    /// completion wake was armed for the oldest in-flight frame.
    SlotBusy,
    /// `CAMetalLayer::nextDrawable()` timed out and returned `nil`.
    NextDrawableNil,
    /// Other timeout or validation miss.
    Other,
}

/// The next drawable. An outdated or lost surface is reconfigured and tried again, up to
/// `reconfigures` times, synchronously; every other miss returns at once. On macOS a surface
/// wgpu would call occluded is never asked: each failed `get_current_texture` leaks a texture
/// id in wgpu-core 30.0.1.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", not(target_os = "macos"))))]
#[doc(hidden)] pub fn acquire(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration, configured: bool, reconfigures: u32,
    meter: &mut SurfaceMeter) -> Result<rune_gpu::SurfaceTexture, Missed> {
    acquire_checked(surface, gpu, config, configured, reconfigures, meter, true)
}

/// Like `acquire`, also returning the attributed [`TimeoutCause`] on macOS so the window host
/// can distinguish expected Metal GPU-slot backpressure (`SlotBusy`) from `nextDrawable` nil.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn acquire_with_cause(
    surface: &rune_gpu::Surface,
    gpu: &Gpu,
    config: &rune_gpu::SurfaceConfiguration,
    configured: bool,
    reconfigures: u32,
    meter: &mut SurfaceMeter,
    timeout_cause: &mut Option<TimeoutCause>,
) -> Result<rune_gpu::SurfaceTexture, Missed> {
    *timeout_cause = None;
    acquire_checked_inner(surface, gpu, config, configured, reconfigures, meter, true, Some(timeout_cause))
}

/// Bridge into Rune's Vulkan one-shot acquire-timeout cap (`Surface::set_next_acquire_timeout`).
/// Non-Linux Unix targets (such as FreeBSD) use `rune-gpu`'s noop backend and fail closed.
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
mod vulkan_acquire_timeout {
    #[doc(hidden)] pub fn set(surface: &rune_gpu::Surface<'_>, timeout: Option<std::time::Duration>) -> bool {
        #[cfg(target_os = "linux")]
        {
            surface.set_next_acquire_timeout(timeout)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (surface, timeout);
            false
        }
    }
}

/// Like [`acquire_checked`], capping Vulkan's next `vkAcquireNextImageKHR` timeout to `timeout`
/// so a covered Wayland `after_committed` draw fails fast with [`Missed::Timeout`] instead of
/// stalling the UI thread for `wgpu`'s 1-second default when all swapchain images are held (and
/// fails closed to `Missed::Timeout` if the timeout cap is unavailable).
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn acquire_checked_capped(
    surface: &rune_gpu::Surface<'_>,
    gpu: &Gpu,
    config: &rune_gpu::SurfaceConfiguration,
    configured: bool,
    reconfigures: u32,
    meter: &mut SurfaceMeter,
    _check_occlusion: bool,
    timeout: std::time::Duration,
) -> Result<rune_gpu::SurfaceTexture, Missed> {
    struct ClearTimeout<'a, 'b>(&'a rune_gpu::Surface<'b>);
    impl Drop for ClearTimeout<'_, '_> {
        fn drop(&mut self) {
            let _ = vulkan_acquire_timeout::set(self.0, None);
        }
    }
    let _clear = ClearTimeout(surface);
    acquire_checked_with_timeout_cause(
        gpu.is_lost(),
        config,
        configured,
        reconfigures,
        meter,
        false,
        false,
        None,
        || {
            if !vulkan_acquire_timeout::set(surface, Some(timeout)) {
                return Err(Missed::Timeout);
            }
            let res = Missed::of(surface.get_current_texture());
            let _ = vulkan_acquire_timeout::set(surface, None);
            res
        },
        || TimeoutCause::Other,
        || super::configure(surface, gpu, config),
    )
}

/// `acquire`, skipping the occlusion check when the caller has just read the window hosting
/// the surface as visible (`check_occlusion` false). `configured` is whether the surface's last
/// configuration took: one that didn't has no presentation, and wgpu panics on its next
/// drawable (`Missed::Unconfigured`), so it is never asked.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
#[doc(hidden)] pub fn acquire_checked(surface: &rune_gpu::Surface, gpu: &Gpu, config: &rune_gpu::SurfaceConfiguration, configured: bool, reconfigures: u32,
    meter: &mut SurfaceMeter, check_occlusion: bool) -> Result<rune_gpu::SurfaceTexture, Missed> {
    #[cfg(target_os = "macos")]
    return acquire_checked_inner(surface, gpu, config, configured, reconfigures, meter, check_occlusion, None);
    #[cfg(not(target_os = "macos"))]
    acquire_checked_with_timeout_cause(
        gpu.is_lost(),
        config,
        configured,
        reconfigures,
        meter,
        false,
        false,
        None,
        || Missed::of(surface.get_current_texture()),
        || TimeoutCause::Other,
        || super::configure(surface, gpu, config),
    )
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn acquire_checked_inner(
    surface: &rune_gpu::Surface,
    gpu: &Gpu,
    config: &rune_gpu::SurfaceConfiguration,
    configured: bool,
    reconfigures: u32,
    meter: &mut SurfaceMeter,
    check_occlusion: bool,
    timeout_cause: Option<&mut Option<TimeoutCause>>,
) -> Result<rune_gpu::SurfaceTexture, Missed> {
    // Native Metal checks `occluded(&self.layer)` inside `MetalSurface::get_current_texture`
    // without touching wgpu-core's texture ID table, so a pre-check superlayer walk is redundant.
    let native_metal = crate::gpu::native(&gpu.queue);
    #[cfg(any(test, feature = "test-hooks"))]
    let force_precheck = !rune_objc::foundation::NSThread::is_main_thread();
    #[cfg(not(any(test, feature = "test-hooks")))]
    let force_precheck = false;
    let occluded = check_occlusion && (!native_metal || force_precheck) && crate::platform::macos::surface_occluded(surface);
    let skip_occluded_failure = check_occlusion && native_metal;
    acquire_checked_with_timeout_cause(
        gpu.is_lost(),
        config,
        configured,
        reconfigures,
        meter,
        occluded,
        skip_occluded_failure,
        timeout_cause,
        || Missed::of(surface.get_current_texture()),
        || {
            if !native_metal {
                return TimeoutCause::Other;
            }
            match crate::gpu::take_frame_timeout_reason(surface) {
                Some(crate::gpu::MetalTimeoutReason::SlotBusy) => TimeoutCause::SlotBusy,
                Some(crate::gpu::MetalTimeoutReason::NextDrawableNil) => TimeoutCause::NextDrawableNil,
                None => TimeoutCause::Other,
            }
        },
        || super::configure(surface, gpu, config),
    )
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn acquire_checked_with<T>(
    gpu_lost: bool,
    config: &rune_gpu::SurfaceConfiguration,
    configured: bool,
    reconfigures: u32,
    meter: &mut SurfaceMeter,
    occluded: bool,
    skip_occluded_failure: bool,
    get_texture: impl FnMut() -> Result<T, Missed>,
    reconfigure: impl FnMut() -> Result<(), String>,
) -> Result<T, Missed> {
    acquire_checked_with_timeout_cause(
        gpu_lost,
        config,
        configured,
        reconfigures,
        meter,
        occluded,
        skip_occluded_failure,
        None,
        get_texture,
        || TimeoutCause::Other,
        reconfigure,
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn acquire_checked_with_timeout_cause<T>(
    gpu_lost: bool,
    config: &rune_gpu::SurfaceConfiguration,
    configured: bool,
    mut reconfigures: u32,
    meter: &mut SurfaceMeter,
    occluded: bool,
    skip_occluded_failure: bool,
    mut out_cause: Option<&mut Option<TimeoutCause>>,
    mut get_texture: impl FnMut() -> Result<T, Missed>,
    mut classify_timeout: impl FnMut() -> TimeoutCause,
    mut reconfigure: impl FnMut() -> Result<(), String>,
) -> Result<T, Missed> {
    // A lost device configures nothing, and wgpu drops the error that says so: like a surface
    // whose configuration failed, it has no presentation to take a drawable from.
    if gpu_lost || !configured {
        meter.failed(crate::frame::surface_stats::failure_from_missed(Missed::Unconfigured));
        return Err(Missed::Unconfigured);
    }
    // A zero-sized surface cannot produce a swap-chain drawable; skip before calling wgpu so
    // DX12 / wgpu validation errors never turn a minimize or transient 0x0 rect into device-loss
    // or surface-reattach retries.
    if config.width == 0 || config.height == 0 {
        meter.failed(crate::frame::surface_stats::failure_from_missed(Missed::Occluded));
        return Err(Missed::Occluded);
    }
    if occluded {
        meter.skipped();
        return Err(Missed::Occluded);
    }
    loop {
        let status = get_texture();
        if let Err(missed) = status {
            if skip_occluded_failure && missed == Missed::Occluded {
                meter.skipped();
            } else if missed == Missed::Timeout {
                let cause = classify_timeout();
                if let Some(slot) = out_cause.as_deref_mut() {
                    *slot = Some(cause);
                }
                if cause == TimeoutCause::SlotBusy {
                    // Expected per-surface GPU-slot pressure on double-buffered 60 Hz Metal
                    // surfaces: an off-thread completion wake is armed, so do not count it as a
                    // generic missed-frame timeout failure.
                    meter.skipped();
                } else {
                    meter.failed(crate::frame::surface_stats::failure_from_missed(missed));
                }
            } else {
                meter.failed(crate::frame::surface_stats::failure_from_missed(missed));
            }
        }
        match status {
            // A surface that won't take its configuration again is reported rather than
            // panicking in wgpu's default error handler.
            Err(Missed::Outdated) if reconfigures > 0 => {
                if let Err(error) = reconfigure() {
                    let msg = format!("a surface refused its configuration: {error}");
                    eprintln!("rune: {msg}");
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                        meter.name(),
                        &msg,
                    );
                    return Err(Missed::Unconfigured);
                }
                rune_core::diagnostic::reset_code_for_window(
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    meter.name(),
                );
                meter.configured();
                reconfigures -= 1;
                #[cfg(feature = "frame-profile")]
                crate::frame::live_log::reconfigured();
            }
            Err(Missed::Outdated) => {
                return Err(match reconfigure() {
                    Ok(()) => {
                        rune_core::diagnostic::reset_code_for_window(
                            rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                            meter.name(),
                        );
                        meter.configured();
                        Missed::Outdated
                    }
                    Err(error) => {
                        let msg = format!("a surface refused its configuration: {error}");
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                            meter.name(),
                            &msg,
                        );
                        Missed::Unconfigured
                    }
                });
            }
            other => return other,
        }
    }
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )
))]
#[doc(hidden)] pub use crate::window::host::draw::settle_pace::UnpacedPresent;
