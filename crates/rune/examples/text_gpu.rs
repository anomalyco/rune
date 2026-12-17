//! Text drawn from outlines on the GPU against the glyph atlas: stills, and GPU frame times.
//!
//! `cargo run --profile perf -p rune --example text_gpu -- snap <dir> [scale]` writes a paragraph
//! at rest (atlas) and mid-zoom (outlines) at the same zoom, and the zoom sweep's frames.
//! `cargo run --profile perf -p rune --example text_gpu -- perf [scale]` prints the GPU time of
//! the frame pass (timestamp queries, median of 200 frames) for a full screen of text at rest,
//! scrolling and zooming. `WGPU_ADAPTER_NAME` picks the adapter.

use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use rune::render::{Gpu, KIND_GLYPH, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::text::TextSystem;
use rune::{Color, Cx, El, Env, Live, Runtime, TextStyle, col, el, text};
use rune_render_core::gpu_timer::summarize_strict_gpu_series_ms;

const WARMUP_FRAMES: usize = 20;
const MEASURED_FRAMES: usize = 200;
const QUERY_COUNT: u32 = (MEASURED_FRAMES * 2) as u32;
const TIMESTAMP_BUFFER_BYTES: u64 = (QUERY_COUNT as u64) * std::mem::size_of::<u64>() as u64;

const PARAGRAPH: &str = "Windfoil integrates each glyph's outline over the pixel box in closed form, so text that \
zooms, scrolls or turns stays as sharp as text at rest. Quick zephyrs blow, vexing daft Jim; \
0123456789 (){}[] -> => != <= Ag Wa To fi fl ff — “quotes” ‘and’ «more».";

const CJK: &str = "文字は輪郭から直接描かれ、拡大しても鮮明です。中文排版测试：汉字笔画清晰度。한국어 글꼴 테스트입니다. نص عربي للاختبار والتجربة";

struct State {
    content: &'static str,
    zoom: Live<f32>,
    scroll: f32,
    lines: usize,
    size: f32,
    dark: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let grey = |v: u8| { let c = rune::color::srgb_decode(v as f32 / 255.0); Color { r: c, g: c, b: c, a: 1.0 } };
    let (bg, fg) = if s.dark { (grey(0x16), grey(0xed)) } else { (grey(0xff), grey(0x16)) };
    let mut body = col().gap(4.0).w_full();
    for i in 0..s.lines {
        let style = match i % 4 {
            0 => TextStyle::new(s.size, 440.0),
            1 => TextStyle::new(s.size, 400.0).mono(),
            2 => TextStyle::new(s.size * 1.25, 600.0),
            _ => TextStyle::new(s.size * 0.85, 400.0),
        };
        body = body.child(text(s.content).font(style).color(fg).w_full());
    }
    el().w_full().h_full().fill(bg).padding(16.0).child(
        el().key("canvas").w_full().live_scale(&s.zoom).offset(0.0, -s.scroll).child(body),
    )
}

fn frame(
    gpu: &Gpu,
    renderer: &mut Renderer,
    rt: &mut Runtime<State>,
    out: &Offscreen,
    writes: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
    copy_out: bool,
) {
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (out.width, out.height));
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw_timed(&mut enc, &out.view, rt.clear_color(), writes);
    if copy_out { out.copy(&mut enc); }
    renderer.submit(&gpu.queue, enc);
}

fn snap(gpu: &Gpu, renderer: &mut Renderer, rt: &mut Runtime<State>, out: &Offscreen, path: &std::path::Path) {
    frame(gpu, renderer, rt, out, None, true);
    let rgba = out.read(&gpu.device);
    rune::render::write_png(path, out.width, out.height, &rgba).expect("write png");
}

fn runtime(scale: f32, size: (f32, f32), lines: usize, dark: bool) -> Runtime<State> {
    let content = if std::env::args().any(|a| a == "cjk") { CJK } else { PARAGRAPH };
    let state = State { content, zoom: Live::new(1.0), scroll: 0.0, lines, size: 13.0, dark };
    Runtime::with_text(state, view, size, Env::new(dark, scale), TextSystem::default())
}

fn outlined(rt: &Runtime<State>) -> usize {
    rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH && i.radii[3] > 0.0).count()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("snap") => {
            let dir = std::path::PathBuf::from(args.get(1).expect("snap <dir> [scale]"));
            let scale: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
            std::fs::create_dir_all(&dir).unwrap();
            let gpu = Gpu::headless();
            for dark in [false, true] {
                let size = (520.0, 300.0);
                let out = Offscreen::new(&gpu.device, (size.0 * scale) as u32, (size.1 * scale) as u32);
                let mut renderer = if args.get(4).is_some_and(|a| a == "classic") { Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT) } else { Renderer::new(&gpu.device, OFFSCREEN_FORMAT) };
                let mut rt = runtime(scale, size, 4, dark);
                if let Some(mode) = args.get(3) { rt.set_font_smoothing(smoothing(mode)); }
                let zoom = rt.state.zoom.clone();
                let tag = if dark { "dark" } else { "light" };
                // `gpu`: the renderer says first that it fills masks, so the first frame's are GPU-filled.
                if args.get(5).is_some_and(|a| a == "gpu") {
                    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &[], (out.width, out.height));
                }
                let t0 = rune::time::now();
                rt.frame(0.0);
                println!("first frame {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
                snap(&gpu, &mut renderer, &mut rt, &out, &dir.join(format!("rest-{tag}.png")));
                println!("at rest: shader {}", renderer.uber_shader());
                for (i, k) in [1.0f32, 1.06, 1.3, 1.6, 2f32.powf(0.25), std::f32::consts::SQRT_2].iter().enumerate() {
                    zoom.set(*k);
                    rt.frame(1.0 / 120.0);
                    let moving = outlined(&rt);
                    snap(&gpu, &mut renderer, &mut rt, &out, &dir.join(format!("zoom{i}-moving-{tag}.png")));
                    for _ in 0..40 { rt.frame(1.0 / 120.0); }
                    let resting = outlined(&rt);
                    snap(&gpu, &mut renderer, &mut rt, &out, &dir.join(format!("zoom{i}-rest-{tag}.png")));
                    println!("zoom {k}: {moving} outline glyphs moving, {resting} at rest, shader {}", renderer.uber_shader());
                }
            }
            ExitCode::SUCCESS
        }
        Some("perf") => perf(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1.5), args.get(2).map(String::as_str)),
        _ => {
            eprintln!("usage: text_gpu snap <dir> [scale] | perf [scale]");
            ExitCode::FAILURE
        }
    }
}

struct WorkloadStats {
    median_ms: f64,
    p90_ms: f64,
    outline_glyphs: usize,
}

fn measure_workload(
    gpu: &Gpu,
    info: &rune_gpu::AdapterInfo,
    period_ns: f32,
    out: &Offscreen,
    renderer: &mut Renderer,
    rt: &mut Runtime<State>,
    workload: &str,
    scratch: &mut Vec<f64>,
    step: &mut dyn FnMut(&mut Runtime<State>, usize),
) -> Result<WorkloadStats, String> {
    let queries = gpu.device.create_query_set(&rune_gpu::QuerySetDescriptor {
        label: Some("text-gpu-timestamps"),
        ty: rune_gpu::QueryType::Timestamp,
        count: QUERY_COUNT,
    });
    let resolve = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("text-gpu-timestamp-resolve"),
        size: TIMESTAMP_BUFFER_BYTES,
        usage: rune_gpu::BufferUsages::QUERY_RESOLVE | rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let read = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("text-gpu-timestamp-read"),
        size: TIMESTAMP_BUFFER_BYTES,
        usage: rune_gpu::BufferUsages::MAP_READ | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    for f in 0..(WARMUP_FRAMES + MEASURED_FRAMES) {
        step(rt, f);
        rt.frame(1.0 / 120.0);
        let writes = f.checked_sub(WARMUP_FRAMES).map(|sample_idx| {
            let first = (sample_idx * 2) as u32;
            rune_gpu::RenderPassTimestampWrites {
                query_set: &queries,
                beginning_of_pass_write_index: Some(first),
                end_of_pass_write_index: Some(first + 1),
            }
        });
        frame(gpu, renderer, rt, out, writes, false);
        // Wait for each render command buffer to finish on the GPU before continuing and before
        // resolving queries so Metal counter resolves never race the pass's final fragment sample.
        if let Err(err) = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()) {
            return Err(format!(
                "text_gpu perf failed: GPU poll failed after render submission \
                 (adapter={} backend={:?} workload={workload} frame={f} period_ns={period_ns}): {err}",
                info.name, info.backend
            ));
        }
    }

    let mut enc = gpu.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("text-gpu-timestamp-resolve"),
    });
    enc.resolve_query_set(&queries, 0..QUERY_COUNT, &resolve, 0);
    enc.copy_buffer_to_buffer(&resolve, 0, &read, 0, TIMESTAMP_BUFFER_BYTES);
    gpu.queue.submit([enc.finish()]);

    let map_result = Arc::new(Mutex::new(None));
    let map_slot = Arc::clone(&map_result);
    read.slice(..).map_async(rune_gpu::MapMode::Read, move |res| {
        *map_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
    });
    if let Err(err) = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()) {
        return Err(format!(
            "text_gpu perf failed: GPU poll failed during timestamp readback \
             (adapter={} backend={:?} workload={workload} period_ns={period_ns}): {err}",
            info.name, info.backend
        ));
    }
    match map_result.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some(Ok(())) => {}
        Some(Err(err)) => {
            return Err(format!(
                "text_gpu perf failed: timestamp buffer map_async failed \
                 (adapter={} backend={:?} workload={workload} period_ns={period_ns}): {err:?}",
                info.name, info.backend
            ));
        }
        None => {
            return Err(format!(
                "text_gpu perf failed: timestamp buffer map_async did not complete \
                 (adapter={} backend={:?} workload={workload} period_ns={period_ns})",
                info.name, info.backend
            ));
        }
    }

    let mut pairs = Vec::with_capacity(MEASURED_FRAMES);
    {
        let mapped = match read.slice(..).get_mapped_range() {
            Ok(range) => range,
            Err(err) => {
                read.unmap();
                return Err(format!(
                    "text_gpu perf failed: get_mapped_range failed \
                     (adapter={} backend={:?} workload={workload} period_ns={period_ns}): {err:?}",
                    info.name, info.backend
                ));
            }
        };
        if mapped.len() != TIMESTAMP_BUFFER_BYTES as usize {
            let len = mapped.len();
            drop(mapped);
            read.unmap();
            return Err(format!(
                "text_gpu perf failed: unexpected timestamp readback size {len} B \
                 (expected {TIMESTAMP_BUFFER_BYTES} B; adapter={} backend={:?} workload={workload} period_ns={period_ns})",
                info.name, info.backend
            ));
        }
        for chunk in mapped.chunks_exact(16) {
            let begin = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
            let end = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            pairs.push([begin, end]);
        }
    }
    read.unmap();

    let (median_ms, p90_ms) =
        summarize_strict_gpu_series_ms(&pairs, period_ns, scratch).map_err(|(sample_idx, err)| {
            let raw = pairs.get(sample_idx).copied().unwrap_or([0, 0]);
            let frame = WARMUP_FRAMES + sample_idx;
            format!(
                "text_gpu perf failed: invalid GPU timestamp sample \
                 (adapter={} backend={:?} workload={workload} frame={frame} \
                 ticks=[{}, {}] period_ns={period_ns}): {err}",
                info.name, info.backend, raw[0], raw[1]
            )
        })?;

    Ok(WorkloadStats {
        median_ms,
        p90_ms,
        outline_glyphs: outlined(rt),
    })
}

fn perf(scale: f32, mode: Option<&str>) -> ExitCode {
    let gpu = match Gpu::try_with_features(Gpu::instance(), None, rune_gpu::Features::TIMESTAMP_QUERY) {
        Ok(gpu) => gpu,
        Err(err) => {
            eprintln!("text_gpu perf failed: could not acquire GPU with TIMESTAMP_QUERY: {err}");
            return ExitCode::FAILURE;
        }
    };
    let info = gpu.adapter.get_info();
    let period_ns = gpu.queue.get_timestamp_period();
    if !gpu.device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY) {
        eprintln!(
            "text_gpu perf failed: adapter lacks wgpu::Features::TIMESTAMP_QUERY \
             (adapter={} backend={:?} period_ns={period_ns})",
            info.name, info.backend
        );
        return ExitCode::FAILURE;
    }
    if !period_ns.is_finite() || period_ns <= 0.0 {
        eprintln!(
            "text_gpu perf failed: invalid GPU timestamp period \
             (adapter={} backend={:?} period_ns={period_ns}; expected finite > 0.0)",
            info.name, info.backend
        );
        return ExitCode::FAILURE;
    }

    let size = (2560.0 / scale, 1440.0 / scale);
    let out = Offscreen::new(&gpu.device, 2560, 1440);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    // `empty`: the same frame without its text, so the text's own cost is the difference.
    let mut rt = runtime(scale, size, if mode == Some("empty") { 0 } else { 48 }, false);
    if let Some(mode) = mode { rt.set_font_smoothing(smoothing(mode)); }
    let zoom = rt.state.zoom.clone();
    rt.frame(0.0);
    for _ in 0..10 { rt.frame(1.0 / 120.0); }
    let glyphs = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).count();
    let mut scratch = Vec::with_capacity(MEASURED_FRAMES);

    let still = match measure_workload(
        &gpu,
        &info,
        period_ns,
        &out,
        &mut renderer,
        &mut rt,
        "still",
        &mut scratch,
        &mut |_, _| {},
    ) {
        Ok(stats) => stats,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };
    let scroll = match measure_workload(
        &gpu,
        &info,
        period_ns,
        &out,
        &mut renderer,
        &mut rt,
        "scroll",
        &mut scratch,
        &mut |rt, f| {
            rt.state.scroll = (f % 60) as f32 * 3.0;
            rt.invalidate();
        },
    ) {
        Ok(stats) => stats,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };
    rt.state.scroll = 0.0;
    rt.invalidate();
    let zooming = match measure_workload(
        &gpu,
        &info,
        period_ns,
        &out,
        &mut renderer,
        &mut rt,
        "zoom",
        &mut scratch,
        &mut |_, f| {
            zoom.set(1.0 + 0.25 * ((f as f32) * 0.05).sin().abs());
        },
    ) {
        Ok(stats) => stats,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "adapter={} backend={:?} scale={scale} mode={mode:?} glyphs={glyphs} shader={}",
        info.name,
        info.backend,
        renderer.uber_shader()
    );
    for (name, stats) in [("still", still), ("scroll", scroll), ("zoom", zooming)] {
        println!(
            "METRIC case={name} scale={scale} mode={} median_ms={} p90_ms={} outline_glyphs={}",
            mode.unwrap_or("default"),
            format_ms(stats.median_ms),
            format_ms(stats.p90_ms),
            stats.outline_glyphs
        );
    }
    ExitCode::SUCCESS
}

/// Formats a positive millisecond duration without rounding sub-0.1 us values down to `0.0000`.
fn format_ms(ms: f64) -> String {
    if ms >= 0.0001 {
        format!("{ms:.4}")
    } else if ms >= 0.000_001 {
        format!("{ms:.6}")
    } else {
        format!("{ms:.3e}")
    }
}

/// A mode by its name in lower case (`windfoilrgb`, `cleartype`, ...); Windfoil for any other.
fn smoothing(name: &str) -> rune::FontSmoothing {
    rune::FontSmoothing::ALL.into_iter().find(|m| format!("{m:?}").eq_ignore_ascii_case(name)).unwrap_or(rune::FontSmoothing::Windfoil)
}
