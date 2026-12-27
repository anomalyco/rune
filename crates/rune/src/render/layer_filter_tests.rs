use super::*;
use super::tests::{rect, pixels, rgba, near};
use crate::{Color, Cx, El, Env, Live, Runtime, el};

fn filtered(bounds: [f32; 4], sigma: f32) -> Vec<Instance> {
    vec![Instance::begin_layer(bounds, NO_CLIP, LayerSpec { blur: sigma, ..Default::default() }),
        rect(bounds, [1.0; 4]), Instance::end_layer()]
}

// Independent discrete Gaussian oracle (no paired taps, no renderer bounds/pooling logic).
fn coverage(x: i32, start: i32, end: i32, sigma: f32) -> f32 {
    let radius = (3.0 * sigma).ceil() as i32;
    let weight = |d: i32| (-0.5 * (d as f32 / sigma).powi(2)).exp();
    let total: f32 = (-radius..=radius).map(weight).sum();
    (-radius..=radius).filter(|d| (start..end).contains(&(x + d))).map(weight).sum::<f32>() / total
}

#[test]
fn gaussian_pixels_support_offscreen_saturation_and_pooling() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    renderer.set_dither(false);
    let target = Offscreen::with_format(&gpu.device, 64, 48, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;
    // Negative origin tests retained source outside the destination viewport. The duplicate
    // additive shape must saturate BEFORE blur (clamping after convolution doubles the halo).
    for (left, top, sigma, additive) in [(12, 10, 2.0, false), (-6, -4, 3.0, false), (12, 10, 2.0, true)] {
        let bounds = [left as f32, top as f32, 20.0, 16.0];
        let mut content = filtered(bounds, sigma);
        if additive { content[0].params[0] = 1.0; content.insert(2, rect(bounds, [1.0; 4])); }
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (64, 48));
        assert_eq!(renderer.layer_stats().extra_passes, 2);
        let out = pixels(&gpu, &renderer, &target);
        for y in 0..48 { for x in 0..64 {
            let c = coverage(x, left, left + 20, sigma) * coverage(y, top, top + 16, sigma);
            let at = ((y * 64 + x) * 4) as usize;
            near(&out[at..at + 4], rgba([c; 4]));
        } }
    }
    let allocations = renderer.layer_stats().allocations;
    for sigma in [2.1, 2.4, 2.0] {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &filtered([12.0, 10.0, 20.0, 16.0], sigma), (64, 48));
        assert_eq!(renderer.layer_stats().allocations, allocations);
    }
    for sigma in [0.0, -1.0, f32::NAN] {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &filtered([12.0, 10.0, 20.0, 16.0], sigma), (64, 48));
        assert_eq!(renderer.layer_stats().targets, 0);
        assert_eq!(renderer.layer_stats().extra_passes, 0);
    }
}

#[test]
fn cached_blur_only_counts_passes_when_it_draws_the_layer() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 16.0).fill(Color::WHITE).blur(2.0).cache()
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new((), view, (32.0, 32.0), Env::new(true, 1.0));
    let target = Offscreen::new(&gpu.device, 32, 32);
    for expected in [3, 0] {
        rt.frame(1.0 / 60.0);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (32, 32));
        let _ = pixels(&gpu, &renderer, &target);
        assert_eq!(renderer.layer_stats().extra_passes, expected);
    }
}

#[test]
fn blur_live_springs_curves_and_zero_bypass() {
    fn view(value: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        el().size(20.0, 16.0).fill(Color::WHITE).live_blur(value)
    }
    let mut rt = Runtime::new(Live::new(0.0), view, (64.0, 48.0), Env { scale: 2.0, system_dark: true });
    rt.frame(0.0);
    assert_eq!(rt.instances.len(), 1);
    let commits = rt.stats.commits;
    rt.state.set(2.0); rt.frame(0.0);
    assert_eq!(rt.instances[0].kind(), Some(crate::render::Kind::Layer));
    assert_eq!(rt.instances[0].params[2], 4.0);
    assert_eq!(rt.instances[1].params[2], 0.0, "do not also blur each primitive");
    rt.state.set(0.0); rt.frame(0.0);
    assert_eq!(rt.instances.len(), 1);
    assert_eq!(rt.stats.commits, commits);

    fn smooth(value: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        el().size(20.0, 16.0).fill(Color::WHITE).live_blur(value.smooth(crate::Spring::new(0.3, 0.0)))
    }
    let mut rt = Runtime::new(Live::new(0.0), smooth, (64.0, 48.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0); rt.state.set(4.0); rt.frame(0.05);
    let first = rt.instances[0].params[2];
    assert!(first > 0.0 && first < 4.0);
    rt.frame(0.05);
    assert!(rt.instances[0].params[2] > first);

    fn curve(value: &f32, _: &mut Cx<f32>) -> El {
        el().size(20.0, 16.0).fill(Color::WHITE).blur(*value)
            .blur_motion(rune_motion::Curve::ease_in_out(0.2))
    }
    let mut rt = Runtime::new(4.0, curve, (64.0, 48.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0); rt.state = 0.0; rt.invalidate(); rt.frame(0.0); rt.frame(0.05);
    assert!(rt.instances[0].params[2] > 0.0 && rt.instances[0].params[2] < 4.0);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.instances.len(), 1);
}

#[test]
fn runtime_keeps_offscreen_blur_sources_and_presence_transitions() {
    fn offscreen(_: &(), _: &mut Cx<()>) -> El {
        el().child(el().size(6.0, 12.0).absolute(-8.0, 12.0).fill(Color::WHITE).blur(4.0))
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 48);
    let mut rt = Runtime::new((), offscreen, (64.0, 48.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect[0] < 0.0));
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (64, 48));
    let out = pixels(&gpu, &renderer, &target);
    assert!(out[(18 * 64) * 4 + 3] > 0, "offscreen paint contributes to the visible halo");

    fn presence(show: &bool, _: &mut Cx<bool>) -> El {
        el().children(show.then(|| el().key("state").size(20.0, 16.0).fill(Color::WHITE)
            .transition(rune_motion::Transition::blur(4.0))))
    }
    let mut rt = Runtime::new(false, presence, (64.0, 48.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0); rt.state = true; rt.invalidate(); rt.frame(0.0); rt.frame(0.05);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[2] > 0.0));
    assert!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).all(|i| i.params[2] == 0.0));
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    assert!(rt.instances.iter().all(|i| i.kind() != Some(crate::render::Kind::Layer)));
}

#[test]
fn later_live_blur_binding_replaces_the_earlier_source() {
    type State = (Live<f32>, Live<f32>);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(20.0, 16.0).fill(Color::WHITE).live_blur(&s.0).live_blur(&s.1)
    }
    let mut rt = Runtime::new((Live::new(1.0), Live::new(2.0)), view, (64.0, 48.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0);
    rt.state.0.set(4.0); rt.frame(0.0);
    assert_eq!(rt.instances[0].params[2], 2.0);
}

#[test]
fn nested_blur_and_capsule_mask_apply_to_completed_output() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    renderer.set_dither(false);
    let target = Offscreen::with_format(&gpu.device, 64, 48, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let clip = [8.0, 8.0, 56.0, 40.0];
    // The source covers the capsule plus filter support; mask AFTER filtering must preserve
    // unit coverage in the middle of its straight edges and transparent corner exteriors.
    let mut outer = Instance::begin_layer([0.0, 0.0, 64.0, 48.0], clip,
        LayerSpec { blur: 2.0, clip_radius: 16.0, opacity: 0.5, ..Default::default() });
    let mut all = vec![outer];
    all.extend(filtered([0.0, 0.0, 64.0, 48.0], 2.0));
    all.push(Instance::end_layer());
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &all, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 4);
    let out = pixels(&gpu, &renderer, &target);
    for (x, y, c) in [(8, 8, 0.0), (55, 39, 0.0), (32, 24, 0.5), (32, 9, 0.5), (4, 24, 0.0)] {
        let at = (y * 64 + x) * 4;
        near(&out[at..at + 4], rgba([c; 4]));
    }
    // An intersecting rectangular ancestor must not recenter the child's rounded rectangle.
    outer = Instance::begin_layer([0.0, 0.0, 64.0, 48.0], [24.0, 0.0, 64.0, 48.0],
        LayerSpec { opacity: 0.5, ..Default::default() });
    all = vec![outer, Instance::begin_layer([0.0, 0.0, 64.0, 48.0], clip,
        LayerSpec { clip_radius: 16.0, ..Default::default() }), rect([0.0, 0.0, 64.0, 48.0], [1.0; 4]),
        Instance::end_layer(), Instance::end_layer()];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &all, (64, 48));
    let out = pixels(&gpu, &renderer, &target);
    near(&out[(8 * 64 + 24) * 4..(8 * 64 + 25) * 4], rgba([0.5; 4]));
    near(&out[(24 * 64 + 20) * 4..(24 * 64 + 21) * 4], [0; 4]);
}

#[test]
fn nested_targets_bound_ancestor_support_without_losing_halos() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_dither(false);
    let target = Offscreen::new(&gpu.device, 512, 512);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let clip = [240.0, 240.0, 272.0, 272.0];
    let mut content = vec![Instance::begin_layer([0.0, 0.0, 512.0, 512.0], NO_CLIP,
        LayerSpec { blur: 3.0, ..Default::default() })];
    content.push(Instance::begin_layer([0.0, 0.0, 512.0, 512.0], NO_CLIP,
        LayerSpec { blur: 2.0, ..Default::default() }));
    content.extend(filtered([232.0, 246.0, 6.0, 20.0], 1.0));
    content.extend([Instance::end_layer(), Instance::end_layer()]);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (512, 512));
    let reference = pixels(&gpu, &renderer, &target);
    content[0].clip = clip;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (512, 512));
    for t in renderer.layers_fx().targets.iter().flatten() {
        assert!(t.texture.width() <= 64 && t.texture.height() <= 64, "bound every nested texture");
    }
    let out = pixels(&gpu, &renderer, &target);
    let mut halo = false;
    for y in 0..512 { for x in 0..512 {
        let at = (y * 512 + x) * 4 + 3;
        let inside = (240..272).contains(&x) && (240..272).contains(&y);
        let want = if inside { reference[at] } else { 0 };
        assert!(out[at].abs_diff(want) <= 1, "({x},{y})");
        halo |= inside && out[at] > 0;
    } }
    assert!(halo, "off-wall source still contributes through all ancestor filters");
}

#[test]
fn unchanged_blur_reuses_uniforms_and_changed_inputs_refresh_them() {
    let Some(gpu) = Gpu::test_headless().filter(|g| !rune_gpu::present_policy::is_dx12_warp(&g.device.adapter_info())) else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let mut writes = 0;
    // Exercise uniform/quad write caching directly on the active `BlurAtlas` path (including `Blend::PlusLighter`).
    for (width, sigma, additive, changed) in [(20.0, 2.0, false, true), (20.0, 2.0, false, false),
        (20.0, 2.5, false, true), (22.0, 2.5, false, true), (22.0, 2.5, true, true),
        (22.0, 4.0, true, true), (22.0, 4.0, true, false), (22.0, 2.0, true, true)] {
        let mut content = filtered([12.0, 10.0, width, 16.0], sigma);
        content[0].params[0] = if additive { 1.0 } else { 0.0 };
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (64, 48));
        assert!(renderer.layers_fx().blur_atlas.has_active(), "width={width} sigma={sigma} additive={additive} stays on BlurAtlas");
        let expected = writes + if changed { renderer.blur_passes() } else { 0 };
        assert_eq!(renderer.layers_fx().blur_atlas.uniform_writes, expected);
        writes = expected;
    }
}

#[cfg(feature = "media")]
#[test]
fn filtered_video_and_image_page_match_primitive_source() {
    use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, SurfaceDraw, SurfaceFit};
    use crate::pixels::{Pixels, ImageAtlas};
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_dither(false);
    let target = Offscreen::new(&gpu.device, 64, 48);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let bounds = [12.0, 10.0, 20.0, 16.0];
    let mut content = filtered(bounds, 2.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (64, 48));
    let reference = pixels(&gpu, &renderer, &target);
    let mut images = ImageAtlas::default();
    let full = Pixels::new(); full.set(1024, 1024, vec![255; 1024 * 1024 * 4]);
    images.place(&full, [1024.0; 2]).unwrap();
    let white = Pixels::new(); white.set(1, 1, vec![255; 4]);
    let image = images.place(&white, [20.0, 16.0]).unwrap();
    assert_eq!(image.page, 1);
    content[1] = Instance { rect: bounds, fill: [0.0, 0.0, 0.0, 1.0], clip: NO_CLIP,
        uv: image.rect.map(|v| v as f32), params: [image.page as f32, KIND_IMAGE, 0.0, 1.0], ..Instance::zeroed() };
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (64, 48));
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    let img_px = pixels(&gpu, &renderer, &target);
    assert!(img_px.iter().zip(&reference).all(|(a, b)| a.abs_diff(*b) <= 1), "filtered image page matches primitive source within 1 LSB");
    content.remove(1);
    let surface = NativeSurface::new();
    surface.push_bytes(ByteFrame { width: 1, height: 1, format: Format::Bgra, color: ColorInfo::default(),
        planes: [vec![255; 4], vec![]] }, 1).unwrap();
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &[SurfaceDraw { fit: SurfaceFit::Fill, before_instance: 1,
        ..SurfaceDraw::new(surface.clone(), bounds) }], (64, 48));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (64, 48));
    let vid_px = pixels(&gpu, &renderer, &target);
    assert!(vid_px.iter().zip(&reference).all(|(a, b)| a.abs_diff(*b) <= 1), "filtered video matches primitive source within 1 LSB");
    surface.push_bytes(ByteFrame { width: 1, height: 1, format: Format::Bgra, color: ColorInfo::default(),
        planes: [vec![0, 0, 0, 255], vec![]] }, 2).unwrap();
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &[SurfaceDraw { fit: SurfaceFit::Fill, before_instance: 1,
        ..SurfaceDraw::new(surface, bounds) }], (64, 48));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &content, (64, 48));
    let black = pixels(&gpu, &renderer, &target);
    assert_eq!(black[(18 * 64 + 22) * 4], 0, "new video frame is never cached");
    assert_eq!(black[(18 * 64 + 22) * 4 + 3], reference[(18 * 64 + 22) * 4 + 3]);
}

pub(super) fn gpu_time(gpu: &Gpu, mut draw: impl FnMut(&mut rune_gpu::CommandEncoder, rune_gpu::RenderPassTimestampWrites<'_>)) -> (f64, f64) {
    const N: u32 = 68;
    let queries = gpu.device.create_query_set(&rune_gpu::QuerySetDescriptor { label: None, ty: rune_gpu::QueryType::Timestamp, count: N * 2 });
    let resolve = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: u64::from(N) * 16,
        usage: rune_gpu::BufferUsages::QUERY_RESOLVE | rune_gpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
    let read = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: u64::from(N) * 16,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    for i in 0..N {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        draw(&mut enc, rune_gpu::RenderPassTimestampWrites { query_set: &queries,
            beginning_of_pass_write_index: Some(i * 2), end_of_pass_write_index: Some(i * 2 + 1) });
        gpu.queue.submit([enc.finish()]);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.resolve_query_set(&queries, 0..N * 2, &resolve, 0);
    enc.copy_buffer_to_buffer(&resolve, 0, &read, 0, u64::from(N) * 16);
    gpu.queue.submit([enc.finish()]);
    read.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let bytes = read.slice(..).get_mapped_range().unwrap();
    let mut ms: Vec<f64> = bytes.as_chunks::<16>().0.iter().skip(8).map(|b| {
        let a = u64::from_le_bytes(b[..8].try_into().unwrap());
        let z = u64::from_le_bytes(b[8..].try_into().unwrap());
        assert!(z >= a && z != 0);
        (z - a) as f64 * f64::from(gpu.queue.get_timestamp_period()) / 1e6
    }).collect();
    ms.sort_by(f64::total_cmp);
    (ms[30], ms[56])
}

#[test]
#[ignore = "manual 400x40pt pill and oversized 400x120pt stress fixture at 2x"]
fn pill_blur_gpu_cost() {
    let Some(gpu) = Gpu::test_headless() else { return };
    eprintln!("adapter: {:?}", gpu.adapter.get_info());
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 1024, 512);
    let mut atlas = crate::text::TextSystem::default().atlas;
    for height in [80.0, 240.0] {
      let mut baseline = 0.0;
      for sigma in [0.0, 3.0, 8.0, 16.0] {
        let mut all = filtered([112.0, 136.0, 800.0, height], sigma);
        all[0].fill[3] = 0.5; // already-isolated crossfade, measure incremental filter cost
        all[1].radii = [height * 0.5; 4];
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &all, (1024, 512));
        let (median, p95) = gpu_time(&gpu, |enc, writes| { renderer.draw_timed(enc, &target.view, [0.0; 4], Some(writes)); renderer.before_submit(enc); });
        if sigma == 0.0 { baseline = median; }
        eprintln!("pill height={height}px sigma={sigma}px: median={median:.6}ms p95={p95:.6}ms added={:.6}ms {:?}", median - baseline, renderer.layer_stats());
      }
    }
}

#[test]
fn reduced_gaussian_accuracy_and_resolution_boundary_continuity() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_dither(false);
    let target = Offscreen::with_format(&gpu.device, 128, 96, format);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let mut previous: Option<Vec<u8>> = None;
    for sigma in [2.999, 3.001, 4.0, 8.0, 16.0, 64.0] {
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &filtered([24.0, 24.0, 80.0, 48.0], sigma), (128, 96));
        let out = pixels(&gpu, &renderer, &target);
        let mut worst = 0;
        for y in 0..96 { for x in 0..128 {
            let c = coverage(x, 24, 104, sigma) * coverage(y, 24, 72, sigma);
            worst = worst.max(out[((y * 128 + x) * 4 + 3) as usize].abs_diff((c * 255.0).round() as u8));
        } }
        eprintln!("sigma={sigma} max alpha error versus full Gaussian={worst}/255");
        assert!(worst <= 3, "sigma={sigma} error={worst}");
        if sigma == 3.001 {
            let before = previous.as_ref().unwrap();
            // Both 2-pass Direct (2.999) and 4-pass Reduced (3.001) stay within 1/255 of the
            // exact Gaussian on 8-bit SDR Rgba8Unorm intermediates; opposite-direction rounding
            // can differ by up to 2/255 across the boundary.
            assert!(out.iter().zip(before).all(|(a,b)| a.abs_diff(*b) <= 2), "resolution boundary must be continuous");
        }
        previous = Some(out);
    }
}

#[test]
#[ignore = "manual legacy/4pt/equivalent/capped presence-blur comparison and list GPU cost"]
fn blur_replace_cost_and_appearance() {
    struct State { rows: usize, alpha: f32, sigma: f32, scale: Live<f32> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().fill(Color { r: 0.012, g: 0.012, b: 0.016, a: 1.0 }).children((0..s.rows).map(|i| {
            el().size(300.0, 36.0).absolute(12.0, 12.0 + i as f32 * 48.0)
                .radius(8.0).fill(Color { r: 0.055, g: 0.07, b: 0.10, a: 1.0 })
                .opacity(s.alpha).blur(s.sigma).live_scale(&s.scale)
                .child(el().size(16.0, 16.0).absolute(10.0, 10.0).radius(8.0)
                    .fill(Color { r: 0.08, g: 0.45, b: 0.8, a: 1.0 }))
                .child(crate::text("Replace this row").absolute(36.0, 8.0).color(Color::WHITE))
        }))
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    eprintln!("adapter: {:?}", gpu.adapter.get_info());
    let modes = [("legacy-radius4", 4.0), ("sigma4", 4.0), ("equivalent", 4.0 / 3.0f32.sqrt()),
        ("capped", rune_motion::Transition::blur_replace().insertion.blur)];
    let mut sheet = vec![0u8; 648 * 120 * 4 * modes.len()];
    for rows in [1, 12] {
        let size = (648, (rows as u32 * 48 + 12) * 2);
        let target = Offscreen::new(&gpu.device, size.0, size.1);
        for alpha in [0.25, 0.5, 0.75] {
            let mut renderers = Vec::new();
            for (mode, (_, peak)) in modes.into_iter().enumerate() {
                let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                let mut rt = Runtime::new(State { rows, alpha, sigma: peak * (1.0 - alpha),
                    scale: Live::new(0.96 + 0.04 * alpha) }, view,
                    (size.0 as f32 / 2.0, size.1 as f32 / 2.0), Env { scale: 2.0, system_dark: true });
                rt.frame(0.0);
                if mode == 0 {
                    // Reconstruct pre-b3 emission: opacity scopes already existed; radius was
                    // a linear SDF ramp on rects, half-radius added to shadows, no glyph blur.
                    let mut depth = 0;
                    for i in &mut rt.instances {
                        match i.kind() {
                            Some(crate::render::Kind::Layer) => { depth += 1; i.params[2] = 0.0; }
                            Some(crate::render::Kind::LayerEnd) => depth -= 1,
                            Some(crate::render::Kind::Rect) if depth > 0 => i.params[2] = 4.0 * (1.0 - alpha) * 2.0,
                            Some(crate::render::Kind::Shadow) if depth > 0 => i.params[2] += 4.0 * (1.0 - alpha),
                            _ => {},
                        }
                    }
                }
                renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
                if rows == 1 && alpha == 0.5 {
                    let out = pixels(&gpu, &renderer, &target);
                    let start = mode * out.len();
                    sheet[start..start + out.len()].copy_from_slice(&out);
                }
                renderers.push(renderer);
            }
            let samples = interleaved_gpu_times(&gpu, &renderers, &target);
            for (mode, (name, _)) in modes.into_iter().enumerate() {
                let mut times = samples[mode].clone();
                let mut deltas: Vec<_> = times.iter().zip(&samples[0]).map(|(a,b)| a-b).collect();
                times.sort_by(f64::total_cmp); deltas.sort_by(f64::total_cmp);
                eprintln!("blur_replace rows={rows} alpha={alpha} {name}: median={:.6}ms p95={:.6}ms paired-added={:.6}ms per-row={:.6}ms {:?}",
                    times[30], times[56], deltas[30], deltas[30] / rows as f64, renderers[mode].layer_stats());
            }
        }
    }
    if let Some(path) = std::env::var_os("RUNE_TRANSITION_PROOF") {
        write_png(&std::path::PathBuf::from(path), 648, 480, &sheet).unwrap();
    }
}

// Rotate order every sample to avoid attributing a changing shared-worker load to a variant.
fn interleaved_gpu_times(gpu: &Gpu, renderers: &[Renderer], target: &Offscreen) -> Vec<Vec<f64>> {
    let count = 68 * renderers.len() as u32;
    let queries = gpu.device.create_query_set(&rune_gpu::QuerySetDescriptor { label: None, ty: rune_gpu::QueryType::Timestamp, count: count * 2 });
    let resolve = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: u64::from(count) * 16,
        usage: rune_gpu::BufferUsages::QUERY_RESOLVE | rune_gpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
    let read = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: u64::from(count) * 16,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    for sample in 0..68 {
        for j in 0..renderers.len() {
            let mode = (j + sample) % renderers.len();
            let index = (sample * renderers.len() + mode) as u32;
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderers[mode].draw_timed(&mut enc, &target.view, [0.0; 4], Some(rune_gpu::RenderPassTimestampWrites {
                query_set: &queries, beginning_of_pass_write_index: Some(index * 2), end_of_pass_write_index: Some(index * 2 + 1) }));
            renderers[mode].submit(&gpu.queue, enc);
            gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
        }
    }
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.resolve_query_set(&queries, 0..count * 2, &resolve, 0);
    enc.copy_buffer_to_buffer(&resolve, 0, &read, 0, u64::from(count) * 16);
    gpu.queue.submit([enc.finish()]);
    read.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let bytes = read.slice(..).get_mapped_range().unwrap();
    let mut samples = vec![Vec::new(); renderers.len()];
    for (index, b) in bytes.as_chunks::<16>().0.iter().enumerate().skip(8 * renderers.len()) {
        let a = u64::from_le_bytes(b[..8].try_into().unwrap());
        let z = u64::from_le_bytes(b[8..].try_into().unwrap());
        assert!(z >= a && z != 0);
        samples[index % renderers.len()].push((z - a) as f64 * f64::from(gpu.queue.get_timestamp_period()) / 1e6);
    }
    samples
}

#[test]
fn work_target_size_buckets_tightly_grows_geometrically_and_shrinks() {
    use super::layer_blur::work_target_size;
    let cap = [2816, 1472];
    // Static wide blur (sigma = 24, 1/8 scale -> 348x180): tight 64-px bucket, not full 2816x1472.
    assert_eq!(work_target_size(None, [348.0, 180.0], cap), [384, 192]);
    // Static sigma = 16 (522x270): tight 64-px bucket.
    assert_eq!(work_target_size(None, [522.0, 270.0], cap), [576, 320]);
    // Within 4× area and fitting: reuse existing allocation.
    assert_eq!(work_target_size(Some([576, 320]), [400.0, 220.0], cap), [576, 320]);
    // Growing during downward sigma animation: double overflowing axis, clamped to cap.
    assert_eq!(work_target_size(Some([384, 192]), [420.0, 210.0], cap), [768, 384]);
    assert_eq!(work_target_size(Some([1536, 768]), [2000.0, 1000.0], cap), [2816, 1472]);
    // Shrinking past 4× area reclaims back to tight bucket.
    assert_eq!(work_target_size(Some([2816, 1472]), [348.0, 180.0], cap), [384, 192]);
    // Orientation flip whose grown union exceeds 4× area switches directly to `need`.
    assert_eq!(work_target_size(Some([64, 512]), [256.0, 64.0], cap), [256, 64]);
}

#[test]
fn reduced_layer_blur_sizes_scratch_to_reduced_bucket_and_drops_work_in_direct() {
    let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !rune_gpu::present_policy::is_dx12_warp(&g.device.adapter_info())) else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let viewport = (1024, 512);
    let bounds = [0.0, 0.0, 1024.0, 512.0];

    // Sigma 24 -> 1/8 reduced resolution (plus 3*sigma=72 px filter halo on each side -> 1168x656,
    // primary bucket 1216x704; reduced 146x82 -> bucket 192x128): both scratch textures use 192x128
    // instead of two extra 1216x704 full-layer textures.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &filtered(bounds, 24.0), viewport);
    let bpp = u64::from(renderer.layer_format().block_copy_size(None).unwrap());
    assert_eq!(bpp, 4, "SDR OFFSCREEN_FORMAT uses 4 B/px layers");
    let p0 = &renderer.layers_fx().blur_atlas.active_pages()[0];
    let reduced_primary = u64::from(p0.texture.width()) * u64::from(p0.texture.height()) * bpp;
    let reduced_total = renderer.layer_stats().bytes;
    let expected_scratch = 2 * (192u64 * 128 * bpp);
    assert_eq!(
        reduced_total,
        reduced_primary + expected_scratch,
        "reduced blur keeps both scratch textures at reduced 192x128 bucket",
    );

    // Returning to Direct mode (sigma = 2.0) drops `work` and keeps only one primary-sized scratch.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &filtered(bounds, 2.0), viewport);
    let p1 = &renderer.layers_fx().blur_atlas.active_pages()[0];
    let direct_primary = u64::from(p1.texture.width()) * u64::from(p1.texture.height()) * bpp;
    let direct_rect = renderer.layers_fx().planner.dispositions[0].rect();
    let direct_scratch_w = (direct_rect[2].ceil() as u32).next_multiple_of(64);
    let direct_scratch_h = (direct_rect[3].ceil() as u32).next_multiple_of(64);
    let direct_total = renderer.layer_stats().bytes;
    assert_eq!(
        direct_total,
        direct_primary + u64::from(direct_scratch_w) * u64::from(direct_scratch_h) * bpp,
        "direct blur drops reduced work texture",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn static_uncached_blur_reuses_target_across_sibling_animation_and_invalidates() {
    use crate::pixels::{ImageAtlas, Pixels};
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, 64, 48, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let bounds = [10.0, 10.0, 20.0, 16.0];

    let render_fresh = |instances: &[Instance], atlas: &mut crate::text::Atlas| -> Vec<u8> {
        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        fresh.prepare(&gpu.device, &gpu.queue, atlas, instances, (64, 48));
        pixels(&gpu, &fresh, &target)
    };

    let make_scene = |sibling_x: f32, opacity: f32, sigma: f32, fill: [f32; 4], extra_sibling: bool| {
        let mut inst = vec![
            Instance::begin_layer(bounds, NO_CLIP, LayerSpec { opacity, blur: sigma, ..Default::default() }),
            rect(bounds, fill),
            Instance::end_layer(),
            rect([sibling_x, 34.0, 8.0, 8.0], [0.2, 0.8, 0.4, 1.0]),
        ];
        if extra_sibling {
            inst.push(rect([48.0, 34.0, 6.0, 6.0], [0.8, 0.4, 0.2, 1.0]));
        }
        inst
    };

    // Frame 1 (Direct mode, sigma = 2.0): cold render runs 1 sharp capture + 1 Direct-H pass.
    let f1 = make_scene(4.0, 1.0, 2.0, [1.0, 0.2, 0.1, 1.0], false);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f1, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 2, "cold direct blur runs 1 + 1 passes");
    // Preparing again before encoding must NOT skip an unencoded target.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f1, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 2, "unencoded blur target must not be skipped");
    let out1 = pixels(&gpu, &renderer, &target);
    assert_eq!(out1, render_fresh(&f1, &mut atlas));
    let allocs = renderer.layer_stats().allocations;

    // Frame 2: unrelated sibling animates (same length -> `layers_kept` fast path).
    let f2 = make_scene(16.0, 1.0, 2.0, [1.0, 0.2, 0.1, 1.0], false);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f2, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "unchanged blur skips passes on sibling animation");
    assert_eq!(renderer.layer_stats().allocations, allocs);
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f2, &mut atlas));

    // Frame 3: blurred layer's opacity changes and a sibling is added (`prepare_layers_inner` path).
    let f3 = make_scene(24.0, 0.5, 2.0, [1.0, 0.2, 0.1, 1.0], true);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f3, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "opacity/sibling change reuses static blur target");
    assert_eq!(renderer.layer_stats().allocations, allocs);
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f3, &mut atlas));

    // Frame 4: growing blur sigma into Reduced mode (sigma = 6.0) expands halo and runs 1 + 3 passes.
    let f4 = make_scene(24.0, 0.5, 6.0, [1.0, 0.2, 0.1, 1.0], true);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f4, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 4, "sigma growth runs 1 + 3 passes");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f4, &mut atlas));

    // Frame 5: sibling animates while Reduced blur stays static -> 0 extra passes.
    let f5 = make_scene(30.0, 0.5, 6.0, [1.0, 0.2, 0.1, 1.0], true);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f5, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "static reduced blur skips all passes");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f5, &mut atlas));

    // Frame 6: changing child content invalidates and re-renders cleanly.
    let f6 = make_scene(30.0, 0.5, 6.0, [0.1, 0.3, 1.0, 1.0], true);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f6, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 4, "child content mutation invalidates blur target");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f6, &mut atlas));

    // Frame 7: glyph atlas mutation invalidates even with identical instances.
    atlas.data.resize(crate::text::ATLAS_SIZE.pow(2) as usize, 0);
    atlas.data[0] = 255;
    atlas.dirty = Some((0, 1));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f6, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 4, "glyph atlas mutation invalidates blur target");
    drop(pixels(&gpu, &renderer, &target));

    // Frame 8: unrelated image upload must NOT invalidate a non-image blurred layer.
    let mut images = ImageAtlas::default();
    let px = Pixels::new();
    px.set(2, 2, [0, 0, 255, 255].repeat(4));
    let placed = images.place(&px, [2.0, 2.0]).unwrap();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f6, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "non-image blur ignores unrelated image upload");
    drop(pixels(&gpu, &renderer, &target));

    // Frame 9..10: clearing blur to 0.0 (while staying isolated via opacity = 0.5) unblurs cleanly,
    // and restoring blur re-blurs cleanly.
    let f_unblur = make_scene(30.0, 0.5, 0.0, [0.1, 0.3, 1.0, 1.0], true);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f_unblur, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 1, "unblurring re-renders without blur passes");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f_unblur, &mut atlas));
    let f_reblur = make_scene(30.0, 0.5, 2.0, [0.1, 0.3, 1.0, 1.0], true);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f_reblur, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 2, "re-enabling blur invalidates and blurs again");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f_reblur, &mut atlas));

    // Image-bearing blurred layer reuses when unchanged and invalidates on image update.
    let make_img_blur = |opacity: f32| {
        vec![
            Instance::begin_layer(bounds, NO_CLIP, LayerSpec { opacity, blur: 2.0, ..Default::default() }),
            Instance {
                rect: bounds,
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
                uv: placed.rect.map(|v| v as f32),
                clip: NO_CLIP,
                ..Instance::zeroed()
            },
            Instance::end_layer(),
        ]
    };
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &make_img_blur(0.6), (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 2);
    drop(pixels(&gpu, &renderer, &target));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &make_img_blur(0.9), (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "image blur reuses when images unchanged");
    drop(pixels(&gpu, &renderer, &target));
    px.set(2, 2, [0, 255, 0, 255].repeat(4));
    let replaced = images.place(&px, [2.0, 2.0]).unwrap();
    assert_eq!(replaced.rect, placed.rect);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    let img_frame = make_img_blur(0.9);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &img_frame, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 2, "image upload invalidates image-bearing blur");
    let out_img = pixels(&gpu, &renderer, &target);
    let mut fresh_images = ImageAtlas::default();
    let fresh_px = Pixels::new();
    fresh_px.set(2, 2, [0, 255, 0, 255].repeat(4));
    let fresh_placed = fresh_images.place(&fresh_px, [2.0, 2.0]).unwrap();
    assert_eq!(fresh_placed.rect, placed.rect);
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    fresh.upload_images(&gpu.device, &gpu.queue, &mut fresh_images);
    fresh.prepare(&gpu.device, &gpu.queue, &mut atlas, &img_frame, (64, 48));
    assert_eq!(out_img, pixels(&gpu, &fresh, &target));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_static_blur_reuses_both_targets_and_invalidates_on_child_blur_change() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, 64, 48, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let outer_bounds = [8.0, 6.0, 36.0, 24.0];
    let inner_bounds = [16.0, 12.0, 16.0, 12.0];

    let render_fresh = |instances: &[Instance], atlas: &mut crate::text::Atlas| -> Vec<u8> {
        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        fresh.prepare(&gpu.device, &gpu.queue, atlas, instances, (64, 48));
        pixels(&gpu, &fresh, &target)
    };

    let make_nested = |sibling_x: f32, outer_alpha: f32, outer_fill: [f32; 4], child_sigma: f32| {
        vec![
            Instance::begin_layer(outer_bounds, NO_CLIP, LayerSpec { opacity: outer_alpha, blur: 2.0, ..Default::default() }),
            rect(outer_bounds, outer_fill),
            Instance::begin_layer(inner_bounds, NO_CLIP, LayerSpec { blur: child_sigma, ..Default::default() }),
            rect(inner_bounds, [0.0, 1.0, 0.0, 1.0]),
            Instance::end_layer(),
            Instance::end_layer(),
            rect([sibling_x, 38.0, 8.0, 6.0], [1.0, 1.0, 0.0, 1.0]),
        ]
    };

    // Frame 1: cold nested direct blurs run (1 cap + 1 Direct-H) * 2 = 4 passes.
    let f1 = make_nested(4.0, 0.75, [1.0, 0.0, 0.0, 1.0], 2.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f1, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 4, "cold nested blurs run 2 + 2 passes");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f1, &mut atlas));

    // Frame 2: sibling animates -> both outer and inner blurred layers are skipped (0 passes).
    let f2 = make_nested(20.0, 0.75, [1.0, 0.0, 0.0, 1.0], 2.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f2, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "sibling animation reuses nested blur targets");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f2, &mut atlas));

    // Frame 3: outer opacity fades -> still 0 extra passes.
    let f3 = make_nested(20.0, 0.5, [1.0, 0.0, 0.0, 1.0], 2.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f3, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "outer opacity fade reuses nested blur targets");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f3, &mut atlas));

    // Frame 4: child blur sigma changes (2.0 -> 4.0) -> invalidates both parent (2) and child (4).
    let f4 = make_nested(20.0, 0.5, [1.0, 0.0, 0.0, 1.0], 4.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f4, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 6, "child sigma change invalidates parent and child");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f4, &mut atlas));

    // Frame 5: sibling animates -> both reused again (0 passes).
    let f5 = make_nested(36.0, 0.5, [1.0, 0.0, 0.0, 1.0], 4.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f5, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f5, &mut atlas));

    // Frame 6: parent fill changes while blurred child stays identical -> only parent re-renders (2 passes).
    let f6 = make_nested(36.0, 0.5, [0.0, 0.0, 1.0, 1.0], 4.0);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f6, (64, 48));
    assert_eq!(renderer.layer_stats().extra_passes, 2, "parent re-renders while unchanged blurred child stays reused");
    assert_eq!(pixels(&gpu, &renderer, &target), render_fresh(&f6, &mut atlas));
}
