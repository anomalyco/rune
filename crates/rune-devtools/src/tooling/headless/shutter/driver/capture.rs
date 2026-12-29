//! Render, accumulate and deliver the subframes of one shutter-averaged capture.

use std::io::Write;

use rune_json::json;

use crate::frame::host_step::{draw_ui, prepare_gpu_resources};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::tooling::{FrameTiming, crop, tree_json_core};

use crate::tooling::headless::app::HeadlessRenderArgs;
use crate::tooling::headless::frame::{FrameShot, SETTLE_PASSES, settle, step_window_frame, take_window_frame};
use crate::tooling::headless::report_traffic_light_overlaps;

use super::{HeadlessLoop, HostedWindow, OutputSink, ShutteredFrameCtx};

/// Renders `ctx.shutter.samples` virtual-clock subframes for captured frame `ctx.k`, accumulates
/// them in linear light in `state.shutter_accum`, and delivers the single averaged frame to
/// `--video`, `--out`, `--strip`, `--snap`, `FrameSink`, and `GpuFrameSink`.
#[doc(hidden)] pub fn run_shuttered_frame(
    state: &mut HeadlessLoop<'_>,
    win: &mut HostedWindow,
    sink: &mut OutputSink<'_>,
    mut ctx: ShutteredFrameCtx,
) {
    let mut frame_scope = win.observability.enter_frame(&mut state.reports);
    let saved_attempt = frame_scope.saved_attempt();
    let shot = state.frame_shot(ctx.k);
    state.shutter_accum.begin(state.wp, state.hp);
    state.settle_outcome = None;

    let mut any_animating = false;
    let mut total_update_ms = 0.0;
    let mut total_decode_ms = 0.0;
    let mut chrome = None;
    let mut encoded_stamp = None;

    for sub in 0..ctx.shutter.samples {
        if state.error.is_some() {
            break;
        }
        let is_first_sub = sub == 0;
        let is_last_sub = sub + 1 == ctx.shutter.samples;
        let sub_t = ctx.shutter.sample_time(ctx.k as u64, sub, ctx.fps);
        let sub_dt = (sub_t - state.virtual_clock_s).max(0.0);
        state.virtual_clock_s += sub_dt;

        let sub_start = crate::time::now();
        take_window_frame(win.app.rt_mut(), &mut state.frame_anim, sub_t, &mut state.limits);
        if !state.idle {
            step_window_frame(win.app.rt_mut(), &mut state.frame_anim, sub_t, state.scale);
        }
        {
            let rt = win.app.rt_mut();
            rt.host.window_resting = state.frame_anim.is_none() && rt.host.window_frame.is_none();
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if is_first_sub && let Some(g) = state.gate.as_mut() {
            win.app.gate_before(g);
        }
        if state.gpu.as_ref().is_some_and(|g| g.renderer.srgb_blend() != win.app.rt().srgb_blend()) {
            state.reblend_offscreen(win.app.rt_mut());
        }

        let mut animating = {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            let _ = win.app.rt_mut().paint.take_video_decode_ms();
            let asked = (is_first_sub
                && win.app.rt().loop_check_on()
                && ctx.k > 0
                && state.frame_anim.is_none())
                .then(|| win.app.rt_mut().loop_step(sub_dt));
            win.app.tick_overlay(sub_t);
            let mut animating = win.app.frame(sub_dt);
            if let Some(asked) = asked {
                state.loop_check.add(sub_t, ctx.script_had_events, asked, win.app.rt_mut().loop_checked());
            }
            if state.args.settle && state.is_settle_frame(ctx.k) {
                if let (_, Some(settled)) = win.app.settle_layout_passes(SETTLE_PASSES) {
                    animating = settled;
                }
                if is_first_sub && !state.has_comp && let Some(timeout) = win.app.settle_ready_timeout() {
                    let outcome = settle::wait_settle_ready_app(
                        win.app.as_mut(),
                        &win.shortcuts,
                        &mut win.menus,
                        &state.wake,
                        ctx.k,
                        ctx.real_t,
                        timeout,
                        &mut animating,
                    );
                    state.settle_outcome = Some(outcome);
                    state.settle_summary.record(outcome);
                }
            }
            animating
        };

        if state.gpu.as_ref().is_some_and(|g| g.renderer.srgb_blend() != win.app.rt().srgb_blend()) {
            state.reblend_offscreen(win.app.rt_mut());
        }
        win.app.open_popup_headless();
        if let Some(limits) = win.app.rt_mut().host.window_size_limits.take() {
            state.limits = limits.as_tuple();
        }
        if win.app.rt().host.window_frame.is_some() {
            let shown = if win.app.rt_mut().host.fit.take_held() { 0.0 } else { sub_dt };
            take_window_frame(win.app.rt_mut(), &mut state.frame_anim, sub_t - shown, &mut state.limits);
        }
        state.idle = !animating && state.frame_anim.is_none();
        if let Some(place) = win.shared_core.take_place().or(ctx.requested_place.take()).or(state.early_place.take()) {
            let (display, frame) = state.desktop.place(&place, state.size);
            win.app.rt_mut().set_window_origin((frame[0], frame[1]));
            let record = json!({ "t": ctx.real_t, "display": display, "frame": frame });
            println!("rune-placed {record}");
            state.placed = Some(record);
        }
        let sub_update_ms = sub_start.elapsed().as_secs_f64() * 1000.0;
        total_update_ms += sub_update_ms;
        total_decode_ms += win.app.rt_mut().paint.take_video_decode_ms();
        if is_first_sub && let Some(tool) = state.cpu_boot.borrow_mut().as_mut() {
            tool.frame(win.app.rt_mut(), (state.wp, state.hp), ctx.k, (sub_update_ms * 1e6) as u64, ctx.k == state.snap_frame);
        }

        let (wp, hp, scale, dark, has_comp) = (state.wp, state.hp, state.scale, state.dark, state.has_comp);
        if state.gpu.is_none() && state.cpu.is_none() {
            if let Err(err) = state.ensure_pixel_backend(win.app.as_mut()) {
                state.record_error(err);
                break;
            }
        }
        let blocker = state.cpu.as_mut().and_then(|c| c.prepare_and_check_blocker(win.app.rt_mut()));
        if let Some(hard) = blocker
            && let Err(err) = state.promote_cpu_to_gpu(win.app.as_mut())
        {
            state.record_error(format!(
                "CPU renderer cannot draw {} and GPU promotion failed: {err}",
                hard.name()
            ));
            break;
        }
        let mut prerendered_cpu = None;
        let mut prerendered_gpu = None;
        if state.args.settle && state.is_settle_frame(ctx.k) && has_comp {
            let mut settle_update_ms = sub_update_ms;
            let Some(settled) = settle::settle_compositor_frame(
                state,
                win.app.as_mut(),
                &win.shared_core,
                &win.shortcuts,
                &mut win.menus,
                &mut ctx.requested_place,
                settle::CompositorSettleParams {
                    k: ctx.k,
                    real_t: sub_t,
                    log_t: ctx.real_t,
                    frame_start: sub_start,
                    dt: sub_dt,
                    want_pixels: ctx.want_pixels,
                    acquire_sink: false,
                },
                &mut animating,
                &mut settle_update_ms,
            ) else {
                break;
            };
            if let Some(outcome) = settled.outcome {
                state.settle_outcome =
                    Some(state.settle_outcome.map_or(outcome, |prev| prev.merge(outcome)));
            }
            total_update_ms += (settle_update_ms - sub_update_ms).max(0.0);
            match settled.pass {
                settle::PendingPass::Cpu { comp_animating } => prerendered_cpu = Some(comp_animating),
                settle::PendingPass::Gpu { encoder, comp_animating } => {
                    prerendered_gpu = Some((encoder, comp_animating));
                }
            }
        }
        if is_first_sub && ctx.want_pixels && state.args.chrome_overlay {
            chrome = Some(win.app.rt().headless_chrome_current());
        }
        if state.cpu.is_some() {
            let comp_anim = match prerendered_cpu {
                Some(anim) => anim,
                None => match state
                    .cpu
                    .as_mut()
                    .unwrap()
                    .paint_app(win.app.as_mut(), sub_dt, sub_update_ms)
                {
                    Ok(anim) => anim,
                    Err(hard) => {
                        state.record_error(format!("headless CPU renderer could not paint subframe ({})", hard.name()));
                        break;
                    }
                },
            };
            #[cfg(any(test, feature = "test-hooks"))]
            crate::tooling::headless::run_pool::note_headless_raster_frame();
            state.target_rendered_frame = Some(ctx.k);
            if is_last_sub {
                state.cpu.as_ref().unwrap().answer_captures(win.app.rt_mut(), state.scale);
            }
            any_animating |= animating || comp_anim;
            if is_first_sub && !state.crop_locked && ctx.k >= state.start_frame {
                match crop::clip_rect_for(win.app.rt(), state.args, state.scale, (state.wp, state.hp), state.has_sink) {
                    Ok(rect) => {
                        state.clip_crop.set(rect);
                        if let Some(trace) = &mut state.trace { trace.crop(rect, state.scale); }
                    }
                    Err(err) => state.record_error(err),
                }
                state.crop_locked = true;
            }
            if is_first_sub && shot.snap {
                match crop::snap_rect(win.app.rt(), state.args, state.scale, (state.wp, state.hp)) {
                    Ok(rect) => state.snap_crop.set(rect),
                    Err(err) => state.record_error(err),
                }
            }
            if state.error.is_some() {
                break;
            }
            encoded_stamp = state.reports.stamp();
            if is_last_sub {
                let rt = win.app.rt_mut();
                for id in rt.take_after_presented() {
                    rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
                }
            }
            let opacity = win.app.overlay_opacity();
            let raw = state.cpu.as_mut().unwrap().compose_bgra(win.app.rt(), sub_t, sub_dt, state.dark, opacity);
            state.shutter_accum.accumulate_raw(&raw, rune_gpu::TextureFormat::Bgra8Unorm, true, true);
            continue;
        }
        let (mut encoder, comp_animating, capture_batch) = {
            let g = state.gpu.as_mut().expect("shuttered capture requires GPU resources");
            let out_texture = g.target.texture();
            let out_view = &g.target.view;
            let view = g.alpha.as_ref().map_or(out_view, |a| &a.view);
            let (mut encoder, comp_animating) = match prerendered_gpu {
                Some(pair) => pair,
                None => {
                    {
                        let _upload = StageGuard::enter(FrameStage::Upload);
                        crate::frame::encoded::begin_sampled_surfaces(&state.reports, &mut g.renderer);
                        prepare_gpu_resources(&mut g.renderer, &g.gpu, win.app.rt_mut(), (wp, hp), false);
                    }
                    let mut encoder = g.gpu.device.create_command_encoder(&Default::default());
                    let _encode = StageGuard::enter(FrameStage::Encode);
                    let comp_animating = if has_comp {
                        win.app.render_compositor(HeadlessRenderArgs {
                            device: &g.gpu.device,
                            queue: &g.gpu.queue,
                            encoder: &mut encoder,
                            target: view,
                            format: g.target_format,
                            size: (wp, hp),
                            dt: sub_dt,
                            update_ms: sub_update_ms,
                            ui: &mut g.renderer,
                        })
                    } else {
                        let opacity = win.app.overlay_opacity();
                        let rt = win.app.rt_mut();
                        let clear = rt.clear_color_for([wp as f32, hp as f32]);
                        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                        if opacity < 1.0 - 1e-4 {
                            crate::overlay::headless::draw_ui_faded(&mut g.renderer, &g.gpu, &mut encoder, view, rt, (wp, hp), clear, opacity);
                        } else {
                            draw_ui(&mut g.renderer, &g.gpu, &mut encoder, view, rt, (wp, hp), clear);
                        }
                        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                        {
                            let _ = opacity;
                            draw_ui(&mut g.renderer, &g.gpu, &mut encoder, view, rt, (wp, hp), clear);
                        }
                        false
                    };
                    (encoder, comp_animating)
                }
            };
            if let Some((ov, ui)) = g.overlay.as_mut() {
                let _encode = StageGuard::enter(FrameStage::Encode);
                let _mask = crate::frame::stage::mask_outer_scope();
                let rt = win.app.rt();
                let ort = ov.frame(sub_t, sub_dt, rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), dark));
                if !ort.instances.is_empty() {
                    ui.set_fade_stops(ort.fade_stops());
                    ui.set_dither(ort.dither());
                    ui.set_element_shaders(ort.element_shaders());
                    ui.set_layer_masks(ort.layer_masks());
                    ui.set_layer_motion_blurs(ort.layer_motion_blurs());
                    ui.set_layer_drop_shadows(ort.layer_drop_shadows());
                    ui.set_layer_render_effects(ort.layer_render_effects());
                    ui.set_backdrop_filters(ort.backdrop_filters());
                    ui.set_effect_backdrops(ort.effect_backdrops());
                    ui.set_spatial_nodes(ort.spatial_nodes());
                    ui.prepare_ui(&g.gpu.device, &g.gpu.queue, &mut ort.text.atlas, &ort.instances, (wp, hp));
                    ui.draw_over(&mut encoder, view);
                }
            }
            let capture_batch = if is_last_sub {
                let captures = win.app.rt_mut().take_frame_captures();
                if !captures.is_empty() {
                    let src_texture = g.alpha.as_ref().map_or(out_texture, |a| a.texture());
                    let can_copy = src_texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
                    crate::frame::capture::encode_gpu_captures(
                        &g.gpu.device,
                        &mut encoder,
                        src_texture,
                        can_copy,
                        g.target_format,
                        win.app.rt().srgb_blend(),
                        (wp, hp),
                        scale,
                        captures,
                        &mut |id, res| win.app.rt_mut().answer_frame_capture(id, res),
                    )
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(alpha) = &g.alpha {
                alpha.draw(&mut encoder, out_view);
            }
            (encoder, comp_animating, capture_batch)
        };
        animating |= comp_animating;
        any_animating |= animating;
        if is_first_sub && !state.crop_locked && ctx.k >= state.start_frame {
            match crop::clip_rect_for(win.app.rt(), state.args, state.scale, (state.wp, state.hp), state.has_sink) {
                Ok(rect) => {
                    state.clip_crop.set(rect);
                    if let Some(trace) = &mut state.trace { trace.crop(rect, state.scale); }
                }
                Err(err) => state.record_error(err),
            }
            state.crop_locked = true;
        }
        if is_first_sub && shot.snap {
            match crop::snap_rect(win.app.rt(), state.args, state.scale, (state.wp, state.hp)) {
                Ok(rect) => state.snap_crop.set(rect),
                Err(err) => state.record_error(err),
            }
        }
        if state.error.is_some() {
            break;
        }
        {
            let g = state.gpu.as_mut().expect("shuttered capture requires GPU resources");
            g.target.copy(&mut encoder);
            let _submit = StageGuard::enter(FrameStage::Submit);
            if let Some((_, ui)) = g.overlay.as_ref() {
                ui.before_submit(&mut encoder);
            }
            let submission = g.renderer.submit(&g.gpu.queue, encoder);
            g.in_flight.push(submission);
            encoded_stamp = crate::frame::encoded::stamp_encoded_merged(&mut state.reports, &g.renderer);
        }
        #[cfg(any(test, feature = "test-hooks"))]
        crate::tooling::headless::run_pool::note_headless_raster_frame();
        state.target_rendered_frame = Some(ctx.k);
        if let Some(batch) = capture_batch {
            let g = state.gpu.as_ref().expect("shuttered capture requires GPU resources");
            for (id, res) in batch.finish_blocking(&g.gpu.device) {
                win.app.rt_mut().answer_frame_capture(id, res);
            }
        }
        if is_last_sub {
            let rt = win.app.rt_mut();
            for id in rt.take_after_presented() {
                rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (raw, target_format, premul, srgb_blend) = {
                let g = state.gpu.as_mut().expect("shuttered capture requires GPU resources");
                let raw = g.target.read(&g.gpu.device);
                g.in_flight.clear();
                (raw, g.target_format, g.alpha.is_none(), g.renderer.srgb_blend())
            };
            state.shutter_accum.accumulate_raw(&raw, target_format, premul, srgb_blend);
        }
        #[cfg(target_arch = "wasm32")]
        {
            state.record_error("blocking GPU readback is unsupported on web".into());
            break;
        }
    }

    if state.has_comp && let Some(outcome) = state.settle_outcome {
        state.settle_summary.record(outcome);
    }

    frame_scope.end();
    state.reports.set_cache_counts(win.app.rt().cache_counts());
    state.reports.drawn(encoded_stamp, None, ctx.frame_start, total_update_ms);
    state.reports.end_attempt(saved_attempt);

    let ms = ctx.frame_start.elapsed().as_secs_f64() * 1000.0;
    #[cfg(feature = "frame-profile")]
    {
        let cpu_ms = ctx.fp_cpu0.and_then(crate::frame::profile::thread_cpu_since).map(|ns| ns / 1e6);
        let phases = crate::frame::profile::take();
        let rt = win.app.rt_mut();
        state.profile.push(crate::frame::profile::Row {
            phases,
            update_ms: total_update_ms,
            encode_ms: ms - total_update_ms,
            events: ctx.fp_events,
            allocations: procwatch::alloc::thread_allocations() - ctx.fp_alloc0,
            commits: rt.stats.commits - ctx.fp_commits0,
            // The gate reads and clears the same reasons after the profile.
            why: if state.gate.is_some() { rt.commit.commit_why() } else { rt.take_commit_why() },
            shaped: rt.stats.shaped,
            animating: any_animating,
            cpu_ms,
        });
    }
    let ui_ms = (ms - total_decode_ms).max(0.0);
    state.idle &= !any_animating;
    state.cpu_ms.push(ui_ms);
    if ctx.k > 0 {
        if any_animating { state.anim_ms.push(ui_ms); } else { state.rest_ms.push(ui_ms); }
    }
    if let Some(tr) = state.trace.as_mut() && (!state.args.capture_crop_requested() || state.crop_locked) {
        win.app.rt_mut().paint.add_video_decode_ms(total_decode_ms);
        tr.frame_timed_core(win.app.rt_mut(), ctx.real_t * 1000.0, ms, FrameTiming::default());
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    if let Some(g) = state.gate.as_mut() {
        win.app.gate_frame(g, any_animating);
    }

    if state.error.is_none() {
        if let Err(err) = state.finish_readbacks(sink) {
            state.error.get_or_insert(err);
        }
        if state.error.is_none() && ctx.want_pixels {
            let resolve_start = crate::time::now();
            let (need_rgba8, need_rgba16) = state.frame_pixel_needs(shot);
            let encode = state.gpu_encode();
            let rgba16le = need_rgba16.then(|| state.shutter_accum.resolve_rgba64le(encode));
            let rgba8 = need_rgba8.then(|| state.shutter_accum.resolve_srgb_rgba8());
            let (target_format, srgb_blend) = match state.gpu.as_ref() {
                Some(g) => (g.target_format, g.renderer.srgb_blend()),
                None => (rune_gpu::TextureFormat::Bgra8Unorm, true),
            };
            let color = encode.color_info(target_format, srgb_blend);
            let frame = crate::tooling::record::DecodedFrame { rgba8, rgba16le, color };
            if ctx.first_pixels {
                let marker = json!({
                    "headless_ms": state.launched.elapsed().as_secs_f64() * 1000.0,
                    "state_ms": state.state_ms, "runtime_ms": state.runtime_ms, "gpu_init_ms": state.init_ms,
                    "frame_cpu_ms": ms, "readback_ms": resolve_start.elapsed().as_secs_f64() * 1000.0,
                    "pixel_bytes": frame.byte_len(),
                });
                println!("rune-first-pixels {marker}");
                std::io::stdout().flush().ok();
            }
            let frame_shot = FrameShot { shot, chrome, size: state.size, wp: state.wp, hp: state.hp, time_s: ctx.real_t };
            if let Err(err) = sink.deliver_frame(frame_shot, frame) {
                state.record_error(err);
            }
        }
        if state.error.is_none() && ctx.in_gpu_range && let Some(gpu_frame) = state.acquire_gpu_frame_for_shutter(ctx.k, ctx.real_t) {
            let hdr_encode = state.has_hdr_gpu_encode();
            let (wp, hp) = (state.wp, state.hp);
            let (target_format, premul, srgb_blend) = {
                let g = state.gpu.as_ref().expect("shuttered capture requires GPU resources");
                (g.target_format, g.alpha.is_none(), g.renderer.srgb_blend())
            };
            let bytes = state.shutter_accum.resolve_target_bytes(target_format, premul, srgb_blend);
            let bpp = target_format.block_copy_size(None).unwrap_or(4);
            let mut encoder = {
                let g = state.gpu.as_ref().expect("shuttered capture requires GPU resources");
                let upload_dst = if hdr_encode { g.target.texture() } else { &gpu_frame.texture };
                g.gpu.queue.write_texture(
                    upload_dst.as_image_copy(),
                    &bytes,
                    rune_gpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(wp * bpp),
                        rows_per_image: None,
                    },
                    rune_gpu::Extent3d { width: wp, height: hp, depth_or_array_layers: 1 },
                );
                g.gpu.device.create_command_encoder(&Default::default())
            };
            state.run_gpu_before_submit(&mut encoder, Some(&gpu_frame));
            if state.error.is_none() {
                {
                    let g = state.gpu.as_mut().expect("shuttered capture requires GPU resources");
                    let submission = g.gpu.queue.submit([encoder.finish()]);
                    g.in_flight.push(submission);
                }
                state.finish_gpu_submit(Some(gpu_frame), shot);
                {
                    let g = state.gpu.as_mut().expect("shuttered capture requires GPU resources");
                    g.in_flight.pace(&g.gpu.device);
                }
                state.poll_gpu_sink();
            }
        }
    }

    if ctx.k == state.snap_frame
        && state.args.chrome_overlay
        && let Some(lights) = win.app.rt().headless_chrome_current().traffic_light_rects_in(state.size.0, crate::labels::rtl())
    {
        report_traffic_light_overlaps(win.app.rt(), &lights);
    }
    if let Some(base) = &state.args.tree {
        let at_snap = ctx.k == state.snap_frame;
        let has_extra = state.tree_frames.iter().any(|&(f, _)| f == ctx.k);
        if at_snap || has_extra {
            let mut tree = tree_json_core(win.app.rt(), ctx.real_t);
            if let Some(placed) = &state.placed { tree["placed"] = placed.clone(); }
            if let Some(outcome) = state.settle_outcome {
                tree["settle"] = outcome.to_json();
            }
            crate::tooling::apply_tree_hook(&mut tree);
            crate::tooling::sanitize_non_finite(&mut tree);
            if has_extra {
                // Several files share one rendered text.
                let text = rune_json::to_string_pretty(&tree).unwrap();
                if at_snap && let Err(err) = crate::tooling::try_write_tree_file(base, &text) {
                    state.error.get_or_insert(err);
                }
                for &(frame, idx) in &state.tree_frames {
                    if frame == ctx.k
                        && let Err(err) = crate::tooling::try_write_tree_file(
                            &crate::tooling::tree_at_path(base, idx),
                            &text,
                        )
                    {
                        state.error.get_or_insert(err);
                    }
                }
            } else if let Err(err) = write_tree_pretty(base, &tree) {
                // One file: stream the pretty JSON to it instead of building it all in a String.
                state.error.get_or_insert(err);
            }
        }
    }
}

/// Writes `tree` as pretty JSON to `path`, creating the parent folder when needed.
fn write_tree_pretty(path: &std::path::Path, tree: &rune_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).ok();
    }
    let bytes = rune_json::to_vec_pretty(tree).map_err(|e| crate::tooling::path_error(path, &e))?;
    std::fs::write(path, bytes).map_err(|e| crate::tooling::path_error(path, &e))
}
