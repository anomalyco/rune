//! macOS: opening and drawing windows on the CPU renderer (`CpuPainter`) when no Metal device is
//! available (such as macOS virtual machines without GPU passthrough) or when `CpuFirst::Only` /
//! `RUNE_CPU_FIRST=only` is set.
//!
//! Unlike Windows and Linux CPU-first startup, macOS stays on the CPU renderer without GPU
//! handover: Macs with a Metal device keep their existing GPU path under `CpuFirst::Auto`, and
//! Macs without Metal have no GPU to hand over to. Frames present BGRA8 `CGImage` snapshots onto a
//! dedicated `CALayer` sublayer (`platform::cpu_frames::macos`) and pace animations by timer
//! backoff, matching X11.

use crate::gpu::fallback::Policy;
use crate::window::CpuFirst;

/// Whether the macOS launch path should skip spawning `prewarm_gpu()` because the window will open
/// on the CPU renderer.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn should_skip_prewarm(mode: CpuFirst, policy: Policy, has_metal_device: bool) -> bool {
    mode.macos_opens_on_cpu(policy, false, has_metal_device)
}

/// Lazy variant of [`should_skip_prewarm`] that skips probing Metal under `CpuFirst::Only`,
/// `CpuFirst::Off`, and `Policy::Pinned`.
#[doc(hidden)] pub fn should_skip_prewarm_lazy(
    mode: CpuFirst,
    policy: Policy,
    has_metal_device: impl FnOnce() -> bool,
) -> bool {
    mode.macos_opens_on_cpu_lazy(policy, false, has_metal_device)
}

/// Whether a resolved macOS `CpuFirst` mode defers Intel GPUs on `macOS >= 13` to `CpuPainter`
/// (`macOS < 13` stays unchanged).
///
/// Only `CpuFirst::Auto` applies the fallback: `CpuFirst::Gpu` (`RUNE_CPU_FIRST=gpu` /
/// `prefer-gpu`) and `CpuFirst::Off` (`RUNE_CPU_FIRST=off` / `0`) stay on Metal, while
/// `CpuFirst::Only` opens on `CpuPainter` unconditionally without probing Metal.
#[doc(hidden)] pub const fn defers_intel_macos(mode: CpuFirst) -> bool {
    matches!(mode, CpuFirst::Auto)
}

/// Runs `f` with the resolved `macOS >= 13` Intel GPU deferral policy for `mode` active during
/// native Metal adapter selection on the current thread (only `CpuFirst::Auto` defers Intel).
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn with_intel_deferral<R>(mode: CpuFirst, f: impl FnOnce() -> R) -> R {
    let defer = defers_intel_macos(mode);
    #[cfg(feature = "metal-backend")]
    {
        crate::gpu::metal::with_defer_intel_macos(defer, f)
    }
    #[cfg(not(feature = "metal-backend"))]
    {
        let _ = defer;
        f()
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::window::cpu_first::monitor_frame_interval as frame_interval;

/// How a macOS CPU window schedules its follow-up frame when settling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MacCpuPacing {
    /// Window is hidden or idle: schedule nothing.
    Idle,
    /// Window is visible and still moving (or capturing trace frames): pace by display refresh.
    Backoff,
}

/// Pure follow-up pacing rule for macOS CPU frames.
#[doc(hidden)] pub const fn next_cpu_pacing(hidden: bool, idle: bool, trace_frames: bool) -> MacCpuPacing {
    if hidden || (idle && !trace_frames) { MacCpuPacing::Idle } else { MacCpuPacing::Backoff }
}

#[cfg(target_os = "macos")]
mod live {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use winit::event_loop::ActiveEventLoop;
    use winit::window::Window;

    use super::{MacCpuPacing, next_cpu_pacing, should_skip_prewarm_lazy};
    use crate::frame::host_step::{Gate, RenderPrep, StepInfo};
    use crate::platform::cpu_frames::{Frames, Put};
    use crate::render::cpu_boot::CpuPainter;
    use crate::time::Instant;
    use crate::window::chrome::mac;
    use crate::window::cpu_first::frame_host::{
        CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuWinInit, PreparedFrame,
        backoff_to_refresh, initial_cpu_render_tier, install_cpu_win, log_needs_gpu,
        mark_first_paint, paint_cpu_frames, run_cpu_frame,
    };
    use crate::window::host::Host;
    use crate::window::surface::{
        BackoffEvent, HiddenDrawable, LaunchDrawables, Missed, Native, TIMER_FRAME, Win,
        drawable_size, max_surface_dim, native,
    };
    use crate::window::{CpuFirst, DriverBridge, WakeEvent};

    /// The CPU renderer's side of a macOS window.
    #[doc(hidden)] pub struct Cpu {
        #[doc(hidden)] pub frames: Frames,
        painter: CpuPainter,
    }

    /// Whether a macOS window draws on Metal or on `CpuPainter`.
    #[derive(Default)]
    #[doc(hidden)] pub enum SurfaceMode {
        #[default]
        Gpu,
        Cpu(Cpu),
    }

    impl SurfaceMode {
        /// Whether the CPU renderer draws this window's frames.
        #[doc(hidden)] pub fn cpu_draws(&self) -> bool { matches!(self, SurfaceMode::Cpu(_)) }

        /// Mutable access to the CPU renderer state when active.
        #[doc(hidden)] pub fn cpu(&mut self) -> Option<&mut Cpu> {
            match self {
                SurfaceMode::Cpu(cpu) => Some(cpu),
                SurfaceMode::Gpu => None,
            }
        }

        /// Mutable access to the active CPU painter for rest/trim reclamation.
        #[doc(hidden)] pub fn cpu_painter_mut(&mut self) -> Option<&mut CpuPainter> {
            self.cpu().map(|cpu| &mut cpu.painter)
        }
    }

    /// Launch flags forwarded from `Host::try_create` into `Host::open_on_cpu`.
    #[derive(Clone, Copy)]
    #[doc(hidden)] pub struct OpenStage {
        #[doc(hidden)] pub built: bool,
        #[doc(hidden)] pub visible: bool,
        #[doc(hidden)] pub launcher: bool,
        #[doc(hidden)] pub focus: bool,
        #[doc(hidden)] pub a11y_start: native::A11yStart,
    }

    /// Owned resources returned to `Host::try_create` if `Frames::new_macos` cannot attach a layer.
    #[doc(hidden)] pub type CpuOpenRejected = (
        Arc<Window>,
        Option<crate::a11y_host::Adapter>,
        Option<crate::platform::macos::Panel>,
    );

    /// Whether `host` should open its macOS window on `CpuPainter` instead of Metal.
    #[doc(hidden)] pub fn opens_on_cpu(host: &Host) -> bool {
        let mode = host.effective_cpu_first();
        mode.macos_opens_on_cpu_lazy(
            crate::gpu::pick::env_policy(),
            host.gpu.is_some() || host.initial_gpu.is_some(),
            || crate::platform::macos::has_metal_device_for(mode),
        )
    }

    /// Whether `run_configured` should skip `prewarm_gpu()` on macOS for this launch's `CpuFirst`.
    #[doc(hidden)] pub fn skip_prewarm(mode: CpuFirst) -> bool {
        cfg!(feature = "cpu-boot") && {
            let resolved = mode.effective();
            should_skip_prewarm_lazy(
                resolved,
                crate::gpu::pick::env_policy(),
                || crate::platform::macos::has_metal_device_for(resolved),
            )
        }
    }

    impl Host {
        /// Completes `try_create` on macOS using `CpuPainter` and a `CALayer` `CGImage` sublayer
        /// with no Metal device or GPU handover.
        #[allow(clippy::result_large_err)]
        #[doc(hidden)] pub fn open_on_cpu(
            &mut self,
            event_loop: &ActiveEventLoop,
            window: Arc<Window>,
            a11y: Option<crate::a11y_host::Adapter>,
            panel: Option<crate::platform::macos::Panel>,
            stage: OpenStage,
        ) -> Result<(), CpuOpenRejected> {
            let OpenStage { built, visible, launcher, focus, a11y_start } = stage;
            let phys = window.inner_size();
            let size = drawable_size(None, (phys.width, phys.height), max_surface_dim(None));
            let scale = window.scale_factor() as f32;
            let Some(frames) = Frames::new_macos(
                &window,
                self.options.transparent,
                f64::from(scale),
                self.macos_window.color_space,
                self.resize_anchor,
            ) else {
                return Err((window, a11y, panel));
            };
            let has_alpha = frames.has_alpha();
            crate::platform::macos::window_shape::apply_corners(
                &window, &self.macos_window, self.options.transparent, self.options.borderless,
            );
            crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
            let cpu = Cpu { frames, painter: CpuPainter::new(crate::window::cpu_first::painter_threads()) };
            crate::marks::mark("cpu.side");
            if self.options.transparent { self.app.rt_mut().transparent = has_alpha; }
            let fn_key = self.app.rt().modifier_keys().then(|| crate::input::fn_key::FnKey::new(&window)).flatten();
            let media_keys = self.app.rt().media_keys().then(|| {
                let handle = self.native_handle.clone();
                crate::input::media_keys::MediaKeys::new(&window, Arc::new(move || handle.send(WakeEvent::App)))
            }).flatten();
            let full_screen = mac::FullScreenWatch::new(&window);
            let prime = if visible && panel.is_none() { native::Prime::launching() } else { native::Prime::Steady };
            let materials = crate::window::shell_hooks::MacosMaterials::new();
            let native_views = {
                let nv = crate::window::shell_hooks::MacosNativeViews::new(materials.present_flag());
                let handle = self.native_handle.clone();
                nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
                nv
            };
            let dot_cycles = crate::platform::macos::dot_cycle::DotCycleLayers::new(materials.present_flag());
            let carets = crate::platform::macos::caret::CaretLayers::new(materials.present_flag());
            let slot_wake = {
                let handle = self.native_handle.clone();
                crate::window::surface::MetalSlotWake::new(Arc::new(move |ticket| {
                    handle.send(move |slot| WakeEvent::FrameSlot(slot, ticket));
                }))
            };
            let miniaturize_observer = self
                .native_handle
                .attach_macos_minimized(&window, panel.is_some());
            let native = Native {
                // CPU windows pace animations with timer backoff rather than CVDisplayLink.
                pacing: None,
                momentum_pace: Default::default(),
                present: None,
                present_log: None,
                shadow: None,
                aspect_ratio: crate::platform::macos::AspectRatio::new(&window, self.aspect_ratio),
                attention: Default::default(),
                background_color: Default::default(),
                panel,
                transient_parent: self.native_handle.transient_parent_weak(),
                materials,
                native_views,
                dot_cycles,
                carets,
                help: Default::default(),
                cursor_sync: Default::default(),
                same_app_blur: crate::platform::macos::app_active::SameAppBlur::new(self.wake.clone()),
                full_screen,
                edr_observer: None,
                fn_key,
                media_keys,
                prime,
                launch_display: crate::window::surface::LaunchDisplay::Settled,
                launch_drawables: LaunchDrawables::Steady,
                demote_expose: crate::window::surface::launch_drawables::DemoteExpose::Idle,
                hidden_drawable: HiddenDrawable::Full,
                hidden_drawable_drain: Default::default(),
                system_cover_shrink_at: None,
                copy_src: crate::window::MetalCopySrc::FramebufferOnly,
                metal_alpha: crate::window::MetalAlpha::Opaque,
                slot_wake,
                mode: SurfaceMode::Cpu(cpu),
                a11y_start,
                _spot: crate::platform::macos::traffic_lights::Spot::new(&window),
                _drop: None,
                _miniaturize: miniaturize_observer,
            };
            let init = CpuWinInit {
                size, scale, usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
                has_alpha, visible, settle_reveal: (self.shown || launcher) && !built, launcher,
                render_tier: initial_cpu_render_tier(self.effective_cpu_first(), false, false),
            };
            install_cpu_win(self, window, a11y, native, init);
            self.sync_window_backdrop(false);
            self.sync_macos_window_background();
            self.sync_keep_awake(); self.sync_shortcuts_inhibit_visibility();
            self.sync_window_opacity_on_create();
            self.apply_placement(event_loop);
            if visible { self.sync_macos_panel_input(); }
            if visible && let Some(w) = &mut self.win && w.native.panel.is_some() { w.show(focus); }
            if !self.announce_created(false) {
                self.finish_macos_post_frame_setup();
                return Ok(());
            }
            self.first_frame_after_create(event_loop, visible, launcher);
            Ok(())
        }

        /// Draws a macOS frame on `CpuPainter` and presents it via `CALayer.contents`.
        #[doc(hidden)] pub fn draw_cpu(&mut self, resizing: bool) {
            run_cpu_frame(self, resizing, MacCpuFrame { interval: None });
        }
    }

    struct MacCpuFrame {
        interval: Option<crate::frame::work_interval::WorkIntervalGuard>,
    }

    impl CpuFrameBackend for MacCpuFrame {
        const STEP_WHEN_HIDDEN: bool = true;
        const RECORD_AFTER_PRESENTED: bool = false;
        const METER_WHEN_HIDDEN: bool = false;
        const REPORT_HIDDEN: bool = true;

        fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate {
            if host.poll_gpu_loss() { return Gate::Skip; }
            let launcher = host.launcher();
            let rt_scale_bits = host.app.rt().env.scale.to_bits();
            let Some(l) = host.win.as_ref() else { return Gate::Skip };
            if !l.native.mode.cpu_draws() { return Gate::Skip; }
            let hidden = launcher && !host.life.shown();
            let covered = (!launcher && !host.life.uncovered()) || l.minimized();
            if covered { return state.skip_covered(host); }
            let now = crate::time::now();
            if !state.resizing && l.backing_off(now) { return Gate::Skip; }
            let Some(l) = host.win.as_mut() else { return Gate::Skip };
            l.timer_frame.drawn();
            let mut presumed_shown = false;
            if !hidden {
                if !l.natively_occluded() {
                    l.native.prime.stop();
                } else if !l.native.prime.presumes_at(now) {
                    host.meter.skipped();
                    state.frame_scope.end();
                    host.missed_frame(Missed::Occluded, false);
                    return Gate::Skip;
                } else {
                    presumed_shown = true;
                    if !crate::platform::macos::launching() {
                        l.native.prime.spend();
                    }
                }
            }
            let size = (l.config.width, l.config.height);
            let scale = l.window.scale_factor();
            let backing_mismatch = match &l.native.mode {
                SurfaceMode::Cpu(cpu) => {
                    cpu.frames.painted_size() != Some(size)
                        || !cpu.painter.has_retained_size(size)
                        || !scale.is_finite()
                        || (cpu.frames.scale() - scale).abs() > f64::EPSILON
                        || (scale as f32).to_bits() != rt_scale_bits
                }
                SurfaceMode::Gpu => true,
            };
            let meter_paced = l.paced_for_stats() || state.resizing;
            let gate = state.finish_gate(host, hidden, false, meter_paced, presumed_shown || backing_mismatch);
            if !hidden && !matches!(gate, Gate::Skip) {
                let period = crate::frame::work_interval::period_from_hz(
                    host.win.as_ref().and_then(|l| l.cached_display_hz()),
                );
                self.interval = crate::frame::work_interval::begin(
                    crate::frame::work_interval::frame_budget(period, None, now),
                );
            }
            gate
        }

        fn advance_runtime(&mut self, host: &mut Host, state: &CpuFrameState, now: Instant) -> (bool, f64) {
            let native_materials = host.win.as_ref().is_some_and(|l| l.native.materials.native());
            host.app.rt_mut().paint.set_native_materials(native_materials);
            host.app.clock_advance(&mut host.clock, now, state.hidden)
        }

        fn before_sync_platform(
            &mut self,
            host: &mut Host,
            state: &mut CpuFrameState,
            info: &mut StepInfo,
        ) {
            let (transparent, found) = {
                let rt = host.app.rt();
                (rt.transparent, !rt.system_materials().is_empty())
            };
            let (rebuild, now_native) = if let Some(l) = host.win.as_mut()
                && let SurfaceMode::Cpu(cpu) = &l.native.mode
            {
                let layer = cpu.frames.macos_layer();
                let rebuild = l.native.materials.update_cpu(transparent, found, &l.window, layer);
                (rebuild, l.native.materials.native())
            } else {
                (false, false)
            };
            if host.app.rt().paint.native_materials() != now_native {
                host.app.rt_mut().paint.set_native_materials(now_native);
            }
            if rebuild {
                state.ran_loop_step = false;
                let more = host.app.frame(0.0);
                info.runtime_animating |= more;
                info.animating |= more;
            }
        }

        fn after_sync_platform(&mut self, host: &mut Host, _info: &StepInfo) {
            host.sync_macos_window_background();
        }

        fn prepare_render(&mut self, host: &mut Host, state: &mut CpuFrameState) -> RenderPrep<PreparedFrame> {
            let Some(l) = host.win.as_mut() else { return RenderPrep::Abort };
            let size = (l.config.width, l.config.height);
            let scale = l.window.scale_factor();
            let first_frame = !l.first_frame.ready();
            let Some(cpu) = l.native.mode.cpu() else { return RenderPrep::Abort };
            cpu.frames.set_scale(scale);
            let want_alpha = host.options.transparent
                || crate::window::surface::draws_need_under_alpha(host.app.rt().native_views());
            let Frames::MacOs(ref mut mac_frames) = cpu.frames;
            if mac_frames.set_alpha(want_alpha) {
                state.owed = true;
            }
            let Cpu { frames, painter } = cpu;
            let opts = CpuPaintOpts { size, dt: state.dt, update_ms: state.update_ms, sync_resident_caches: true, report_degraded_blocker: true };
            match paint_cpu_frames(
                frames, painter, &mut *host.app, &host.frame_capture, opts, CpuFirst::macos_degraded_paint, |_, _, _| {},
            ) {
                Ok((plan, kept, degraded)) => {
                    if degraded.is_some() {
                        crate::marks::mark_once(&DEGRADED_PAINT, "cpu_first.degraded_paint");
                        mark_first_paint();
                    }
                    if !kept { state.owed = true; }
                    RenderPrep::Ready(Some(plan))
                }
                Err(None) => {
                    l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                    RenderPrep::Abort
                }
                Err(Some((why, cause_idx))) => {
                    if !NEEDS_GPU.swap(true, Ordering::Relaxed) {
                        log_needs_gpu(host.app.rt(), why, cause_idx, first_frame, false);
                    }
                    l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                    RenderPrep::Abort
                }
            }
        }

        #[allow(unsafe_code)]
        fn render(&mut self, host: &mut Host, state: &mut CpuFrameState, prepared: &mut PreparedFrame) -> bool {
            let Some(plan) = prepared.as_ref() else { return false };
            let rt = host.app.rt();
            let (mat_draws, mat_scale) = crate::window::shell_hooks::system_material_present_draws(rt);
            let (nv_draws, nv_scale) = crate::window::shell_hooks::native_view_present_draws(rt);
            let Some(l) = host.win.as_mut() else { return false };
            let size = (l.config.width, l.config.height);
            let win_ref = &l.window;
            let native = &mut l.native;
            let Some(cpu) = native.mode.cpu() else { return false };
            let upload = plan.upload_plan(size, cpu.frames.stride());
            let put = Put::from_plan(upload, state.owed);
            let _present = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
            let _present_wd = crate::watchdog::enter_present();
            let sent = native.native_views.present_cpu(win_ref, nv_draws, nv_scale, || {
                native.materials.present(mat_draws, mat_scale, || cpu.frames.present(put))
            });
            state.presented = sent;
            if sent
                && state.owed
                && host.options.transparent
                && let Some(ns) = crate::platform::macos::ns_window(&l.window)
            {
                // SAFETY: `ns` is a live `NSWindow` on the main thread; `hasShadow` returns `BOOL`.
                let has_shadow: rune_objc::BOOL = unsafe { rune_objc::msg_send![&*ns, hasShadow] };
                if rune_objc::from_objc_bool(has_shadow) {
                    ns.invalidate_shadow();
                }
            }
            false
        }

        fn on_presented_win(&mut self, win: &mut Win, state: &CpuFrameState) {
            if state.hidden { win.hidden_pace.rendered(crate::time::now()); }
        }

        fn painter_of(win: &mut Win) -> Option<&mut CpuPainter> {
            win.native.mode.cpu_painter_mut()
        }

        fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool) {
            (info.animating || host.window_motion_moving(), !state.hidden && !host.has_trace_frames())
        }

        fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, _now: Instant) {
            let trace_frames = host.has_trace_frames();
            let Some(l) = host.win.as_mut() else { return };
            let pacing = next_cpu_pacing(state.hidden, host.idle, trace_frames);
            if pacing == MacCpuPacing::Backoff { backoff_to_refresh(l); }
            host.meter.set_pacing(l.pacing_state(pacing == MacCpuPacing::Backoff));
        }
    }

    static DEGRADED_PAINT: AtomicBool = AtomicBool::new(false);
    static NEEDS_GPU: AtomicBool = AtomicBool::new(false);
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use live::{OpenStage, SurfaceMode, opens_on_cpu, skip_prewarm};
