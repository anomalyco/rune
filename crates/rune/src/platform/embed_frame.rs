//! Non-Metal per-frame pipeline logic shared by [`super::embed::LayerHost`], compiled on all
//! test targets so the frame-step ordering, clock hand-off and request draining are verified
//! off-Apple too.

use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
};
use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;
use crate::window::Missed;

/// Consecutive transient (`Missed::Outdated` or `Missed::Timeout`) drawable frames an embedded
/// layer retries before stopping its display-link `animating` signal until a resize or a drawn
/// frame clears the run.
pub(crate) const EMBED_MAX_LOST_RETRIES: u8 = 5;

/// Health of an embedded layer's drawable acquisition across frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EmbedSurfaceHealth {
    #[default]
    Ready,
    Retrying { failures: u8 },
    GaveUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmbedSurfaceEvent {
    Presented,
    Missed(Missed),
    Resized,
}

impl EmbedSurfaceHealth {
    /// Steps the embedded surface state and returns whether the missed frame should ask the
    /// display link to keep ticking immediately.
    pub(crate) fn step(&mut self, event: EmbedSurfaceEvent) -> bool {
        match (*self, event) {
            (_, EmbedSurfaceEvent::Presented | EmbedSurfaceEvent::Resized) => {
                *self = Self::Ready;
                false
            }
            (Self::Ready, EmbedSurfaceEvent::Missed(Missed::Outdated | Missed::Timeout)) => {
                *self = Self::Retrying { failures: 1 };
                true
            }
            (
                Self::Retrying { failures },
                EmbedSurfaceEvent::Missed(Missed::Outdated | Missed::Timeout),
            ) => {
                let next = failures.saturating_add(1);
                if next >= EMBED_MAX_LOST_RETRIES {
                    *self = Self::GaveUp;
                    false
                } else {
                    *self = Self::Retrying { failures: next };
                    true
                }
            }
            (_, EmbedSurfaceEvent::Missed(Missed::Unconfigured)) => {
                *self = Self::GaveUp;
                false
            }
            (Self::GaveUp, EmbedSurfaceEvent::Missed(Missed::Outdated | Missed::Timeout))
            | (_, EmbedSurfaceEvent::Missed(Missed::Occluded)) => false,
        }
    }
}

/// Summary produced after presenting (or missing) one embedded layer frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FrameSummary {
    pub(crate) drew: bool,
    pub(crate) animating: bool,
    pub(crate) wake_after_secs: Option<f64>,
    pub(crate) cpu_us: u64,
}

/// Surface and draw callbacks supplied by [`super::embed::LayerHost`] (or a fake surface in
/// off-Apple unit tests) to [`run_embed_frame`].
pub(crate) trait EmbedSurface {
    type Drawable;
    type Prepared;

    fn suspended(&self) -> bool;
    /// Whether this surface steps the runtime before acquiring a drawable (`Gate::PreStepped`)
    /// so CPU layout/paint overlaps drawable-pool backpressure and in-frame blend or `COPY_SRC`
    /// switches reconfigure before a single acquisition.
    fn steps_before_acquire(&self) -> bool { false }
    /// Whether this surface steps the runtime before acquiring a drawable (`Gate::QuietTimer`)
    /// and skips swapchain acquisition + presentation when [`Self::is_unchanged`] returns `true`.
    fn skips_unchanged_before_acquire(&self) -> bool { false }
    /// Whether the just-stepped pre-acquire frame produced zero visual change and can skip
    /// swapchain acquisition and presentation cleanly.
    fn is_unchanged(&mut self, _info: &StepInfo) -> bool { false }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth;
    fn renderer_srgb_blend(&self) -> bool;
    fn rt_srgb_blend(&self) -> bool;
    fn needs_depth_reblend(&self) -> bool { false }
    fn reblend(&mut self) -> bool;
    fn acquire(&mut self) -> Acquire<Self::Drawable>;
    fn prepare(&mut self, drawable: Self::Drawable) -> Self::Prepared;
    fn compositor_animating(&self) -> bool;
    fn render(&mut self, prepared: &mut Self::Prepared, dt: f64, update_ms: f64) -> bool;
    fn submit_and_present(&mut self, prepared: Self::Prepared) -> Instant;
    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore);
    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R;
    /// Opens this embedded surface's stage scope for one frame, or masks any outer window's
    /// stage sink when no embedded stage observer is registered.
    fn scope_frame_stages(&mut self) -> crate::frame::stage::StageScopeGuard {
        crate::frame::stage::mask_outer_scope()
    }
    /// Whether the embedding host drains `rt.shell_request` and `rt.host.user_close_request`
    /// itself after the frame (Android page stack) instead of discarding them in `flush_requests`.
    fn preserve_shell_requests(&self) -> bool { false }
    /// Returns `true` once when post-present GPU-loss recovery replaced the swapchain surface and
    /// requires a replacement redraw on the next tick instead of treating this frame as presented.
    fn take_post_present_redraw(&mut self) -> bool { false }
    /// Synchronizes lazy Metal `COPY_SRC` usage before acquiring a drawable.
    #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
    fn sync_copy_src_before_acquire(&mut self) -> bool { true }
    /// Whether the just-stepped frame needs a post-step Metal `COPY_SRC` upgrade.
    #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
    fn needs_copy_src_upgrade(&self) -> bool { false }
    /// Upgrades a Metal surface to include `COPY_SRC` after dropping the previous drawable.
    #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
    fn upgrade_copy_src(&mut self) -> bool { true }
    /// Records the presented frame's Metal `COPY_SRC` usage for idle downgrade cooldown.
    #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
    fn settle_copy_src(&mut self) {}
}

struct EmbedFrameHost<'a, E: EmbedSurface> {
    surface: &'a mut E,
    target: Option<Instant>,
    t0: Option<Instant>,
    acquire_us: u64,
    summary: FrameSummary,
}

impl<E: EmbedSurface> FrameHost for EmbedFrameHost<'_, E> {
    type Drawable = E::Drawable;
    type Prepared = E::Prepared;

    #[inline]
    fn gate(&mut self) -> Gate {
        if self.surface.suspended() {
            return Gate::Skip;
        }
        let (_, rt) = self.surface.clock_and_rt_mut();
        let _ = rt.follow_font_families();
        if *self.surface.surface_health_mut() != EmbedSurfaceHealth::GaveUp {
            if self.surface.skips_unchanged_before_acquire() && !self.needs_reblend() {
                return Gate::QuietTimer;
            }
            if self.surface.steps_before_acquire() {
                return Gate::PreStepped(self.step_runtime());
            }
        }
        Gate::Draw
    }

    #[inline]
    fn step_quiet(&mut self) -> StepInfo {
        self.step_runtime()
    }

    #[inline]
    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        !self.needs_reblend() && self.surface.is_unchanged(info)
    }

    #[inline]
    fn on_unchanged(&mut self, info: &StepInfo) {
        let t0 = self.t0.unwrap_or_else(crate::time::now);
        let comp_animating = self.surface.compositor_animating();
        let (_, rt) = self.surface.clock_and_rt_mut();
        let keep_ticking = info.animating
            || comp_animating
            || rt.stale()
            || rt.has_pending_input()
            || rt.has_pending_frame_captures()
            || rt.live_pending()
            || rt.text.async_fallbacks_ready();
        self.summary = FrameSummary {
            drew: false,
            animating: keep_ticking,
            wake_after_secs: wake_after_secs(rt),
            cpu_us: t0.elapsed().as_micros() as u64,
        };
    }

    #[inline]
    fn needs_reblend(&self) -> bool {
        self.surface.renderer_srgb_blend() != self.surface.rt_srgb_blend()
            || self.surface.needs_depth_reblend()
    }

    #[inline]
    fn reblend(&mut self) -> bool {
        self.surface.reblend()
    }

    #[inline]
    fn acquire(&mut self) -> Acquire<Self::Drawable> {
        #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
        if !self.surface.sync_copy_src_before_acquire() {
            return Acquire::Missed(Missed::Unconfigured);
        }
        if self.t0.is_some() {
            let acquire_start = crate::time::now();
            let got = self.surface.acquire();
            self.acquire_us = self
                .acquire_us
                .saturating_add(acquire_start.elapsed().as_micros() as u64);
            got
        } else {
            self.surface.acquire()
        }
    }

    #[inline]
    fn step_runtime(&mut self) -> StepInfo {
        let _runtime =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Runtime);
        let started = crate::time::now();
        self.t0 = Some(started);
        let frame_time = self.target.unwrap_or(started);
        let compositing = self.surface.compositor_animating();
        let preserve_shell = self.surface.preserve_shell_requests();
        let (animating, dt, update_ms) = self.surface.with_driver(|clock, rt, app| {
            step_and_flush_at(clock, rt, app, frame_time, started, compositing, preserve_shell)
        });
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms,
            presents_at: self.target,
        }
    }

    #[inline]
    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        if self.needs_reblend() {
            return PostStepCheck::Reacquire(ReacquireReason::Reblend);
        }
        #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
        if self.surface.needs_copy_src_upgrade() {
            return PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage);
        }
        PostStepCheck::Keep
    }

    #[inline]
    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        match reason {
            ReacquireReason::Reblend => self.surface.reblend(),
            #[cfg(any(test, target_os = "macos", target_os = "windows"))]
            ReacquireReason::NativeMaterials => true,
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
            ReacquireReason::SurfaceUsage => self.surface.upgrade_copy_src(),
        }
    }

    #[inline]
    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        let t0 = self.t0.unwrap_or_else(crate::time::now);
        let retry_now = self.surface.surface_health_mut().step(EmbedSurfaceEvent::Missed(missed));
        let comp_animating = self.surface.compositor_animating();
        let preserve_shell = self.surface.preserve_shell_requests();
        self.summary = if stepped {
            let (_, rt) = self.surface.clock_and_rt_mut();
            let mut summary = missed_after_step(rt, t0, comp_animating, retry_now);
            summary.cpu_us = summary.cpu_us.saturating_sub(self.acquire_us);
            summary
        } else {
            self.surface.with_driver(|_, rt, app| {
                missed_step_with(rt, app, t0, comp_animating, retry_now, preserve_shell)
            })
        };
    }

    #[inline]
    fn prepare_render(&mut self, drawable: Self::Drawable, _info: &mut StepInfo) -> RenderPrep<Self::Prepared> {
        RenderPrep::Ready(self.surface.prepare(drawable))
    }

    #[inline]
    fn render(&mut self, prepared: &mut Self::Prepared, info: &StepInfo) -> bool {
        self.surface.render(prepared, info.dt, info.update_ms)
    }

    #[inline]
    fn submit_and_present(&mut self, prepared: Self::Prepared, _info: &StepInfo) -> Instant {
        self.surface.submit_and_present(prepared)
    }

    #[inline]
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        let (clock, rt) = self.surface.clock_and_rt_mut();
        (Some(clock), rt)
    }

    #[inline]
    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let t0 = self.t0.unwrap_or(submitted);
        self.surface.surface_health_mut().step(EmbedSurfaceEvent::Presented);
        let needs_redraw = self.surface.take_post_present_redraw();
        #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
        if !needs_redraw {
            self.surface.settle_copy_src();
        }
        let (_, rt) = self.surface.clock_and_rt_mut();
        let mut summary = frame_summary_presented(rt, submitted, t0, info.animating || needs_redraw);
        if needs_redraw {
            summary.drew = false;
        }
        summary.cpu_us = summary.cpu_us.saturating_sub(self.acquire_us);
        self.summary = summary;
    }
}

/// Runs one embedded layer frame through the shared [`crate::frame::host_step::run`] sequencer,
/// stepping animations to `target` (for example `CADisplayLink.targetTimestamp`) when supplied or
/// to `crate::time::now()` when `None`.
#[inline]
pub(crate) fn run_embed_frame_at<E: EmbedSurface>(
    surface: &mut E,
    target: Option<Instant>,
) -> FrameSummary {
    let _scope = surface.scope_frame_stages();
    let mut host = EmbedFrameHost {
        surface,
        target,
        t0: None,
        acquire_us: 0,
        summary: FrameSummary::default(),
    };
    host_step::run(&mut host);
    host.summary
}

/// Runs one embedded layer frame through the shared [`crate::frame::host_step::run`] sequencer.
#[cfg(test)]
#[inline]
pub(crate) fn run_embed_frame<E: EmbedSurface>(surface: &mut E) -> FrameSummary {
    run_embed_frame_at(surface, None)
}

/// Drains and discards host requests an embedded layer cannot serve (window close/minimize/frame,
/// native pop-ups when `App::on_popup_menu` is not active, native file dialogs) and flushes
/// in-memory clipboard writes. When `App::on_popup_menu` is active on a platform without native
/// pop-up menus (Android, iOS), queued pop-ups are delivered to the app's fallback hook instead of
/// being cancelled. Leaves `rt.host.haptics` intact so the embedding host drains them via
/// `LayerHost::take_haptics()`.
pub(crate) fn flush_requests_with(rt: &mut RuntimeCore, app: &mut dyn AppDriver, preserve_shell: bool) {
    crate::clipboard::flush_memory(rt);
    if rt.front_is_text_menu() {
        // Left for the embedding host (e.g. Android's floating ActionMode) via `take_text_menu`.
    } else if rt.popup_menu_fallback_active(app) {
        let _ = rt.deliver_popup_menu_fallback_from_host(app);
    } else if rt.popup_menu().is_some() {
        rt.cancel_non_text_popups(app);
    }
    if !rt.host.file_dialogs {
        rt.refuse_file_dialog_unsupported("native file dialogs are unsupported in embedded views");
    }
    if !rt.host.share_sheets {
        rt.refuse_share("share sheets are unsupported in embedded views");
    }
    if !rt.host.user_presence_host {
        rt.refuse_user_presence();
    }
    if !preserve_shell {
        rt.shell_request = None;
        rt.host.user_close_request = false;
    }
    rt.ignore_minimize("an embedded layer");
    rt.host.window_frame = None;
    rt.host.window_opacity = None;
}

/// Advances the runtime on `clock` for a frame whose drawable has already been acquired, passing
/// `compositing` so a compositor-driven animation keeps real frame gaps instead of clamping to
/// `RESUME_STEP`.
#[cfg(test)]
pub(crate) fn step_and_flush(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    t0: Instant,
    compositing: bool,
) -> (bool, f64, f64) {
    step_and_flush_at(clock, rt, app, t0, t0, compositing, false)
}

pub(crate) fn step_and_flush_at(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    frame_time: Instant,
    started: Instant,
    compositing: bool,
    preserve_shell: bool,
) -> (bool, f64, f64) {
    let (animating, dt) = clock.advance_core(rt, app, frame_time, compositing);
    let update_ms = started.elapsed().as_secs_f64() * 1000.0;
    flush_requests_with(rt, app, preserve_shell);
    (animating, dt, update_ms)
}

/// Runs due timers, `poll` and queued input when drawable acquisition failed before stepping,
/// without advancing `FrameClock` (matching `window/host/draw.rs::missed_frame`).
#[cfg(test)]
pub(crate) fn missed_step(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    t0: Instant,
    comp_animating: bool,
    retry_now: bool,
) -> FrameSummary {
    missed_step_with(rt, app, t0, comp_animating, retry_now, false)
}

pub(crate) fn missed_step_with(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    t0: Instant,
    comp_animating: bool,
    retry_now: bool,
    preserve_shell: bool,
) -> FrameSummary {
    rt.covered_wake(app);
    flush_requests_with(rt, app, preserve_shell);
    missed_after_step(rt, t0, comp_animating, retry_now)
}

/// Computes the missed-frame summary when the runtime has already stepped (e.g. a post-step
/// blend-mode switch refused reconfiguration or re-acquisition failed).
pub(crate) fn missed_after_step(
    rt: &RuntimeCore,
    t0: Instant,
    comp_animating: bool,
    retry_now: bool,
) -> FrameSummary {
    FrameSummary {
        drew: false,
        animating: retry_now || comp_animating || rt.animating || rt.stale() || rt.has_pending_input() || rt.has_pending_frame_captures() || rt.live_pending() || rt.text.async_fallbacks_ready(),
        wake_after_secs: wake_after_secs(rt),
        cpu_us: t0.elapsed().as_micros() as u64,
    }
}

/// Computes the presented-frame summary after [`host_step::run`] has recorded presentation on
/// `clock` and interaction timing.
fn frame_summary_presented(
    rt: &RuntimeCore,
    submitted: Instant,
    t0: Instant,
    animating: bool,
) -> FrameSummary {
    let cpu_us = submitted.saturating_duration_since(t0).as_micros() as u64;
    let keep_ticking = animating || rt.stale() || rt.has_pending_input() || rt.has_pending_frame_captures() || rt.live_pending() || rt.text.async_fallbacks_ready();
    FrameSummary {
        drew: true,
        animating: keep_ticking,
        wake_after_secs: wake_after_secs(rt),
        cpu_us,
    }
}

/// Records presentation on `clock` and interaction timing, then computes the frame outcome.
#[cfg(test)]
pub(crate) fn post_present(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    submitted: Instant,
    t0: Instant,
    animating: bool,
    comp_animating: bool,
) -> FrameSummary {
    clock.presented_core(rt, submitted);
    rt.interaction_presented(submitted, None);
    frame_summary_presented(rt, submitted, t0, animating || comp_animating)
}

pub(crate) fn wake_after_secs(rt: &RuntimeCore) -> Option<f64> {
    rt.wake_deadline().and_then(|d| {
        let elapsed = rt.wall_start?.elapsed().as_secs_f64();
        Some((d - elapsed).max(0.0))
    })
}

/// Sanitized embedded swapchain dimensions and display scale.
#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EmbedViewport {
    pub(crate) px: (u32, u32),
    pub(crate) logical: (f32, f32),
    pub(crate) scale: f32,
    pub(crate) suspended: bool,
}

/// Sanitizes `(viewport, scale)` against zero, negative, and non-finite inputs while clamping
/// device pixels to `1..=max_dim.max(1)` so `wgpu::SurfaceConfiguration` never receives zero.
#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
pub(crate) fn sanitize_embed_viewport(viewport: (f32, f32), scale: f32, max_dim: u32) -> EmbedViewport {
    let suspended = !viewport.0.is_finite() || !viewport.1.is_finite() || viewport.0 <= 0.0 || viewport.1 <= 0.0;
    let scale = if scale.is_finite() { scale.max(1.0) } else { 1.0 };
    let max_dim = max_dim.max(1);
    let safe_w = if viewport.0.is_finite() { viewport.0.max(0.0) } else { 0.0 };
    let safe_h = if viewport.1.is_finite() { viewport.1.max(0.0) } else { 0.0 };
    let px_w = ((safe_w * scale).round() as u32).clamp(1, max_dim);
    let px_h = ((safe_h * scale).round() as u32).clamp(1, max_dim);
    EmbedViewport { px: (px_w, px_h), logical: (px_w as f32 / scale, px_h as f32 / scale), scale, suspended }
}

/// Target metadata used by [`EmbedDamage::prepare`] to plan and arm retained partial redraw.
#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct EmbedDamageTarget {
    pub(crate) size: (u32, u32),
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) usage: wgpu::TextureUsages,
    pub(crate) swap: u64,
    pub(crate) has_compositor: bool,
    pub(crate) has_alpha: bool,
}

#[cfg(any(target_vendor = "apple", target_os = "android", desktop_embed))]
impl EmbedDamageTarget {
    /// Builds target metadata directly from an attached swapchain `surface` and `config`.
    #[inline]
    pub(crate) fn for_surface(
        surface: &wgpu::Surface<'_>,
        config: &wgpu::SurfaceConfiguration,
        has_compositor: bool,
        has_alpha: bool,
    ) -> Self {
        Self {
            size: (config.width, config.height),
            format: config.format,
            usage: config.usage,
            swap: crate::window::surface_generation(surface),
            has_compositor,
            has_alpha,
        }
    }
}

/// Resolved per-frame damage fraction and whole-frame reason from [`EmbedDamage`].
#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EmbedDamageReport {
    pub(crate) damage_pct: u8,
    pub(crate) whole_why: Option<&'static str>,
}

#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
impl Default for EmbedDamageReport {
    fn default() -> Self {
        Self { damage_pct: 100, whole_why: Some("whole") }
    }
}

#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
#[inline]
pub(crate) fn resolve_embed_damage_report(
    was_armed: bool,
    planned_damage_pct: u8,
    planned_whole_why: Option<&'static str>,
    drawn: Result<crate::render::KeptDraw, &'static str>,
) -> EmbedDamageReport {
    if !was_armed {
        return EmbedDamageReport {
            damage_pct: 100,
            whole_why: Some(planned_whole_why.unwrap_or("whole")),
        };
    }
    match drawn {
        Ok(crate::render::KeptDraw::Partial) => EmbedDamageReport {
            damage_pct: planned_damage_pct,
            whole_why: None,
        },
        Ok(crate::render::KeptDraw::Whole) => EmbedDamageReport {
            damage_pct: 100,
            whole_why: Some("kept behind"),
        },
        Err(why) => EmbedDamageReport {
            damage_pct: 100,
            whole_why: Some(why),
        },
    }
}

/// Per-renderer partial-damage tracker shared by embedded [`super::embed::LayerHost`] surfaces
/// (iOS, macOS, Android embedders) and stacked Android `AndroidSurface` pages.
#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
#[derive(Default)]
pub(crate) struct EmbedDamage {
    damage: crate::window::damage::Damage,
    armed: bool,
    pending: bool,
    planned_damage_pct: u8,
    planned_whole_why: Option<&'static str>,
    last_report: EmbedDamageReport,
    #[cfg(test)]
    last_drawn: Option<Result<crate::render::KeptDraw, &'static str>>,
}

#[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple", target_os = "android", desktop_embed))]
impl EmbedDamage {
    /// Drops the tracked baseline so the next frame draws whole. Leaves `pending` set if a prior
    /// frame panicked before [`Self::finish`] so the next [`Self::prepare`] still drains
    /// `renderer.damage_drawn()`.
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.damage.reset();
        self.armed = false;
    }

    /// Samples dirty image pages before GPU upload clears them, prepares GPU resources, and plans
    /// and arms culled retained partial redraw for `target`.
    ///
    /// Restores via `copy_texture_to_texture` when `damage_restore_via_copy` allows it and via
    /// the fullscreen exact-texel `Blit` render pass otherwise (preserving `framebufferOnly = YES`
    /// / AFBC on Metal when no drawable `COPY_SRC` is needed). Localized dirty image atlas writes
    /// stay on partial or scroll-blit damage; falls back to a whole frame on frame 1,
    /// resize/scale/swap-chain change, glyph atlas reset or refill, whole-atlas image resets,
    /// active `AlphaSurface`, or custom compositor.
    pub(crate) fn prepare(
        &mut self,
        renderer: &mut crate::render::Renderer,
        gpu: &crate::render::Gpu,
        rt: &mut RuntimeCore,
        target: EmbedDamageTarget,
    ) {
        if std::mem::replace(&mut self.pending, false) {
            renderer.damage_drawn().ok();
            self.reset();
        }
        self.pending = true;
        let dirty_images = rt.images.dirty_images();
        host_step::prepare_gpu_resources(renderer, gpu, rt, target.size, true);
        let prefix_proof = rt.upload_prefix_proof(false);
        rt.note_upload_prefix_submitted(rt.paint_count(), prefix_proof, rt.instances.len());
        renderer.next_instances_with_prefix(rt.paint_count(), None, prefix_proof, &rt.instances);
        renderer.arm_for_compositor(false);
        let in_place = !target.has_alpha
            && !dirty_images.is_whole()
            && !target.has_compositor
            && !gpu.forces_whole_frames();
        let clear = rt.clear_color_for([target.size.0 as f32, target.size.1 as f32]);
        let atlas = crate::window::damage::GlyphAtlas::of(&rt.text.atlas);
        let copy_dst = crate::render::damage_restore_via_copy(target.usage, gpu.backend());
        let skip_prefix = renderer.damage_skip_prefix(prefix_proof, &rt.instances);
        let allow_scroll = crate::render::damage_supports_scroll_blit(
            target.usage,
            gpu.backend(),
            renderer.supports_first_instance(),
            renderer.format(),
        ) && crate::render::scroll_blit_fits(target.size, target.format);
        let planned = self.damage.plan_with_images_inline(
            renderer.last_instances(),
            &rt.instances,
            target.size,
            clear,
            target.swap,
            atlas,
            rt.fade_stops(),
            in_place,
            dirty_images.as_rects(),
            skip_prefix,
            allow_scroll,
        );
        let (armed, planned_pct, planned_why) = match planned.plan {
            crate::window::damage::InlinePlan::All(why) => (false, 100, Some(why)),
            crate::window::damage::InlinePlan::Part { draw, present } => {
                renderer.arm_damage_culled(
                    &gpu.device,
                    &gpu.queue,
                    &rt.instances,
                    &draw,
                    clear,
                    target.size,
                    target.format,
                    copy_dst,
                );
                renderer.note_armed_dirty_image(&rt.instances, planned.first_dirty_image);
                (true, crate::damage_area_pct(&present, target.size), None)
            }
            crate::window::damage::InlinePlan::ScrollBlit { blit, draw, present } => {
                let armed = renderer.arm_damage_scroll_culled(
                    &gpu.device,
                    &gpu.queue,
                    &rt.instances,
                    blit,
                    &draw,
                    clear,
                    target.size,
                    target.format,
                    copy_dst,
                );
                if armed {
                    (true, crate::damage_area_pct(&present, target.size), None)
                } else {
                    (false, 100, Some("scroll blit"))
                }
            }
        };
        self.armed = armed;
        self.planned_damage_pct = planned_pct;
        self.planned_whole_why = planned_why;
    }

    /// Consumes `renderer.damage_drawn()` after every rendered frame (including custom compositor
    /// frames) so an unarmed or whole-drawn frame leaves the kept texture behind, and any hazard
    /// abort while armed resets `Damage`.
    pub(crate) fn finish(&mut self, renderer: &crate::render::Renderer) {
        self.pending = false;
        let was_armed = std::mem::replace(&mut self.armed, false);
        let drawn = renderer.damage_drawn();
        if was_armed && drawn.is_err() {
            self.damage.reset();
        }
        self.last_report = resolve_embed_damage_report(
            was_armed,
            self.planned_damage_pct,
            self.planned_whole_why,
            drawn,
        );
        #[cfg(test)]
        {
            self.last_drawn = Some(drawn);
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    #[inline]
    pub(crate) fn last_report(&self) -> EmbedDamageReport {
        self.last_report
    }

    #[cfg(test)]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed
    }

    #[cfg(test)]
    pub(crate) fn last_drawn(&self) -> Option<Result<crate::render::KeptDraw, &'static str>> {
        self.last_drawn
    }
}

#[cfg(target_vendor = "apple")]
pub(super) fn sync_embed_copy_src(
    gpu: &crate::render::Gpu,
    attached: Option<(&wgpu::Surface<'_>, &mut wgpu::SurfaceConfiguration, &mut crate::window::MetalCopySrc)>,
    damage: &mut EmbedDamage,
    instances: &[crate::render::Instance],
    has_compositor: bool,
    has_pending_captures: bool,
) -> bool {
    let Some((surface, config, copy_src)) = attached else { return true };
    let size = (config.width, config.height);
    match crate::window::sync_metal_copy_src_before_acquire(
        surface,
        gpu,
        config,
        copy_src,
        || crate::window::frame_needs_drawable_copy_src(instances, size, has_compositor, has_pending_captures, false),
        None,
    ) {
        Ok(reconfigured) => {
            if reconfigured {
                damage.reset();
            }
            true
        }
        Err(error) => {
            let msg = format!("embedded layer surface refused COPY_SRC reconfiguration: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                None,
                &msg,
            );
            false
        }
    }
}

#[cfg(target_vendor = "apple")]
pub(super) fn embed_needs_copy_src_upgrade(
    gpu: &crate::render::Gpu,
    attached: Option<(&wgpu::SurfaceConfiguration, crate::window::MetalCopySrc)>,
    instances: &[crate::render::Instance],
    has_compositor: bool,
    has_pending_captures: bool,
) -> bool {
    let Some((config, copy_src)) = attached else { return false };
    gpu.backend() == wgpu::Backend::Metal
        && copy_src.needs_post_step_check()
        && crate::window::frame_needs_drawable_copy_src(
            instances,
            (config.width, config.height),
            has_compositor,
            has_pending_captures,
            false,
        )
}

#[cfg(target_vendor = "apple")]
pub(super) fn upgrade_embed_copy_src(
    gpu: &crate::render::Gpu,
    attached: Option<(&wgpu::Surface<'_>, &mut wgpu::SurfaceConfiguration, &mut crate::window::MetalCopySrc)>,
    damage: &mut EmbedDamage,
) -> bool {
    let Some((surface, config, copy_src)) = attached else { return false };
    match crate::window::upgrade_metal_copy_src(surface, gpu, config, copy_src, None) {
        Ok(reconfigured) => {
            if reconfigured {
                damage.reset();
            }
            true
        }
        Err(error) => {
            let msg = format!("embedded layer surface refused COPY_SRC upgrade: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                None,
                &msg,
            );
            false
        }
    }
}

#[cfg(target_vendor = "apple")]
pub(super) fn settle_embed_copy_src(
    attached: Option<(&wgpu::SurfaceConfiguration, &mut crate::window::MetalCopySrc)>,
    instances: &[crate::render::Instance],
    has_compositor: bool,
    had_pending_captures: bool,
) {
    let Some((config, copy_src)) = attached else { return };
    if copy_src.tracks_presented() {
        let used = crate::window::frame_needs_drawable_copy_src(
            instances,
            (config.width, config.height),
            has_compositor,
            had_pending_captures,
            false,
        );
        copy_src.note_presented(used);
    }
}

#[cfg(test)]
#[path = "embed_frame_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "embed_frame_timeout_tests.rs"]
mod timeout_tests;

#[cfg(test)]
#[path = "embed_frame_prestep_tests.rs"]
mod prestep_tests;
