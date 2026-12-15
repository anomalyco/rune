//! The paired CPU-versus-software-GPU timing runs.

use std::time::Duration;

use rune::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target, attach_text};
use rune::render::{Gpu, Offscreen, Renderer};
use rune::{Cx, El, Env, Runtime, el};

use crate::memory::sample_memory;
use crate::scenes::{
    HandoverTrigger, ScrollState, ShellState, SpringState, canvas_instances, scroll_view, shell_view,
    spring_view,
};
use crate::{CANVAS_COUNT, FRAME_ROUNDS, GPU_FORMAT, HEIGHT, SCALE, WIDTH, painter_threads, stats};

pub(crate) fn new_runtime<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, for_cpu: bool) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, (WIDTH as f32 / SCALE, HEIGHT as f32 / SCALE), Env::new(true, SCALE));
    rt.set_srgb_blend(true);
    if for_cpu { attach_text(&mut rt.text.atlas); }
    rt
}

pub(crate) fn new_gpu_renderer(gpu: &Gpu) -> (Renderer, Offscreen) {
    let mut renderer = Renderer::new(&gpu.device, GPU_FORMAT);
    renderer.set_srgb_blend(true);
    let target = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, GPU_FORMAT);
    (renderer, target)
}

pub(crate) fn gpu_render_runtime<S: 'static>(gpu: &Gpu, renderer: &mut Renderer, target: &Offscreen, rt: &mut Runtime<S>) {
    let size = (target.width, target.height);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    #[cfg(feature = "media")]
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, size);
    renderer.set_fade_stops(rt.fade_stops());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, rt.clear_color());
    renderer.submit(&gpu.queue, encoder);
    if let Err(err) = gpu.device.poll(rune_gpu::PollType::wait_indefinitely()) {
        panic!("device poll failed: {err}");
    }
}

pub(crate) fn cpu_render_runtime<S: 'static>(painter: &mut CpuPainter, pixels: &mut [u8], rt: &mut Runtime<S>) -> rune::render::cpu_boot::Painted {
    let _ = painter.fill_masks(&mut rt.text.atlas);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (WIDTH, HEIGHT), rt.clear_color())
        .srgb_blend(true).fade_stops(rt.fade_stops());
    painter.paint(&scene, &mut Target::new(pixels, WIDTH, HEIGHT)).expect("CpuPainter refused benchmark scene")
}

pub(crate) fn bench_hover(gpu: &Gpu) {
    let mut cpu_rt = new_runtime(ShellState { hovered: 0, trigger: HandoverTrigger::None }, shell_view, true);
    let mut gpu_rt = new_runtime(ShellState { hovered: 0, trigger: HandoverTrigger::None }, shell_view, false);
    let mut painter = CpuPainter::new(painter_threads());
    let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    let (mut renderer, target) = new_gpu_renderer(gpu);

    for i in 0..4usize {
        cpu_rt.update(|s, _| s.hovered = i % 2);
        cpu_rt.frame(1.0 / 60.0);
        let _ = cpu_render_runtime(&mut painter, &mut pixels, &mut cpu_rt);
        gpu_rt.update(|s, _| s.hovered = i % 2);
        gpu_rt.frame(1.0 / 60.0);
        gpu_render_runtime(gpu, &mut renderer, &target, &mut gpu_rt);
    }

    let (mut cpu_r, mut gpu_r, mut cpu_t, mut gpu_t, mut dirty) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut total_tiles = 0usize;
    let n = 20usize;
    for round in 0..FRAME_ROUNDS {
        let mut run_cpu = |step: usize| {
            let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for f in 0..n {
                let t0 = rune::time::now();
                cpu_rt.update(|s, _| s.hovered = (step + f) % 2);
                cpu_rt.frame(1.0 / 60.0);
                let t1 = rune::time::now();
                let p = cpu_render_runtime(&mut painter, &mut pixels, &mut cpu_rt);
                let t2 = rune::time::now();
                r.push((t2 - t1).as_secs_f64() * 1e3);
                t.push((t2 - t0).as_secs_f64() * 1e3);
                dirty.push(p.dirty_tiles as f64);
                total_tiles = p.tiles;
            }
            cpu_r.push(stats(&r).0);
            cpu_t.push(stats(&t).0);
        };
        let mut run_gpu = |step: usize| {
            let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for f in 0..n {
                let t0 = rune::time::now();
                gpu_rt.update(|s, _| s.hovered = (step + f) % 2);
                gpu_rt.frame(1.0 / 60.0);
                let t1 = rune::time::now();
                gpu_render_runtime(gpu, &mut renderer, &target, &mut gpu_rt);
                let t2 = rune::time::now();
                r.push((t2 - t1).as_secs_f64() * 1e3);
                t.push((t2 - t0).as_secs_f64() * 1e3);
            }
            gpu_r.push(stats(&r).0);
            gpu_t.push(stats(&t).0);
        };
        let step = round * n;
        if round % 2 == 0 { run_cpu(step); run_gpu(step); } else { run_gpu(step); run_cpu(step); }
    }

    let (cm, cmin, cmax) = stats(&cpu_r);
    let (gm, gmin, gmax) = stats(&gpu_r);
    println!(
        "SCENARIO hover (small-damage, dirty={:.0}/{total_tiles} tiles): cpu_render_med={cm:.3} ms (min={cmin:.3} max={cmax:.3}) | gpu_render_med={gm:.3} ms (min={gmin:.3} max={gmax:.3}) | ratio_gpu_over_cpu={:.2}x | total_med cpu={:.3} ms gpu={:.3} ms",
        stats(&dirty).0, gm / cm.max(1e-6), stats(&cpu_t).0, stats(&gpu_t).0
    );
}

pub(crate) fn bench_canvas_12500(gpu: &Gpu) {
    let cpu_rt = new_runtime((), |_, _| el(), true);
    let mut gpu_rt = new_runtime((), |_, _| el(), false);
    let mut painter = CpuPainter::new(painter_threads());
    let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    let (mut renderer, target) = new_gpu_renderer(gpu);
    let clear = [0.1, 0.1, 0.12, 1.0];

    for i in 0..2usize {
        let inst = canvas_instances(i);
        let scene = Scene::new(&inst, &cpu_rt.text.atlas, &cpu_rt.images, (WIDTH, HEIGHT), clear).srgb_blend(true);
        let _ = painter.paint(&scene, &mut Target::new(&mut pixels, WIDTH, HEIGHT)).expect("cpu canvas");
        renderer.prepare(&gpu.device, &gpu.queue, &mut gpu_rt.text.atlas, &inst, (WIDTH, HEIGHT));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        renderer.submit(&gpu.queue, enc);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    }

    let (mut cpu_ms, mut gpu_ms) = (Vec::with_capacity(FRAME_ROUNDS), Vec::with_capacity(FRAME_ROUNDS));
    let n = 10usize;
    for round in 0..FRAME_ROUNDS {
        let mut run_cpu = |base: usize| {
            let mut times = Vec::with_capacity(n);
            for f in 0..n {
                let inst = canvas_instances(base + f);
                let t0 = rune::time::now();
                let scene = Scene::new(&inst, &cpu_rt.text.atlas, &cpu_rt.images, (WIDTH, HEIGHT), clear).srgb_blend(true);
                let _ = painter.paint(&scene, &mut Target::new(&mut pixels, WIDTH, HEIGHT)).expect("cpu canvas");
                times.push(t0.elapsed().as_secs_f64() * 1e3);
            }
            cpu_ms.push(stats(&times).0);
        };
        let mut run_gpu = |base: usize| {
            let mut times = Vec::with_capacity(n);
            for f in 0..n {
                let inst = canvas_instances(base + f);
                let t0 = rune::time::now();
                renderer.prepare(&gpu.device, &gpu.queue, &mut gpu_rt.text.atlas, &inst, (WIDTH, HEIGHT));
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, clear);
                renderer.submit(&gpu.queue, enc);
                gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
                times.push(t0.elapsed().as_secs_f64() * 1e3);
            }
            gpu_ms.push(stats(&times).0);
        };
        let base = round * n;
        if round % 2 == 0 { run_cpu(base); run_gpu(base); } else { run_gpu(base); run_cpu(base); }
    }

    let (cm, cmin, cmax) = stats(&cpu_ms);
    let (gm, gmin, gmax) = stats(&gpu_ms);
    println!(
        "SCENARIO canvas_12500 ({CANVAS_COUNT} instances): cpu_render_med={cm:.3} ms (min={cmin:.3} max={cmax:.3}) | gpu_render_med={gm:.3} ms (min={gmin:.3} max={gmax:.3}) | ratio_gpu_over_cpu={:.2}x",
        gm / cm.max(1e-6)
    );
}

pub(crate) fn bench_scroll(gpu: &Gpu, backdrop_blur: bool, label: &str, n: usize) {
    let mut cpu_rt = new_runtime(ScrollState { backdrop_blur }, scroll_view, true);
    let mut gpu_rt = new_runtime(ScrollState { backdrop_blur }, scroll_view, false);
    let mut painter = CpuPainter::new(painter_threads());
    let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    let (mut renderer, target) = new_gpu_renderer(gpu);

    for _ in 0..4 {
        cpu_rt.frame(1.0 / 60.0);
        let _ = cpu_render_runtime(&mut painter, &mut pixels, &mut cpu_rt);
        gpu_rt.frame(1.0 / 60.0);
        gpu_render_runtime(gpu, &mut renderer, &target, &mut gpu_rt);
    }

    let (mut cpu_r, mut gpu_r, mut cpu_t, mut gpu_t, mut dirty) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut scroll_hits, mut scroll_frames, mut total_tiles) = (0usize, 0usize, 0usize);

    for round in 0..FRAME_ROUNDS {
        let dir = if round % 2 == 0 { -16.0 } else { 16.0 };
        let mut run_cpu = || {
            let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for _ in 0..n {
                let t0 = rune::time::now();
                cpu_rt.wheel(WIDTH as f32 * 0.5, HEIGHT as f32 * 0.5, dir);
                cpu_rt.frame(1.0 / 60.0);
                let t1 = rune::time::now();
                let p = cpu_render_runtime(&mut painter, &mut pixels, &mut cpu_rt);
                let t2 = rune::time::now();
                r.push((t2 - t1).as_secs_f64() * 1e3);
                t.push((t2 - t0).as_secs_f64() * 1e3);
                scroll_frames += 1;
                if p.scrolled.is_some() { scroll_hits += 1; }
                dirty.push(p.dirty_tiles as f64);
                total_tiles = p.tiles;
            }
            cpu_r.push(stats(&r).0);
            cpu_t.push(stats(&t).0);
        };
        let mut run_gpu = || {
            let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for _ in 0..n {
                let t0 = rune::time::now();
                gpu_rt.wheel(WIDTH as f32 * 0.5, HEIGHT as f32 * 0.5, dir);
                gpu_rt.frame(1.0 / 60.0);
                let t1 = rune::time::now();
                gpu_render_runtime(gpu, &mut renderer, &target, &mut gpu_rt);
                let t2 = rune::time::now();
                r.push((t2 - t1).as_secs_f64() * 1e3);
                t.push((t2 - t0).as_secs_f64() * 1e3);
            }
            gpu_r.push(stats(&r).0);
            gpu_t.push(stats(&t).0);
        };
        if round % 2 == 0 { run_cpu(); run_gpu(); } else { run_gpu(); run_cpu(); }
    }

    let (cm, cmin, cmax) = stats(&cpu_r);
    let (gm, gmin, gmax) = stats(&gpu_r);
    println!(
        "SCENARIO {label} (dirty={:.0}/{total_tiles} tiles, scroll_fast_path={scroll_hits}/{scroll_frames}): cpu_render_med={cm:.3} ms (min={cmin:.3} max={cmax:.3}) | gpu_render_med={gm:.3} ms (min={gmin:.3} max={gmax:.3}) | ratio_gpu_over_cpu={:.2}x | total_med cpu={:.3} ms gpu={:.3} ms",
        stats(&dirty).0, gm / cm.max(1e-6), stats(&cpu_t).0, stats(&gpu_t).0
    );
}

pub(crate) fn bench_spring(gpu: &Gpu) {
    let mut cpu_rt = new_runtime(SpringState { phase: 0 }, spring_view, true);
    let mut gpu_rt = new_runtime(SpringState { phase: 0 }, spring_view, false);
    let mut painter = CpuPainter::new(painter_threads());
    let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    let (mut renderer, target) = new_gpu_renderer(gpu);

    cpu_rt.frame(0.0);
    let _ = cpu_render_runtime(&mut painter, &mut pixels, &mut cpu_rt);
    gpu_rt.frame(0.0);
    gpu_render_runtime(gpu, &mut renderer, &target, &mut gpu_rt);

    let (mut cpu_r, mut gpu_r, mut cpu_t, mut gpu_t, mut dirty) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut total_tiles = 0usize;
    let n = 16usize;

    for round in 0..FRAME_ROUNDS {
        let phase = round + 1;
        let mut run_cpu = || {
            cpu_rt.update(|s, _| s.phase = phase);
            let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for _ in 0..n {
                let t0 = rune::time::now();
                cpu_rt.frame(1.0 / 60.0);
                let t1 = rune::time::now();
                let p = cpu_render_runtime(&mut painter, &mut pixels, &mut cpu_rt);
                let t2 = rune::time::now();
                r.push((t2 - t1).as_secs_f64() * 1e3);
                t.push((t2 - t0).as_secs_f64() * 1e3);
                dirty.push(p.dirty_tiles as f64);
                total_tiles = p.tiles;
            }
            cpu_r.push(stats(&r).0);
            cpu_t.push(stats(&t).0);
        };
        let mut run_gpu = || {
            gpu_rt.update(|s, _| s.phase = phase);
            let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
            for _ in 0..n {
                let t0 = rune::time::now();
                gpu_rt.frame(1.0 / 60.0);
                let t1 = rune::time::now();
                gpu_render_runtime(gpu, &mut renderer, &target, &mut gpu_rt);
                let t2 = rune::time::now();
                r.push((t2 - t1).as_secs_f64() * 1e3);
                t.push((t2 - t0).as_secs_f64() * 1e3);
            }
            gpu_r.push(stats(&r).0);
            gpu_t.push(stats(&t).0);
        };
        if round % 2 == 0 { run_cpu(); run_gpu(); } else { run_gpu(); run_cpu(); }
    }

    let (cm, cmin, cmax) = stats(&cpu_r);
    let (gm, gmin, gmax) = stats(&gpu_r);
    println!(
        "SCENARIO spring (full-window, dirty={:.0}/{total_tiles} tiles): cpu_render_med={cm:.3} ms (min={cmin:.3} max={cmax:.3}) | gpu_render_med={gm:.3} ms (min={gmin:.3} max={gmax:.3}) | ratio_gpu_over_cpu={:.2}x | total_med cpu={:.3} ms gpu={:.3} ms",
        stats(&dirty).0, gm / cm.max(1e-6), stats(&cpu_t).0, stats(&gpu_t).0
    );
}

pub(crate) fn bench_degraded_fallback(trigger: HandoverTrigger, expected: NeedsGpu, label: &str) {
    let mut rt = new_runtime(ShellState { hovered: 0, trigger }, shell_view, true);
    let mut painter = CpuPainter::new(painter_threads());
    let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];

    for i in 0..4usize {
        rt.update(|s, _| s.hovered = i % 2);
        rt.frame(1.0 / 60.0);
        let _ = painter.fill_masks(&mut rt.text.atlas);
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (WIDTH, HEIGHT), rt.clear_color())
            .srgb_blend(true).fade_stops(rt.fade_stops());
        assert_eq!(scene.needs_gpu(), Some(expected));
        let _ = painter.paint(&scene.degraded(true), &mut Target::new(&mut pixels, WIDTH, HEIGHT))
            .expect("degraded fallback must paint");
    }

    let (mut render_rounds, mut total_rounds) = (Vec::with_capacity(FRAME_ROUNDS), Vec::with_capacity(FRAME_ROUNDS));
    let mut dirty = Vec::new();
    let mut total_tiles = 0usize;
    let n = 20usize;
    for round in 0..FRAME_ROUNDS {
        let (mut r, mut t) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for f in 0..n {
            let t0 = rune::time::now();
            rt.update(|s, _| s.hovered = (round * n + f) % 2);
            rt.frame(1.0 / 60.0);
            let t1 = rune::time::now();
            let _ = painter.fill_masks(&mut rt.text.atlas);
            let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (WIDTH, HEIGHT), rt.clear_color())
                .srgb_blend(true).fade_stops(rt.fade_stops()).degraded(true);
            let p = painter.paint(&scene, &mut Target::new(&mut pixels, WIDTH, HEIGHT))
                .expect("degraded fallback must paint");
            let t2 = rune::time::now();
            r.push((t2 - t1).as_secs_f64() * 1e3);
            t.push((t2 - t0).as_secs_f64() * 1e3);
            dirty.push(p.dirty_tiles as f64);
            total_tiles = p.tiles;
        }
        render_rounds.push(stats(&r).0);
        total_rounds.push(stats(&t).0);
    }

    let (rm, rmin, rmax) = stats(&render_rounds);
    let (tm, tmin, tmax) = stats(&total_rounds);
    println!(
        "SCENARIO {label} (degraded fallback, dirty={:.0}/{total_tiles} tiles): cpu_render_med={rm:.3} ms (min={rmin:.3} max={rmax:.3}) | total_med={tm:.3} ms (min={tmin:.3} max={tmax:.3})",
        stats(&dirty).0
    );
}

pub(crate) fn run_handover_sample(kind: &str) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (trigger, expected) = match kind {
        "rotate" => (HandoverTrigger::Rotate, NeedsGpu::TurnedLayer),
        _ => (HandoverTrigger::Blur, NeedsGpu::LayerBlur),
    };
    let mut rt = new_runtime(ShellState { hovered: 0, trigger: HandoverTrigger::None }, shell_view, true);
    let mut painter = CpuPainter::new(painter_threads());
    let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
    for i in 0..10usize {
        rt.update(|s, _| s.hovered = i % 16);
        rt.frame(1.0 / 60.0);
        let _ = cpu_render_runtime(&mut painter, &mut pixels, &mut rt);
    }
    let before = sample_memory();

    rt.update(|s, _| s.trigger = trigger);
    rt.frame(1.0 / 60.0);
    let _ = painter.fill_masks(&mut rt.text.atlas);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (WIDTH, HEIGHT), rt.clear_color())
        .srgb_blend(true).fade_stops(rt.fade_stops());
    let reason = painter.paint(&scene, &mut Target::new(&mut pixels, WIDTH, HEIGHT))
        .expect_err("NeedsGpu handover trigger frame must require GPU");
    assert_eq!(reason, expected);
    assert!(reason.is_degradable());

    // Spawn off-thread cold software-GPU handover (matching win32/handover.rs) while the UI thread
    // keeps painting live degraded CPU frames paced at ~60 Hz. The Renderer stays on the worker
    // thread that created it (it is `!Send` on macOS) and only timings and memory metrics return.
    let instances_for_bg = rt.instances.clone();
    let clear = rt.clear_color();
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = done.clone();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let bg = std::thread::spawn(move || {
        let t0 = rune::time::now();
        let gpu = Gpu::headless();
        let t1 = rune::time::now();
        let (mut renderer, target) = new_gpu_renderer(&gpu);
        let t2 = rune::time::now();
        let mut atlas = rune::text::Atlas::new();
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances_for_bg, (WIDTH, HEIGHT));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        renderer.submit(&gpu.queue, enc);
        if let Err(err) = gpu.device.poll(rune_gpu::PollType::wait_indefinitely()) {
            panic!("device poll failed: {err}");
        }
        let t3 = rune::time::now();
        done_bg.store(true, Ordering::Release);
        if release_rx.recv().is_err() {
            // Main thread exited before signaling; sample and drop cleanly anyway.
        }
        let after = sample_memory();
        drop((target, renderer, gpu));
        (
            (t1 - t0).as_secs_f64() * 1e3,
            (t2 - t1).as_secs_f64() * 1e3,
            (t3 - t2).as_secs_f64() * 1e3,
            (t3 - t0).as_secs_f64() * 1e3,
            after,
        )
    });

    let mut ui_frames = 0usize;
    let mut ui_max_ms = 0.0f64;
    while !done.load(Ordering::Acquire) && !bg.is_finished() {
        let f0 = rune::time::now();
        rt.update(|s, _| s.hovered = ui_frames % 16);
        rt.frame(1.0 / 60.0);
        let _ = painter.fill_masks(&mut rt.text.atlas);
        let degraded = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (WIDTH, HEIGHT), rt.clear_color())
            .srgb_blend(true).fade_stops(rt.fade_stops()).degraded(true);
        let _ = painter.paint(&degraded, &mut Target::new(&mut pixels, WIDTH, HEIGHT))
            .expect("mid-handover degraded paint");
        let ms = f0.elapsed().as_secs_f64() * 1e3;
        ui_max_ms = ui_max_ms.max(ms);
        ui_frames += 1;
        std::thread::sleep(Duration::from_millis(16));
    }

    drop(painter);
    drop(pixels);
    if release_tx.send(()).is_err() {
        // Worker exited early; bg.join() below surfaces any panic.
    }
    let (gpu_create, renderer_new, first_frame, total, after) = bg.join().expect("handover bg thread");

    println!(
        "HANDOVER kind={kind}|gpu_create={gpu_create:.3}|renderer_new={renderer_new:.3}|first_frame={first_frame:.3}|total={total:.3}|before_priv={:.3}|after_priv={:.3}|ui_frames={ui_frames}|ui_max_ms={ui_max_ms:.3}",
        before.private_mib,
        after.private_mib,
    );
}

