//! macOS: opening and drawing windows on the CPU renderer (`CpuPainter`) when no Metal device is
//! available (such as macOS virtual machines without GPU passthrough) or when `CpuFirst::Only` /
//! `RUNE_CPU_FIRST=only` is set.
//!
//! Unlike Windows and Linux CPU-first startup, macOS stays on the CPU renderer without GPU
//! handover: Macs with a Metal device keep their existing GPU path under `CpuFirst::Auto`, and
//! Macs without Metal have no GPU to hand over to. Frames present BGRA8 `CGImage` snapshots onto a
//! dedicated `CALayer` sublayer (`platform::cpu_frames::macos`) and pace animations by timer
//! backoff, matching X11.

use std::time::Duration;

use crate::gpu::fallback::Policy;
use crate::window::CpuFirst;

/// Whether the macOS launch path should skip spawning `prewarm_gpu()` because the window will open
/// on the CPU renderer.
pub(in crate::window) const fn should_skip_prewarm(
    mode: CpuFirst,
    policy: Policy,
    has_metal_device: bool,
) -> bool {
    mode.macos_opens_on_cpu(policy, false, has_metal_device)
}

/// Timer backoff interval for animated macOS CPU frames from the monitor's refresh rate in
/// millihertz (defaulting to 60 Hz and clamped to 24..=480 Hz).
pub(in crate::window) fn frame_interval(refresh_mhz: Option<u32>) -> Duration {
    let hz = refresh_mhz.map_or(60.0, |mhz| f64::from(mhz) / 1000.0);
    Duration::from_secs_f64(1.0 / hz.clamp(24.0, 480.0))
}

/// How a macOS CPU window schedules its follow-up frame when settling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MacCpuPacing {
    /// Window is hidden or idle: schedule nothing.
    Idle,
    /// Window is visible and still moving (or capturing trace frames): pace by display refresh.
    Backoff,
}

/// Pure follow-up pacing rule for macOS CPU frames.
pub(in crate::window) const fn next_cpu_pacing(
    hidden: bool,
    idle: bool,
    trace_frames: bool,
) -> MacCpuPacing {
    if hidden || (idle && !trace_frames) {
        MacCpuPacing::Idle
    } else {
        MacCpuPacing::Backoff
    }
}

#[cfg(target_os = "macos")]
mod live {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use winit::event_loop::ActiveEventLoop;
    use winit::window::Window;

    use super::{MacCpuPacing, frame_interval, next_cpu_pacing, should_skip_prewarm};
    use crate::frame::clock::FrameClock;
    use crate::frame::host_step::{self, Acquire, FrameHost, Gate, RenderPrep, StepInfo};
    use crate::platform::cpu_frames::{Frames, Put};
    use crate::render::cpu_boot::{CpuPainter, Scene, Target};
    use crate::runtime::RuntimeCore;
    use crate::time::Instant;
    use crate::window::chrome::{mac, sync_platform_core};
    use crate::window::handle::native_window_number;
    use crate::window::host::Host;
    use crate::window::state::{FirstFrame, RestEvent, rest};
    use crate::window::surface::{
        Backoff, BackoffEvent, FRAME_LATENCY, HiddenDrawable, HiddenPace, LaunchDrawables,
        LoopFrame, Missed, Native, Presented, Redraw, SurfaceRetries, TIMER_FRAME, TimerFrame, Win,
        drawable_size, max_surface_dim, native,
    };
    use crate::window::{CpuFirst, DriverBridge, WakeEvent};

    /// The CPU renderer's side of a macOS window.
    pub(in crate::window) struct Cpu {
        pub(in crate::window) frames: Frames,
        painter: CpuPainter,
    }

    /// Whether a macOS window draws on Metal or on `CpuPainter`.
    #[derive(Default)]
    pub(in crate::window) enum SurfaceMode {
        #[default]
        Gpu,
        Cpu(Cpu),
    }

    impl SurfaceMode {
        /// Whether the CPU renderer draws this window's frames.
        pub(in crate::window) fn cpu_draws(&self) -> bool {
            matches!(self, SurfaceMode::Cpu(_))
        }

        /// Mutable access to the CPU renderer state when active.
        pub(in crate::window) fn cpu(&mut self) -> Option<&mut Cpu> {
            match self {
                SurfaceMode::Cpu(cpu) => Some(cpu),
                SurfaceMode::Gpu => None,
            }
        }
    }

    /// Launch flags forwarded from `Host::try_create` into `Host::open_on_cpu`.
    #[derive(Clone, Copy)]
    pub(in crate::window) struct OpenStage {
        pub(in crate::window) built: bool,
        pub(in crate::window) visible: bool,
        pub(in crate::window) launcher: bool,
        pub(in crate::window) focus: bool,
    }

    /// Owned resources returned to `Host::try_create` if `Frames::new_macos` cannot attach a layer.
    pub(in crate::window) type CpuOpenRejected = (
        Arc<Window>,
        Option<crate::a11y::Adapter>,
        Option<crate::platform::macos::Panel>,
        Option<crate::platform::macos::drop::DropTarget>,
    );

    /// Whether `host` should open its macOS window on `CpuPainter` instead of Metal.
    pub(in crate::window) fn opens_on_cpu(host: &Host) -> bool {
        host.effective_cpu_first().macos_opens_on_cpu(
            crate::gpu::pick::env_policy(),
            host.gpu.is_some() || host.initial_gpu.is_some(),
            crate::platform::macos::has_metal_device(),
        )
    }

    /// Whether `run_configured` should skip `prewarm_gpu()` on macOS for this launch's `CpuFirst`.
    pub(in crate::window) fn skip_prewarm(mode: CpuFirst) -> bool {
        should_skip_prewarm(
            mode.effective(),
            crate::gpu::pick::env_policy(),
            crate::platform::macos::has_metal_device(),
        )
    }

    impl Host {
        /// Completes `try_create` on macOS using `CpuPainter` and a `CALayer` `CGImage` sublayer
        /// with no Metal device or GPU handover.
        #[allow(clippy::result_large_err)]
        pub(in crate::window) fn open_on_cpu(
            &mut self,
            event_loop: &ActiveEventLoop,
            window: Arc<Window>,
            a11y: Option<crate::a11y::Adapter>,
            panel: Option<crate::platform::macos::Panel>,
            drop_target: Option<crate::platform::macos::drop::DropTarget>,
            stage: OpenStage,
        ) -> Result<(), CpuOpenRejected> {
            let OpenStage { built, visible, launcher, focus } = stage;
            let phys = window.inner_size();
            let size = drawable_size(None, (phys.width, phys.height), max_surface_dim(None));
            let scale = window.scale_factor() as f32;
            let alpha = self.options.transparent;
            let Some(frames) = Frames::new_macos(
                &window,
                alpha,
                f64::from(scale),
                self.macos_window.color_space,
                self.resize_anchor,
            ) else {
                return Err((window, a11y, panel, drop_target));
            };
            let has_alpha = frames.has_alpha();
            crate::platform::macos::window_shape::apply_corners(
                &window,
                &self.macos_window,
                self.options.transparent,
                self.options.borderless,
            );
            crate::render::cpu_boot::attach_text(&mut self.app.rt_mut().text.atlas);
            let cpu = Cpu {
                frames,
                painter: CpuPainter::new(crate::window::cpu_first::painter_threads()),
            };
            crate::marks::mark("cpu.side");
            let config = wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: wgpu::TextureFormat::Bgra8Unorm,
                width: size.0,
                height: size.1,
                present_mode: wgpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: FRAME_LATENCY,
                alpha_mode: if has_alpha {
                    wgpu::CompositeAlphaMode::PreMultiplied
                } else {
                    wgpu::CompositeAlphaMode::Opaque
                },
                view_formats: vec![],
                color_space: Default::default(),
            };
            if self.options.transparent {
                self.app.rt_mut().transparent = has_alpha;
            }
            {
                let rt = self.app.rt_mut();
                rt.set_system_dark(crate::platform::preferences::window_dark(
                    &window,
                    self.args.theme.as_deref(),
                ));
                rt.set_viewport((size.0 as f32 / scale, size.1 as f32 / scale), scale);
                rt.set_renderer_kind(crate::RendererKind::Cpu);
                if (self.shown || launcher) && !built {
                    rt.settle_reveal();
                }
            }
            self.shown = true;
            if visible {
                self.life.show();
            }
            self.idle = true;
            self.app.set_live_visible(visible);
            *crate::sync::lock_unpoisoned(&self.native_handle.native.window) = Arc::downgrade(&window);
            self.native_handle
                .native
                .number
                .store(native_window_number(&window).unwrap_or(0), Ordering::Release);
            self.native_handle.native.concealed.store(false, Ordering::Release);
            let fn_key = if self.app.rt().modifier_keys() {
                crate::input::fn_key::FnKey::new(&window)
            } else {
                None
            };
            let media_keys = if self.app.rt().media_keys() {
                let handle = self.native_handle.clone();
                crate::input::media_keys::MediaKeys::new(
                    &window,
                    Arc::new(move || handle.send(WakeEvent::App)),
                )
            } else {
                None
            };
            let full_screen = mac::FullScreenWatch::new(&window);
            let prime = if visible && panel.is_none() {
                native::Prime::launching()
            } else {
                native::Prime::Steady
            };
            let materials = crate::system_material::macos::Materials::new();
            let native_views = {
                let nv = crate::native_view::macos::NativeViews::new(materials.present_flag());
                let handle = self.native_handle.clone();
                nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
                nv
            };
            let dot_cycles = crate::platform::macos::dot_cycle::DotCycleLayers::new(materials.present_flag());
            let slot_wake = {
                let handle = self.native_handle.clone();
                crate::window::surface::MetalSlotWake::new(Arc::new(move |ticket| {
                    handle.send(move |slot| WakeEvent::FrameSlot(slot, ticket));
                }))
            };
            let native = Native {
                // CPU windows pace animations with timer backoff rather than CVDisplayLink.
                pacing: None,
                present: None,
                present_log: None,
                shadow: None,
                aspect_ratio: crate::platform::macos::AspectRatio::new(&window, self.aspect_ratio),
                panel,
                materials,
                native_views,
                dot_cycles,
                help: Default::default(),
                cursor_sync: Default::default(),
                full_screen,
                edr_observer: None,
                fn_key,
                media_keys,
                prime,
                launch_display: crate::window::surface::LaunchDisplay::Settled,
                launch_drawables: LaunchDrawables::Steady,
                hidden_drawable: HiddenDrawable::Full,
                copy_src: crate::window::MetalCopySrc::FramebufferOnly,
                slot_wake,
                mode: SurfaceMode::Cpu(cpu),
                _spot: crate::platform::macos::traffic_lights::Spot::new(&window),
                _drop: drop_target,
            };
            let mut first_frame = FirstFrame::opened(crate::time::now());
            if launcher {
                first_frame.prepare(crate::time::now());
            }
            self.win = Some(Win {
                a11y,
                native,
                first_frame,
                surface: None,
                config,
                surface_ok: true,
                surface_retries: SurfaceRetries::default(),
                window,
                backoff: Backoff::default(),
                hidden_pace: HiddenPace::default(),
                cursor: crate::cursor::os::OsCursor::new(),
                pointer_grab: Default::default(),
                alpha: None,
                corners: None,
                timer_frame: TimerFrame::default(),
                loop_frame: LoopFrame::default(),
                damage: Default::default(),
                presented: None,
                redraw: std::cell::Cell::new(Redraw::Idle),
            });
            self.sync_window_backdrop(false);
            self.sync_keep_awake();
            self.sync_window_opacity_on_create();
            self.apply_placement(event_loop);
            if visible
                && let Some(w) = &mut self.win
                && w.native.panel.is_some()
            {
                w.show(focus);
            }
            if !self.announce_created(false) {
                return Ok(());
            }
            self.first_frame_after_create(event_loop, visible, launcher);
            Ok(())
        }

        /// Draws a macOS frame on `CpuPainter` and presents it via `CALayer.contents`.
        pub(in crate::window) fn draw_cpu(&mut self, resizing: bool) {
            self.reset_frame_hold();
            let frame_scope = self.observability.enter_frame(&mut self.frame_reports);
            let saved_attempt = frame_scope.saved_attempt();
            let mut frame = MacCpuWindowFrame {
                host: self,
                resizing,
                hidden: false,
                owed: false,
                now: None,
                encoded: None,
                frame_scope,
            };
            host_step::run(&mut frame);
            self.frame_reports.end_attempt(saved_attempt);
        }
    }

    struct MacCpuWindowFrame<'a> {
        host: &'a mut Host,
        resizing: bool,
        hidden: bool,
        owed: bool,
        now: Option<Instant>,
        encoded: Option<Instant>,
        frame_scope: crate::frame::stage::FrameStageScope,
    }

    impl FrameHost for MacCpuWindowFrame<'_> {
        type Drawable = ();
        type Prepared = Option<Vec<[u32; 4]>>;

        fn gate(&mut self) -> Gate {
            if self.host.poll_gpu_loss() {
                return Gate::Skip;
            }
            let launcher = self.host.launcher();
            let Some(l) = self.host.win.as_ref() else { return Gate::Skip };
            if !l.native.mode.cpu_draws() {
                return Gate::Skip;
            }
            let hidden = launcher && !self.host.life.shown();
            let covered = (!launcher && !self.host.life.uncovered()) || l.minimized();
            if covered {
                self.frame_scope.end();
                self.host.covered_frame();
                return Gate::Skip;
            }
            if !self.resizing && l.backing_off(crate::time::now()) {
                return Gate::Skip;
            }
            let Some(l) = self.host.win.as_mut() else { return Gate::Skip };
            l.timer_frame.drawn();
            if !hidden {
                if !l.natively_occluded() {
                    l.native.prime.stop();
                } else if !l.native.prime.presumes() {
                    self.host.meter.skipped();
                    self.frame_scope.end();
                    self.host.missed_frame(Missed::Occluded, false);
                    return Gate::Skip;
                } else if !crate::platform::macos::launching() {
                    l.native.prime.spend();
                }
            }
            if self.host.native_handle.native.number.load(Ordering::Relaxed) == 0 {
                self.host
                    .native_handle
                    .native
                    .number
                    .store(native_window_number(&l.window).unwrap_or(0), Ordering::Release);
            }
            if !hidden {
                self.host.meter.redraw(l.paced_for_stats() || self.resizing);
            }
            self.hidden = hidden;
            Gate::Draw
        }

        fn before_acquire(&mut self) {
            if !self.resizing {
                self.host.step_frame(crate::time::now());
            }
            let Some(l) = self.host.win.as_mut() else { return };
            l.backoff_step(BackoffEvent::Lapsed);
            l.backoff_step(BackoffEvent::Presented);
            if self.host.frame_reports.wanted() {
                self.host.frame_reports.set_refresh(
                    l.window
                        .current_monitor()
                        .and_then(|m| m.refresh_rate_millihertz())
                        .map(|hz| hz as f64 / 1000.0),
                );
            }
        }

        fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

        fn step_runtime(&mut self) -> StepInfo {
            let _runtime =
                crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Runtime);
            self.host.frame_reports.latch_input();
            let now = crate::time::now();
            self.now = Some(now);
            let _ = self.host.flush_edr_for_frame();
            let (animating, dt) = self.host.app.clock_advance(&mut self.host.clock, now, self.hidden);
            self.host.ensure_edr_observer();
            let _ = self.host.app.rt_mut().take_hold_frame();
            crate::marks::mark_once(&FIRST_LAYOUT, "frame.first.layout");
            StepInfo {
                runtime_animating: animating,
                animating,
                dt,
                update_ms: 0.0,
                presents_at: None,
            }
        }

        fn sync_after_step(&mut self, info: &mut StepInfo) {
            let now = self.now.unwrap_or_else(crate::time::now);
            info.update_ms = now.elapsed().as_secs_f64() * 1000.0;
            let menu_scheme = self.host.effective_menu_scheme();
            let Some(l) = self.host.win.as_mut() else { return };
            sync_platform_core(
                l,
                self.host.app.rt_mut(),
                &mut self.host.secure_input,
                &mut self.host.ime,
                self.host.ime_waits,
                &self.host.clipboard,
                menu_scheme,
            );
        }

        fn prepare_render(
            &mut self,
            _drawable: (),
            _info: &mut StepInfo,
        ) -> RenderPrep<Option<Vec<[u32; 4]>>> {
            let has_comp = self.host.app.has_compositor();
            let Some(l) = self.host.win.as_mut() else { return RenderPrep::Abort };
            let (width, height) = (l.config.width, l.config.height);
            let scale = l.window.scale_factor();
            let first_frame = !l.first_frame.ready();
            let rt = self.host.app.rt_mut();
            let Some(cpu) = l.native.mode.cpu() else { return RenderPrep::Abort };
            cpu.frames.set_scale(scale);
            if rt.text.atlas.has_pending_fills() {
                let _atlas = crate::frame::stage::StageGuard::enter(
                    crate::frame::stage::FrameStage::GlyphAtlas,
                );
                cpu.painter.fill_masks(&mut rt.text.atlas);
            } else {
                cpu.painter.fill_masks(&mut rt.text.atlas);
            }
            crate::marks::mark_once(&FIRST_MASKS, "frame.first.masks");
            let scene = Scene::new(
                &rt.instances,
                &rt.text.atlas,
                &rt.images,
                (width, height),
                rt.clear_color(),
            )
            .srgb_blend(rt.srgb_blend())
            .fade_stops(rt.fade_stops())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(has_comp)
            .font_smoothing(rt.font_smoothing());
            let Cpu { frames, painter } = cpu;
            let Some(canvas) = frames.begin((width, height)) else {
                l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                return RenderPrep::Abort;
            };
            if !canvas.kept {
                painter.forget();
            }
            let (kept, stride) = (canvas.kept, canvas.stride);
            let painted = {
                let _encode =
                    crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Encode);
                painter.paint(&scene, &mut Target::with_stride(&mut *canvas.bytes, width, height, stride))
            };
            match painted {
                Ok(painted) => {
                    let captures = rt.take_frame_captures();
                    if !captures.is_empty() {
                        crate::frame::capture::capture_cpu_buffer(
                            canvas.bytes,
                            (width, height),
                            stride,
                            rt.env.scale,
                            captures,
                            &mut |id, res| self.host.frame_capture.send(id, res),
                        );
                    }
                    crate::marks::mark_once(&FIRST_PAINT, "frame.first.painted");
                    if !kept {
                        self.owed = true;
                    }
                    RenderPrep::Ready(Some(painted.rects))
                }
                Err(why) => {
                    let mut report_why = why;
                    let mut cause_idx = scene.needs_gpu_cause().and_then(|(_, idx)| idx);
                    if CpuFirst::macos_degraded_paint(why) {
                        let degraded_scene = scene.degraded(true);
                        match painter.paint(
                            &degraded_scene,
                            &mut Target::with_stride(&mut *canvas.bytes, width, height, stride),
                        ) {
                            Ok(painted) => {
                                drop(degraded_scene);
                                crate::marks::mark_once(&DEGRADED_PAINT, "cpu_first.degraded_paint");
                                let captures = rt.take_frame_captures();
                                if !captures.is_empty() {
                                    crate::frame::capture::capture_cpu_buffer(
                                        canvas.bytes,
                                        (width, height),
                                        stride,
                                        rt.env.scale,
                                        captures,
                                        &mut |id, res| self.host.frame_capture.send(id, res),
                                    );
                                }
                                crate::marks::mark_once(&FIRST_PAINT, "frame.first.painted");
                                if !kept {
                                    self.owed = true;
                                }
                                return RenderPrep::Ready(Some(painted.rects));
                            }
                            Err(non_degradable) => {
                                report_why = non_degradable;
                                cause_idx = degraded_scene
                                    .blocking_needs_gpu_cause()
                                    .and_then(|(_, idx)| idx);
                            }
                        }
                    }
                    if !NEEDS_GPU.swap(true, Ordering::Relaxed) {
                        let element = rt.needs_gpu_element_label(report_why, cause_idx);
                        crate::window::cpu_first::record_needs_gpu(
                            report_why,
                            element.as_deref(),
                            first_frame,
                            false,
                        );
                    }
                    l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                    RenderPrep::Abort
                }
            }
        }

        fn render(&mut self, prepared: &mut Option<Vec<[u32; 4]>>, _info: &StepInfo) -> bool {
            let Some(rects) = prepared.as_deref() else { return false };
            let (nv_draws, nv_scale) = crate::native_view::present_draws(self.host.app.rt());
            let Some(l) = self.host.win.as_mut() else { return false };
            let win_ref = &l.window;
            let native = &mut l.native;
            let Some(cpu) = native.mode.cpu() else { return false };
            let put = if self.owed { Put::All } else { Put::Rects(rects) };
            let _present =
                crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
            let sent = native.native_views.present_cpu(win_ref, nv_draws, nv_scale, || cpu.frames.present(put));
            if sent
                && self.owed
                && self.host.options.transparent
                && let Some(ns) = crate::platform::macos::ns_window(&l.window)
                && ns.hasShadow()
            {
                ns.invalidateShadow();
            }
            false
        }

        fn submit_and_present(
            &mut self,
            prepared: Option<Vec<[u32; 4]>>,
            _info: &StepInfo,
        ) -> Instant {
            self.encoded = self.host.frame_reports.stamp();
            crate::window::frame_presented();
            if let Some(rects) = prepared.as_deref() {
                self.host.app.rt_mut().record_presented_damage_u32(rects);
            }
            if prepared.is_some()
                && let Some(l) = self.host.win.as_mut()
            {
                crate::marks::mark_once(&FIRST_CPU, "frame.first.cpu");
                if !l.first_frame.ready() {
                    l.first_frame.gpu_done();
                }
                if self.hidden {
                    l.hidden_pace.rendered(crate::time::now());
                }
                if self.host.app.rt().has_pending_subtree_captures() {
                    let rt = self.host.app.rt_mut();
                    let requests = rt.take_subtree_captures();
                    if let Some(cpu) = l.native.mode.cpu() {
                        for (id, key) in requests {
                            let res = cpu.painter.capture_subtree_core(rt, &key);
                            rt.resolve_subtree_capture(id, res);
                        }
                    } else {
                        for (id, key) in requests {
                            let res = rt.capture_subtree_pixels_core(&key);
                            rt.resolve_subtree_capture(id, res);
                        }
                    }
                    l.request_redraw();
                }
            }
            crate::time::now()
        }

        fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
            (Some(&mut self.host.clock), self.host.app.rt_mut())
        }

        fn settle(&mut self, submitted: Instant, info: &StepInfo) {
            let now = self.now.unwrap_or(submitted);
            if !self.hidden {
                self.host.meter.presented();
            }
            crate::haptics::flush_live(self.host.app.rt_mut(), false);
            self.frame_scope.end();
            self.host.frame_reports.set_cache_counts(self.host.app.rt().cache_counts());
            self.host.frame_reports.drawn_with_present(
                self.encoded,
                self.encoded,
                None,
                now,
                info.update_ms,
                self.hidden,
            );
            self.host.app.inspect_frame();
            let window_moving = self.host.window_motion_moving();
            let Some(l) = self.host.win.as_mut() else { return };
            let next_tick = l.next_tick(now).filter(|_| !self.hidden);
            let trace_frames = self.host.trace.is_some() && self.host.args.frames.is_some();
            let rests = !self.hidden && !trace_frames;
            self.host.idle = Presented::settle_core(
                &mut l.presented,
                self.host.app.rt(),
                &l.config,
                info.animating || window_moving,
                next_tick,
                rests,
                false,
            );
            if !self.hidden {
                let _ = rest::step(
                    &mut self.host.rest,
                    RestEvent::Drew { now, low: rest::low_memory() },
                );
            }
            let pacing = next_cpu_pacing(self.hidden, self.host.idle, trace_frames);
            match pacing {
                MacCpuPacing::Idle => {}
                MacCpuPacing::Backoff => {
                    let interval = frame_interval(
                        l.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()),
                    );
                    l.backoff_step(BackoffEvent::At(crate::time::now() + interval));
                }
            }
            self.host.meter.set_pacing(l.pacing_state(pacing == MacCpuPacing::Backoff));
            if !self.hidden && !self.resizing {
                self.host.latch_post_frame_requests(now);
            }
        }
    }

    static FIRST_CPU: AtomicBool = AtomicBool::new(false);
    static FIRST_LAYOUT: AtomicBool = AtomicBool::new(false);
    static FIRST_MASKS: AtomicBool = AtomicBool::new(false);
    static FIRST_PAINT: AtomicBool = AtomicBool::new(false);
    static DEGRADED_PAINT: AtomicBool = AtomicBool::new(false);
    static NEEDS_GPU: AtomicBool = AtomicBool::new(false);
}

#[cfg(target_os = "macos")]
pub(in crate::window) use live::{OpenStage, SurfaceMode, opens_on_cpu, skip_prewarm};

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
