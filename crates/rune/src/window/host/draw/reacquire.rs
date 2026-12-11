//! Post-step material/reblend reacquisition, missed-frame accounting, and GPU render/submit steps
//! for [`WindowFrame`].

use std::cell::RefCell;
use std::time::Duration;

use rustc_hash::FxHashMap;
use winit::window::WindowId;

use super::*;

/// How long a sampled monitor refresh rate stays valid before re-querying the OS.
pub(super) const DISPLAY_HZ_TTL: Duration = crate::window::surface::poll_pace::REFRESH_TTL;

/// Eviction window for closed-window entries in the thread-local display-rate cache.
const DISPLAY_HZ_EVICT: Duration = Duration::from_secs(60);

/// Explicit state machine for caching one window's monitor refresh rate across frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum DisplayHzEntry {
    #[default]
    Empty,
    Sampled {
        hz: Option<f64>,
        scale_bits: u64,
        monitor_id: Option<u64>,
        sampled_at: Instant,
    },
}

/// Outcome returned by [`DisplayHzEntry::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DisplayHzOutcome {
    /// Cached refresh rate is fresh; return without querying the OS.
    Hit(Option<f64>),
    /// Cache is empty, expired, or invalidated; query the OS and feed [`DisplayHzEvent::Sampled`].
    Sample,
}

/// Events driving [`DisplayHzEntry`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DisplayHzEvent {
    /// Looks up the cached rate for `(now, scale_bits)`. When `monitor_check` is `Some(id)`
    /// (for example after a Win32 move/resize/scale event), a mismatched monitor handle
    /// invalidates immediately even within [`DISPLAY_HZ_TTL`].
    Query {
        now: Instant,
        scale_bits: u64,
        monitor_check: Option<Option<u64>>,
    },
    /// Stores an OS-sampled refresh rate (including `None`, cached for [`DISPLAY_HZ_TTL`]).
    Sampled {
        hz: Option<f64>,
        scale_bits: u64,
        monitor_id: Option<u64>,
        now: Instant,
    },
    /// Explicit invalidation on monitor or display change.
    #[cfg_attr(not(test), allow(dead_code))]
    Invalidate,
}

impl DisplayHzEntry {
    pub(super) fn step(&mut self, event: DisplayHzEvent) -> DisplayHzOutcome {
        match event {
            DisplayHzEvent::Query {
                now,
                scale_bits,
                monitor_check,
            } => match *self {
                Self::Sampled {
                    hz,
                    scale_bits: cached_scale,
                    monitor_id,
                    sampled_at,
                } if cached_scale == scale_bits
                    && now.saturating_duration_since(sampled_at) < DISPLAY_HZ_TTL
                    && monitor_check.is_none_or(|id| monitor_id == id) =>
                {
                    DisplayHzOutcome::Hit(hz)
                }
                _ => {
                    *self = Self::Empty;
                    DisplayHzOutcome::Sample
                }
            },
            DisplayHzEvent::Sampled {
                hz,
                scale_bits,
                monitor_id,
                now,
            } => {
                *self = Self::Sampled {
                    hz,
                    scale_bits,
                    monitor_id,
                    sampled_at: now,
                };
                DisplayHzOutcome::Hit(hz)
            }
            DisplayHzEvent::Invalidate => {
                *self = Self::Empty;
                DisplayHzOutcome::Sample
            }
        }
    }

    pub(super) fn is_recent(self, now: Instant, max_age: Duration) -> bool {
        match self {
            Self::Empty => false,
            Self::Sampled { sampled_at, .. } => now.saturating_duration_since(sampled_at) < max_age,
        }
    }
}

thread_local! {
    static DISPLAY_HZ_CACHE: RefCell<FxHashMap<WindowId, DisplayHzEntry>> =
        RefCell::new(FxHashMap::default());
}

#[cfg(target_os = "windows")]
fn platform_monitor_id(monitor: Option<&winit::monitor::MonitorHandle>) -> Option<u64> {
    use winit::platform::windows::MonitorHandleExtWindows;
    monitor.map(|m| m.hmonitor() as u64)
}

#[cfg(not(target_os = "windows"))]
fn platform_monitor_id(_monitor: Option<&winit::monitor::MonitorHandle>) -> Option<u64> {
    None
}

/// Invalidates a window's cached display refresh rate on Windows when a move/resize/scale/focus
/// event (`Look::Due`) moved the window onto a different `HMONITOR`, while keeping the cache
/// warm on same-monitor focus/resize without invoking `EnumDisplaySettingsExW`.
#[cfg(target_os = "windows")]
pub(super) fn check_win32_display_hz_monitor(w: &Win) {
    if !matches!(w.native.look, crate::window::win32::look::Look::Due) {
        return;
    }
    let monitor_id = platform_monitor_id(w.window.current_monitor().as_ref());
    let now = crate::time::now();
    let scale_bits = w.window.scale_factor().to_bits();
    DISPLAY_HZ_CACHE.with_borrow_mut(|cache| {
        if let Some(entry) = cache.get_mut(&w.window.id()) {
            let _ = entry.step(DisplayHzEvent::Query {
                now,
                scale_bits,
                monitor_check: Some(monitor_id),
            });
        }
    });
}

/// Returns `l`'s monitor refresh rate in Hz using a `1 s` (`DISPLAY_HZ_TTL`) per-window cache
/// invalidated on scale or monitor changes, avoiding per-frame `EnumDisplaySettingsExW` syscalls.
pub(super) fn cached_display_hz(l: &Win) -> Option<f64> {
    let id = l.window.id();
    let now = crate::time::now();
    let scale_bits = l.window.scale_factor().to_bits();
    let hit = DISPLAY_HZ_CACHE.with_borrow_mut(|cache| {
        cache.get_mut(&id).and_then(|entry| {
            match entry.step(DisplayHzEvent::Query {
                now,
                scale_bits,
                monitor_check: None,
            }) {
                DisplayHzOutcome::Hit(hz) => Some(hz),
                DisplayHzOutcome::Sample => None,
            }
        })
    });
    if let Some(hz) = hit {
        return hz;
    }
    let monitor = l.window.current_monitor();
    let hz = monitor
        .as_ref()
        .and_then(|m| m.refresh_rate_millihertz())
        .map(|mhz| mhz as f64 / 1000.0);
    let monitor_id = platform_monitor_id(monitor.as_ref());
    DISPLAY_HZ_CACHE.with_borrow_mut(|cache| {
        if cache.len() >= 32 {
            cache.retain(|_, entry| entry.is_recent(now, DISPLAY_HZ_EVICT));
        }
        cache.entry(id).or_default().step(DisplayHzEvent::Sampled {
            hz,
            scale_bits,
            monitor_id,
            now,
        });
    });
    hz
}

impl WindowFrame<'_> {
    pub(super) fn post_step_check_inner(&mut self, info: &mut StepInfo) -> PostStepCheck {
        self.latch_post_acquire_live_if_needed(info);
        // frame-profile, `RUNE_MISS_LOOP_FRAMES=<n>`: every nth loop-only frame ends here as if its
        // drawable never came, after the step: what the next frame redraws (with
        // `RUNE_LOOP_CHECK=2`, whether its picture is right).
        #[cfg(feature = "frame-profile")]
        if !self.state.profile.forced_miss_checked {
            self.state.profile.forced_miss_checked = true;
            if self.state.looped.is_some() && crate::window::surface::loop_frame::forced_miss() {
                return PostStepCheck::Missed(Missed::Timeout);
            }
        }
        #[cfg(target_os = "macos")]
        if !self.state.materials_checked {
            self.state.materials_checked = true;
            self.ensure_dot_cycles_for_capture(info);
            let rt = self.host.app.rt();
            let (draws, scale) = crate::system_material::present_draws(rt);
            let (nv_draws, _) = crate::native_view::present_draws(rt);
            let dc_draws = rt.paint.host_dot_cycles();
            let transparent = rt.transparent;
            if let Some(l) = self.host.win.as_mut()
                && l.surface.as_ref().is_some_and(|surface| {
                    l.native
                        .materials
                        .update_draws(transparent, draws, scale, &l.window, surface)
                        | l.native
                            .native_views
                            .update_draws(nv_draws, scale, &l.window, surface)
                        | l.native
                            .dot_cycles
                            .update_draws(dc_draws, scale, &l.window, surface)
                })
            {
                return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
            }
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if !self.state.materials_checked {
            self.state.materials_checked = true;
            let device_type = self
                .host
                .gpu
                .as_ref()
                .map(|(gpu, _)| gpu.adapter.get_info().device_type);
            let transparent = self.host.options.transparent;
            let window_backdrop = self.host.app.rt().window_backdrop();
            let found = !self.host.app.rt().paint.windows_material_draws().is_empty();
            let has_native_views = !self.host.app.rt().native_views().is_empty();
            let high_contrast = self.host.app.rt().system_contrast().is_some();
            if let Some(l) = self.host.win.as_mut()
                && (found || l.native.materials.native())
            {
                let mut effects = crate::system_material::windows::current_policy();
                effects.high_contrast |= high_contrast;
                let hwnd = crate::platform::win32::hwnd(&l.window).map(|h| h as isize);
                let inputs = crate::system_material::windows::MaterialInputs {
                    transparent,
                    build: crate::platform::win32::dark_mode::windows_build(),
                    swapchain: crate::render::Gpu::dx12_swapchain_kind(),
                    alpha_mode: l.surface.is_some().then_some(l.config.alpha_mode),
                    cpu_painter: l.native.mode.cpu_draws(),
                    renderer_kind: self.host.app.rt().renderer_kind(),
                    device_type,
                    window_backdrop,
                    mode: l.native.materials.mode(),
                    has_handover: l.native.mode.handover().is_some(),
                    composition_topmost: self.host.windows_window.composition_topmost,
                    has_native_views,
                    effects,
                };
                let native = &mut l.native;
                if native
                    .materials
                    .update(hwnd, inputs, found, native.mode.handover_mut())
                {
                    return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
                }
            }
        }
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        if self.host.prepare_wayland_material_blur() {
            self.state.ran_loop_step = false;
            self.state.looped = None;
            let more = self.host.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
        }
        if self.needs_reblend() {
            return PostStepCheck::Reacquire(ReacquireReason::Reblend);
        }
        #[cfg(target_os = "macos")]
        if self.needs_copy_src_upgrade() {
            return PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage);
        }
        PostStepCheck::Keep
    }

    pub(super) fn prepare_reacquire_inner(
        &mut self,
        reason: ReacquireReason,
        info: &mut StepInfo,
    ) -> bool {
        match reason {
            #[cfg(any(
                test,
                target_os = "macos",
                all(target_os = "windows", feature = "windows-system-material")
            ))]
            ReacquireReason::NativeMaterials => {
                // Rebuild with the updated native-materials state before acquiring the replacement drawable.
                #[cfg(target_os = "macos")]
                {
                    let native = self
                        .host
                        .win
                        .as_ref()
                        .is_some_and(|l| l.native.materials.native());
                    if self.host.app.rt().paint.native_materials() == native {
                        return true;
                    }
                    self.host.app.rt_mut().paint.set_native_materials(native);
                }
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                {
                    let native = self
                        .host
                        .win
                        .as_ref()
                        .is_some_and(|l| l.native.materials.native());
                    self.host
                        .app
                        .rt_mut()
                        .paint
                        .set_windows_acrylic_materials(native);
                }
                #[cfg(not(any(
                    target_os = "macos",
                    all(target_os = "windows", feature = "windows-system-material")
                )))]
                self.host.app.rt_mut().paint.set_native_materials(true);
                self.state.ran_loop_step = false;
                self.state.looped = None;
                let more = self.host.app.frame(0.0);
                info.runtime_animating |= more;
                info.animating |= more;
                true
            }
            ReacquireReason::Reblend => {
                let _ = info;
                self.reblend_surface()
            }
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(target_os = "macos")]
            ReacquireReason::SurfaceUsage => self.upgrade_copy_src(),
            #[cfg(all(
                any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"),
                not(target_os = "macos")
            ))]
            ReacquireReason::SurfaceUsage => true,
        }
    }

    pub(super) fn on_drawable_dropped_inner(&mut self) {
        self.host.note_frame_texture_released();
    }

    pub(super) fn on_missed_inner(&mut self, missed: Missed, stepped: bool) {
        if let Some(fid) = self.state.encoded_present_frame_id.take() {
            let was_pose = self.state.pose_plan.take().is_some();
            self.host.retire_failed_retained_frame(
                fid,
                was_pose,
                crate::present::PoseRejectReason::SubmitFailed,
            );
        }
        self.state.frame_scope.end();
        if missed == Missed::Unconfigured {
            self.host.missed_frame(Missed::Unconfigured, stepped);
            return;
        }
        if self.state.hidden {
            if let Some(l) = self.host.win.as_mut() {
                l.first_frame.missed();
                l.backoff_step(BackoffEvent::HiddenMissed {
                    preparing: l.first_frame.deadline().is_some(),
                    now: crate::time::now(),
                });
            }
            crate::haptics::flush_live(self.host.app.rt_mut(), false);
            self.host
                .frame_reports
                .skipped(crate::frame::encoded::skip_from_missed(missed));
            return;
        }
        #[cfg(target_os = "macos")]
        if missed == Missed::Timeout {
            match self.state.timeout_cause.take() {
                Some(TimeoutCause::SlotBusy) => {
                    #[cfg(feature = "frame-profile")]
                    crate::frame::live_log::slot_busy();
                    self.host.handle_macos_slot_pressure(
                        self.state.target,
                        self.state.urgent_admitted,
                        stepped,
                    );
                    return;
                }
                Some(TimeoutCause::NextDrawableNil) => {
                    #[cfg(feature = "frame-profile")]
                    crate::frame::live_log::next_drawable_nil();
                    if let Some(l) = self.host.win.as_mut() {
                        l.native
                            .slot_wake
                            .note_slot_busy(self.state.target, self.state.urgent_admitted);
                    }
                    self.host.missed_frame_with_log(missed, stepped, false);
                    return;
                }
                Some(TimeoutCause::Other) | None => {}
            }
        }
        self.host.missed_frame(missed, stepped);
    }

    pub(super) fn sync_after_step_inner(&mut self, info: &mut StepInfo) {
        #[cfg(target_os = "macos")]
        self.state.shown.take();
        let now = self.state.now.unwrap_or_else(crate::time::now);
        let menu_scheme = self.host.effective_menu_scheme();
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        if !self.state.hidden
            && (self.host.app.rt().has_pending_after_presented()
                || self.host.app.rt().wants_present_feedback())
            && l.native.present.is_some()
            && let Some(log) = l.native.present_log.as_ref()
        {
            log.set_after_presented_active(true);
        }
        l.backoff_step(BackoffEvent::Presented);
        if self.state.hidden {
            l.hidden_pace.rendered(now);
        }
        let (update_ms, report_started) =
            quiet_adjusted_timing(now, crate::time::now(), self.state.quiet_step);
        info.update_ms = update_ms;
        self.state.report_started = Some(report_started);
        self.state.profile.mark_built();
        // On Windows, defer `sync_ime` until post-present (`WindowFrame::settle`) after the
        // DX12 `SurfaceTexture` is released and `FrameStage::Redraw` has ended so IMM32/TSF
        // ALPC calls never stall rendering or presentation on the first keystroke.
        #[cfg(target_os = "windows")]
        let defer_win32_ime = !self.host.ime_waits;
        #[cfg(not(target_os = "windows"))]
        let defer_win32_ime = false;
        #[cfg(target_os = "windows")]
        {
            self.state.win32_ime_deferred = defer_win32_ime;
        }
        sync_platform_core(
            l,
            self.host.app.rt_mut(),
            &mut self.host.secure_input,
            &mut self.host.ime,
            self.host.ime_waits || defer_win32_ime,
            &self.host.clipboard,
            menu_scheme,
        );
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        self.host.sync_wayland_drop();
        #[cfg(target_os = "macos")]
        {
            self.host.sync_macos_window_background();
            self.record_copy_src_usage();
        }
    }

    pub(super) fn prepare_render_inner(
        &mut self,
        drawable: wgpu::SurfaceTexture,
        info: &mut StepInfo,
    ) -> RenderPrep<PreparedWindowFrame> {
        let prep = prepare_window_render(
            self.host,
            drawable,
            self.state.corners,
            self.state.looped.as_ref(),
            self.state.pose_plan,
            &mut self.state.profile,
            info,
        );
        let mut keep_pose_plan = false;
        if let RenderPrep::Ready(ref p) = prep {
            self.state.encoded_present_frame_id = p.encoded_present_frame_id;
            keep_pose_plan = p.pose_only;
        }
        if !keep_pose_plan {
            self.state.pose_plan = None;
            if self.state.frame_decision == crate::window::surface::FrameDecision::PoseOnly {
                self.state.frame_decision = crate::window::surface::FrameDecision::Full;
            }
        }
        prep
    }

    pub(super) fn render_inner(
        &mut self,
        prepared: &mut PreparedWindowFrame,
        info: &StepInfo,
    ) -> bool {
        let out = render_window_frame(
            self.host,
            prepared,
            self.state.corners,
            &mut self.state.profile,
            info,
        );
        if out.gpu_failed
            && let Some(fid) = prepared.encoded_present_frame_id.take()
        {
            self.state.encoded_present_frame_id = None;
            self.host.retire_failed_retained_frame(
                fid,
                prepared.pose_only,
                crate::present::PoseRejectReason::SurfaceOrDeviceLost,
            );
        }
        out.comp_animating
    }

    pub(super) fn submit_and_present_inner(
        &mut self,
        prepared: PreparedWindowFrame,
        info: &StepInfo,
    ) -> Instant {
        submit_and_present_window(
            self.host,
            prepared,
            self.state.looped.as_ref(),
            &mut self.state.profile,
            &mut self.state.encoded,
            &mut self.state.drawable,
            &mut self.state.present_returned,
            &mut self.state.encoded_present_frame_id,
            #[cfg(target_os = "macos")]
            self.state.transactional,
            info,
        )
    }

    /// Flushes Win32 IME sync deferred out of `sync_after_step_inner` once presentation has
    /// released the DX12 `SurfaceTexture` and exited `FrameStage::Redraw`.
    #[cfg(target_os = "windows")]
    pub(super) fn flush_deferred_win32_ime(&mut self) {
        if !std::mem::take(&mut self.state.win32_ime_deferred) {
            return;
        }
        if let Some(l) = self.host.win.as_ref() {
            crate::input::host_events::sync_ime(
                &l.window,
                self.host.app.rt_mut(),
                &mut self.host.ime,
                l.window.has_focus(),
            );
        }
    }
}
