//! Submit the encoded window frame and record its presentation.

use super::*;

#[allow(unsafe_code)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn submit_and_present_window(
    host: &mut Host,
    prepared: PreparedWindowFrame,
    looped: Option<&Vec<u32>>,
    profile: &mut FrameProfile,
    encoded: &mut Option<Instant>,
    drawable: &mut Option<u64>,
    present_returned: &mut Option<Instant>,
    encoded_present_frame_id_out: &mut Option<crate::present::FrameId>,
    #[cfg(target_os = "macos")] transactional: bool,
    info: &StepInfo,
) -> Instant {
    // macOS: the first frame of a window already on screen is taken as finished when it is
    // presented. The GPU takes 9,000 to 18,000 µs over it (an M4's, by the command buffer's own
    // GPU times), and the UI thread has AppKit's launch work, the next frame and input to get
    // to meanwhile. A frame a hidden window prepares still waits for the GPU: a reveal shows it.
    #[cfg(target_os = "macos")]
    let launcher = host.launcher();
    #[cfg(target_os = "macos")]
    let shown_frame = !(launcher && !host.life.shown());
    #[cfg(target_os = "macos")]
    let waits = launcher
        || !host.life.shown()
        || std::env::var_os("RUNE_FIRST_FRAME_WAITS").is_some();
    #[cfg(not(target_os = "macos"))]
    let waits = true;
    // Unpack so `frame` (the live `wgpu::SurfaceTexture`) can always be dropped BEFORE any
    // terminal surface/GPU teardown runs (`note_frame_texture_released`).
    let PreparedWindowFrame {
        frame,
        view,
        #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(unused_mut))]
        mut encoder,
        size,
        whole_why,
        present_rect,
        mut capture,
        encoded_present_frame_id,
        pose_only,
        ..
    } = prepared;
    if host.poll_device_for_terminal_loss()
        || host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost())
    {
        crate::window::host::draw::gpu_telemetry::on_gpu_submit_aborted(host);
        if let Some(fid) = encoded_present_frame_id {
            host.retire_failed_retained_frame(
                fid,
                pose_only,
                crate::present::PoseRejectReason::SurfaceOrDeviceLost,
            );
        }
        *encoded_present_frame_id_out = None;
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| {
                host.frame_capture.send(id, res)
            });
        }
        drop((encoder, view, frame));
        host.note_frame_texture_released();
        return crate::time::now();
    }
    #[cfg(target_os = "linux")]
    let readback = {
        let (Some(l), Some((gpu, _))) = (host.win.as_mut(), host.gpu.as_mut()) else {
            crate::window::host::draw::gpu_telemetry::on_gpu_submit_aborted(host);
            if let Some(batch) = capture.take() {
                batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| {
                    host.frame_capture.send(id, res)
                });
            }
            drop((encoder, view, frame));
            host.note_frame_texture_released();
            return crate::time::now();
        };
        crate::window::linux::handover::readback(l, gpu, &mut encoder, &frame)
    };
    let Some((gpu, renderer)) = host.gpu.as_mut() else {
        crate::window::host::draw::gpu_telemetry::on_gpu_submit_aborted(host);
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| {
                host.frame_capture.send(id, res)
            });
        }
        drop((encoder, view, frame));
        host.note_frame_texture_released();
        return crate::time::now();
    };
    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    let frame_submission = {
        let _submit = StageGuard::enter(FrameStage::Submit);
        #[cfg(target_os = "windows")]
        gpu.transition_for_dx12_present(encoder.encoder_mut(), &frame.texture);
        renderer.core.submit_tracked(&gpu.queue, encoder)
    };
    #[cfg(all(target_os = "linux", not(feature = "test-gpu-noop")))]
    if frame_submission == rune_gpu::SubmissionIndex::new(0) { renderer.core.release_damage_copy(); }
    renderer.sync_confirmed_tiled_residency(&mut host.app.rt_mut().text.atlas);
    // Drop the view before checking/presenting; never call `pre_present_notify()` (which arms an
    // unfulfillable Wayland frame callback) or `queue.present()` on a lost/latched device under
    // either `Terminal` or `Recover`.
    drop(view);
    let terminal_lost = host.poll_device_for_terminal_loss();
    let gpu_lost = host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost());
    if !crate::render::loss_latch::should_present_after_submit(gpu_lost, terminal_lost) {
        if let Some(fid) = encoded_present_frame_id {
            host.retire_failed_retained_frame(
                fid,
                pose_only,
                crate::present::PoseRejectReason::SurfaceOrDeviceLost,
            );
        }
        *encoded_present_frame_id_out = None;
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| {
                host.frame_capture.send(id, res)
            });
        }
        drop(frame);
        host.note_frame_texture_released();
        return crate::time::now();
    }
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| {
                host.frame_capture.send(id, res)
            });
        }
        drop(frame);
        host.note_frame_texture_released();
        return crate::time::now();
    };
    if let Some(batch) = capture.take() {
        batch.spawn_native(gpu.clone(), host.frame_capture.sink());
    }
    profile.mark_submitted();
    crate::marks::mark_once(&FIRST_ENCODED, "frame.first.encoded");
    *encoded = crate::frame::encoded::stamp_encoded(&mut host.frame_reports, renderer);
    let (mut present_stage, present_wd) = (StageGuard::enter(FrameStage::Present), crate::watchdog::enter_present());
    l.window.pre_present_notify();
    #[cfg(target_os = "macos")]
    {
        let rt = host.app.rt();
        let (draws, scale) = crate::window::shell_hooks::system_material_present_draws(rt);
        let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(rt);
        let (dc_draws, caret_draws, rt_clock) = (rt.paint.host_dot_cycles(), rt.paint.host_carets(), rt.clock);
        let dc_color = crate::platform::macos::dot_cycle::DotCycleColorConfig {
            color_space: host.macos_window.color_space,
            wide_color: crate::window::is_wide_color_config(&l.config),
        };
        if drawable.is_none() && l.native.present.is_some() {
            let late_after = shown_frame
                && (rt.has_pending_after_presented()
                    || rt.wants_present_feedback()
                    || host.after_presented.has_pending_drawable());
            let late_obs = host.frame_reports.obs_fast_path_target().is_some();
            if (late_after || late_obs || host.frame_presented.wanted())
                && let Some(log) = l.native.present_log.as_ref()
                && let Some(seq) =
                    crate::frame::present_time::metal::attach_presented_handler(&frame, log.clone())
            {
                if late_after {
                    log.set_after_presented_active(true);
                }
                if late_obs {
                    if let Some(p) = l.native.pacing.as_ref() {
                        log.set_expected_period(p.hw_period());
                    }
                    log.set_obs_active(true);
                }
                *drawable = Some(seq);
            }
        }
        let native = &mut l.native;
        let caret_was_failed = native.carets.setup_failed();
        native
            .dot_cycles
            .present(dc_draws, scale, dc_color, rt_clock, || {
                native
                    .carets
                    .present(caret_draws, scale, dc_color, rt_clock, || {
                        native.native_views.present(nv_draws, scale, || {
                            native
                                .materials
                                .present(draws, scale, || gpu.queue.present(frame))
                        })
                    })
            });
        if !caret_was_failed && native.carets.setup_failed() {
            let rt = host.app.rt_mut();
            rt.paint.set_native_carets(false);
            rt.commit.dirty = true;
            l.window.request_redraw();
        }
    }
    #[cfg(target_os = "windows")]
    if !gpu.forces_whole_frames()
        && !renderer.core.retained_damage_policy().is_disabled()
        && !l.compositor_forces_whole_present()
        && let (Some(rects), Some(surface)) = (&present_rect, l.surface.as_ref())
    {
        if let Some([left, top, right, bottom]) = coalesce_dx12_present_rects(rects.as_slice()) {
            surface.set_present_rects(&[rune_win32::Win32::Foundation::RECT {
                left,
                top,
                right,
                bottom,
            }]);
        } else {
            let mut buf = [rune_win32::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            }; crate::render::MAX_RECTS];
            let count = rects.len().min(buf.len());
            for (d, &[left, top, right, bottom]) in buf.iter_mut().zip(rects.as_slice()) {
                *d = rune_win32::Win32::Foundation::RECT {
                    left,
                    top,
                    right,
                    bottom,
                };
            }
            surface.set_present_rects(&buf[..count]);
        }
    }
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    if host.wayland && !(cfg!(all(target_os = "linux", not(feature = "test-gpu-noop"))) && frame_submission == rune_gpu::SubmissionIndex::new(0))
        && let (Some(rects), Some(surface)) = (&present_rect, l.surface.as_ref())
    {
        damage::vulkan_present::set_present_rects(surface, rects);
    }
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    if host.wayland
        && let Some(blur) = l.native.wayland_backdrop.as_mut()
    {
        let rt = host.app.rt();
        blur.sync_frame_materials(
            host.window_backdrop,
            host.options.transparent,
            l.surface.is_some().then_some(l.config.alpha_mode),
            false,
            (l.config.width, l.config.height),
            rt.window_scale(),
            rt.paint.wayland_material_blurs(),
            rt.paint.has_materials(),
            false,
        );
    }
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    if host.wayland
        && (host.frame_presented.wanted()
            || host.app.rt().has_pending_after_presented()
            || host.after_presented.has_pending_wayland_presentation()
            || host.app.rt().wants_present_feedback())
    {
        if l.native.wayland_present.is_none() && !l.native.wayland_present_probed {
            l.native.wayland_present_probed = true;
            l.native.wayland_present =
                crate::platform::wayland::presentation::SurfacePresentation::for_window(&l.window);
        }
        if let Some(wp) = l.native.wayland_present.as_mut() {
            *drawable = wp.request_feedback();
        }
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    )))]
    let _ = drawable;
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    {
        let (nv_draws, nv_scale) = crate::window::shell_hooks::native_view_present_draws(host.app.rt());
        let nv_key = (l.window.id(), l.swap_generation());
        let nv_empty = nv_draws.is_empty();
        if native_views_need_sync(nv_key, nv_empty) {
            l.native.native_views.sync(&l.window, nv_draws, nv_scale);
            record_native_views_synced(nv_key, nv_empty);
        }
    }
    #[cfg(target_os = "windows")]
    let mut under_dcomp_dirty = false;
    #[cfg(target_os = "windows")]
    {
        let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(host.app.rt());
        let nv_key = (l.window.id(), l.swap_generation());
        let nv_empty = nv_draws.is_empty() && !l.native.native_views.has_active_under_visuals();
        if native_views_need_sync(nv_key, nv_empty)
            && let Some(hwnd) = crate::platform::win32::hwnd(&l.window)
        {
            let native = &mut l.native;
            under_dcomp_dirty = native.native_views.sync_with_handover(
                hwnd,
                nv_draws,
                native.mode.handover(),
                true,
            );
            let empty_after =
                nv_draws.is_empty() && !native.native_views.has_active_under_visuals();
            record_native_views_synced(nv_key, empty_after);
        }
    }
    #[cfg(target_os = "windows")]
    let want_dxgi_feedback = host.frame_presented.wanted()
        || host.app.rt().has_pending_after_presented()
        || host.app.rt().wants_present_feedback();
    #[cfg(target_os = "windows")]
    if l.surface.as_ref().is_some_and(rune_gpu::Surface::take_present_count_untracked) {
        l.native.dxgi_present.note_untracked_present();
    }
    #[cfg(target_os = "windows")]
    let offload_dx12 = crate::frame::present_worker::Win32PresentOffload {
        sync_env_forced: crate::frame::present_worker::win32_sync_present_forced(),
        is_dx12: gpu.backend() == rune_gpu::Backend::Dx12,
        uncovered: host.life.uncovered(),
        minimized: l.minimized(),
        first_frame_ready: l.first_frame.ready(),
        cloak_held: l.native.cloak.held(),
        materials_active: {
            #[cfg(feature = "windows-system-material")]
            { l.native.materials.has_host() }
            #[cfg(not(feature = "windows-system-material"))]
            { false }
        },
        compositor_pace_enabled: l.native.compositor_pace.is_enabled(),
        rebinding: matches!(l.native.mode, handover::SurfaceMode::Rebinding { .. }),
        under_dcomp_commit_pending: under_dcomp_dirty
            || l.native.under_dcomp_pending_commit.is_some(),
        resize_sync_leaving: l.native.resize_sync.is_leaving(),
        feedback_needs_sync_seed: want_dxgi_feedback
            && !l.native.dxgi_present.can_record_pending_present(),
    }
    .eligible();
    #[cfg(target_os = "windows")] let is_plain_hwnd_flip = l.native.note_gpu_present_dispatch(l.surface.as_ref());
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    let (materials_ok, offloaded_present) = {
        let rt = host.app.rt();
        let draws = crate::window::shell_hooks::system_material_windows_present_draws(rt);
        let dark = rt.env.system_dark;
        let mut offloaded = false;
        let native = &mut l.native;
        let materials_ok = native
            .materials
            .present(draws, dark, native.mode.handover_mut(), || {
                offloaded = crate::frame::present_worker::dispatch_win32_present(
                    &gpu.queue,
                    frame,
                    &mut native.present,
                    offload_dx12,
                );
            });
        (materials_ok, offloaded)
    };
    #[cfg(all(target_os = "windows", not(feature = "windows-system-material")))]
    let offloaded_present = crate::frame::present_worker::dispatch_win32_present(
        &gpu.queue,
        frame,
        &mut l.native.present,
        offload_dx12,
    );
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    gpu.queue.present(frame);
    if l.surface.as_ref().is_some_and(rune_gpu::Surface::take_present_uncommitted) { l.window.cancel_present_notify(); l.window.request_redraw(); renderer.core.disarm_damage(); }
    present_stage.end(); drop(present_wd);
    // `frame` has been consumed by `queue.present`: mark released before any post-present polls.
    host.note_frame_texture_released();
    *present_returned = host.frame_reports.stamp();
    let (Some(l), Some((gpu, _))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        return crate::time::now();
    };
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    if !host.wayland {
        crate::platform::x11::resize_sync::ack_after_present(&l.window);
    }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    if !materials_ok {
        host.app.rt_mut().paint.set_windows_acrylic_materials(false);
        l.request_redraw();
    }
    // A window that opened on the CPU is the GPU's from this frame (`linux::handover`).
    #[cfg(target_os = "linux")]
    crate::window::linux::handover::handed(l, gpu, readback);
    #[cfg(target_os = "windows")]
    l.native.note_gpu_presented(l.surface.as_ref(), is_plain_hwnd_flip);
    #[cfg(target_os = "windows")]
    if want_dxgi_feedback
        && !gpu.is_lost()
        && let Some(surface) = l.surface.as_ref()
    {
        let hz = crate::window::host::draw::display_hz(l);
        *drawable = if offloaded_present {
            l.native.dxgi_present.record_pending_present(crate::time::now(), hz)
        } else {
            l.native.dxgi_present.record_present(surface, crate::time::now(), hz)
        };
    } else {
        l.native.dxgi_present.note_untracked_present();
    }
    let mut idle_wait = FrameIdleWait::default();
    #[cfg(target_os = "windows")]
    let mut terminal_commit_error = None;
    // A swap chain made again on a handed-over window's visual takes over now (`cpu_frame`).
    #[cfg(target_os = "windows")]
    if matches!(l.native.mode, handover::SurfaceMode::Rebinding { .. })
        && idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        )
        && let handover::SurfaceMode::Rebinding { handover } = std::mem::take(&mut l.native.mode)
    {
        under_dcomp_dirty = false;
        l.native.under_dcomp_pending_commit = None;
        if let Err(error) = handover.commit() {
            let msg = format!("the window's new swap chain couldn't take over: {error}");
            terminal_commit_error = crate::window::host::create::handle_rebind_commit_failure(
                l,
                handover,
                host.terminal_loss.is_terminal(),
                error,
            );
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                Some(host.native_handle.key()),
                &msg,
            );
        } else {
            l.native.mode = handover::SurfaceMode::Handed { handover };
        }
    }
    #[cfg(target_os = "windows")]
    if should_commit_dirty_under_dcomp(
        &mut l.native.under_dcomp_pending_commit,
        under_dcomp_dirty,
        matches!(l.native.mode, handover::SurfaceMode::Rebinding { .. }),
        l.native.mode.handover().map(|h| h.generation()),
        || {
            let poll = rune_gpu::PollType::Wait { submission_index: Some(frame_submission.clone()), timeout: None };
            idle_wait.wait_submission_live(|| rune_gpu::health::poll(&gpu.device, poll), || gpu.is_lost())
        },
    ) && let Some(handover) = l.native.mode.handover()
    {
        handover.commit().ok();
    }
    // Synchronized drag resize exit (`RUNE_RESIZE_SYNC=1`): once this normal flip-model frame
    // finishes on the GPU, re-attach DirectComposition and free drag resources.
    #[cfg(target_os = "windows")]
    let drag_exit_completed = if l.native.resize_sync.is_leaving() {
        Some(idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        ))
    } else {
        None
    };
    // The frame landed with this present; later ones needn't wait for a transaction.
    #[cfg(target_os = "macos")]
    if !FrameMove::moving(&host.frame_move) {
        l.present_with_transaction(false);
    }
    if !l.first_frame.ready() && !waits && l.first_frame.deadline().is_none() {
        if !gpu.is_lost() {
            l.first_frame.gpu_done();
            gpu.queue
                .on_submitted_work_done(|| crate::marks::mark("frame.first.gpu_done"));
        }
    } else if !l.first_frame.ready()
        && idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        )
    {
        l.first_frame.gpu_done();
        crate::marks::mark("frame.first.gpu_done");
        #[cfg(target_os = "windows")]
        crate::platform::win32::unidle_d3d_threads_soon();
    }
    // The window shows once the GPU has finished a frame matching its current size.
    #[cfg(target_os = "windows")]
    if l.surface_ok
        && l.native.cloak.held()
        && {
            let inner = l.window.inner_size();
            crate::platform::win32::Cloak::size_matches(
                (l.config.width, l.config.height),
                (inner.width, inner.height),
                crate::window::surface::max_surface_dim(Some(gpu)),
            )
        }
        && idle_wait.wait_live(
            || rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()),
            || gpu.is_lost(),
        )
    {
        l.native
            .cloak
            .lift(&l.window, host.native_handle.is_concealed());
        crate::marks::mark("window.shown");
    }
    // The frame reached the screen only if the device stayed alive through submit, present, and
    // any synchronous wait above; a lost frame must keep `surface_retries` moving toward GiveUp.
    let present_ok =
        finalize_present_retries(gpu.is_lost() || !l.surface_ok, &mut l.surface_retries);
    if present_ok {
        if pose_only && let Some(fid) = encoded_present_frame_id {
            host.note_retained_pose_submit_succeeded(fid);
        }
        *encoded_present_frame_id_out = encoded_present_frame_id;
    } else {
        l.window.cancel_present_notify();
        if !host.terminal_loss.is_terminal() && l.surface_retries.loss_retry(crate::time::now(), crate::render::Gpu::env_fallback_policy(), crate::gpu::fallback::software_fallback_available()).is_some() { l.window.request_redraw(); }
        if let Some(fid) = encoded_present_frame_id {
            host.retire_failed_retained_frame(
                fid,
                pose_only,
                crate::present::PoseRejectReason::SurfaceOrDeviceLost,
            );
        }
        *encoded_present_frame_id_out = None;
    }
    #[cfg(target_os = "windows")]
    if let Some(reason) = terminal_commit_error {
        host.fail_terminal_rebind_commit(reason);
        return crate::time::now();
    }
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        return crate::time::now();
    };
    if present_ok {
        #[cfg(all(target_os = "windows", feature = "media"))]
        {
            if l.native.video_layers.has_retiring_visual() {
                l.wait_present_worker();
            }
            l.native
                .video_layers
                .drawn(l.native.mode.handover(), |key| {
                    renderer.surface_drew_isolated(key)
                });
        }
        l.note_gpu_frame_presented(host.app.rt().text.async_fallbacks_unresolved());
        #[cfg(target_os = "macos")]
        if let Some(shadow) = &l.native.shadow {
            shadow.presented(transactional);
        }
        renderer.warm_effects(&gpu.device);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        crate::render::flush_pipeline_cache_async(&gpu.device);
        let damage = present_rect.as_deref().map(|rects| {
            if l.damage.synthetic_present && whole_why.is_none() {
                &[][..]
            } else {
                rects
            }
        });
        submit_gpu_subtree_captures(host);
        host.app
            .rt_mut()
            .record_gpu_present_damage(present_rect.as_deref(), whole_why);
        crate::window::host::draw::gpu_telemetry::on_gpu_frame_presented(
            host, damage, whole_why, size,
        );
    } else {
        crate::render::runtime_hooks::fail_gpu_subtree_captures(
            host.app.rt_mut(),
            &mut host.subtree_readbacks,
            "GPU device lost",
        );
    }
    #[cfg(feature = "frame-profile")]
    profile.build_frame(
        host,
        info.animating,
        looped,
        present_rect.map(|r| r.to_vec()),
    );
    #[cfg(not(feature = "frame-profile"))]
    let _ = (looped, info);
    #[cfg(target_os = "windows")]
    if let Some(completed) = drag_exit_completed {
        host.finish_resize_sync_exit_frame(completed);
    }
    crate::time::now()
}

/// Maximum absolute extra pixel area (`<= 4096 px²`) tolerated when collapsing a multi-rect DX12
/// `Present1` list into a single bounding `RECT`.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const PRESENT_UNION_MAX_SMALL_WASTE_PX: u64 = 4096;

/// Computes exact union (covered) pixel area for non-empty `[l, t, r, b]` rectangles.
///
/// Pairwise disjoint lists return `sum_area` with zero allocations; overlapping lists fall back
/// to an exact X-interval sweep so duplicate or overlapping rects never understate union waste.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
fn covered_rect_area(rects: &[[i32; 4]], sum_area: u64) -> u64 {
    let mut overlaps = false;
    'outer: for (i, &[al, at, ar, ab]) in rects.iter().enumerate() {
        if ar <= al || ab <= at {
            continue;
        }
        for &[bl, bt, br, bb] in &rects[i + 1..] {
            if br <= bl || bb <= bt {
                continue;
            }
            if al < br && bl < ar && at < bb && bt < ab {
                overlaps = true;
                break 'outer;
            }
        }
    }
    if !overlaps {
        return sum_area;
    }
    let mut xs = Vec::with_capacity(rects.len() * 2);
    for &[l, t, r, b] in rects {
        if r > l && b > t {
            xs.push(l);
            xs.push(r);
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut xs, |a, b| a < b);
    xs.dedup();
    let mut ys: Vec<(i32, i32)> = Vec::with_capacity(rects.len());
    let mut covered = 0u64;
    for pair in xs.windows(2) {
        let (x0, x1) = (pair[0], pair[1]);
        if x1 <= x0 {
            continue;
        }
        ys.clear();
        for &[l, t, r, b] in rects {
            if r > l && b > t && l <= x0 && r >= x1 {
                ys.push((t, b));
            }
        }
        if ys.is_empty() {
            continue;
        }
        rune_core::sort::small_sort_unstable_by(&mut ys, |a, b| a < b);
        let mut strip_h = 0u64;
        let (mut cur_t, mut cur_b) = ys[0];
        for &(t, b) in &ys[1..] {
            if t <= cur_b {
                cur_b = cur_b.max(b);
            } else {
                strip_h = strip_h.saturating_add(u64::from(cur_b.abs_diff(cur_t)));
                cur_t = t;
                cur_b = b;
            }
        }
        strip_h = strip_h.saturating_add(u64::from(cur_b.abs_diff(cur_t)));
        covered = covered.saturating_add(u64::from(x1.abs_diff(x0)).saturating_mul(strip_h));
    }
    covered
}

/// Returns `Some([left, top, right, bottom])` when `rects.len() > 1` and collapsing all dirty
/// rectangles into their bounding box adds negligible area (`<= 25%` relative overhead or
/// `<= PRESENT_UNION_MAX_SMALL_WASTE_PX` absolute waste over the true covered area). Returns
/// `None` for empty/single-rect lists or widely separated rects where per-rect `Present1` saves
/// compositor bandwidth.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn coalesce_dx12_present_rects(rects: &[[i32; 4]]) -> Option<[i32; 4]> {
    if rects.len() <= 1 {
        return None;
    }
    let mut min_l = i32::MAX;
    let mut min_t = i32::MAX;
    let mut max_r = i32::MIN;
    let mut max_b = i32::MIN;
    let mut sum_area = 0u64;
    let mut non_empty = 0usize;
    for &[l, t, r, b] in rects {
        if r <= l || b <= t {
            continue;
        }
        non_empty += 1;
        min_l = min_l.min(l);
        min_t = min_t.min(t);
        max_r = max_r.max(r);
        max_b = max_b.max(b);
        let w = u64::from(r.abs_diff(l));
        let h = u64::from(b.abs_diff(t));
        sum_area = sum_area.saturating_add(w.saturating_mul(h));
    }
    if non_empty == 0 {
        return None;
    }
    let covered = covered_rect_area(rects, sum_area);
    let union_area = u64::from(max_r.abs_diff(min_l)).saturating_mul(u64::from(max_b.abs_diff(min_t)));
    let waste = union_area.saturating_sub(covered);
    if waste <= PRESENT_UNION_MAX_SMALL_WASTE_PX || waste <= covered / 4 {
        Some([min_l, min_t, max_r, max_b])
    } else {
        None
    }
}

/// Bounded per-window cache tracking which `(WindowId, swap_generation)` keys have completed a
/// clean empty `native_views.sync(...)` so steady empty frames skip `hwnd()`/`IsWindow()` and
/// `native_views.sync(...)`. Callers must invoke [`Self::record_synced`] strictly after `sync`
/// succeeds so a missing `HWND` or aborted sync never falsely latches empty state.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
    test, feature = "test-hooks"
))]
#[doc(hidden)] pub struct NativeViewEmptyCache<K> {
    #[doc(hidden)] pub empty_synced: std::collections::VecDeque<K>,
    #[doc(hidden)] pub cap: usize,
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
    test, feature = "test-hooks"
))]
impl<K: Copy + PartialEq> NativeViewEmptyCache<K> {
    #[doc(hidden)] pub const fn new(cap: usize) -> Self {
        Self { empty_synced: std::collections::VecDeque::new(), cap }
    }

    /// Returns `true` when `native_views.sync` must run for `key`, and `false` only when both
    /// the previously completed sync and current frame for `key` are empty.
    #[inline]
    #[doc(hidden)] pub fn needs_sync(&self, key: K, current_empty: bool) -> bool {
        !current_empty || !self.empty_synced.contains(&key)
    }

    /// Latches or clears `key` strictly after `native_views.sync(...)` completes cleanly.
    #[inline]
    #[doc(hidden)] pub fn record_synced(&mut self, key: K, current_empty: bool) {
        if current_empty {
            if !self.empty_synced.contains(&key) && self.cap > 0 {
                if self.empty_synced.len() >= self.cap {
                    self.empty_synced.pop_front();
                }
                self.empty_synced.push_back(key);
            }
        } else if let Some(pos) = self.empty_synced.iter().position(|k| *k == key) {
            self.empty_synced.swap_remove_back(pos);
        }
    }
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
const DEFAULT_NATIVE_VIEW_CACHE_CAP: usize = 64;

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
thread_local! {
    static NATIVE_VIEW_EMPTY_CACHE: std::cell::RefCell<
        NativeViewEmptyCache<(winit::window::WindowId, u64)>,
    > = const {
        std::cell::RefCell::new(NativeViewEmptyCache::new(DEFAULT_NATIVE_VIEW_CACHE_CAP))
    };
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[inline]
fn native_views_need_sync(key: (winit::window::WindowId, u64), current_empty: bool) -> bool {
    NATIVE_VIEW_EMPTY_CACHE.with(|cache| cache.borrow().needs_sync(key, current_empty))
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[inline]
fn record_native_views_synced(key: (winit::window::WindowId, u64), current_empty: bool) {
    NATIVE_VIEW_EMPTY_CACHE.with(|cache| cache.borrow_mut().record_synced(key, current_empty));
}

/// Per-frame memo of synchronous GPU drain polls after submit/present so sequential post-present
/// gates poll the device at most once per wait scope in the same frame.
#[derive(Default)]
#[doc(hidden)] pub struct FrameIdleWait {
    #[doc(hidden)] pub polled_ok: Option<bool>,
    #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
    #[doc(hidden)] pub submission_ok: Option<bool>,
}

#[doc(hidden)] pub type PollOut = Result<rune_gpu::PollStatus, rune_gpu::health::PollFailed>;

impl FrameIdleWait {
    fn latch_lost(&mut self) -> bool {
        self.polled_ok = Some(false);
        #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
        { self.submission_ok = Some(false); }
        false
    }

    #[doc(hidden)] pub fn wait_live(&mut self, poll: impl FnOnce() -> PollOut, is_lost: impl FnOnce() -> bool) -> bool {
        let ok = *self.polled_ok.get_or_insert_with(|| super::super::draw::settle::should_commit_rebind(&poll(), false));
        if ok && !is_lost() { true } else { self.latch_lost() }
    }

    #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_submission_live(&mut self, poll: impl FnOnce() -> PollOut, is_lost: impl FnOnce() -> bool) -> bool {
        let ok = self.polled_ok.unwrap_or_else(|| {
            *self.submission_ok.get_or_insert_with(|| super::super::draw::settle::should_commit_rebind(&poll(), false))
        });
        if ok && !is_lost() { true } else { self.latch_lost() }
    }
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn should_commit_dirty_under_dcomp(
    pending_commit: &mut Option<u64>, sync_dirty: bool, is_rebinding: bool,
    handover_gen: Option<u64>, wait_submission_live: impl FnOnce() -> bool,
) -> bool {
    let Some(hgen) = handover_gen else { *pending_commit = None; return false; };
    if *pending_commit != Some(hgen) { *pending_commit = sync_dirty.then_some(hgen); }
    if *pending_commit != Some(hgen) || is_rebinding { return false; }
    let ok = wait_submission_live();
    if ok { *pending_commit = None; }
    ok
}
