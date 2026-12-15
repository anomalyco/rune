//! Paired, alternating off-screen benchmark comparing `CpuPainter` against software `wgpu`
//! (Windows D3D12 WARP or Linux Vulkan lavapipe/llvmpipe) for the `CpuFirst::Auto` decision
//! (#2068).
//!
//! Run with `--profile perf` (never opens a window):
//! ```sh
//! WGPU_ADAPTER_NAME="Microsoft Basic Render Driver" cargo run --profile perf -p rune --example cpu_vs_software_gpu_bench
//! WGPU_ADAPTER_NAME=llvmpipe cargo run --profile perf -p rune --example cpu_vs_software_gpu_bench
//! ```
//!
//! All scenarios run with explicit sRGB blending (`srgb_blend(true)` into `Bgra8Unorm`), matching
//! live desktop windows and `CpuPainter`. Headless timings leave out window creation, OS buffer
//! presentation (GDI `BitBlt` / `wl_shm` commit), and GPU swap-chain presentation. Memory and cold
//! mid-session handover samples run in fresh child processes so driver state and allocations never
//! bleed across runs. Outliers are kept in all medians and min/max ranges.

mod benches;
mod memory;
mod scenes;

use std::process::Command;

use rune::render::Gpu;
use rune::render::cpu_boot::NeedsGpu;

use benches::{
    bench_canvas_12500, bench_degraded_fallback, bench_hover, bench_scroll, bench_spring,
    run_handover_sample,
};
use scenes::HandoverTrigger;
use memory::{MemSample, run_memory_sample};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;
const SCALE: f32 = 1.0;
const GPU_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Bgra8Unorm;
const FRAME_ROUNDS: usize = 11;
const MEM_ROUNDS: usize = 7;
const HANDOVER_ROUNDS: usize = 7;
const CANVAS_COUNT: usize = 12_500;

fn painter_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 6)
}

fn stats(values: &[f64]) -> (f64, f64, f64) {
    assert!(!values.is_empty());
    let mut sorted = values.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    (sorted[sorted.len() / 2], sorted[0], sorted[sorted.len() - 1])
}

fn parse_kv(line: &str, key: &str) -> f64 {
    line.split('|').find_map(|p| p.strip_prefix(key)).and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("missing {key} in line: {line}"))
}

fn spawn_memory_sample(exe: &std::path::Path, mode: &str) -> MemSample {
    let out = Command::new(exe).args(["--sample-memory", mode]).output().expect("spawn memory sample");
    assert!(out.status.success(), "memory sample failed (mode={mode}): {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let rest = stdout.lines().find(|l| l.starts_with("MEM ")).expect("missing MEM line").trim_start_matches("MEM ");
    MemSample { private_mib: parse_kv(rest, "priv="), rss_mib: parse_kv(rest, "rss="), peak_mib: parse_kv(rest, "peak=") }
}

fn bench_memory(exe: &std::path::Path) {
    let (mut cp, mut cr, mut cpk) = (Vec::new(), Vec::new(), Vec::new());
    let (mut gp, mut gr, mut gpk) = (Vec::new(), Vec::new(), Vec::new());
    for round in 0..MEM_ROUNDS {
        let (c, g) = if round % 2 == 0 {
            (spawn_memory_sample(exe, "cpu"), spawn_memory_sample(exe, "gpu"))
        } else {
            let g = spawn_memory_sample(exe, "gpu");
            (spawn_memory_sample(exe, "cpu"), g)
        };
        cp.push(c.private_mib); cr.push(c.rss_mib); cpk.push(c.peak_mib);
        gp.push(g.private_mib); gr.push(g.rss_mib); gpk.push(g.peak_mib);
    }
    let (cp_m, cp_min, cp_max) = stats(&cp);
    let (cr_m, cr_min, cr_max) = stats(&cr);
    let (gp_m, gp_min, gp_max) = stats(&gp);
    let (gr_m, gr_min, gr_max) = stats(&gr);
    println!(
        "SCENARIO memory ({MEM_ROUNDS} fresh paired processes): cpu_priv_med={cp_m:.2} MiB (min={cp_min:.2} max={cp_max:.2}) cpu_rss_med={cr_m:.2} MiB (min={cr_min:.2} max={cr_max:.2}) cpu_peak_med={:.2} MiB | gpu_priv_med={gp_m:.2} MiB (min={gp_min:.2} max={gp_max:.2}) gpu_rss_med={gr_m:.2} MiB (min={gr_min:.2} max={gr_max:.2}) gpu_peak_med={:.2} MiB | saved_priv={:.2} MiB saved_rss={:.2} MiB",
        stats(&cpk).0, stats(&gpk).0, gp_m - cp_m, gr_m - cr_m
    );
}

fn bench_cold_handover(exe: &std::path::Path, kind: &str, label: &str) {
    let (mut create_ms, mut renderer_ms, mut frame_ms, mut total_ms, mut before_p, mut after_p, mut ui_frames, mut ui_max) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for _ in 0..HANDOVER_ROUNDS {
        let out = Command::new(exe).args(["--sample-handover", kind]).output().expect("spawn handover sample");
        assert!(out.status.success(), "handover sample failed ({kind}): {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let rest = stdout.lines().find(|l| l.starts_with("HANDOVER ")).expect("missing HANDOVER line").trim_start_matches("HANDOVER ");
        create_ms.push(parse_kv(rest, "gpu_create="));
        renderer_ms.push(parse_kv(rest, "renderer_new="));
        frame_ms.push(parse_kv(rest, "first_frame="));
        total_ms.push(parse_kv(rest, "total="));
        before_p.push(parse_kv(rest, "before_priv="));
        after_p.push(parse_kv(rest, "after_priv="));
        ui_frames.push(parse_kv(rest, "ui_frames="));
        ui_max.push(parse_kv(rest, "ui_max_ms="));
    }
    let (tm, tmin, tmax) = stats(&total_ms);
    println!(
        "SCENARIO cold_handover_{kind} ({HANDOVER_ROUNDS} fresh processes, {label}): total_med={tm:.2} ms (min={tmin:.2} max={tmax:.2}) [gpu_create_med={:.2} ms, renderer_new_med={:.2} ms, first_frame_med={:.2} ms] | ui_live_frames_med={:.0} ui_frame_max={:.3} ms | priv_med before={:.2} MiB after={:.2} MiB",
        stats(&create_ms).0, stats(&renderer_ms).0, stats(&frame_ms).0, stats(&ui_frames).0, stats(&ui_max).2, stats(&before_p).0, stats(&after_p).0
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--sample-memory") {
        run_memory_sample(args.get(2).map(String::as_str).unwrap_or("cpu"));
        return;
    }
    if args.get(1).map(String::as_str) == Some("--sample-handover") {
        run_handover_sample(args.get(2).map(String::as_str).unwrap_or("blur"));
        return;
    }
    if cfg!(debug_assertions) {
        eprintln!("cpu_vs_software_gpu_bench: debug build; run with --profile perf for real numbers");
    }

    let gpu = Gpu::headless();
    let info = gpu.adapter.get_info();
    let adapter_env = rune::env::var("WGPU_ADAPTER_NAME").unwrap_or_else(|| "<unset>".into());
    println!(
        "HEADER os={} arch={} adapter={:?} backend={:?} device_type={:?} WGPU_ADAPTER_NAME={} blend=srgb format={:?} size={}x{} scale={} cpu_threads={}",
        std::env::consts::OS, std::env::consts::ARCH, info.name, info.backend, info.device_type,
        adapter_env, GPU_FORMAT, WIDTH, HEIGHT, SCALE, painter_threads()
    );
    println!("NOTE headless off-screen benchmark: leaves out window creation, GDI BitBlt / wl_shm commit, and GPU swap-chain presentation; outliers kept");
    if info.device_type != rune_gpu::DeviceType::Cpu && !args.iter().any(|a| a == "--allow-hardware") {
        eprintln!("WARNING: selected adapter {:?} is {:?}, not DeviceType::Cpu; set WGPU_ADAPTER_NAME='Microsoft Basic Render Driver' (Windows) or WGPU_ADAPTER_NAME=llvmpipe (Linux)", info.name, info.device_type);
    }

    bench_hover(&gpu);
    bench_canvas_12500(&gpu);
    bench_scroll(&gpu, false, "scroll", 20);
    bench_spring(&gpu);
    bench_scroll(&gpu, true, "backdrop_blur", 10);
    bench_degraded_fallback(HandoverTrigger::Blur, NeedsGpu::LayerBlur, "degraded_blur");
    bench_degraded_fallback(HandoverTrigger::Rotate, NeedsGpu::TurnedLayer, "degraded_rotate");

    let exe = std::env::current_exe().expect("current_exe");
    bench_memory(&exe);
    bench_cold_handover(&exe, "rotate", "NeedsGpu::TurnedLayer");
    bench_cold_handover(&exe, "blur", "NeedsGpu::LayerBlur");
}
