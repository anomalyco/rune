//! No window/pixel readback. Import/encode/submit CPU and GPU render-pass timestamp duration.
use rune::native_surface::{ImageFilter, NativeSurface, SurfaceDraw, SurfaceFit, SurfacePlace, SurfaceRenderer, synthetic};
use rune::render::{Gpu, OFFSCREEN_FORMAT};
use rune_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn run() {
    let gpu = Gpu::new(Gpu::instance(), None);
    eprintln!("adapter={:?}", gpu.adapter.get_info());
    for (tiles, w, h) in [(1, 1920, 1080), (4, 1920, 1080), (9, 1920, 1080), (1, 3840, 2160), (1, 5120, 2880)] {
        let columns = (tiles as f32).sqrt() as u32;
        let size = (w * columns, h * columns);
        let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("video benchmark"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let timings = Arc::new(Mutex::new(Vec::new()));
        let (completed, completion) = std::sync::mpsc::channel();
        let surfaces: Vec<_> = (0..tiles).map(|_| NativeSurface::new()).collect();
        let times = timings.clone();
        surfaces[0].set_observer(Arc::new(move |t| {
            if let (Some(a), Some(b)) = (t.gpu_start_seconds, t.gpu_end_seconds) {
                times.lock().unwrap().push((b - a) * 1000.0);
            }
            if t.completed_at.is_some() {
                completed.send(()).ok();
            }
        }));
        let draws: Vec<_> = surfaces
            .iter()
            .enumerate()
            .map(|(i, s)| SurfaceDraw {
                surface: s.clone(),
                fit: SurfaceFit::Fit,
                place: SurfacePlace::CENTRED,
                filter: ImageFilter::Linear,
                before_instance: 0,
                rect: [(i as u32 % columns * w) as f32, (i as u32 / columns * h) as f32, w as f32, h as f32],
                radii: [0.0; 4],
                clip: rune::render::NO_CLIP,
                fade: [0; 4],
                opacity: 1.0,
            })
            .collect();
        // Three independent IOSurface buffers per tile model a decoder's recyclable output pool.
        // Fill only before timing: production import never accesses pixels on CPU.
        #[cfg(target_os = "macos")]
        let buffers: Vec<Vec<_>> = (0..tiles)
            .map(|_| {
                (0..3)
                    .map(|i| rune::native_surface::macos::PixelBuffer::from_bytes(&synthetic(w, h, i)).unwrap())
                    .collect()
            })
            .collect();
        let mut runs = Vec::with_capacity(7);
        for run in 0..8 {
            timings.lock().unwrap().clear();
            let mut cpu = Vec::with_capacity(30);
            for frame in 0..30 {
                let begin = rune::time::now();
                for (i, s) in surfaces.iter().enumerate() {
                    #[cfg(target_os = "macos")]
                    s.push(buffers[i][frame % 3].clone(), (run * 30 + frame) as u64).unwrap();
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = i;
                        s.push_bytes(synthetic(w, h, frame as u64), (run * 30 + frame) as u64).unwrap();
                    }
                }
                renderer.prepare(&gpu.device, &gpu.queue, &draws, size);
                let mut encoder = gpu.device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                        label: Some("video benchmark"),
                        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: rune_gpu::Operations {
                                load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                                store: rune_gpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: renderer.timestamp_writes(),
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    for i in 0..renderer.len() {
                        renderer.draw(&mut pass, i);
                    }
                }
                renderer.submit(&gpu.queue, encoder);
                cpu.push(begin.elapsed().as_secs_f64() * 1000.0);
                completion.recv_timeout(Duration::from_secs(10)).expect("final frame completion without another draw");
                // Pace actual submissions at 60 Hz; waiting is excluded from CPU cost.
                if let Some(wait) = Duration::from_secs_f64(1.0 / 60.0).checked_sub(begin.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
            let mut gpu_ms = timings.lock().unwrap().clone();
            if gpu.device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY) {
                assert_eq!(gpu_ms.len(), 30, "every submitted frame must have a valid GPU timestamp pair");
            }
            for s in &surfaces {
                assert_eq!(s.last_error(), None);
            }
            if run > 0 {
                cpu.sort_unstable_by(f64::total_cmp);
                gpu_ms.sort_unstable_by(f64::total_cmp);
                runs.push(Value::Object(vec![
                    ("cpu_p50_ms".into(), opt_f64(percentile_sorted(&cpu, 0.5))),
                    ("cpu_p95_ms".into(), opt_f64(percentile_sorted(&cpu, 0.95))),
                    ("gpu_samples".into(), Value::from(gpu_ms.len() as u64)),
                    ("gpu_p50_ms".into(), opt_f64(percentile_sorted(&gpu_ms, 0.5))),
                    ("gpu_p95_ms".into(), opt_f64(percentile_sorted(&gpu_ms, 0.95))),
                ]));
            }
        }
        let cpu: Vec<_> = runs.iter().map(|r| r.get("cpu_p50_ms").and_then(Value::as_f64).unwrap()).collect();
        let gpu_ms: Vec<_> = runs.iter().filter_map(|r| r.get("gpu_p50_ms").and_then(Value::as_f64)).collect();
        let cpu_median = median(cpu);
        let gpu_median = median(gpu_ms);
        let summary = Value::Object(vec![
            ("tiles".into(), Value::Int(tiles as i64)),
            ("source".into(), Value::Array(vec![Value::from(w), Value::from(h)])),
            ("target".into(), Value::Array(vec![Value::from(size.0), Value::from(size.1)])),
            ("hz".into(), Value::Int(60)),
            ("warmup_runs".into(), Value::Int(1)),
            ("runs".into(), Value::Array(runs)),
            ("cpu_median_ms".into(), opt_f64(cpu_median)),
            ("gpu_median_ms".into(), opt_f64(gpu_median)),
            ("cpu_per_tile_ms".into(), opt_f64(cpu_median.map(|v| v / tiles as f64))),
            ("gpu_per_tile_ms".into(), opt_f64(gpu_median.map(|v| v / tiles as f64))),
        ]);
        println!("{}", rune_json::to_string(&summary).expect("serialize JSON"));
    }
}

fn opt_f64(value: Option<f64>) -> Value {
    match value {
        Some(v) if v.is_finite() => Value::Float(v),
        _ => Value::Null,
    }
}
fn median(mut xs: Vec<f64>) -> Option<f64> {
    xs.sort_unstable_by(f64::total_cmp);
    percentile_sorted(&xs, 0.5)
}

fn percentile_sorted(xs: &[f64], p: f64) -> Option<f64> {
    xs.get((xs.len() as f64 * p) as usize).copied()
}
