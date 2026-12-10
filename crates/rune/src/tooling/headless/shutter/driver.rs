//! Multi-subframe execution drivers for `--shutter` headless CLI capture and
//! [`super::super::HeadlessStepper`].

use std::io::Write;

use serde_json::json;

use crate::frame::host_step::{draw_ui, prepare_gpu_resources};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::time::Instant;
use crate::tooling::{FrameTiming, crop, tree_json_core};

use super::Shutter;
use super::super::app::HeadlessRenderArgs;
use super::super::capture::OutputSink;
use super::super::frame::{
    FrameShot, HeadlessLoop, SETTLE_PASSES, SettleReadyOutcome, step_window_frame,
    take_window_frame,
};
use super::super::report_traffic_light_overlaps;
use super::super::rgba::{LinearRgbaFrame, RgbaFrame};
use super::super::stepper::HeadlessStepper;
use super::super::timings::PassTimings;
use super::super::windows::HostedWindow;

/// Maximum sleep interval between `App::settle_ready` polls during a shuttered frame.
const SETTLE_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(2);

impl HeadlessLoop<'_> {
    #[inline]
    pub(in crate::tooling::headless) fn active_shutter(&self) -> Option<Shutter> {
        self.args.shutter.filter(|s| s.is_active())
    }

    #[inline]
    pub(in crate::tooling::headless) fn step_delta_for(&mut self, first_frame: bool, real_t: f64) -> f64 {
        self.shutter_accum.clear();
        if first_frame {
            if self.active_shutter().is_some() { self.virtual_clock_s = real_t; }
            0.0
        } else if self.active_shutter().is_some() {
            let delta = (real_t - self.virtual_clock_s).max(0.0);
            self.virtual_clock_s += delta;
            delta
        } else {
            self.dt
        }
    }
}

/// Runs a shutter-averaged captured frame when `--shutter` is active and frame `k` produces pixel
/// or GPU-sink output. Returns `true` if handled, or `false` to run the single-sample path.
#[allow(clippy::too_many_arguments)]
pub(in crate::tooling::headless) fn try_run_shuttered_frame(
    state: &mut HeadlessLoop<'_>,
    win: &mut HostedWindow,
    sink: &mut OutputSink<'_>,
    k: usize,
    real_t: f64,
    fps: f64,
    frame_start: Instant,
    script_had_events: bool,
    requested_place: &mut Option<crate::windows::PlaceRequest>,
    #[cfg(feature = "frame-profile")]
    fp: (u64, u64, Option<crate::frame::profile::ThreadCpuMark>, usize),
) -> bool {
    let Some(shutter) = state.active_shutter() else { return false };
    let shot = state.frame_shot(k);
    let first_pixels = state.args.first_pixels && k == 0;
    let want_pixels = shot.dump || shot.video || shot.sink || shot.snap || first_pixels;
    let in_gpu_range = state.gpu_sink.is_some()
        && k >= state.start_frame
        && k < state.start_frame.saturating_add(state.frames);
    if !want_pixels && !in_gpu_range {
        return false;
    }
    run_shuttered_frame(
        state,
        win,
        sink,
        ShutteredFrameCtx {
            k,
            real_t,
            fps,
            shutter,
            frame_start,
            script_had_events,
            requested_place: requested_place.take(),
            want_pixels,
            first_pixels,
            in_gpu_range,
            #[cfg(feature = "frame-profile")]
            fp_alloc0: fp.0,
            #[cfg(feature = "frame-profile")]
            fp_commits0: fp.1,
            #[cfg(feature = "frame-profile")]
            fp_cpu0: fp.2,
            #[cfg(feature = "frame-profile")]
            fp_events: fp.3,
        },
    );
    true
}

/// Per-frame parameters for driving a shutter-averaged captured frame in `run_headless_pool`.
struct ShutteredFrameCtx {
    k: usize,
    real_t: f64,
    fps: f64,
    shutter: Shutter,
    frame_start: Instant,
    script_had_events: bool,
    requested_place: Option<crate::windows::PlaceRequest>,
    want_pixels: bool,
    first_pixels: bool,
    in_gpu_range: bool,
    #[cfg(feature = "frame-profile")]
    fp_alloc0: u64,
    #[cfg(feature = "frame-profile")]
    fp_commits0: u64,
    #[cfg(feature = "frame-profile")]
    fp_cpu0: Option<crate::frame::profile::ThreadCpuMark>,
    #[cfg(feature = "frame-profile")]
    fp_events: usize,
}

fn wait_settle_ready_app(
    state: &mut HeadlessLoop<'_>,
    win: &mut HostedWindow,
    k: usize,
    real_t: f64,
    timeout: std::time::Duration,
    animating: &mut bool,
) -> SettleReadyOutcome {
    let start = crate::time::now();
    if win.app.is_settle_ready() {
        return SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 0.0 };
    }
    let deadline = start.checked_add(timeout);
    loop {
        let remaining = deadline.map(|d| d.saturating_duration_since(crate::time::now()));
        match remaining {
            Some(r) if r.is_zero() => {}
            Some(r) => { state.wake.wait_timeout(r.min(SETTLE_POLL_STEP)); }
            None => { state.wake.wait_timeout(SETTLE_POLL_STEP); }
        }
        win.shortcuts.drain();
        win.menus.drain();
        win.app.drain_updates(&mut win.menus);
        let ready_before = win.app.is_settle_ready();
        *animating = win.app.frame(0.0);
        if let (_, Some(settled)) = win.app.settle_layout_passes(SETTLE_PASSES) {
            *animating = settled;
        }
        if ready_before {
            return SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }
        if win.app.is_settle_ready() {
            win.shortcuts.drain();
            win.menus.drain();
            win.app.drain_updates(&mut win.menus);
            *animating = win.app.frame(0.0);
            if let (_, Some(settled)) = win.app.settle_layout_passes(SETTLE_PASSES) {
                *animating = settled;
            }
            return SettleReadyOutcome {
                ready: true,
                timed_out: false,
                wait_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }
        if deadline.is_some_and(|d| crate::time::now() >= d) {
            let wait_ms = start.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "rune: --settle timed out on frame {k} (t={real_t:.3}s) after {wait_ms:.1} ms waiting for settle_ready (capture may be incomplete)"
            );
            return SettleReadyOutcome { ready: false, timed_out: true, wait_ms };
        }
    }
}

/// Renders `ctx.shutter.samples` virtual-clock subframes for captured frame `ctx.k`, accumulates
/// them in linear light in `state.shutter_accum`, and delivers the single averaged frame to
/// `--video`, `--out`, `--strip`, `--snap`, `FrameSink`, and `GpuFrameSink`.
fn run_shuttered_frame(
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
        if is_first_sub && let Some(g) = state.gate.as_mut() {
            win.app.gate_before(g);
        }
        if state.renderer.srgb_blend() != win.app.rt().srgb_blend() {
            state.reblend_offscreen(win.app.rt_mut());
        }

        let mut animating = {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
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
                if is_first_sub && let Some(timeout) = win.app.settle_ready_timeout() {
                    let outcome = wait_settle_ready_app(state, win, ctx.k, ctx.real_t, timeout, &mut animating);
                    state.settle_outcome = Some(outcome);
                    state.settle_summary.record(outcome);
                }
            }
            animating
        };

        if state.renderer.srgb_blend() != win.app.rt().srgb_blend() {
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
        if is_first_sub && let Some(tool) = state.cpu_boot.borrow_mut().as_mut() {
            tool.frame(win.app.rt_mut(), (state.wp, state.hp), ctx.k, (sub_update_ms * 1e6) as u64, ctx.k == state.snap_frame);
        }

        {
            let _upload = StageGuard::enter(FrameStage::Upload);
            prepare_gpu_resources(&mut state.renderer, state.gpu, win.app.rt_mut(), (state.wp, state.hp), false);
        }
        if is_first_sub && ctx.want_pixels && state.args.chrome_overlay {
            chrome = Some(win.app.rt().headless_chrome_current());
        }

        let mut encoder = state.gpu.device.create_command_encoder(&Default::default());
        let out_texture = state.target.texture();
        let out_view = &state.target.view;
        let view = state.alpha.as_ref().map_or(out_view, |a| &a.view);
        let comp_animating = {
            let _encode = StageGuard::enter(FrameStage::Encode);
            let comp_animating = if state.has_comp {
                win.app.render_compositor(HeadlessRenderArgs {
                    device: &state.gpu.device,
                    queue: &state.gpu.queue,
                    encoder: &mut encoder,
                    target: view,
                    format: state.target_format,
                    size: (state.wp, state.hp),
                    dt: sub_dt,
                    update_ms: sub_update_ms,
                    ui: &mut state.renderer,
                })
            } else {
                let opacity = win.app.overlay_opacity();
                let rt = win.app.rt_mut();
                let clear = rt.clear_color();
                #[cfg(not(target_arch = "wasm32"))]
                if opacity < 1.0 - 1e-4 {
                    crate::overlay::headless::draw_ui_faded(&mut state.renderer, state.gpu, &mut encoder, view, rt, (state.wp, state.hp), clear, opacity);
                } else {
                    draw_ui(&mut state.renderer, state.gpu, &mut encoder, view, rt, (state.wp, state.hp), clear);
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = opacity;
                    draw_ui(&mut state.renderer, state.gpu, &mut encoder, view, rt, (state.wp, state.hp), clear);
                }
                false
            };
            if let Some((ov, ui)) = state.overlay.as_mut() {
                let _mask = crate::frame::stage::mask_outer_scope();
                let rt = win.app.rt();
                let ort = ov.frame(sub_t, sub_dt, rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), state.dark));
                if !ort.instances.is_empty() {
                    ui.set_fade_stops(ort.fade_stops());
                    ui.set_element_shaders(ort.element_shaders());
                    ui.set_layer_masks(ort.layer_masks());
                    ui.set_layer_motion_blurs(ort.layer_motion_blurs());
                    ui.set_backdrop_filters(ort.backdrop_filters());
                    ui.prepare_ui(&state.gpu.device, &state.gpu.queue, &mut ort.text.atlas, &ort.instances, (state.wp, state.hp));
                    ui.draw_over(&mut encoder, view);
                }
            }
            comp_animating
        };
        animating |= comp_animating;
        any_animating |= animating;

        let capture_batch = if is_last_sub {
            let captures = win.app.rt_mut().take_frame_captures();
            if !captures.is_empty() {
                let src_texture = state.alpha.as_ref().map_or(out_texture, |a| a.texture());
                let can_copy = src_texture.usage().contains(wgpu::TextureUsages::COPY_SRC);
                crate::frame::capture::encode_gpu_captures(
                    &state.gpu.device,
                    &mut encoder,
                    src_texture,
                    can_copy,
                    state.target_format,
                    win.app.rt().srgb_blend(),
                    (state.wp, state.hp),
                    state.scale,
                    captures,
                    &mut |id, res| win.app.rt_mut().answer_frame_capture(id, res),
                )
            } else {
                None
            }
        } else {
            None
        };
        if let Some(alpha) = &state.alpha {
            alpha.draw(&mut encoder, out_view);
        }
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
        state.target.copy(&mut encoder);
        if state.error.is_some() {
            break;
        }
        {
            let _submit = StageGuard::enter(FrameStage::Submit);
            let submission = state.renderer.submit(&state.gpu.queue, encoder);
            state.in_flight.push(submission);
        }
        encoded_stamp = state.reports.stamp();
        if let Some(batch) = capture_batch {
            for (id, res) in batch.finish_blocking(&state.gpu.device) {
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
            let raw = state.target.read(&state.gpu.device);
            state.in_flight.clear();
            state.shutter_accum.accumulate_raw(
                &raw,
                state.target_format,
                state.alpha.is_none(),
                state.renderer.srgb_blend(),
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            state.record_error("blocking GPU readback is unsupported on web".into());
            break;
        }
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
            why: rt.take_commit_why(),
            shaped: rt.stats.shaped,
            animating: any_animating,
            cpu_ms,
        });
    }
    state.idle &= !any_animating;
    state.cpu_ms.push(ms);
    if ctx.k > 0 {
        if any_animating { state.anim_ms.push(ms); } else { state.rest_ms.push(ms); }
    }
    if let Some(tr) = state.trace.as_mut() && (!state.args.capture_crop_requested() || state.crop_locked) {
        tr.frame_timed_core(win.app.rt_mut(), ctx.real_t * 1000.0, ms, FrameTiming::default());
    }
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
            let color = encode.color_info(state.target_format, state.renderer.srgb_blend());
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
            let bytes = state.shutter_accum.resolve_target_bytes(
                state.target_format,
                state.alpha.is_none(),
                state.renderer.srgb_blend(),
            );
            let bpp = state.target_format.block_copy_size(None).unwrap_or(4);
            let upload_dst = if state.has_hdr_gpu_encode() {
                state.target.texture()
            } else {
                &gpu_frame.texture
            };
            state.gpu.queue.write_texture(
                upload_dst.as_image_copy(),
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(state.wp * bpp),
                    rows_per_image: None,
                },
                wgpu::Extent3d { width: state.wp, height: state.hp, depth_or_array_layers: 1 },
            );
            let mut encoder = state.gpu.device.create_command_encoder(&Default::default());
            state.run_gpu_before_submit(&mut encoder, Some(&gpu_frame));
            if state.error.is_none() {
                let submission = state.gpu.queue.submit([encoder.finish()]);
                state.in_flight.push(submission);
                state.finish_gpu_submit(Some(gpu_frame), shot);
                state.in_flight.pace(&state.gpu.device);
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
            if has_extra {
                // Several files share one rendered text.
                let text = serde_json::to_string_pretty(&tree).unwrap();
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

/// Writes `tree` as pretty JSON to `path` through a buffered file, the bytes
/// `crate::tooling::try_write_tree_file` would write for `serde_json::to_string_pretty`, without
/// holding the whole text in memory. Creates the parent folder, as it does.
fn write_tree_pretty(path: &std::path::Path, tree: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).ok();
    }
    let written = std::fs::File::create(path).and_then(|file| {
        let mut out = std::io::BufWriter::new(file);
        serde_json::to_writer_pretty(&mut out, tree)?;
        out.flush()
    });
    written.map_err(|e| crate::tooling::path_error(path, &e))
}

#[cfg(not(target_arch = "wasm32"))]
fn merge_shutter_timings(acc: &mut Option<PassTimings>, sub: PassTimings, frame_index: u64, time_s: f64) {
    match acc {
        None => {
            let mut first = sub;
            first.frame_index = frame_index;
            first.time_s = time_s;
            *acc = Some(first);
        }
        Some(total) => {
            total.update_ms += sub.update_ms;
            total.layout_ms += sub.layout_ms;
            total.paint_ms += sub.paint_ms;
            total.encode_ms += sub.encode_ms;
            total.gpu_ms = match (total.gpu_ms, sub.gpu_ms) {
                (Some(a), Some(b)) => Some(a + b),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            };
            total.instance_count = sub.instance_count;
            total.extra_passes = total.extra_passes.saturating_add(sub.extra_passes);
            total.layer_targets = sub.layer_targets;
            total.layer_bytes = sub.layer_bytes;
            total.layer_allocations = total.layer_allocations.saturating_add(sub.layer_allocations);
            total.cache_hits = total.cache_hits.saturating_add(sub.cache_hits);
            total.cache_misses = total.cache_misses.saturating_add(sub.cache_misses);
            total.cache_counts = sub.cache_counts;
            total.settle_passes = total.settle_passes.saturating_add(sub.settle_passes);
            total.settled &= sub.settled;
            for pass in sub.passes {
                if let Some(existing) = total.passes.iter_mut().find(|p| p.name == pass.name) {
                    existing.cpu_ms += pass.cpu_ms;
                    existing.gpu_ms = match (existing.gpu_ms, pass.gpu_ms) {
                        (Some(a), Some(b)) => Some(a + b),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                    existing.pass_count = existing.pass_count.saturating_add(pass.pass_count);
                } else {
                    total.passes.push(pass);
                }
            }
        }
    }
}

impl<S: 'static> HeadlessStepper<S> {
    #[inline]
    pub(in crate::tooling::headless) fn active_shutter(&self) -> Option<Shutter> {
        self.config.shutter.filter(|s| s.is_active())
    }

    pub(in crate::tooling::headless) fn read_shutter_rgba(&self) -> Option<RgbaFrame> {
        (self.shutter_accum.sample_count() > 0).then(|| RgbaFrame {
            width: self.wp,
            height: self.hp,
            bytes: self.shutter_accum.resolve_srgb_rgba8(),
        })
    }

    pub(in crate::tooling::headless) fn read_shutter_linear(&self) -> Option<LinearRgbaFrame> {
        (self.shutter_accum.sample_count() > 0).then(|| {
            let premul = self.alpha.is_none();
            LinearRgbaFrame {
                width: self.wp,
                height: self.hp,
                rgba: self.shutter_accum.resolve_linear_f32(premul),
                raw_bytes: self.shutter_accum.resolve_target_bytes(
                    self.target_format,
                    premul,
                    self.renderer.srgb_blend(),
                ),
                format: self.target_format,
            }
        })
    }

    pub(in crate::tooling::headless) fn step_frame_shuttered(&mut self, shutter: Shutter) -> Result<PassTimings, String> {
        let is_first = !self.rendered_any;
        let (next_index, next_time) = if is_first {
            (0, 0.0)
        } else {
            let idx = self.frame_index.saturating_add(1);
            (idx, idx as f64 / self.config.fps)
        };
        self.execute_shuttered_frame(shutter, next_index, next_time, is_first)
    }

    pub(in crate::tooling::headless) fn seek_to_frame_shuttered(&mut self, shutter: Shutter, target_frame: u64) -> Result<PassTimings, String> {
        let dt = 1.0 / self.config.fps;
        if !self.rendered_any {
            if target_frame == 0 {
                return self.execute_shuttered_frame(shutter, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
        } else if target_frame == self.frame_index {
            return self.execute_rendered_frame(0.0, self.frame_index, self.time_s, false);
        }
        while self.frame_index + 1 < target_frame {
            let next_idx = self.frame_index + 1;
            let next_t = next_idx as f64 * dt;
            let step_dt = (next_t - self.virtual_clock_s).max(0.0);
            self.step_intermediate(step_dt, next_idx, next_t, false)?;
        }
        self.execute_shuttered_frame(shutter, target_frame, target_frame as f64 * dt, false)
    }

    pub(in crate::tooling::headless) fn seek_to_time_shuttered(&mut self, shutter: Shutter, target_time_s: f64) -> Result<PassTimings, String> {
        if !self.rendered_any && target_time_s <= 1e-12 {
            return self.execute_shuttered_frame(shutter, 0, 0.0, true);
        }
        if self.rendered_any && (target_time_s - self.time_s).abs() <= 1e-12 {
            return self.execute_rendered_frame(0.0, self.frame_index, self.time_s, false);
        }
        if !self.rendered_any {
            self.step_intermediate(0.0, 0, 0.0, true)?;
        }
        let dt = 1.0 / self.config.fps;
        let delta = (target_time_s - self.time_s).max(0.0);
        let full_steps = ((delta / dt) + 1e-9).floor() as u64;
        let remainder = target_time_s - (self.time_s + full_steps as f64 * dt);
        let has_remainder = remainder > 1e-9;
        if full_steps == 0 {
            let next_idx = self.frame_index.saturating_add(1);
            return self.execute_shuttered_frame(shutter, next_idx, target_time_s, false);
        }
        let intermediate_steps = if has_remainder { full_steps } else { full_steps.saturating_sub(1) };
        for _ in 0..intermediate_steps {
            let next_idx = self.frame_index.saturating_add(1);
            let next_t = self.time_s + dt;
            let step_dt = (next_t - self.virtual_clock_s).max(0.0);
            self.step_intermediate(step_dt, next_idx, next_t, false)?;
        }
        let final_idx = self.frame_index.saturating_add(1);
        self.execute_shuttered_frame(shutter, final_idx, target_time_s, false)
    }

    fn execute_shuttered_frame(
        &mut self,
        shutter: Shutter,
        frame_index: u64,
        nominal_time_s: f64,
        is_first_frame: bool,
    ) -> Result<PassTimings, String> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (shutter, frame_index, nominal_time_s, is_first_frame);
            Err("blocking GPU readback is unsupported on web".into())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shutter_accum.begin(self.wp, self.hp);
            let mut combined: Option<PassTimings> = None;
            for sub in 0..shutter.samples {
                let sub_t = shutter.sample_time_from(nominal_time_s, sub, self.config.fps);
                let sub_dt = (sub_t - self.virtual_clock_s).max(0.0);
                let sub_timings = self.execute_rendered_frame_inner(
                    sub_dt,
                    frame_index,
                    sub_t,
                    is_first_frame && sub == 0,
                    false,
                )?;
                self.virtual_clock_s += sub_dt;
                let raw = self.target.read(&self.gpu.device);
                self.shutter_accum.accumulate_raw(
                    &raw,
                    self.target_format,
                    self.alpha.is_none(),
                    self.renderer.srgb_blend(),
                );
                merge_shutter_timings(&mut combined, sub_timings, frame_index, nominal_time_s);
            }
            let timings = combined.unwrap_or(PassTimings { frame_index, time_s: nominal_time_s, ..PassTimings::default() });
            self.frame_index = frame_index;
            self.time_s = nominal_time_s;
            self.rendered_any = true;
            self.cached_raw_readback = None;
            self.last_timings = Some(timings.clone());
            if self.record_history {
                self.timings_history.push(timings.clone());
            }
            Ok(timings)
        }
    }
}