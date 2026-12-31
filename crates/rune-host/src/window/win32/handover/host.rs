//! The host side of the hand-over: starting the background GPU, watching it, drawing the
//! frame both renderers draw and committing the visual.

#[cfg(target_os = "windows")]
use super::*;
#[cfg(target_os = "windows")]
use super::thread::{FIRST_GPU, count_drift, lower_priority, prepare, raise_priority};

#[cfg(target_os = "windows")]
impl Host {
    /// The first idle turn after the window's first CPU frame: starts background GPU handover
    /// unless suppressed (`CpuFirst::Only`) or deferred on a software-only machine under
    /// `CpuFirst::Auto` + `Policy::Automatic`.
    #[doc(hidden)] pub fn cpu_idle(&mut self) {
        if self.poll_gpu_loss() { return; }
        let now = crate::time::now();
        let due = self.win.as_ref().is_some_and(|w| matches!(w.native.mode, SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at, .. }, .. } if retry_at.is_none_or(|at| at <= now)) && w.first_frame.ready());
        match idle_handover_action(
            self.effective_cpu_first(),
            crate::gpu::pick::env_policy(),
            due,
            crate::gpu::pick::dxgi_has_hardware_adapter,
        ) {
            IdleHandover::Skip => {}
            IdleHandover::DeferSoftware => {
                if let Some(w) = self.win.as_mut()
                    && let SurfaceMode::Cpu { job, .. } = &mut w.native.mode
                {
                    *job = GpuJob::SoftwareDeferred;
                    crate::marks::mark("gpu.window.software_deferred");
                    if self.app.rt_mut().set_render_tier(Some(crate::RenderTier::SoftwareCpu)) {
                        w.request_redraw();
                    }
                }
            }
            IdleHandover::Start { defer_software, direct_warp_hwnd } => {
                // Start `rune-gpu-window` directly at NORMAL priority so handover finishes
                // promptly without racing a worker-side `lower_priority()` call.
                self.start_gpu_with(false, false, defer_software, direct_warp_hwnd)
            }
        }
    }

    /// Whether the GPU is due to start now (`cpu_idle`).
    #[doc(hidden)] pub fn gpu_owed(&self) -> bool {
        let now = crate::time::now();
        let due = self.win.as_ref().is_some_and(|w| matches!(w.native.mode, SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at, .. }, .. } if retry_at.is_none_or(|at| at <= now)) && w.first_frame.ready());
        self.effective_cpu_first().gpu_owed(due)
    }

    /// Starts a hardware-only GPU probe (`defer_software = true`) when a cosmetic `NeedsGpu`
    /// modifier arrives before any GPU decision is settled, without overriding software deferral
    /// on an already-building job. Hardware GPUs still promote cleanly; software-only hosts defer
    /// into `GpuJob::SoftwareDeferred` without escalating to WARP.
    #[doc(hidden)] pub fn start_gpu_probe_hardware_only(&mut self, first_frame_ready: bool) {
        if self.poll_gpu_loss() { return; }
        let now = crate::time::now();
        let mut wake_ready = false;
        let should_start = {
            let Some(w) = self.win.as_mut() else { return };
            let SurfaceMode::Cpu { job, .. } = &mut w.native.mode else { return };
            match job {
                GpuJob::Waiting { retry_at, .. } => {
                    !first_frame_ready || retry_at.is_none_or(|at| at <= now)
                }
                GpuJob::Building { urgent, raised, thread, ready, .. } => {
                    if !first_frame_ready {
                        *urgent = true;
                        if !*raised {
                            *raised = true;
                            raise_priority(thread);
                            crate::marks::mark("gpu.window.raised");
                        }
                        if ready.is_some() {
                            wake_ready = true;
                        }
                    }
                    false
                }
                GpuJob::SoftwareDeferred | GpuJob::Failed => false,
            }
        };
        if wake_ready {
            self.native_handle.send(WakeEvent::GpuReady);
        }
        if should_start {
            self.start_gpu_with(first_frame_ready, !first_frame_ready, true, false);
        }
    }

    /// Starts or escalates GPU handover when a frame hits hard `NeedsGpu` content: allows software
    /// adapters, runs at normal priority, and bypasses `QUIET_WAIT` deferral.
    #[doc(hidden)] pub fn start_gpu_for_needs_gpu(&mut self) {
        if self.poll_gpu_loss() { return; }
        let mut wake_ready = false;
        let mut from_software_deferred = false;
        let should_start = {
            let Some(w) = self.win.as_mut() else { return };
            let SurfaceMode::Cpu { job, .. } = &mut w.native.mode else { return };
            match job {
                GpuJob::Waiting { .. } => true,
                GpuJob::SoftwareDeferred => {
                    *job = GpuJob::Waiting { tries: 0, retry_at: None };
                    from_software_deferred = true;
                    true
                }
                GpuJob::Building { urgent, allow_software, raised, thread, ready, .. } => {
                    *urgent = true;
                    *allow_software = true;
                    if !*raised {
                        *raised = true;
                        raise_priority(thread);
                        crate::marks::mark("gpu.window.raised");
                    }
                    if ready.is_some() {
                        wake_ready = true;
                    }
                    false
                }
                GpuJob::Failed => false,
            }
        };
        if wake_ready {
            self.native_handle.send(WakeEvent::GpuReady);
        }
        if should_start {
            self.start_gpu_with(false, true, false, from_software_deferred);
        }
    }

    /// Starts making the GPU for this window on a thread (`below`: at below-normal priority, as
    /// after the first frame; a frame that needs the GPU makes it at normal priority with
    /// `urgent = true` and `defer_software = false`).
    fn start_gpu_with(&mut self, below: bool, urgent: bool, defer_software: bool, direct_warp_hwnd: bool) {
        if !cfg!(feature = "dx12-backend") {
            if let Some(w) = self.win.as_mut()
                && let SurfaceMode::Cpu { job, .. } = &mut w.native.mode
            {
                *job = GpuJob::Failed;
                if self.app.rt_mut().set_render_tier(Some(crate::RenderTier::SoftwareCpu)) {
                    w.request_redraw();
                }
            }
            return;
        }
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.win.as_mut() else { return };
        let SurfaceMode::Cpu { job, .. } = &mut w.native.mode else { return };
        let GpuJob::Waiting { tries, retry_at } = *job else { return };
        if retry_at.is_some() { crate::marks::mark("gpu.window.retry"); }
        let Some(hwnd) = crate::platform::win32::hwnd(&w.window) else {
            *job = GpuJob::Failed;
            if self.app.rt_mut().set_render_tier(Some(crate::RenderTier::SoftwareCpu)) {
                w.request_redraw();
            }
            return;
        };
        let slot = Arc::new(Mutex::new(None));
        let frame_latency = crate::window::window_frame_latency(self.frame_latency, &w.window);
        let (out, handle, srgb, wide_color, wide_color_blend, vsync, present_mode, size) = (slot.clone(), self.native_handle.clone(), self.app.rt().srgb_blend(), self.wide_color, self.wide_color_blend, self.vsync, self.present_mode, (w.config.width, w.config.height));
        // What the window draws, for the GPU thread's first frame of its own (`warm_frame`): each CPU
        // frame until then replaces it.
        let latest = Arc::new(Mutex::new(warm_instances(&self.app.rt().instances)));
        let instances = latest.clone();
        let features = self.app.compositor_features();
        let hwnd = hwnd as isize;
        let spawned = std::thread::Builder::new().name("rune-gpu-window".into()).spawn(move || {
            if below { lower_priority(); }
            let made = run_prepare_guarded(|| prepare(hwnd, size, srgb, wide_color, wide_color_blend, vsync, present_mode, frame_latency, features, &instances, defer_software, direct_warp_hwnd));
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
            handle.send(WakeEvent::GpuReady);
        });
        let allow_software = !defer_software;
        match spawned {
            Ok(thread) => { crate::marks::mark("gpu.window.start"); *job = GpuJob::Building { slot, latest, thread, since: crate::time::now(), raised: !below, tries: tries + 1, animating: false, ready: None, urgent, allow_software }; }
            Err(error) => self.fail_gpu(format!("its thread couldn't start: {error}"), tries + 1),
        }
    }

    /// The GPU thread finished: attach its device, renderer and surface and start handing over,
    /// or stay on the CPU if it failed or deferred a software GPU. While handing over: the GPU
    /// finished a frame.
    #[doc(hidden)] pub fn gpu_ready(&mut self) {
        if !cfg!(feature = "dx12-backend") { return; }
        if self.poll_gpu_loss() { return; }
        if self.win.as_ref().is_some_and(|w| matches!(w.native.mode, SurfaceMode::HandingOver { .. })) { return self.hand_over_if_done(); }
        let Some(w) = self.win.as_mut() else { return };
        let SurfaceMode::Cpu { job: GpuJob::Building { slot, tries, animating, ready, urgent, allow_software, .. }, .. } = &mut w.native.mode else { return };
        let (tries, urgent, allow_software) = (*tries, *urgent, *allow_software);
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        // Ready while the CPU frames move something (a view fading in): an idle hand-over waits
        // for a frame at rest, so the frame both renderers draw costs what a frame at rest does.
        // A hand-over triggered or escalated by `NeedsGpu` (`urgent`) skips `QUIET_WAIT` (0 ms).
        let now = crate::time::now();
        let ready_ok = matches!(slot.as_ref(), Some(PrepareOutcome::Ready(_)));
        if ready_ok && *animating && !urgent {
            let ready_since = *ready.get_or_insert(now);
            if should_defer_quiet_wait(true, true, false, now, ready_since) {
                crate::marks::mark("gpu.window.deferred");
                return;
            }
        }
        let Some(made) = slot.take() else { return };
        drop(slot);
        let prepared = match made {
            PrepareOutcome::Ready(prepared) => *prepared,
            PrepareOutcome::SoftwareDeferred => {
                if allow_software {
                    // A hard NeedsGpu frame escalated this idle handover while it was checking
                    // adapters: restart immediately allowing software adapters.
                    if let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
                        *job = GpuJob::SoftwareDeferred;
                    }
                    self.start_gpu_for_needs_gpu();
                    return;
                }
                crate::marks::mark("gpu.window.software_deferred");
                if let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
                    *job = GpuJob::SoftwareDeferred;
                }
                let tier_changed = self.app.rt_mut().set_render_tier(Some(crate::RenderTier::SoftwareCpu));
                if tier_changed || !w.first_frame.ready() {
                    w.request_redraw();
                }
                return;
            }
            PrepareOutcome::Failed(error) => return self.fail_gpu(error, tries),
        };
        crate::marks::mark("gpu.window.ready");
        let Prepared { gpu, mut renderer, surface, mut config, handover } = prepared;
        if self.terminal_loss.is_terminal() {
            if gpu.is_lost() || gpu.sample_removal() {
                drop((surface, renderer, gpu));
                self.latch_loss_latch(crate::render::loss_latch::GpuFailureKind::InitFailed, "the GPU device was lost before handover");
                return;
            }
            self.terminal_loss.attach_gpu(&gpu);
        }
        self.meter.configured();
        if is_wide_color_config(&config) {
            let effective = effective_srgb_blend_for_config(&config, self.app.rt().srgb_blend());
            if self.wide_color_blend == crate::WideColorBlend::Linear || !effective {
                self.app.rt_mut().set_srgb_blend(false);
                renderer.set_srgb_blend(false);
            }
        }
        // Keep CPU atlas pages, outline texels, and `Support::MasksOnly` across every
        // `attach_text` / `prepare*` / compositor call while `SurfaceMode::HandingOver` shares
        // `rt.text.atlas` with the CPU painter.
        renderer.set_retain_cpu_for_handover(handover.is_some());
        if renderer.srgb_blend() != self.app.rt().srgb_blend() {
            if !reblend_core(&surface, &gpu, &mut config, &mut renderer, &mut w.alpha, self.app.rt_mut(), &mut self.wide_color_depth, Some(&mut self.meter)) {
                w.alpha = None;
                drop((surface, renderer, gpu));
                drop(handover);
                return self.fail_gpu("couldn't reconfigure the surface for the window's blend mode".into(), tries);
            }
        } else {
            let target_format = crate::window::blend_target(config.format, self.app.rt().srgb_blend());
            rebuild_renderer_core(&gpu.device, &mut renderer, target_format, self.app.rt_mut());
        }
        *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
        crate::render::surface_gpu(&gpu);
        {
            let rt = self.app.rt_mut();
            if !rt.text.atlas.resident_caches.is_empty() {
                rt.text.atlas.resident_caches.clear();
                rt.invalidate();
            }
        }
        let size = w.window.inner_size();
        let SurfaceMode::Cpu { cpu, .. } = std::mem::replace(&mut w.native.mode, SurfaceMode::Gpu) else { unreachable!() };
        match handover {
            Some(handover) => {
                #[cfg(feature = "media")]
                {
                    let vendor = gpu.adapter.get_info().vendor;
                    w.native.video_layers.hold_premultiplied(
                        hold_premultiplied(self.options.transparent, vendor, config.alpha_mode),
                    );
                }
                w.native.mode = SurfaceMode::HandingOver { cpu, handover, done: None, readback: None, since: crate::time::now(), nudged: None, tries, paused: false };
            }
            None => {
                // Plain HWND swap chain (`DxgiFromHwnd`): no DirectComposition visual to commit
                // seamlessly, so free the CPU DIB, skip the premultiplied video-layer VRR hold,
                // and transition straight to `SurfaceMode::Gpu`.
                if let Some(dib) = cpu.into_dib() {
                    free_later(dib);
                }
                if w.native.cloak.held() {
                    w.native.cloak.lift(&w.window, self.native_handle.is_concealed());
                    crate::marks::mark("window.shown");
                }
                w.presented = None;
                let gpu_info = std::sync::Arc::new(gpu.adapter.get_info());
                let tier = crate::render::render_tier_for_adapter(&gpu_info);
                self.native_handle.set_gpu_adapter_info(Some(gpu_info.clone()));
                self.shared.set_gpu_adapter_info(Some(gpu_info.clone()));
                {
                    let rt = self.app.rt_mut();
                    rt.set_renderer_kind(crate::RendererKind::Gpu);
                    rt.set_render_tier(Some(tier));
                    rt.set_gpu_adapter_info(Some(gpu_info));
                }
                crate::marks::mark("gpu.window.handed");
            }
        }
        w.native.slot.reset();
        w.native.dxgi_present.reset();
        w.damage.reset();
        self.frame_presented.reset();
        // D3D12's idle-priority threads compile the first frame's shaders: on a busy machine they
        // would hold the hand-over frame off.
        crate::platform::win32::unidle_d3d_threads_soon();
        w.surface = Some(surface);
        w.config = config;
        w.surface_ok = true;
        w.bump_swap_generation();
        w.configure_compositor_pace(gpu.backend());
        if gpu.adapter.get_info().device_type == rune_gpu::DeviceType::Cpu {
            w.surface_retries.note_software();
        }
        // The window changed size while the GPU was made.
        if size.width > 0 && size.height > 0 { w.resize_surface(Some(&*gpu), size, &mut self.meter); }
        // A window that hands over names its effects when the hand-over is committed
        // (`hand_over_if_done`). Named here, the hand-over frame's own prepare would start the
        // warm worker, and while the GPU finishes that frame nothing is prepared: a frame it is
        // slow to finish would read to the worker as a window at rest.
        if let Some(bytes) = self.layer_cache_budget {
            renderer.set_cache_budget(bytes);
        }
        if !matches!(w.native.mode, SurfaceMode::HandingOver { .. }) {
            renderer.core.set_prewarm_effects_if_hooked(crate::window::surface::setup::host_prewarm_effects(
                self.prewarm_effects,
                gpu.adapter.get_info().device_type,
            ));
            crate::render::runtime_hooks::set_prewarm_shaders(&mut renderer, &self.prewarm_shaders);
        }
        self.recover_wake.bind(self.life.shown(), &self.terminal_loss, &gpu);
        self.gpu = Some((gpu, renderer));
        w.request_redraw();
    }

    /// While handing over: the GPU draws the instances the CPU just painted, into its swap chain
    /// on the uncommitted visual.
    #[doc(hidden)] pub fn gpu_draws_same_frame(&mut self) {
        if self.poll_gpu_loss() { return; }
        let (Some(l), Some((gpu, renderer))) = (self.win.as_mut(), self.gpu.as_mut()) else { return };
        if !matches!(l.native.mode, SurfaceMode::HandingOver { paused: false, .. }) { return; }
        if renderer.srgb_blend() != self.app.rt().srgb_blend() {
            l.wait_present_worker();
            let Some(surface) = l.surface.as_ref() else { return };
            let ok = reblend_core(surface, gpu, &mut l.config, renderer, &mut l.alpha, self.app.rt_mut(), &mut self.wide_color_depth, Some(&mut self.meter));
            if ok { l.bump_swap_generation(); }
            if ok && is_wide_color_config(&l.config) {
                self.wide_color_blend = if self.app.rt().srgb_blend() { crate::WideColorBlend::Srgb } else { crate::WideColorBlend::Linear };
            }
            l.native.slot.reconfigured(ok);
            if !ok {
                l.surface_ok = false;
                return;
            }
        }
        let inner = l.window.inner_size();
        if l.minimized() || inner.width == 0 || inner.height == 0 {
            return;
        }
        if l.surface_ok {
            let _ = l.resize_surface(Some(&**gpu), inner, &mut self.meter);
            if !l.surface_ok {
                return;
            }
        }
        let SurfaceMode::HandingOver { done, readback, paused: false, .. } = &mut l.native.mode else { return };
        let Some(surface) = l.surface.as_ref() else { return };
        let configures_before = self.meter.totals().configures;
        let acquired = acquire(surface, gpu, &l.config, l.surface_ok, 1, &mut self.meter);
        if self.meter.totals().configures != configures_before {
            l.swap_generation = crate::window::surface::configure::next_generation();
        }
        let Ok(frame) = acquired else { return };
        self.terminal_loss.note_frame_texture_acquired_direct();
        let target_format = crate::window::blend_target(l.config.format, self.app.rt().srgb_blend());
        debug_assert_eq!(renderer.format(), target_format);
        let view = frame.texture.create_view(&rune_gpu::TextureViewDescriptor { format: (target_format != l.config.format).then_some(target_format), ..Default::default() });
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let size = (l.config.width, l.config.height);
        {
            let mut renderer = renderer.retain_cpu_for_handover_guard();
            {
                let rt = self.app.rt_mut();
                renderer.upload_images_retaining_cpu(&gpu.device, &gpu.queue, &mut rt.images);
                #[cfg(feature = "native-surface")]
                {
                    crate::render::runtime_hooks::build_gpu_surfaces(
                        &mut *renderer,
                        &gpu.device,
                        rt,
                    );
                    crate::render::runtime_hooks::prepare_gpu_surfaces(
                        &mut *renderer,
                        &gpu.device,
                        &gpu.queue,
                        rt,
                        size,
                    );
                }
                renderer.set_frame_wake(rt.live_wake());
            }
            // The app's compositor draws the current frame into the uncommitted visual. If this frame
            // contains effect slots (or another GPU-only feature), `prepare_render` held the previous
            // CPU frame instead of painting blank slots while waiting for this commit.
            if self.app.has_compositor() {
                let _ = self.app.render_compositor(CompositorFrame {
                    device: &gpu.device,
                    queue: &gpu.queue,
                    encoder: &mut enc,
                    target: &view,
                    format: target_format,
                    size,
                    dt: 0.0,
                    update_ms: 0.0,
                    ui: &mut *renderer,
                });
            } else {
                let rt = self.app.rt_mut();
                renderer.set_fade_stops(rt.fade_stops());
                renderer.set_dither(rt.dither());
                crate::render::runtime_hooks::set_element_shaders(
                    &mut *renderer,
                    rt.element_shaders(),
                );
                renderer.set_layer_masks(rt.layer_masks());
                renderer.set_layer_motion_blurs(rt.layer_motion_blurs());
                renderer.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
                renderer.set_layer_drop_shadows(rt.layer_drop_shadows());
                renderer.set_layer_render_effects(rt.layer_render_effects());
                renderer.set_backdrop_filters(rt.backdrop_filters());
                renderer.set_backdrop_blur_batching(rt.backdrop_blur_batching());
                renderer.set_effect_backdrops(rt.effect_backdrops());
                renderer.set_spatial_nodes(rt.spatial_nodes());
                renderer.prepare_ui_retaining_cpu(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
                renderer.draw(&mut enc, &view, rt.clear_color_for([size.0 as f32, size.1 as f32]));
            }
        }
        // Keep `resident_caches` empty while `HandingOver` so a subsequent CPU redraw never sees
        // GPU-only elisions; normal GPU frames repopulate it once committed to `SurfaceMode::Gpu`.
        self.app.rt_mut().text.atlas.resident_caches.clear();
        // A copy of the frame, for the drift count once it's the one the window commits to: only
        // when it's asked for (`RUNE_CPU_BOOT_DRIFT`), as the count is a diagnostic.
        *readback = (crate::render::cpu_boot::drift_wanted()
            && l.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC)
            && l.config.format.remove_srgb_suffix() == rune_gpu::TextureFormat::Bgra8Unorm).then(|| {
            let (width, height) = size;
            let row = (width * 4).div_ceil(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT) * rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let buffer = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: Some("rune hand-over readback"), size: u64::from(row) * u64::from(height), usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            enc.copy_texture_to_buffer(frame.texture.as_image_copy(), rune_gpu::TexelCopyBufferInfo { buffer: &buffer, layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) } },
                rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 });
            Readback { buffer, row, size: (width, height) }
        });
        if self.terminal_loss.is_terminal() {
            if matches!(rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll), Err(rune_gpu::health::PollFailed::Lost)) {
                gpu.mark_lost();
            }
            if gpu.sample_removal() || gpu.is_lost() || self.terminal_loss.is_failed() {
                drop((enc, view, frame));
                self.note_frame_texture_released();
                let _ = self.poll_gpu_loss();
                return;
            }
        }
        renderer.submit(&gpu.queue, enc);
        drop(view);
        if gpu.is_lost() {
            drop(frame);
            self.note_frame_texture_released();
            let _ = self.poll_gpu_loss();
            return;
        }
        gpu.queue.present(frame);
        self.terminal_loss.note_frame_texture_released_direct();
        l.native.slot.presented_surface(l.surface.as_ref());
        let flag = Arc::new(AtomicBool::new(false));
        let set = flag.clone();
        gpu.queue.on_submitted_work_done(move || set.store(true, Ordering::Release));
        *done = Some((flag, crate::time::now()));
        // A thread waits for the GPU and wakes the loop, which commits (`hand_over_if_done`).
        let (waiting, handle) = (gpu.clone(), self.native_handle.clone());
        let spawned = std::thread::Builder::new().name("rune-gpu-wait".into()).spawn(move || {
            rune_gpu::health::poll(&waiting.device, rune_gpu::PollType::wait_indefinitely()).ok();
            handle.send(WakeEvent::GpuReady);
        });
        if let Err(error) = spawned {
            let msg = format!("could not wait for the GPU's frame: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                Some(self.native_handle.key()),
                &msg,
            );
        }
        crate::marks::mark_once(&FIRST_GPU, "frame.first.gpu");
        // A first frame only the GPU could draw.
        if !l.first_frame.ready() { l.first_frame.gpu_done(); }
    }

    /// At the start of a turn while handing over: when the GPU's last frame is done, commit the
    /// visual (DWM shows the GPU from its next composition) and leave the CPU behind; the CPU's
    /// buffer goes on a worker after counting the frame's drift.
    #[doc(hidden)] pub fn hand_over_if_done(&mut self) {
        if self.poll_gpu_loss() { return; }
        let (Some(w), Some((gpu, renderer))) = (self.win.as_mut(), self.gpu.as_mut()) else { return };
        match &mut w.native.mode {
            SurfaceMode::HandingOver { done: Some((done, _)), tries, .. } => {
                let tries = *tries;
                rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
                let lost = gpu.is_lost();
                if !lost && !done.load(Ordering::Acquire) { return; }
                let committed = if lost { Err("its device was lost".to_owned()) } else if let SurfaceMode::HandingOver { handover, .. } = &w.native.mode { handover.commit() } else { unreachable!() };
                if let Err(error) = committed { return self.fail_gpu(format!("the GPU couldn't take over the window: {error}"), tries); }
                let SurfaceMode::HandingOver { cpu, handover, readback, .. } = std::mem::replace(&mut w.native.mode, SurfaceMode::Gpu) else { unreachable!() };
                w.native.font_redraw_pending = false;
                renderer.set_retain_cpu_for_handover(false);
                crate::marks::mark("gpu.window.handed");
                // The window is the GPU's: its effects are named now (`gpu_ready`), and the warm
                // worker starts its rest from here.
                renderer.core.set_prewarm_effects_if_hooked(crate::window::surface::setup::host_prewarm_effects(
                    self.prewarm_effects,
                    gpu.adapter.get_info().device_type,
                ));
                crate::render::runtime_hooks::set_prewarm_shaders(renderer, &self.prewarm_shaders);
                renderer.warm_effects(&gpu.device);
                crate::platform::win32::unidle_d3d_threads_soon();
                // A first frame only the GPU could draw showed cloaked: it comes on screen now.
                if w.native.cloak.held() {
                    w.native.cloak.lift(&w.window, self.native_handle.is_concealed());
                    crate::marks::mark("window.shown");
                }
                // What DWM shows is in the window's own surface now, not in the buffer: it goes on a
                // worker, after counting how many of its pixels the GPU's same frame drew otherwise.
                // A frame only the GPU draws (Slug's text, a native surface) never showed a CPU
                // frame: its buffer holds nothing to count against.
                let last_frame = cpu.last_frame;
                let shown = should_count_drift(matches!(cpu.shown, Shown::Copied(_)), last_frame);
                if let Some(dib) = cpu.into_dib() {
                    match readback {
                        Some(r) if shown => count_drift(gpu.clone(), r, dib),
                        Some(_) => {
                            let why = match last_frame {
                                CpuLastFrame::Held => "the CPU held its previous frame for the GPU",
                                CpuLastFrame::Degraded => "the last CPU frame painted degraded",
                                CpuLastFrame::None | CpuLastFrame::Exact => "the CPU showed no frame (the first needed the GPU)",
                            };
                            eprintln!("rune: cpu boot drift: none to count, {why}");
                            free_later(dib);
                        }
                        None => free_later(dib),
                    }
                }
                w.native.mode = SurfaceMode::Handed { handover };
                w.presented = None;
                // What was asked for while the GPU finished its frame draws now, on the GPU.
                w.request_redraw();
                let gpu_info = std::sync::Arc::new(gpu.adapter.get_info());
                let tier = crate::render::render_tier_for_adapter(&gpu_info);
                self.native_handle.set_gpu_adapter_info(Some(gpu_info.clone()));
                self.shared.set_gpu_adapter_info(Some(gpu_info.clone()));
                {
                    let rt = self.app.rt_mut();
                    renderer.attach_text(&mut rt.text.atlas);
                    rt.set_renderer_kind(crate::RendererKind::Gpu);
                    rt.set_render_tier(Some(tier));
                    rt.set_gpu_adapter_info(Some(gpu_info));
                }
                self.sync_window_backdrop(false);
                self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Handover);
            }
            SurfaceMode::HandingOver { done: None, .. } | SurfaceMode::Gpu | SurfaceMode::Cpu { .. } | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => {}
        }
    }

    /// The GPU couldn't take over (`why`), on its `tries`th try: the window goes on, or back, to
    /// the CPU renderer, and tries again after `RETRY_AFTER`, or stays there after `TRIES` tries.
    fn fail_gpu(&mut self, why: String, tries: u8) {
        let policy = if self.is_terminal_gpu_policy() { crate::GpuLossPolicy::Terminal } else { crate::GpuLossPolicy::Recover };
        if matches!(crate::window::host::gpu_loss::decide_handover_failure(policy, tries, TRIES), crate::window::host::gpu_loss::HandoverFailureAction::LatchTerminal) {
            if let Some(w) = self.win.as_mut() && let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
                *job = GpuJob::Failed;
            }
            self.latch_loss_latch(crate::render::loss_latch::GpuFailureKind::InitFailed, why);
            return;
        }
        let msg = format!("the window stays on the CPU renderer for now (try {tries} of {TRIES}): {why}");
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            Some(self.native_handle.key()),
            &msg,
        );
        crate::marks::mark("gpu.window.failed");
        if !crate::marks::noted("gpu.window.why") { crate::marks::note("gpu.window.why", Box::leak(why.into_boxed_str())); }
        let Some(w) = self.win.as_mut() else { return };
        let permanently_failed = tries >= TRIES;
        let job = if !permanently_failed { GpuJob::Waiting { tries, retry_at: Some(crate::time::now() + RETRY_AFTER) } } else { GpuJob::Failed };
        let handing_over = matches!(w.native.mode, SurfaceMode::HandingOver { .. });
        // From a hand-over: unregister waits and drop the swap chain before replacing `mode`,
        // which drops its DirectComposition `Handover`. DWM kept the window's own content, which
        // the CPU goes on drawing.
        w.native.compositor_pace.disable();
        w.native.slot.reset();
        w.native.dxgi_present.reset();
        w.alpha = None;
        w.surface = None;
        w.swap_generation = 0;
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) = std::mem::replace(&mut w.native.mode, SurfaceMode::Gpu) else { unreachable!("only a CPU window hands over") };
        w.native.font_redraw_pending = false;
        w.native.mode = SurfaceMode::Cpu { cpu, job };
        self.frame_presented.reset();
        self.recover_wake.disconnect();
        let old_gpu = self.gpu.take().map(|(gpu, renderer)| {
            drop(renderer);
            gpu
        });
        crate::window::host::create::evict_stale_gpu_pool(&self.gpu_pool, old_gpu.as_ref());
        self.app.release_compositor_gpu();
        drop(old_gpu);
        // Its hand-over frame took the atlases' dirty rows into the renderer that just went: the
        // next try's renderer starts empty and gets them all again.
        if handing_over { crate::window::cpu_takes_atlases_back(self.app.rt_mut()); }
        self.native_handle.set_gpu_adapter_info(None);
        self.shared.set_gpu_adapter_info(None);
        {
            let rt = self.app.rt_mut();
            rt.set_renderer_kind(crate::RendererKind::Cpu);
            rt.set_gpu_adapter_info(None);
            rt.reset_shader_statuses();
            if permanently_failed {
                rt.set_render_tier(Some(crate::RenderTier::SoftwareCpu));
            }
        }
        w.request_redraw();
    }

    /// The hand-over's deadlines, at the start of a turn (`Win::handover_deadline` wakes the loop
    /// for them): a GPU thread still making the GPU is raised to normal priority, then logged as
    /// slow; a frame both renderers draw is asked for until one is, in sight or not; a GPU that
    /// doesn't finish that frame fails; a failed try is made again.
    #[doc(hidden)] pub fn watch_handover(&mut self, now: Instant) {
        if self.poll_gpu_loss() { return; }
        let input_pending = waiting::handover_work_pending(
            self.app.rt().has_pending_input(),
            self.app.rt().text.async_fallbacks_ready(),
            self.win.as_ref().is_some_and(|w| w.native.font_redraw_pending),
        );
        let Some(w) = self.win.as_mut() else { return };
        match &mut w.native.mode {
            SurfaceMode::Cpu { job: GpuJob::Building { thread, since, raised, ready, .. }, .. } => {
                if ready.is_some_and(|at| now >= at + QUIET_WAIT) { return self.gpu_ready(); }
                if !*raised && now >= *since + RAISE_AFTER {
                    *raised = true;
                    raise_priority(thread);
                    crate::marks::mark("gpu.window.raised");
                }
                if now >= *since + BUILD_SLOW { crate::marks::mark("gpu.window.slow"); }
            }
            SurfaceMode::HandingOver { done: None, since, nudged, tries, paused, .. } => match waiting_turn(now, *since, *nudged, *paused, input_pending) {
                WaitingTurn::Fail => {
                    let tries = *tries;
                    self.fail_gpu(format!("no frame could be drawn by both renderers in {} s", FINISH_LIMIT.as_secs()), tries);
                }
                WaitingTurn::Resume => {
                    (*paused, *since, *nudged) = (false, now, Some(now));
                    w.request_redraw();
                }
                WaitingTurn::Nudge => {
                    *nudged = Some(now);
                    crate::marks::mark("gpu.window.nudged");
                    w.request_redraw();
                }
                WaitingTurn::Wait => {}
            },
            SurfaceMode::HandingOver { done: Some((_, at)), tries, .. } => {
                if now < *at + FINISH_LIMIT { return; }
                let tries = *tries;
                self.fail_gpu(format!("the GPU didn't finish the hand-over frame in {} s", FINISH_LIMIT.as_secs()), tries);
            }
            SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at: Some(at), .. }, .. } => {
                if now >= *at && w.first_frame.ready() { self.cpu_idle(); }
            }
            SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at: None, .. } | GpuJob::SoftwareDeferred | GpuJob::Failed, .. }
            | SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => {}
        }
    }
}
