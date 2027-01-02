//! An overlay frame's step and draw: the post-step checks and reacquire, the render, submit and present, and the settle.

use super::*;
#[cfg(any(test, feature = "test-hooks", target_os = "macos", all(target_os = "windows", feature = "windows-system-material")))]
use crate::window::DriverBridge;
use crate::frame::host_step::{
    FrameHost, PostStepCheck, ReacquireReason, RenderPrep, StepInfo, create_frame_encoder, draw_ui,
    flat_fallback_spatial_nodes, prepare_gpu_resources, spatial_forces_whole_frame,
};

/// Whether an overlay frame must skip loop partial-damage arming and incremental present damage.
#[inline]
#[doc(hidden)] pub fn overlay_requires_whole_frame(
    has_alpha: bool,
    images_changed: bool,
    has_compositor: bool,
    gpu_forces_whole: bool,
    had_non_identity_spatial: bool,
    cur_non_identity_spatial: bool,
    renderer_non_identity_spatial: bool,
) -> bool {
    has_alpha
        || images_changed
        || has_compositor
        || gpu_forces_whole
        || spatial_forces_whole_frame(
            had_non_identity_spatial,
            cur_non_identity_spatial,
            renderer_non_identity_spatial,
            false,
        )
}

#[inline]
#[doc(hidden)] pub fn post_step_check(overlay: &mut OverlayFrame<'_>, _info: &mut StepInfo) -> PostStepCheck {
    if overlay.core.poll_terminal_gpu_loss(overlay.app) {
        return PostStepCheck::Keep;
    }
    if !overlay.content_resized && let Some(next) = overlay.core.take_live_fit_resize(overlay.app.rt_mut()) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        match overlay.core.wayland_request_content_resize(next) {
            super::sizing::WaylandContentResize::Hold => return PostStepCheck::Hold,
            super::sizing::WaylandContentResize::Unchanged => {
                overlay.content_resized = true;
            }
            super::sizing::WaylandContentResize::NotLayer => {
                overlay.content_resized = true;
                overlay.pending_content_size = Some(next);
                return PostStepCheck::Reacquire(ReacquireReason::ContentResize);
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            overlay.content_resized = true;
            overlay.pending_content_size = Some(next);
            return PostStepCheck::Reacquire(ReacquireReason::ContentResize);
        }
    }
    #[cfg(target_os = "macos")]
    if !overlay.materials_checked {
        overlay.materials_checked = true;
        if let Some(live) = overlay.core.surface.live_mut() {
            let Backing::Window(window) = &live.backing;
            let (nv_draws, nv_scale) = crate::window::shell_hooks::native_view_present_draws(overlay.app.rt());
            let mat_re = live.materials.update(overlay.app.rt().transparent, !overlay.app.rt().system_materials().is_empty(), window, &live.surface);
            let nv_re = live.native_views.update_draws(nv_draws, nv_scale, window, &live.surface);
            if mat_re | nv_re {
                return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
            }
        }
    }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    if !overlay.materials_checked {
        overlay.materials_checked = true;
        let device_type = overlay.core.gpu.as_ref().map(|gpu| gpu.adapter.get_info().device_type);
        let window_backdrop = overlay.app.rt().window_backdrop();
        let found = !overlay.app.rt().paint.windows_material_draws().is_empty();
        let has_native_views = !overlay.app.rt().native_views().is_empty();
        let high_contrast = overlay.app.rt().system_contrast().is_some();
        if let Some(live) = overlay.core.surface.live_mut()
            && (found || live.materials.native())
        {
            let hwnd = live.backing.window().and_then(|w| crate::platform::win32::hwnd(w)).map(|h| h as isize);
            let frame = crate::window::shell_hooks::WindowsMaterialFrame {
                transparent: true,
                build: crate::platform::win32::dark_mode::windows_build(),
                swapchain: crate::render::Gpu::dx12_swapchain_kind(),
                alpha_mode: Some(live.config.alpha_mode),
                cpu_painter: false,
                renderer_kind: overlay.app.rt().renderer_kind(),
                device_type,
                window_backdrop,
                has_handover: live.handover.is_some(),
                composition_topmost: false,
                has_native_views,
                high_contrast,
            };
            if crate::window::shell_hooks::system_material_windows_update(
                &mut live.materials,
                hwnd,
                frame,
                found,
                live.handover.as_mut(),
            ) {
                return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
            }
        }
    }
    if overlay.needs_reblend() {
        return PostStepCheck::Reacquire(ReacquireReason::Reblend);
    }
    #[cfg(target_os = "macos")]
    if overlay.needs_copy_src_upgrade() {
        return PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage);
    }
    PostStepCheck::Keep
}


#[inline]
#[doc(hidden)] pub fn prepare_reacquire(overlay: &mut OverlayFrame<'_>, reason: ReacquireReason, info: &mut StepInfo) -> bool {
    if overlay.core.poll_terminal_gpu_loss(overlay.app) {
        return false;
    }
    match reason {
        #[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
        ReacquireReason::NativeMaterials => {
            // Rebuild with the updated native-materials state into a replacement drawable.
            #[cfg(target_os = "macos")]
            {
                let native = overlay.core.surface.live().is_some_and(|l| l.materials.native());
                overlay.app.rt_mut().paint.set_native_materials(native);
            }
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            {
                let native = overlay.core.surface.live().is_some_and(|l| l.materials.native());
                overlay.app.rt_mut().paint.set_windows_acrylic_materials(native);
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            overlay.app.rt_mut().paint.set_native_materials(true);
            overlay.looped = None;
            let more = overlay.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
            true
        }
        ReacquireReason::Reblend => {
            let _ = info;
            let ok = overlay.reblend_surface();
            if !ok && overlay.core.is_terminal_gpu_policy() {
                overlay.core.latch_terminal_loss_latch(
                    overlay.app,
                    crate::render::loss_latch::GpuFailureKind::SurfaceFailed,
                    "its GPU surface refused blend reconfiguration",
                );
            }
            ok
        }
        ReacquireReason::ContentResize => {
            let _ = info;
            overlay.looped = None;
            overlay.pending_content_size
                .take()
                .is_none_or(|next| overlay.core.apply_content_resize_gpu(overlay.app, overlay.event_loop, next))
        }
        #[cfg(any(
            all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
            target_vendor = "apple",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        ReacquireReason::SurfaceUsage => {
            #[cfg(target_os = "macos")]
            {
                let ok = overlay.upgrade_copy_src();
                if !ok && overlay.core.is_terminal_gpu_policy() {
                    overlay.core.latch_terminal_loss_latch(
                        overlay.app,
                        crate::render::loss_latch::GpuFailureKind::SurfaceFailed,
                        "its GPU surface refused COPY_SRC reconfiguration",
                    );
                }
                ok
            }
            #[cfg(not(target_os = "macos"))]
            { true }
        }
    }
}


#[inline]
#[doc(hidden)] pub fn on_drawable_dropped(overlay: &mut OverlayFrame<'_>) {
    overlay.core.note_frame_texture_released(overlay.app);
}


#[inline]
#[doc(hidden)] pub fn on_missed(overlay: &mut OverlayFrame<'_>, missed: crate::window::Missed, stepped: bool) {
    overlay.core.acquire_missed(overlay.app, missed, overlay.paced, overlay.prewarm, stepped);
    overlay.more = false;
}


#[inline]
#[doc(hidden)] pub fn sync_after_step(overlay: &mut OverlayFrame<'_>, info: &mut StepInfo) {
    let now = overlay.now.unwrap_or_else(crate::time::now);
    info.update_ms = if overlay.app.has_compositor() { now.elapsed().as_secs_f64() * 1000.0 } else { 0.0 };
    if let Some(backdrop) = overlay.app.rt_mut().host.window_backdrop_request.take() {
        overlay.core.window_backdrop = backdrop;
        overlay.core.sync_window_backdrop(overlay.app.rt_mut(), false);
    }
    overlay.core.take_window_requests(overlay.app.rt_mut());
    overlay.core.begin_drag_out(overlay.app.rt_mut());
    overlay.core.sync_drop_feedback(overlay.app.rt_mut());
    overlay.core.clipboard.flush_core(overlay.app.rt_mut());
    overlay.core.sync_ime(overlay.app);
    // Publish the geometry just rendered, never a layout cached from the preceding frame.
    overlay.core.publish_regions(overlay.app.rt());
    #[cfg(target_os = "macos")]
    overlay.record_copy_src_usage();
}


#[inline]
#[doc(hidden)] pub fn prepare_render(overlay: &mut OverlayFrame<'_>, drawable: rune_gpu::SurfaceTexture, _info: &mut StepInfo) -> RenderPrep<PreparedOverlayFrame> {
    let (Some(live), Some(renderer), Some(gpu)) = (
        overlay.core.surface.live_mut(),
        overlay.core.renderer.as_mut(),
        overlay.core.gpu.as_ref(),
    ) else {
        unreachable!("overlay surface, renderer and gpu live across frame");
    };
    let target_format = crate::window::blend_target(live.config.format, overlay.app.rt().srgb_blend());
    let view_format = (target_format != live.config.format).then_some(target_format);
    #[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
    let view = drawable.cached_view(view_format);
    #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop"))))]
    let view = drawable.texture.create_view(&rune_gpu::TextureViewDescriptor {
        format: view_format,
        ..Default::default()
    });
    let size = (live.config.width, live.config.height);
    let images_changed = overlay.app.rt().images.pages.iter().any(|p| p.dirty.is_some());
    renderer.core.set_collect_sampled_surfaces(!overlay.prewarm && overlay.core.frame_reports.wanted());
    let had_non_identity_spatial = renderer.has_non_identity_spatial_nodes();
    {
        let rt = overlay.app.rt_mut();
        prepare_gpu_resources(renderer, gpu, rt, size, true);
        renderer.set_spatial_nodes(flat_fallback_spatial_nodes(rt));
        let proof = rt.upload_prefix_proof(overlay.looped.is_some());
        rt.note_upload_prefix_submitted(rt.paint_count(), proof, rt.instances.len());
        renderer.next_instances_with_prefix(rt.paint_count(), overlay.looped.as_deref(), proof, &rt.instances);
    }
    let encoder = create_frame_encoder(gpu);
    // On a loop-only frame, redraw only where the loop drew into the renderer's kept frame and
    // copy or blit it into the drawable; otherwise record this frame's baseline for the next.
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    let present_input;
    #[cfg(target_os = "windows")]
    let part;
    {
        let rt = overlay.app.rt();
        let clear = [0.0; 4];
        let copy_dst = crate::render::damage_restore_via_copy(live.config.usage, gpu.backend());
        let whole = overlay_requires_whole_frame(
            live.alpha.is_some(),
            images_changed,
            overlay.app.has_compositor(),
            gpu.forces_whole_frames(),
            had_non_identity_spatial,
            rt.has_non_identity_spatial_nodes(),
            renderer.has_non_identity_spatial_nodes(),
        );
        let swap = crate::window::surface_generation(&live.surface);
        let atlas = crate::window::damage::GlyphAtlas::of(&rt.text.atlas);
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        {
            present_input = live.present_damage.as_ref().map(|_| crate::window::damage::PresentInput {
                size,
                swap,
                fade_stops: rt.fade_stops(),
                atlas,
                instances_only: !overlay.prewarm && !whole,
            });
        }
        let fade_stops = rt.fade_stops();
        #[cfg(target_os = "windows")]
        {
            part = super::damage::plan_and_arm_windows_overlay(
                live,
                renderer,
                gpu,
                rt,
                overlay.looped.as_deref(),
                size,
                clear,
                swap,
                atlas,
                fade_stops,
                copy_dst,
                whole,
                overlay.prewarm,
            );
        }
        #[cfg(not(target_os = "windows"))]
        {
            let armed = !whole && overlay.looped.as_deref().is_some_and(|p| {
                live.damage.can_patch_loop(renderer.last_instances(), &rt.instances, p, size, clear, swap, atlas, fade_stops).is_ok()
                    && renderer.arm_loop(&gpu.device, &gpu.queue, rt.paint_count(), &rt.instances, p, clear, size, live.config.format, copy_dst).is_ok()
            });
            if !armed {
                // Overlays only seed `Damage` for `can_patch_loop`; ordinary overlay frames draw whole,
                // so skip instance diffing here (`in_place = false`).
                let _ = live.damage.plan(renderer.last_instances(), &rt.instances, size, clear, swap, atlas, fade_stops, false);
            }
        }
    }
    RenderPrep::Ready(PreparedOverlayFrame {
        frame: drawable,
        view,
        encoder,
        target_format,
        size,
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        present_input,
        #[cfg(target_os = "windows")]
        part,
        #[cfg(target_os = "windows")]
        present_rect: None,
        capture: None,
    })
}


#[inline]
#[doc(hidden)] pub fn render(overlay: &mut OverlayFrame<'_>, prepared: &mut PreparedOverlayFrame, info: &StepInfo) -> bool {
    let (Some(live), Some(renderer), Some(gpu)) = (
        overlay.core.surface.live(),
        overlay.core.renderer.as_mut(),
        overlay.core.gpu.as_ref(),
    ) else {
        return false;
    };
    let target = live.alpha.as_ref().map_or(&prepared.view, |a| &a.view);
    let comp_animating = if overlay.app.has_compositor() {
        overlay.app.render_compositor(OverlayRenderArgs {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut prepared.encoder,
            target,
            format: prepared.target_format,
            size: prepared.size,
            dt: info.dt,
            update_ms: info.update_ms,
            ui: renderer,
        })
    } else {
        draw_ui(renderer, gpu, &mut prepared.encoder, target, overlay.app.rt_mut(), prepared.size, [0.0; 4]);
        false
    };
    // Check after `prepare_ui` so effects, backdrop blurs, GPU springs, non-in-place layers,
    // and active native surfaces force this (and the following) Wayland present to be whole.
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    if let Some(input) = prepared.present_input.as_mut() {
        input.instances_only &= renderer.redraws_in_place(false).is_ok();
    }
    // Every frame, so a frame drawn whole leaves the renderer's kept frame behind.
    let drawn = renderer.damage_drawn();
    #[cfg(target_os = "windows")]
    {
        prepared.present_rect =
            super::damage::resolve_windows_overlay_present_rects(drawn, prepared.part.take());
    }
    #[cfg(not(target_os = "windows"))]
    drawn.ok();
    let captures = overlay.app.rt_mut().take_frame_captures();
    if !captures.is_empty() {
        let (src_texture, can_copy) = match &live.alpha {
            Some(alpha) => (alpha.texture(), true),
            None => (&prepared.frame.texture, live.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC)),
        };
        let scale = overlay.app.rt().env.scale;
        prepared.capture = crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            &mut prepared.encoder,
            src_texture,
            can_copy,
            prepared.target_format, overlay.app.rt().srgb_blend(),
            prepared.size,
            scale,
            captures,
            &mut |id, res| overlay.core.frame_capture.send(id, res),
        );
    }

    if let Some(alpha) = &live.alpha {
        alpha.draw(&mut prepared.encoder, &prepared.view);
    }
    if overlay.core.poll_device_for_terminal_loss(overlay.app) {
        return false;
    }
    comp_animating
}


#[inline]
#[doc(hidden)] pub fn submit_and_present(overlay: &mut OverlayFrame<'_>, prepared: PreparedOverlayFrame, _info: &StepInfo) -> Instant {
    let PreparedOverlayFrame {
        frame,
        view,
        encoder,
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        present_input,
        #[cfg(target_os = "windows")]
        present_rect,
        mut capture,
        ..
    } = prepared;
    let after_presented_ids = if overlay.prewarm {
        Vec::new()
    } else {
        overlay.app.rt_mut().take_after_presented()
    };
    if overlay.core.poll_device_for_terminal_loss(overlay.app)
        || overlay.core.gpu.as_ref().is_none_or(|gpu| gpu.is_lost())
    {
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| overlay.core.frame_capture.send(id, res));
        }
        drop((encoder, view, frame));
        overlay.core.note_frame_texture_released(overlay.app);
        overlay.core.record_overlay_presented(overlay.app, after_presented_ids, None);
        if !overlay.prewarm { overlay.core.fail_waiting_after_committed(overlay.app); }
        return crate::time::now();
    }
    let terminal = overlay.core.is_terminal_gpu_policy();
    drop(view);
    // Submit synchronously first so any submit-time device loss is detected BEFORE
    // `pre_present_notify()`, `layer.request_frame()`, or `queue.present()`, and so `frame`
    // is dropped strictly before any surface teardown.
    let submitted_on_worker = if capture.is_none()
        && after_presented_ids.is_empty()
        && !overlay.core.after_committed.has_waiting_commit()
    {
        let (Some(live), Some(renderer), Some(gpu)) = (
            overlay.core.surface.live_mut(),
            overlay.core.renderer.as_mut(),
            overlay.core.gpu.as_ref(),
        ) else {
            drop((encoder, frame));
            overlay.core.note_frame_texture_released(overlay.app);
            return crate::time::now();
        };
        frame::try_submit_on_macos_worker(live, renderer, gpu, overlay.app.rt(), encoder, frame, overlay.prewarm, terminal, &mut overlay.core.on_materials)
    } else {
        Err((encoder, frame))
    };
    let (encoder, frame) = match submitted_on_worker {
        Ok(()) => {
            overlay.core.note_frame_texture_released(overlay.app);
            frame::record_presented(overlay.prewarm, overlay.app.rt().text.async_fallbacks_unresolved());
            crate::render::gpu_events::presented();
            if let (Some(renderer), Some(gpu)) = (overlay.core.renderer.as_mut(), overlay.core.gpu.as_ref())
                && !gpu.is_lost()
            {
                if overlay.prewarm {
                    renderer.warm_element_shaders(&gpu.device);
                } else {
                    renderer.warm_effects(&gpu.device);
                }
            }
            return crate::time::now();
        }
        Err(back) => back,
    };
    {
        let (Some(renderer), Some(gpu)) = (overlay.core.renderer.as_mut(), overlay.core.gpu.as_ref()) else {
            if let Some(batch) = capture.take() {
                batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| overlay.core.frame_capture.send(id, res));
            }
            drop((encoder, frame));
            overlay.core.note_frame_texture_released(overlay.app);
            overlay.core.record_overlay_presented(overlay.app, after_presented_ids, None);
            if !overlay.prewarm { overlay.core.fail_waiting_after_committed(overlay.app); }
            return crate::time::now();
        };
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let mut encoder = encoder;
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        gpu.transition_for_present(&mut encoder, &frame.texture);
        renderer.submit(&gpu.queue, encoder);
    }
    let terminal_lost = overlay.core.poll_device_for_terminal_loss(overlay.app);
    let gpu_lost = overlay.core.gpu.as_ref().is_none_or(|gpu| gpu.is_lost());
    if !crate::render::loss_latch::should_present_after_submit(gpu_lost, terminal_lost) {
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| overlay.core.frame_capture.send(id, res));
        }
        drop(frame);
        overlay.core.note_frame_texture_released(overlay.app);
        overlay.core.record_overlay_presented(overlay.app, after_presented_ids, None);
        if !overlay.prewarm { overlay.core.fail_waiting_after_committed(overlay.app); }
        return crate::time::now();
    }
    let (Some(live), Some(renderer), Some(gpu)) = (
        overlay.core.surface.live_mut(),
        overlay.core.renderer.as_mut(),
        overlay.core.gpu.as_ref(),
    ) else {
        if let Some(batch) = capture.take() {
            batch.fail(crate::CaptureError::DeviceLost, &mut |id, res| overlay.core.frame_capture.send(id, res));
        }
        drop(frame);
        overlay.core.note_frame_texture_released(overlay.app);
        overlay.core.record_overlay_presented(overlay.app, after_presented_ids, None);
        if !overlay.prewarm { overlay.core.fail_waiting_after_committed(overlay.app); }
        return crate::time::now();
    };
    if let Some(batch) = capture.take() {
        batch.spawn_native(gpu.clone(), overlay.core.frame_capture.sink());
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Backing::Layer(layer) = &live.backing
        && !layer.can_present()
    {
        drop(frame);
        overlay.core.note_frame_texture_released(overlay.app);
        overlay.core.record_overlay_presented(overlay.app, after_presented_ids, None);
        if !overlay.prewarm { overlay.core.fail_waiting_after_committed(overlay.app); }
        return crate::time::now();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let want_present_feedback = !after_presented_ids.is_empty()
        || (!overlay.prewarm && overlay.core.after_presented.has_pending_wayland_presentation());
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let want_present_feedback = !after_presented_ids.is_empty();
    let frame::PresentSubmitted {
        materials_ok,
        after_presented_wait,
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        wayland_frame_id,
    } = frame::present_submitted(
        live,
        gpu,
        overlay.app.rt(),
        overlay.core.window_backdrop,
        frame,
        overlay.prewarm,
        want_present_feedback,
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        present_input,
        #[cfg(target_os = "windows")]
        present_rect,
        &mut overlay.core.on_materials,
    );
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Backing::Layer(layer) = &mut live.backing {
        layer.note_presented();
    }
    #[cfg(target_os = "windows")]
    live.slot.presented_surface(Some(&live.surface));
    frame::record_presented(overlay.prewarm, overlay.app.rt().text.async_fallbacks_unresolved());
    crate::render::gpu_events::presented();
    let committed_ok = materials_ok && !gpu.is_lost();
    if !gpu.is_lost() {
        if overlay.prewarm {
            renderer.warm_element_shaders(&gpu.device);
        } else {
            renderer.warm_effects(&gpu.device);
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            crate::render::flush_pipeline_cache_async(&gpu.device);
        }
    }
    // `frame` was consumed by `queue.present`: release texture tracking before post-present poll.
    overlay.core.note_frame_texture_released(overlay.app);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if !overlay.core.has_staged_live_layer_geometry() {
        overlay.core.clear_staged_frame_wait();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if !overlay.prewarm {
        if let Some(crate::frame::after_presented::WaitKind::WaylandPresentation(seq)) = after_presented_wait {
            overlay.core.after_presented.rearm_wayland_presentation(seq);
        }
        if let Some(frame_id) = wayland_frame_id {
            overlay.core.after_presented.rearm_wayland_frame(frame_id);
        }
    }
    overlay.core.record_overlay_presented(overlay.app, after_presented_ids, after_presented_wait);
    if terminal {
        let _ = overlay.core.poll_device_for_terminal_loss(overlay.app);
    }
    overlay.core.note_overlay_committed(
        overlay.app,
        overlay.prewarm,
        committed_ok && !overlay.core.gpu_loss_failed(),
    );
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    if !materials_ok {
        overlay.app.rt_mut().paint.set_windows_acrylic_materials(false);
        overlay.core.dirty = true;
    }
    #[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
    let _ = materials_ok;
    crate::time::now()
}


#[inline]
#[doc(hidden)] pub fn settle(overlay: &mut OverlayFrame<'_>, submitted: Instant, info: &StepInfo) {
    if overlay.core.poll_terminal_gpu_loss(overlay.app) { overlay.more = false; return; }
    // If the device was lost during a layer surface's own present, Mesa never committed the
    // buffer or the `wl_surface.frame` callback we just requested, so take the surface down
    // instead of waiting on a callback that will never arrive.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if matches!(overlay.core.surface.live().map(|l| &l.backing), Some(Backing::Layer(_)))
        && overlay.core.gpu.as_ref().is_some_and(|gpu| gpu.is_lost())
    {
        overlay.core.surface_refused(overlay.app, "its GPU device was lost".into());
        overlay.more = false;
        return;
    }
    crate::haptics::flush_live(overlay.app.rt_mut(), !overlay.prewarm);
    if !overlay.prewarm { overlay.core.meter.presented(); overlay.core.note_presented(submitted); }
    overlay.core.dirty = false;

    let gpu_live = overlay.core.gpu.as_ref().is_some_and(|g| !g.is_lost());
    if !overlay.prewarm && gpu_live {
        if let Some(renderer) = overlay.core.renderer.as_ref() {
            crate::frame::encoded::collect_sampled_surfaces(&mut overlay.core.frame_reports, renderer);
        }
        let started = overlay.now.unwrap_or(submitted);
        let _seq = overlay.core.frame_reports.drawn(Some(submitted), None, started, info.update_ms);
        overlay.app.run_on_frame_drawn();
    }
    #[cfg(target_os = "macos")]
    if gpu_live { overlay.settle_copy_src(); }
    let Some(live) = overlay.core.surface.live_mut() else {
        overlay.more = false;
        return;
    };
    if !overlay.prewarm && gpu_live {
        live.presented_once = true;
    }
    if gpu_live && overlay.app.rt().has_pending_subtree_captures()
        && let (Some(gpu), Some(renderer)) = (overlay.core.gpu.as_deref(), overlay.core.renderer.as_mut())
    {
        let shared = overlay.core.shared.clone();
        let resolved = crate::render::runtime_hooks::submit_gpu_subtree_captures(
            overlay.app.rt_mut(),
            &mut overlay.core.subtree_readbacks,
            gpu,
            renderer,
            move || shared.wake(),
        );
        if resolved { overlay.core.dirty = true; }
    } else if !gpu_live {
        crate::render::runtime_hooks::fail_gpu_subtree_captures(
            overlay.app.rt_mut(),
            &mut overlay.core.subtree_readbacks,
            "GPU device lost",
        );
    }
    #[cfg(target_os = "macos")]
    let next_tick = live.pacing.as_ref().filter(|p| !overlay.prewarm && p.paced()).map(|p| submitted + Duration::from_secs_f64(1.0 / p.refresh_hz()));
    #[cfg(target_os = "windows")]
    let next_tick = (!overlay.prewarm)
        .then(|| live.compositor_pace.next_tick(submitted))
        .flatten();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let next_tick = None;
    overlay.core.idle = idle_after(overlay.app.rt(), info.animating, next_tick);
    overlay.core.runtime_idle = !overlay.prewarm && idle_after(overlay.app.rt(), info.runtime_animating, next_tick);
    let async_pending = overlay.core.renderer.as_ref().is_some_and(|r| r.async_pipelines_pending());
    let rt = overlay.app.rt();
    overlay.core.quiet.presented_frame(!overlay.prewarm && overlay.core.idle && !overlay.app.has_compositor() && !async_pending, |slot| {
        crate::window::Presented::record_core(slot, rt, &live.config, false);
    });
    if !overlay.prewarm { overlay.core.backoff.step(crate::window::BackoffEvent::Presented); }
    // The display link wakes this overlay, never ControlFlow::Poll. Without one (it can't
    // be made while the displays sleep, or didn't start), a timer paces its motion.
    #[cfg(target_os = "macos")]
    {
        let now = overlay.now.unwrap_or(submitted);
        let idle = overlay.core.idle;
        let paced = live.pacing.as_mut().is_some_and(|pacing| {
            pacing.presented(submitted);
            if overlay.prewarm {
                pacing.stop();
            } else if idle {
                pacing.coast();
            }
            pacing.paced()
        });
        if !paced && !overlay.prewarm && !idle { overlay.core.backoff.step(crate::window::BackoffEvent::At(now + crate::window::TIMER_FRAME)); }
        // A display link that couldn't be made while the displays slept: they're back.
        if !overlay.prewarm && live.pacing.is_none() && let Some(wake) = &overlay.core.frame_wake {
            let Backing::Window(window) = &live.backing;
            live.pacing = crate::platform::display_link::DisplayLink::retry(window, wake.clone());
        }
        if !overlay.prewarm { overlay.core.meter.set_pacing(crate::platform::display_link::pacing(live.pacing.as_ref(), !idle)); }
        overlay.more = false;
    }
    #[cfg(target_os = "windows")]
    {
        live.compositor_pace.note_presented(submitted);
        let compositor_owns_next = if overlay.prewarm || overlay.core.idle {
            live.compositor_pace.coast_immediate();
            false
        } else {
            live.compositor_pace.ensure_subscribed()
        };
        if !overlay.prewarm {
            overlay.core.meter.set_pacing(overlay.core.pacing_state(!overlay.core.idle));
        }
        overlay.more = if overlay.prewarm || compositor_owns_next {
            false
        } else {
            frame::wants_more(overlay.core.idle, overlay.core.awaiting_layer_frame())
        };
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = submitted;
        if !overlay.prewarm { overlay.core.meter.set_pacing(overlay.core.pacing_state(!overlay.core.idle)); }
        overlay.more = frame::wants_more(overlay.core.idle, overlay.core.awaiting_layer_frame());
    }
}
