//! macOS `DrawableCountPolicy` settlement, promotion predicates, and unseen-drawable shrink
//! helpers extracted from [`super`].

use crate::runtime::RuntimeCore;
use crate::time::Instant;
#[cfg(target_os = "macos")]
use crate::window::host::Host;
#[cfg(target_os = "macos")]
use crate::window::host::draw::WindowFrame;
use crate::window::surface::Presented;
#[cfg(target_os = "macos")]
use crate::window::surface::configure;

#[cfg(target_os = "macos")]
impl WindowFrame<'_> {
    #[doc(hidden)] pub fn settle_drawable_count(&mut self, active: bool, scroll_active: bool) {
        if self.state.hidden { return; }
        if self.host.frame_latency.is_some_and(|n| n <= 1) {
            let next = self.host.win.as_mut().and_then(|l| {
                l.native.launch_drawables.sync_target(1, l.config.desired_maximum_frame_latency)
            });
            if let Some(latency) = next { self.host.apply_frame_latency(latency); }
            return;
        }
        let next = self.host.win.as_mut().and_then(|l| l.native.launch_drawables.settle_frame(active, scroll_active));
        if let Some(latency) = next { self.host.apply_frame_latency(latency); }
    }

    #[doc(hidden)] pub fn settle_drawable_count_idle(&mut self) {
        if !self.state.hidden && let Some(l) = self.host.win.as_mut() {
            drop(l.native.launch_drawables.step(
                crate::window::surface::launch_drawables::DrawableCountEvent::SettledIdle,
            ));
        }
    }
}

/// True when an active input gesture (trackpad scroll or pointer drag), scroll coasting, or
/// unphased wheel scrolling should promote `DrawableCountPolicy` immediately to 3 drawables.
#[inline]
#[doc(hidden)] pub fn scroll_promotes_drawables(rt: &RuntimeCore, gesture_active: bool) -> bool {
    gesture_active || rt.has_active_scroll_coast() || rt.scrolling()
}

/// True when a settled frame represents active motion for `DrawableCountPolicy`, excluding
/// background-only `AnimSource::VIRTUAL_FILL` overscan hydration from promoting `TwoWarm -> Three`.
#[inline]
#[doc(hidden)] pub fn frame_promotes_drawables(
    rt: &RuntimeCore, idle: bool, trace_frames: bool, external_moving: bool, next_tick: Option<Instant>,
) -> bool {
    if trace_frames { return true; }
    if idle { return false; }
    if rt.anim_sources() == crate::runtime::AnimSource::VIRTUAL_FILL
        && !external_moving && !rt.retained_present_animating() && !scroll_promotes_drawables(rt, false)
    { return !Presented::runtime_idle(rt, false, next_tick); }
    true
}

/// Evaluates [`frame_promotes_drawables`] using geometry-only idle state, ignoring whole-window
/// `window_opacity` so fades never promote macOS drawables (`Two -> Three`) while `Host::idle`
/// stays on combined motion to keep pacing active.
#[inline]
#[doc(hidden)] pub fn frame_promotes_drawables_for_geometry(
    rt: &mut RuntimeCore,
    geometry_moving: bool,
    trace_frames: bool,
    external_moving: bool,
    next_tick: Option<Instant>,
) -> bool {
    let saved_opacity = rt.host.window_opacity.take();
    let drawable_idle = Presented::runtime_idle(rt, geometry_moving, next_tick);
    let active = frame_promotes_drawables(rt, drawable_idle, trace_frames, external_moving, next_tick);
    if saved_opacity.is_some() {
        rt.host.window_opacity = saved_opacity;
    }
    active
}

/// Demote only on actual idle/unseen rest (`GiveBackUnused`/`GiveBackAll`), never on active memory warnings.
#[inline]
#[doc(hidden)] pub const fn can_demote_on_rest(rest: crate::window::Rest, memory_warning: bool) -> bool {
    !memory_warning && matches!(rest, crate::window::Rest::Idle | crate::window::Rest::Rested)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DemoteOp { ApplyLatency(u32), RetireNowIsIdle }

/// Resolves deferred `Demoting -> Two` after `Retire::retire_now`, immediately stepping
/// `GpuDrained` if `retire_now` drained synchronously so `Demoting` never stalls.
#[doc(hidden)] pub fn finish_demote_step(
    policy: &mut crate::window::surface::launch_drawables::DrawableCountPolicy,
    demote_to: Option<u32>,
    mut needs_retire: bool,
    can_demote: bool,
    mut run: impl FnMut(DemoteOp) -> bool,
) {
    use crate::window::surface::launch_drawables::{
        DrawableCountEffect, DrawableCountEvent, DrawableCountPolicy,
    };
    if let Some(latency) = demote_to && !run(DemoteOp::ApplyLatency(latency)) {
        drop(policy.step(DrawableCountEvent::DemoteDeferred));
        needs_retire = true;
    }
    if needs_retire && run(DemoteOp::RetireNowIsIdle) && *policy == DrawableCountPolicy::Demoting {
        let retry = policy.step(DrawableCountEvent::GpuDrained { can_demote })
            .into_iter().next().map(|DrawableCountEffect::SetLatency(n)| n);
        if let Some(latency) = retry && !run(DemoteOp::ApplyLatency(latency)) {
            drop(policy.step(DrawableCountEvent::DemoteDeferred));
        }
    }
}

#[cfg(target_os = "macos")]
impl Host {
    /// Reconciles `desired_maximum_frame_latency` against the macOS steady target ceiling without
    /// calling `configure`, returning `Some(next)` only when the policy lowers the active latency.
    #[doc(hidden)] pub fn stage_display_frame_latency(&mut self) -> Option<u32> {
        if self.frame_latency.is_some() || !self.life.shown() { return None; }
        let l = self.win.as_mut()?;
        if !l.surface_ok || l.surface.is_none() || self.gpu.is_none() || l.minimized()
            || l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk
            || l.config.width == 0 || l.config.height == 0
        {
            return None;
        }
        let target = crate::window::window_frame_latency_if_known(&l.window)?;
        let next = l.native.launch_drawables.sync_target(target, l.config.desired_maximum_frame_latency)?;
        l.config.desired_maximum_frame_latency = next;
        Some(next)
    }

    /// Applies `latency` (`1` = 2 drawables, `2` = 3 drawables): fast-path native Metal update
    /// (~2 µs, zero `Surface::configure` or swap-gen bump), falling back to `configure` on wgpu.
    fn try_apply_frame_latency(&mut self, latency: u32) -> bool {
        self.revoke_metal_pose_lease();
        let latency = latency.clamp(1, 2);
        let Some(l) = self.win.as_mut() else { return true };
        if !l.surface_ok || l.config.width == 0 || l.config.height == 0 {
            l.config.desired_maximum_frame_latency = latency;
            return true;
        }
        let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) else {
            l.config.desired_maximum_frame_latency = latency;
            return true;
        };
        if crate::gpu::native(&gpu.queue) {
            if crate::gpu::set_metal_surface_frame_latency(surface, latency) {
                l.config.desired_maximum_frame_latency = latency;
                return true;
            }
            return false;
        }
        l.config.desired_maximum_frame_latency = latency;
        if l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk {
            return true;
        }
        match configure(surface, gpu, &l.config) {
            Ok(()) => {
                rune_core::diagnostic::reset_code_for_window(
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                );
                l.bump_swap_generation();
                l.note_surface_configured();
                self.meter.configured();
                true
            }
            Err(error) => {
                let msg = format!("a window's surface refused its frame latency: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
                false
            }
        }
    }

    #[doc(hidden)] pub fn apply_frame_latency(&mut self, latency: u32) {
        let _ = self.try_apply_frame_latency(latency);
    }

    #[doc(hidden)] pub fn sync_display_frame_latency(&mut self) {
        if let Some(next) = self.stage_display_frame_latency() { self.apply_frame_latency(next); }
    }

    fn finish_macos_demote(&mut self, demote_to: Option<u32>, needs_retire: bool, can_demote: bool) {
        let Some(mut policy) = self.win.as_ref().map(|l| l.native.launch_drawables) else { return };
        finish_demote_step(&mut policy, demote_to, needs_retire, can_demote, |op| match op {
            DemoteOp::ApplyLatency(latency) => {
                let applied = self.try_apply_frame_latency(latency);
                if applied && latency == 1 && self.rest == crate::window::Rest::Idle
                    && let Some(l) = self.win.as_mut()
                {
                    l.native.demote_expose.arm(crate::time::now());
                }
                applied
            }
            DemoteOp::RetireNowIsIdle => {
                if let Some((gpu, _)) = self.gpu.as_ref() {
                    self.retire.retire_now(gpu, crate::time::now());
                }
                self.retire.deadline().is_none()
            }
        });
        if let Some(l) = self.win.as_mut() { l.native.launch_drawables = policy; }
    }

    /// Demotes `Three -> Two` on actual `GiveBackUnused`/`GiveBackAll` rest once GPU completion
    /// drains, and shrinks `CAMetalLayer.drawableSize` to `1×1` on `GiveBackAll` except transient
    /// `Cover::System` transitions. Never demotes during active drawing on OS memory warnings.
    #[doc(hidden)] pub fn on_macos_drawable_rest(&mut self, all: bool) {
        self.on_macos_drawable_rest_from(all, self.rest);
    }
    pub(crate) fn on_macos_drawable_rest_from(&mut self, all: bool, prev: crate::window::Rest) {
        use crate::window::surface::hidden_drawable::should_shrink_macos_drawable_on_give_back as can_shrink;
        use crate::window::surface::launch_drawables::DrawableCountPolicy;
        if can_demote_on_rest(self.rest, false) {
            let wants_demote = self.win.as_ref().is_some_and(|l| l.native.launch_drawables.wants_idle_demote());
            let can_demote = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost() && crate::gpu::native(&gpu.queue));
            let gpu_drained = wants_demote && can_demote && self.retire.deadline().is_none()
                && self.gpu.as_ref().is_some_and(|(gpu, _)| {
                    matches!(
                        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll),
                        Ok(rune_gpu::PollStatus::QueueEmpty | rune_gpu::PollStatus::WaitSucceeded)
                    )
                });
            let (demote_to, pending) = {
                let Some(l) = self.win.as_mut() else { return };
                let next = l.native.launch_drawables.idle_rest(gpu_drained, can_demote);
                (next, l.native.launch_drawables == DrawableCountPolicy::Demoting)
            };
            self.finish_macos_demote(demote_to, pending, can_demote);
        }
        if all && can_shrink(self.life, self.is_minimized_now(), prev) {
            self.shrink_macos_unseen_drawable();
        }
    }

    /// Completes deferred hidden-drawable purge and `Three -> Two` demotion after `Retire::poll_due`.
    #[doc(hidden)] pub fn on_macos_drawable_retire_due(&mut self) {
        use crate::window::surface::launch_drawables::{DrawableCountEffect, DrawableCountEvent};
        if !can_demote_on_rest(self.rest, false) { return; }
        let can_demote = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost() && crate::gpu::native(&gpu.queue));
        let demote_to = self.win.as_mut().and_then(|l| {
            l.native.launch_drawables.step(DrawableCountEvent::GpuDrained { can_demote })
                .into_iter().next().map(|DrawableCountEffect::SetLatency(n)| n)
        });
        self.finish_macos_demote(demote_to, false, can_demote);
    }

    /// Releases `CAMetalLayer` drawables when a shown macOS window is minimized or fully occluded.
    #[doc(hidden)] pub fn shrink_macos_unseen_drawable(&mut self) {
        self.revoke_metal_pose_lease();
        if !self.life.shown() { return; }
        let (launcher, covered) = (self.launcher(), self.life.covered());
        let Some(l) = self.win.as_mut() else { return };
        l.native.system_cover_shrink_at = None;
        let unseen = covered || l.minimized() || l.is_minimized_native() || (!l.native.prime.presumes() && l.natively_occluded());
        if !crate::window::surface::HiddenDrawable::should_shrink_unseen_window(
            launcher, l.surface_ok, (l.config.width, l.config.height), unseen,
        ) {
            return;
        }
        if l.shrink_hidden_drawable_internal(crate::window::surface::HiddenDrawableEvent::Unseen) {
            self.arm_macos_hidden_drawable_retire(crate::time::now());
        }
    }
}
