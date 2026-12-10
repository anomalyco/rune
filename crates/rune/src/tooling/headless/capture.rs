//! Offscreen readback sink, dynamic capture-target rebinding, and end-of-run summaries for
//! non-`--desktop` headless runs.

use crate::tooling::{Args, Ev, Trace};

use super::frame::{FrameShot, HeadlessLoop};
use super::windows::{HostedWindow, WindowPool};
use super::{Timeline, dims_px, paint_traffic_lights, publish_run};

/// Receives finished offscreen readbacks in frame order and owns the PNG/video writer and strip
/// crops so the capture target can rebind cleanly when a dynamic `--window KEY` opens mid-run.
pub(super) struct OutputSink<'a> {
    pub(super) args: &'a Args,
    pub(super) scale: f32,
    pub(super) start_frame: usize,
    pub(super) gap: u32,
    pub(super) writer: crate::tooling::record::Writer,
    pub(super) pending_sink: Option<Box<dyn crate::tooling::FrameSink>>,
    pub(super) strip: Vec<Vec<u8>>,
    pub(super) strip_size: Option<(u32, u32)>,
    pub(super) video_size: Option<(u32, u32)>,
    pub(super) crops_px: Vec<[u32; 4]>,
    pub(super) frames_written: usize,
    pub(super) clip_crop: &'a std::cell::Cell<Option<[u32; 4]>>,
    pub(super) snap_crop: &'a std::cell::Cell<Option<[u32; 4]>>,
    pub(super) cpu_boot: &'a std::cell::RefCell<Option<crate::render::cpu_boot::tool::Tool>>,
}

impl OutputSink<'_> {
    pub(super) fn has_sink(&self) -> bool {
        self.pending_sink.is_some() || self.writer.has_sink()
    }

    pub(super) fn deliver(&mut self, shot: FrameShot, mut px: Vec<u8>) -> Result<(), String> {
        let FrameShot { shot, chrome, size, wp, hp, time_s } = shot;
        if shot.snap && let Some(tool) = self.cpu_boot.borrow_mut().as_mut() { tool.gpu(&px, (wp, hp)); }
        if let Some(chrome) = chrome
            && let Some(lights) = chrome.traffic_light_rects_in(size.0, crate::labels::rtl())
        {
            paint_traffic_lights(&mut px, wp, hp, self.scale, &lights);
        }
        if shot.snap && let (Some(path), Some(r)) = (&self.args.snap, self.snap_crop.get()) {
            crate::render::write_png(path, r[2], r[3], &crate::tooling::crop::crop(&px, wp, r))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        } else if shot.snap {
            self.writer.set_size((wp, hp));
            self.writer.png(self.args.snap.clone().unwrap(), px.clone())?;
        }
        let (wp, hp) = if let Some(r) = self.clip_crop.get() {
            px = crate::tooling::crop::padded(&px, (wp, hp), r);
            (r[2], r[3])
        } else { (wp, hp) };
        if shot.dump {
            if self.args.strip.is_some() {
                let (sw, sh) = *self.strip_size.get_or_insert((wp, hp));
                if self.strip.is_empty() {
                    self.crops_px = crate::tooling::strip::crops_px(&self.args.crops, self.scale, (sw, sh))?;
                }
                let strip_px = fit_frame_size(&px, (wp, hp), (sw, sh));
                self.strip.push(crate::tooling::tile(&strip_px, sw, sh, &self.crops_px, self.gap));
            }
            if let Some(dir) = &self.args.out {
                self.writer.set_size((wp, hp));
                self.writer.png(dir.join(format!("frame_{:04}.png", shot.k - self.start_frame)), px.clone())?;
            }
        }
        if shot.dump || shot.video || shot.sink { self.frames_written += 1; }
        if shot.sink {
            if let Some(sink) = self.pending_sink.take() {
                self.writer.attach_sink(sink)?;
            }
            let rgba = if shot.video { px.clone() } else { std::mem::take(&mut px) };
            self.writer.sink_frame(crate::tooling::CapturedFrame {
                width: wp,
                height: hp,
                scale: self.scale,
                index: shot.k - self.start_frame,
                time_s,
                rgba,
            })?;
        }
        if shot.video {
            let (vw, vh) = *self.video_size.get_or_insert((wp, hp));
            if !self.writer.has_video() && let Some(path) = &self.args.video {
                self.writer.set_size((vw, vh));
                self.writer.video(path, self.args.video_rate(), self.args.seekable)?;
            }
            let frame_px = if (wp, hp) == (vw, vh) {
                px
            } else {
                crate::tooling::crop::padded(&px, (wp, hp), [0, 0, vw, vh])
            };
            self.writer.frame(frame_px)?;
        }
        Ok(())
    }

    pub(super) fn rebind(&mut self, px: (u32, u32)) -> Result<bool, String> {
        if self.strip_size.is_none() {
            self.crops_px = crate::tooling::strip::crops_px(&self.args.crops, self.scale, px)?;
        }
        self.writer.set_size(px);
        Ok(self.args.video.is_some())
    }
}

/// Computes physical pixel dimensions for `size` at `scale`, clamped to `1..=max_dim`.
pub(super) fn clamped_dims_px(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    let max = max_dim.max(1);
    let (w, h) = dims_px(size, scale);
    (w.min(max), h.min(max))
}

/// Keeps fixed-dimension sinks (`--strip` tiles and `--video` frames) aligned after a mid-run
/// resize by cropping overflow and zero-padding shortfall from the top-left corner.
fn fit_frame_size<'a>(
    px: &'a [u8],
    actual: (u32, u32),
    fixed: (u32, u32),
) -> std::borrow::Cow<'a, [u8]> {
    if actual == fixed {
        std::borrow::Cow::Borrowed(px)
    } else {
        std::borrow::Cow::Owned(crate::tooling::crop::padded(px, actual, [0, 0, fixed.0, fixed.1]))
    }
}

/// Resizes offscreen GPU capture resources when the capture window changes size from a script
/// `resize` event, draining in-flight readbacks at the previous dimensions first.
pub(super) fn resize_capture_target(
    state: &mut HeadlessLoop<'_>,
    sink: &mut OutputSink<'_>,
    win: &HostedWindow,
    scale: f32,
) -> Result<(), String> {
    let max_dim = state.gpu.device.limits().max_texture_dimension_2d;
    let (new_wp, new_hp) = clamped_dims_px(win.size, scale, max_dim);
    state.size = win.size;
    if (new_wp, new_hp) == (state.wp, state.hp) {
        return Ok(());
    }
    if let Some(rb) = state.readback.as_mut() {
        for (shot, px) in rb.try_finish(&state.gpu.device)? {
            sink.deliver(shot, px)?;
        }
    }
    if let Some(driver) = state.gpu_sink.as_mut() {
        driver.finish_in_flight(&state.gpu.device)?;
    }
    state.wp = new_wp;
    state.hp = new_hp;
    state.target = state.new_target(new_wp, new_hp);
    state.shutter_accum.clear();
    state.readback = None;
    state.alpha = win.transparent.then(|| {
        crate::render::surface_alpha::AlphaSurface::new(&state.gpu.device, state.target_format, (new_wp, new_hp))
    });
    Ok(())
}

/// Rebinds offscreen GPU capture resources to `win` when a dynamically opened `--window KEY`
/// becomes the capture target mid-run (or reopens after closing).
#[allow(clippy::too_many_arguments)]
pub(super) fn rebind_capture_target(
    state: &mut HeadlessLoop<'_>,
    sink: &mut OutputSink<'_>,
    win: &mut HostedWindow,
    args: &Args,
    script: &[Ev],
    timeline: &Timeline,
    scale: f32,
    fps: f64,
    gate_out: Option<&std::path::PathBuf>,
) -> Result<(), String> {
    if let Some(rb) = state.readback.as_mut() {
        for (shot, px) in rb.try_finish(&state.gpu.device)? { sink.deliver(shot, px)?; }
    }
    if let Some(driver) = state.gpu_sink.as_mut() {
        driver.finish_in_flight(&state.gpu.device)?;
    } else if let Some(gs) = win.gpu_frame_sink.take() {
        state.gpu_sink = Some(super::gpu_sink::GpuSinkDriver::try_new(gs, crate::tooling::record::DEPTH)?);
    }
    let max_dim = state.gpu.device.limits().max_texture_dimension_2d;
    let (new_wp, new_hp) = clamped_dims_px(win.size, scale, max_dim);
    let plan = super::gpu_sink::resolve_capture_plan(
        state.requested_gpu_format(),
        state.gpu_encode(),
        win.app.rt().srgb_blend(),
    );
    let (new_format, new_srgb) = (plan.render_format, plan.srgb_blend);
    win.app.rt_mut().set_srgb_blend(new_srgb);
    state.size = win.size;
    state.wp = new_wp;
    state.hp = new_hp;
    state.limits = win.limits;
    state.frame_anim = win.frame_anim;
    state.idle = win.idle;
    state.has_comp = win.app.has_compositor();
    state.placed = win.placed.clone();
    if let Some(p) = win.early_place.take() { state.early_place = Some(p); }
    state.reports = crate::frame::encoded::FrameReports::with_observability(
        win.on_frame_encoded.take(),
        win.observability.wants_stages(),
        win.observability.observation_slot(),
        Some(&win.key),
    );
    state.reports.set_refresh(Some(fps));
    if state.target_format != new_format {
        state.target_format = new_format;
        crate::window::rebuild_renderer_core(&state.gpu.device, &mut state.renderer, new_format, win.app.rt_mut());
    } else {
        state.renderer.attach_text(&mut win.app.rt_mut().text.atlas);
    }
    state.renderer.set_srgb_blend(new_srgb);
    state.target = state.new_target(new_wp, new_hp);
    state.shutter_accum.clear();
    state.readback = None;
    state.alpha = win.transparent.then(|| crate::render::surface_alpha::AlphaSurface::new(&state.gpu.device, new_format, (new_wp, new_hp)));
    if let Some((ov, ui)) = state.overlay.as_mut() {
        *ov = crate::input::keycaps::Overlay::try_new(win.size, scale, args.keys, args.keys_theme, args.pointer)?;
        ov.set_srgb_blend(new_srgb);
        ui.set_format(&state.gpu.device, new_format);
    }
    if !sink.has_sink() && let Some(s) = win.frame_sink.take() {
        sink.pending_sink = Some(s);
    }
    state.has_video = sink.rebind((new_wp, new_hp))?;
    state.has_sink = sink.has_sink();
    if state.trace.is_none() && let Some(p) = &args.trace {
        let mut tr = Trace::try_open(p, win.size, fps, scale)?;
        tr.all = args.trace_all;
        win.app.rt_mut().frame.enable_trace_channels(true);
        win.app.rt_mut().scene.store_mut().audit_retargets(true);
        state.trace = Some(tr);
    }
    if state.gate.is_none() && gate_out.is_some() {
        state.gate = Some(win.app.new_gate(fps));
    }
    publish_run(args, script, timeline, scale, win.size);
    Ok(())
}

/// Prints the end-of-run frame timing summary, compositor summary, and unexecuted open_url /
/// open_path requests across all hosted windows.
pub(super) fn report_run_summary(
    state: &mut HeadlessLoop<'_>,
    pool: &mut WindowPool,
    fps: f64,
    frames: usize,
    last_frame: usize,
    wall: crate::time::Instant,
) -> Result<(), String> {
    if frames > 0 {
        let wall = wall.elapsed().as_secs_f64();
        eprintln!("rune: {} frames in {wall:.2} s wall ({:.1} frames/s)", last_frame + 1, (last_frame + 1) as f64 / wall);
    }
    if let Some(line) = state.settle_summary.timeout_summary_line() {
        eprintln!("{line}");
    }
    let loop_checked = state.loop_check.report();
    let q = |v: &mut Vec<f64>, p: f64| {
        v.sort_by(f64::total_cmp);
        if v.is_empty() { 0.0 } else { v[((v.len() - 1) as f64 * p).round() as usize] }
    };
    if !state.cpu_ms.is_empty() {
        let mut sorted = state.cpu_ms.clone();
        #[cfg(feature = "frame-profile")]
        state.profile.report();
        let steady: Vec<f64> = state.cpu_ms.iter().skip(1).copied().collect();
        let mean = if steady.is_empty() { state.cpu_ms[0] } else { steady.iter().sum::<f64>() / steady.len() as f64 };
        let cap = &pool.windows[pool.capture.unwrap()];
        eprintln!(
            "rune: {} frames at {fps} fps, gpu init {:.1} ms, first frame {:.2} ms, frame cpu mean {mean:.3} ms p50 {:.3} p95 {:.3} max {:.3}, {} instances",
            state.cpu_ms.len(),
            state.init_ms,
            state.cpu_ms[0],
            q(&mut sorted, 0.5),
            q(&mut sorted, 0.95),
            q(&mut sorted, 1.0),
            cap.app.rt().instances.len()
        );
        let budget_ms = 1000.0 / fps;
        eprintln!(
            "rune: frame cpu p99 {:.3} ms, over budget {} of {} frames after the first ({budget_ms:.2} ms a frame at {fps} fps)",
            q(&mut sorted, 0.99),
            steady.iter().filter(|ms| **ms > budget_ms).count(),
            steady.len()
        );
        let (a50, a95) = (q(&mut state.anim_ms, 0.5), q(&mut state.anim_ms, 0.95));
        let (r50, r95) = (q(&mut state.rest_ms, 0.5), q(&mut state.rest_ms, 0.95));
        eprintln!(
            "rune: animating frames {} (cpu p50 {a50:.3} p95 {a95:.3} ms), at-rest frames {} (the window draws none; forced cpu p50 {r50:.3} p95 {r95:.3} ms), layout nodes {}, glyphs {}",
            state.anim_ms.len(),
            state.rest_ms.len(),
            cap.app.rt().stats.layout_nodes,
            cap.app.rt().stats.glyphs
        );
    }
    for w in &mut pool.windows {
        if let Some(s) = w.app.compositor_summary(&state.gpu.device) {
            eprintln!("{s}");
        }
        for url in w.app.rt_mut().host.take_url_requests() {
            eprintln!("rune: open_url {url} (headless: not opened)");
        }
        for req in w.app.rt_mut().host.take_path_requests() {
            eprintln!("rune: {} {} (headless: not opened)", req.action.verb(), req.path.display());
        }
    }
    loop_checked
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "capture_tests.rs"]
mod tests;
