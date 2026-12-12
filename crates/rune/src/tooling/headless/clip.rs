//! Idle-stop state and the machine-readable clip sidecar.
use serde_json::{Value, json};

use crate::tooling::{Args, Ev, Kind};
use super::{frame::HeadlessLoop, windows::{HostedWindow, WindowPool}};

pub(super) fn window_idle(window: &HostedWindow) -> bool {
    let rt = window.app.rt();
    #[cfg(not(target_arch = "wasm32"))]
    if window.app.text_idle_owed() {
        return false;
    }
    window.idle && !rt.has_pending_wakes() && !rt.stale() && !window.pending() && !window.app.overlay_fading()
}

#[derive(Default)]
pub(super) enum IdleStop {
    #[default]
    Busy,
    Idle { since: usize },
}

impl IdleStop {
    pub(super) fn frame(&mut self, k: usize, dt: f64, idle: bool, script_done: bool, tail: Option<f64>) -> bool {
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

    pub(super) fn idle_at(&self) -> Option<usize> {
        match self { Self::Busy => None, Self::Idle { since } => Some(*since) }
    }
}

pub(super) fn write(
    args: &Args, state: &HeadlessLoop<'_>, script: &[Ev], pixel_size: (u32, u32),
    frames: usize, idle_at: Option<usize>,
) -> Result<(), String> {
    let Some(path) = &args.clip_out else { return Ok(()) };
    let mut cpu = state.cpu_ms.clone();
    // `total_cmp` ties are bit-identical, so the unstable sort yields the same order.
    cpu.sort_unstable_by(f64::total_cmp);
    let q = |p: f64| if cpu.is_empty() { 0.0 } else { cpu[((cpu.len() - 1) as f64 * p).round() as usize] };
    let marks: Vec<Value> = script.iter().filter_map(|ev| match &ev.kind {
        Kind::Mark(name) => Some(json!({ "name": name, "timeSec": ev.t, "frame": (ev.t * args.fps).round() as usize })),
        _ => None,
    }).collect();
    let mut value = json!({
        "scene": args.scene, "story": args.playground.as_ref().and_then(|s| s.as_deref()),
        "variant": args.variant, "sizePt": [state.size.0, state.size.1], "scale": state.scale,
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
    std::fs::write(path, serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?)
        .map_err(|e| crate::tooling::path_error(path, &e))
}

/// An implicit end snapshot follows an early stop rather than disappearing at the old cap.
pub(super) fn finish_snapshot(state: &mut HeadlessLoop<'_>, pool: &mut WindowPool, k: usize) -> Result<(), String> {
    if k >= state.snap_frame || state.args.at.is_some() || state.args.at_mark.is_some() { return Ok(()); }
    let Some(cap) = pool.capture else { return Ok(()) };
    let rt = pool.windows[cap].app.rt();
    if let Some(path) = &state.args.snap {
        let mut px = if state.active_shutter().is_some()
            && state.shutter_accum.sample_count() > 0
            && state.shutter_accum.size() == (state.wp, state.hp)
        {
            state.shutter_accum.resolve_srgb_rgba8()
        } else {
            let g = state.gpu.as_ref().ok_or_else(|| "internal error: --snap requires GPU resources".to_owned())?;
            let mut encoder = g.gpu.device.create_command_encoder(&Default::default());
            g.target.copy(&mut encoder);
            g.gpu.queue.submit([encoder.finish()]);
            crate::tooling::record::decode_readback_to_srgb_rgba8(g.target.read(&g.gpu.device), g.target_format, g.alpha.is_none())
        };
        if state.args.chrome_overlay
            && let Some(lights) = rt.headless_chrome_current().traffic_light_rects_in(state.size.0, crate::labels::rtl())
        {
            super::paint_traffic_lights(&mut px, state.wp, state.hp, state.scale, &lights);
            super::chrome::report_traffic_light_overlaps(rt, &lights);
        }
        let rect = crate::tooling::crop::snap_rect(rt, state.args, state.scale, (state.wp, state.hp))?
            .unwrap_or([0, 0, state.wp, state.hp]);
        crate::render::write_png(path, rect[2], rect[3], &crate::tooling::crop::crop(&px, state.wp, rect))
            .map_err(|e| crate::tooling::path_error(path, &e))?;
    }
    if let Some(path) = &state.args.tree {
        let mut tree = crate::tooling::tree_json_core(rt, k as f64 * state.dt);
        if let Some(placed) = &state.placed { tree["placed"] = placed.clone(); }
        if let Some(outcome) = state.settle_outcome { tree["settle"] = outcome.to_json(); }
        crate::tooling::apply_tree_hook(&mut tree);
        crate::tooling::try_write_tree_file(path, &tree.to_string())?;
    }
    Ok(())
}

#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "clip_tests.rs"]
mod tests;
