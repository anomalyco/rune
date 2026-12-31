//! Idle-stop state and the machine-readable clip sidecar.
use rune_json::{Value, json};

use crate::tooling::{Args, Ev, Kind};
use super::{frame::{HeadlessGpu, HeadlessLoop}, windows::{HostedWindow, WindowPool}};

#[doc(hidden)] pub fn window_idle(window: &HostedWindow) -> bool {
    let rt = window.app.rt();
    #[cfg(not(target_arch = "wasm32"))]
    if window.app.text_idle_owed() {
        return false;
    }
    window.idle && !rt.has_pending_wakes() && !rt.stale() && !window.pending() && !window.app.overlay_fading()
}

#[derive(Default)]
#[doc(hidden)] pub enum IdleStop {
    #[default]
    Busy,
    Idle { since: usize },
}

impl IdleStop {
    #[doc(hidden)] pub fn frame(&mut self, k: usize, dt: f64, idle: bool, script_done: bool, tail: Option<f64>) -> bool {
        // Frame zero establishes layout; frame one also gives on_ready a chance to schedule work.
        if k == 0 || !idle || !script_done {
            *self = Self::Busy;
            return false;
        }
        let since = match self {
            Self::Busy => { *self = Self::Idle { since: k }; k }
            Self::Idle { since } => *since,
        };
        tail.is_some_and(|tail| (k - since) as f64 * dt + 1e-9 >= tail)
    }

    #[doc(hidden)] pub fn idle_at(&self) -> Option<usize> {
        match self { Self::Busy => None, Self::Idle { since } => Some(*since) }
    }
}

#[doc(hidden)] pub fn write(
    args: &Args, state: &HeadlessLoop<'_>, script: &[Ev], pixel_size: (u32, u32),
    frames: usize, idle_at: Option<usize>,
) -> Result<(), String> {
    let Some(path) = &args.clip_out else { return Ok(()) };
    let mut cpu = state.cpu_ms.clone();
    // `total_cmp` ties are bit-identical, so the unstable sort yields the same order.
    rune_core::sort::small_sort_unstable_by(&mut cpu, |a, b| a.total_cmp(b).is_lt());
    let q = |p: f64| if cpu.is_empty() { 0.0 } else { cpu[((cpu.len() - 1) as f64 * p).round() as usize] };
    let marks: Vec<Value> = script.iter().filter_map(|ev| match &ev.kind {
        Kind::Mark(name) => Some(json!({ "name": name, "timeSec": ev.t, "frame": (ev.t * args.fps).round() as usize })),
        _ => None,
    }).collect();
    let mut value = json!({
        "scene": args.scene.as_deref(), "story": args.playground.as_ref().and_then(|s| s.as_deref()),
        "variant": args.variant.as_deref(), "sizePt": [state.size.0, state.size.1], "scale": state.scale,
        "pixelSize": [pixel_size.0, pixel_size.1], "cropPx": state.clip_crop.get(),
        "fps": args.fps, "videoFps": args.video_rate(), "framesWritten": frames,
        "durationSec": frames as f64 / args.video_rate(),
        "marks": marks, "idleAtFrame": idle_at, "animatingFrames": state.anim_ms.len(),
        "cpuMsP50": q(0.5), "cpuMsP95": q(0.95),
    });
    if let Some(settle) = state.settle_summary.to_json() {
        value["settle"] = settle;
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| crate::tooling::path_error(parent, &e))?;
    }
    std::fs::write(path, rune_json::to_vec_pretty(&value).map_err(|e| e.to_string())?)
        .map_err(|e| crate::tooling::path_error(path, &e))
}

#[cold]
#[inline(never)]
fn read_target_once_with<R>(
    g: &HeadlessGpu,
    f: impl FnOnce(crate::tooling::record::MappedReadback<'_>) -> Result<R, String>,
) -> Result<R, String> {
    let mut rb = crate::tooling::record::Readback::with_format(
        &g.gpu.device,
        g.target.width,
        g.target.height,
        g.target_format,
        g.alpha.is_none(),
        1,
    );
    let mut encoder = g.gpu.device.create_command_encoder(&Default::default());
    rb.copy(&mut encoder, &g.target, ());
    g.gpu.queue.submit([encoder.finish()]);
    rb.submitted();
    rb.try_pop_mapped_with(&g.gpu.device, true, |(), mapped| f(mapped))?
        .ok_or_else(|| "a frame's readback failed; no image was written".to_owned())
}

#[cold]
#[inline(never)]
fn read_target_once(g: &HeadlessGpu) -> Result<Vec<u8>, String> {
    let (format, premultiplied) = (g.target_format, g.alpha.is_none());
    read_target_once_with(g, |mapped| {
        let raw = rune_staging::try_unpad_rows(
            mapped.data,
            mapped.row_bytes,
            mapped.height,
            mapped.padded_row,
        )
        .ok_or_else(|| "failed to allocate GPU readback pixel buffer".to_owned())?;
        Ok(crate::tooling::record::decode_readback_to_srgb_rgba8(raw, format, premultiplied))
    })
}

#[cold]
#[inline(never)]
fn capture_early_snapshot(
    state: &mut HeadlessLoop<'_>,
    win: &mut HostedWindow,
    k: usize,
) -> Result<Vec<u8>, String> {
    if state.target_rendered_frame == Some(k) {
        if state.cpu.is_none()
            && let Some(g) = state.gpu.as_deref()
            && !g.target.has_readback()
        {
            return read_target_once(g);
        }
        return state.capture_last_frame_srgb_rgba8(win, k);
    }
    // Non-`--until-idle` early exits (such as `Tx::quit()`) may reach `finish_snapshot` with an
    // initial target allocated without a readback buffer; attach one lazily before rendering `k`.
    if state.args.until_idle.is_none() {
        if state.gpu.is_none() && state.cpu.is_none() {
            state.ensure_pixel_backend(win.app.as_mut())?;
        }
        if let Some(hard) = state.cpu.as_deref_mut().and_then(|c| c.prepare_and_check_blocker(win.app.rt_mut())) {
            state.promote_cpu_to_gpu(win.app.as_mut()).map_err(|err| {
                format!("CPU renderer cannot draw {} and GPU promotion failed: {err}", hard.name())
            })?;
        }
    }
    if let Some(g) = state.gpu.as_deref_mut() {
        if !g.target.has_readback() {
            let (w, h, fmt) = (g.target.width, g.target.height, g.target_format);
            let hdr_encode = g.gpu_sink.as_ref().is_some_and(|d| d.encode().is_hdr());
            g.target = super::gpu_sink::make_headless_target_with_binding(
                &g.gpu.device,
                w,
                h,
                fmt,
                false,
                true,
                hdr_encode,
            );
        }
        g.renderer.disarm_damage();
    }
    state.capture_last_frame_srgb_rgba8(win, k)
}

/// An implicit end snapshot follows an early stop rather than disappearing at the old cap.
#[doc(hidden)] pub fn finish_snapshot(state: &mut HeadlessLoop<'_>, pool: &mut WindowPool, k: usize) -> Result<(), String> {
    if k >= state.snap_frame || state.args.at.is_some() || state.args.at_mark.is_some() { return Ok(()); }
    let Some(cap) = pool.capture else { return Ok(()) };
    if let Some(path) = &state.args.snap {
        let use_shutter = state.active_shutter().is_some()
            && state.shutter_accum.sample_count() > 0
            && state.shutter_accum.size() == (state.wp, state.hp);
        let no_lights = !state.args.chrome_overlay
            || pool.windows[cap]
                .app
                .rt()
                .headless_chrome_current()
                .traffic_light_rects_in(state.size.0, crate::labels::rtl())
                .is_none();
        if !use_shutter
            && state.target_rendered_frame == Some(k)
            && state.cpu.is_none()
            && no_lights
            && !rune_host::app::headless_run::has_headless_popup_snapshots()
            && let Some(g) = state.gpu.as_deref()
            && !g.target.has_readback()
            && super::capture::is_passthrough_rgba8(g.target_format)
            && g.target.width == state.wp
            && g.target.height == state.hp
        {
            let rt = pool.windows[cap].app.rt();
            let rect = crate::tooling::crop::snap_rect(rt, state.args, state.scale, (state.wp, state.hp))?
                .unwrap_or([0, 0, state.wp, state.hp]);
            read_target_once_with(g, |mapped| {
                super::capture::write_mapped_rgba8_snap(path, state.wp, state.hp, &mapped, rect)
            })?;
        } else {
            let mut px = if use_shutter {
                state.shutter_accum.resolve_srgb_rgba8()
            } else {
                capture_early_snapshot(state, &mut pool.windows[cap], k)?
            };
            // Release the CPU painter's full-frame buffer before PNG encoding; `state.gpu` stays live
            // for `finish_readbacks`, `gpu_sink.finish_all`, device drain, and `report_run_summary`.
            state.cpu = None;
            let rt = pool.windows[cap].app.rt();
            if state.args.chrome_overlay
                && let Some(lights) = rt.headless_chrome_current().traffic_light_rects_in(state.size.0, crate::labels::rtl())
            {
                super::paint_traffic_lights(&mut px, state.wp, state.hp, state.scale, &lights);
                super::chrome::report_traffic_light_overlaps(rt, &lights);
            }
            rune_host::app::headless_run::composite_headless_popups_rgba8(&mut px, state.wp, state.hp, state.scale);
            let rect = crate::tooling::crop::snap_rect(rt, state.args, state.scale, (state.wp, state.hp))?
                .unwrap_or([0, 0, state.wp, state.hp]);
            let cropped = (rect != [0, 0, state.wp, state.hp]).then(|| crate::tooling::crop::crop(&px, state.wp, rect));
            crate::render::write_png(path, rect[2], rect[3], cropped.as_deref().unwrap_or(&px))
                .map_err(|e| crate::tooling::path_error(path, &e))?;
        }
    }
    let rt = pool.windows[cap].app.rt();
    if let Some(path) = &state.args.tree {
        let mut tree = crate::tooling::tree_json_core(rt, k as f64 * state.dt);
        if let Some(placed) = &state.placed { tree["placed"] = placed.clone(); }
        if let Some(outcome) = state.settle_outcome { tree["settle"] = outcome.to_json(); }
        crate::tooling::apply_tree_hook(&mut tree);
        crate::tooling::try_write_tree_file(path, &tree.to_string())?;
    }
    Ok(())
}
