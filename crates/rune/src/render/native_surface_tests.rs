use std::sync::Arc;

use crate::el::{Align, El, el, row};
use crate::native_surface::place::SurfacePlace;
use crate::native_surface::{ByteFrame, ColorInfo, Format, ImageFilter, NativeSurface, SurfaceFit};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::runtime::{Cx, Env, Runtime};

const TOP_LEFT_1X: SurfacePlace = SurfacePlace { anchor: [Align::Start; 2], unscaled: true };

macro_rules! on_each_backend {
    ($wgpu:ident, $metal:ident, $body:ident) => {
        #[test]
        fn $wgpu() {
            let Some(gpu) = Gpu::test_headless_wgpu() else { return };
            $body(gpu);
        }
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        #[test]
        fn $metal() {
            let Some(gpu) = Gpu::test_on(crate::gpu::metal::instance()) else { return };
            $body(gpu);
        }
    };
}

#[test]
fn the_element_carries_its_placement_to_the_draw() {
    type State = (NativeSurface, bool);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let e = el().size(80.0, 60.0).native_surface(&s.0, SurfaceFit::Fill);
        if s.1 { e.surface_anchor(Align::Start, Align::Start).surface_unscaled(true) } else { e }
    }
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame { width: 4, height: 2, format: Format::Bgra, color: ColorInfo::default(), planes: [vec![0; 32], vec![]] },
            1,
        )
        .unwrap();
    for (anchored, want) in [(false, SurfacePlace::CENTRED), (true, TOP_LEFT_1X)] {
        let mut rt = Runtime::new((surface.clone(), anchored), view, (80.0, 60.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.surfaces.len(), 1);
        assert_eq!(rt.surfaces[0].place, want);
        assert_eq!(rt.surfaces[0].surface.key(), surface.key(), "same frames");
    }
}

on_each_backend!(
    video_interleaves_with_renderer_and_external_timing,
    video_interleaves_with_renderer_and_external_timing_on_metal,
    video_interleaves_with_renderer_and_external_timing_on
);
fn video_interleaves_with_renderer_and_external_timing_on(gpu: Gpu) {
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 16,
                height: 8,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [vec![255; 16 * 8 * 4], vec![]],
            },
            1001,
        )
        .unwrap();

    fn view(s: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        el()
            .w(8.0)
            .h(4.0)
            .fill(crate::Color::BLACK)
            .native_surface(s, SurfaceFit::Fit)
            .border(1.0, crate::Color::BLACK)
            // 3x3 pt (6x6 px at 2x) puts the probed pixel (3, 3) clear of both the 2 px border
            // and the child's outer anti-aliasing boundary.
            .child(el().w(3.0).h(3.0).fill(crate::Color::BLACK))
    }
    let mut rt = Runtime::new(surface.clone(), view, (8.0, 4.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(rt.surfaces[0].rect, [0.0, 0.0, 16.0, 8.0]);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (16, 8));
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, (16, 8));
    let target = Offscreen::new(&gpu.device, 16, 8);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let p = target.read(&gpu.device);
    assert_eq!(&p[0..4], &[0, 0, 0, 255], "border must paint over video");
    assert_eq!(&p[(3 * 16 + 3) * 4..(3 * 16 + 3) * 4 + 4], &[0, 0, 0, 255], "child must paint over video");
    assert_eq!(&p[(4 * 16 + 10) * 4..(4 * 16 + 10) * 4 + 4], &[255; 4], "video must paint over background");

    // A custom compositor can omit video. Preparing it alone must not report a submission.
    let submitted = surface.counts().0;
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, (16, 8));
    renderer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));
    assert_eq!(surface.counts().0, submitted, "undrawn video must not report submission");

    // External pass timing takes precedence without resolving NativeSurface's unwritten
    // query set. Frame completion still arrives, with no native GPU timestamps.
    if gpu.device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY) {
        let external = gpu.device.create_query_set(&rune_gpu::QuerySetDescriptor {
            label: Some("external UI timing"),
            ty: rune_gpu::QueryType::Timestamp,
            count: 2,
        });
        let (done, completion) = std::sync::mpsc::channel();
        surface.set_observer(Arc::new(move |t| {
            if t.completed_at.is_some() {
                done.send(t).ok();
            }
        }));
        renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, (16, 8));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw_timed(
            &mut encoder,
            &target.view,
            [0.0; 4],
            Some(rune_gpu::RenderPassTimestampWrites {
                query_set: &external,
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: Some(1),
            }),
        );
        renderer.submit(&gpu.queue, encoder);
        // The preceding render's callback may still arrive; consume until this submission.
        let submission = surface.timing().unwrap().submitted_at;
        loop {
            let t = completion.recv_timeout(std::time::Duration::from_secs(10)).expect("externally timed frame completion");
            if t.submitted_at != submission {
                continue;
            }
            assert_eq!(t.gpu_start_seconds, None);
            assert_eq!(t.gpu_end_seconds, None);
            break;
        }
    }
}

#[test]
fn video_continuous_corners_match_uber_shader() {
    use crate::render::{Instance, KIND_RECT, NO_CLIP, pack_clip_radii};

    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (96u32, 80u32);
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 80,
                height: 64,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [vec![255; 80 * 64 * 4], vec![]],
            },
            1,
        )
        .unwrap();

    #[allow(clippy::type_complexity)]
    let cases: [(&str, [f32; 4], [f32; 4], [f32; 4], Option<[f32; 4]>); 3] = [
        ("uniform-continuous", [8.0, 8.0, 80.0, 64.0], [-20.0; 4], NO_CLIP, None),
        ("mixed-continuous", [8.0, 8.0, 80.0, 64.0], [-20.0, 12.0, -10.0, 0.0], NO_CLIP, None),
        (
            "continuous-clip",
            [8.0, 8.0, 80.0, 64.0],
            [0.0; 4],
            [12.0, 12.0, 84.0, 68.0],
            Some([-16.0, -10.0, -16.0, 0.0]),
        ),
    ];

    for (name, box_rect, radii, clip, clip_radii) in cases {
        let mut fade = [0u32; 4];
        if let Some(cr) = clip_radii {
            fade[3] = pack_clip_radii(clip, cr);
        }

        // Reference: uber shader (`shader.wgsl`) solid white KIND_RECT with the same geometry.
        let inst = Instance {
            rect: box_rect,
            radii,
            fill: [1.0; 4],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip,
            fade,
        };
        let mut atlas = crate::text::Atlas::new();
        let mut uber = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        uber.prepare(&gpu.device, &gpu.queue, &mut atlas, &[inst], (w, h));
        let uber_target = Offscreen::new(&gpu.device, w, h);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        uber.draw(&mut enc, &uber_target.view, [0.0; 4]);
        uber_target.copy(&mut enc);
        uber.submit(&gpu.queue, enc);
        let uber_px = uber_target.read(&gpu.device);

        // Video shader (`video.wgsl`) with a solid white frame and the exact same rect/radii/clip/fade.
        let draw = crate::native_surface::SurfaceDraw {
            surface: surface.clone(),
            fit: SurfaceFit::Fill,
            place: SurfacePlace::CENTRED,
            filter: ImageFilter::Linear,
            before_instance: 0,
            rect: box_rect,
            radii,
            clip,
            fade,
            opacity: 1.0,
        };
        let mut video = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        video.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (w, h));
        video.prepare_surfaces(&gpu.device, &gpu.queue, &[draw], (w, h));
        let video_target = Offscreen::new(&gpu.device, w, h);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        video.draw(&mut enc, &video_target.view, [0.0; 4]);
        video_target.copy(&mut enc);
        video.submit(&gpu.queue, enc);
        let video_px = video_target.read(&gpu.device);

        let mut max_diff = 0u8;
        let mut worst = None;
        let (x0, y0, x1, y1) = (
            box_rect[0] as u32,
            box_rect[1] as u32,
            (box_rect[0] + box_rect[2]) as u32,
            (box_rect[1] + box_rect[3]) as u32,
        );
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let u = [uber_px[i], uber_px[i + 1], uber_px[i + 2], uber_px[i + 3]];
                let v = [video_px[i], video_px[i + 1], video_px[i + 2], video_px[i + 3]];
                if x < x0 || x >= x1 || y < y0 || y >= y1 {
                    assert_eq!(v, [0, 0, 0, 0], "{name}: video drew outside its rect at ({x},{y}): {v:?}");
                    continue;
                }
                let d = (0..4).map(|k| u[k].abs_diff(v[k])).max().unwrap();
                if d > max_diff {
                    max_diff = d;
                    worst = Some((x, y, u, v));
                }
            }
        }
        assert!(
            max_diff <= 1,
            "{name}: video.wgsl drifted from shader.wgsl: max_diff={max_diff} worst={worst:?}"
        );
    }
}

#[test]
fn the_element_carries_image_filter_to_the_draw() {
    type State = (NativeSurface, ImageFilter);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(80.0, 60.0).native_surface(&s.0, SurfaceFit::Fill).image_filter(s.1)
    }
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame { width: 2, height: 2, format: Format::Bgra, color: ColorInfo::default(), planes: [vec![0; 16], vec![]] },
            1,
        )
        .unwrap();
    for want in [ImageFilter::Linear, ImageFilter::Nearest] {
        let mut rt = Runtime::new((surface.clone(), want), view, (80.0, 60.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.surfaces.len(), 1);
        assert_eq!(rt.surfaces[0].filter, want);
        assert_eq!(rt.surfaces[0].image_filter(), want);
        assert_eq!(rt.surfaces[0].surface.key(), surface.key(), "same frames");
    }
}

#[test]
fn two_elements_sharing_surface_emit_independent_draw_settings() {
    fn view(s: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        row()
            .size(160.0, 60.0)
            .child(
                el().size(80.0, 60.0)
                    .native_surface(s, SurfaceFit::Fit)
                    .surface_anchor(Align::Start, Align::End)
                    .surface_unscaled(true)
                    .image_filter(ImageFilter::Nearest)
                    .opacity(0.6),
            )
            .child(
                el().size(80.0, 60.0)
                    .native_surface(s, SurfaceFit::Fill)
                    .surface_anchor(Align::End, Align::Start)
                    .image_filter(ImageFilter::Linear),
            )
    }
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame { width: 4, height: 2, format: Format::Bgra, color: ColorInfo::default(), planes: [vec![0; 32], vec![]] },
            1,
        )
        .unwrap();
    let mut rt = Runtime::new(surface.clone(), view, (160.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 2);
    assert_eq!(rt.surfaces[0].surface.key(), surface.key());
    assert_eq!(rt.surfaces[1].surface.key(), surface.key());
    assert_eq!(rt.surfaces[0].fit, SurfaceFit::Fit);
    assert_eq!(rt.surfaces[0].place, SurfacePlace::anchored(Align::Start, Align::End).with_unscaled(true));
    assert_eq!(rt.surfaces[0].filter, ImageFilter::Nearest);
    assert!((rt.surfaces[0].opacity - 0.6).abs() < 1e-6);
    assert_eq!(rt.surfaces[1].fit, SurfaceFit::Fill);
    assert_eq!(rt.surfaces[1].place, SurfacePlace::anchored(Align::End, Align::Start));
    assert_eq!(rt.surfaces[1].filter, ImageFilter::Linear);
    assert!((rt.surfaces[1].opacity - 1.0).abs() < 1e-6);
}

on_each_backend!(
    native_surface_image_filter_nearest_keeps_crisp_blocks_at_8x,
    native_surface_image_filter_nearest_keeps_crisp_blocks_at_8x_on_metal,
    native_surface_image_filter_nearest_keeps_crisp_blocks_at_8x_on
);
fn native_surface_image_filter_nearest_keeps_crisp_blocks_at_8x_on(gpu: Gpu) {
    // 2x2 black/white checkerboard drawn at 16x16 (8x): same NativeSurface rendered both with
    // default Linear (left) and ImageFilter::Nearest (right), matching a pixel-magnifier loupe.
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 2,
                height: 2,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [
                    vec![
                        0, 0, 0, 255, 255, 255, 255, 255,
                        255, 255, 255, 255, 0, 0, 0, 255,
                    ],
                    vec![],
                ],
            },
            1,
        )
        .unwrap();

    fn view(s: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        row()
            .size(32.0, 16.0)
            .child(el().size(16.0, 16.0).native_surface(s, SurfaceFit::Fill))
            .child(el().size(16.0, 16.0).native_surface(s, SurfaceFit::Fill).image_filter(ImageFilter::Nearest))
    }

    let mut rt = Runtime::new(surface, view, (32.0, 16.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 2);
    assert_eq!(rt.surfaces[0].image_filter(), ImageFilter::Linear);
    assert_eq!(rt.surfaces[1].image_filter(), ImageFilter::Nearest);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (32, 16));
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, (32, 16));
    let target = Offscreen::new(&gpu.device, 32, 16);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let px = target.read(&gpu.device);

    // Left 16x16 (default Linear): bilinear smoothing yields intermediate grey levels.
    let mut lin_levels = std::collections::BTreeSet::new();
    for y in 0..16usize {
        for x in 0..16usize {
            lin_levels.insert(px[(y * 32 + x) * 4]);
        }
    }
    assert!(lin_levels.len() > 2, "default Linear must stay bilinear-smoothed, got {lin_levels:?}");

    // Right 16x16 (Nearest): crisp 8x8 solid blocks with exact 2 levels.
    let mut near_levels = std::collections::BTreeSet::new();
    for y in 0..16usize {
        for x in 0..16usize {
            let i = (y * 32 + (16 + x)) * 4;
            let got = [px[i], px[i + 1], px[i + 2], px[i + 3]];
            let expected = if ((x / 8) + (y / 8)) % 2 == 0 { 0u8 } else { 255u8 };
            assert_eq!(got, [expected, expected, expected, 255], "Nearest mismatch at ({x}, {y})");
            near_levels.insert(got[0]);
        }
    }
    assert_eq!(near_levels.len(), 2, "Nearest must produce exactly 2 grey levels");
}

on_each_backend!(
    native_surface_turns_with_el_rotate,
    native_surface_turns_with_el_rotate_on_metal,
    native_surface_turns_with_el_rotate_on
);
fn native_surface_turns_with_el_rotate_on(gpu: Gpu) {
    // 2x2 BGRA frame: left column red ([0, 0, 255, 255] BGRA -> [255, 0, 0, 255] RGBA),
    // right column blue ([255, 0, 0, 255] BGRA -> [0, 0, 255, 255] RGBA).
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 2,
                height: 2,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [
                    vec![
                        0, 0, 255, 255, 255, 0, 0, 255,
                        0, 0, 255, 255, 255, 0, 0, 255,
                    ],
                    vec![],
                ],
            },
            1,
        )
        .unwrap();

    let render_case = |rt: &mut Runtime<(NativeSurface, f32)>| -> Vec<u8> {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (24, 24));
        renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, (24, 24));
        let target = Offscreen::new(&gpu.device, 24, 24);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0; 4]);
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        target.read(&gpu.device)
    };
    let px = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
        let i = (y * 24 + x) * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    fn view_rotate((s, angle): &(NativeSurface, f32), _: &mut Cx<(NativeSurface, f32)>) -> El {
        el().size(24.0, 24.0)
            .native_surface(s, SurfaceFit::Fill)
            .image_filter(ImageFilter::Nearest)
            .rotate(*angle)
    }

    // 1. Upright: left half red, right half blue.
    let mut rt = Runtime::new((surface.clone(), 0.0), view_rotate, (24.0, 24.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let upright = render_case(&mut rt);
    assert_eq!(px(&upright, 6, 12), [255, 0, 0, 255], "upright left must be red");
    assert_eq!(px(&upright, 18, 12), [0, 0, 255, 255], "upright right must be blue");

    // 2. El::rotate(FRAC_PI_2) (90 deg CW about centre): left turns to top, right turns to bottom.
    let mut rt = Runtime::new(
        (surface.clone(), std::f32::consts::FRAC_PI_2),
        view_rotate,
        (24.0, 24.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let turned = render_case(&mut rt);
    assert_eq!(px(&turned, 12, 6), [255, 0, 0, 255], "90 deg CW turned top must be red");
    assert_eq!(px(&turned, 12, 18), [0, 0, 255, 255], "90 deg CW turned bottom must be blue");

    // 3. Ancestor El::live_rotation also turns a child NativeSurface identically.
    type LiveState = (NativeSurface, crate::Live<f32>);
    fn view_live((s, angle): &LiveState, _: &mut Cx<LiveState>) -> El {
        el().size(24.0, 24.0)
            .live_rotation(angle)
            .child(el().size(24.0, 24.0).native_surface(s, SurfaceFit::Fill).image_filter(ImageFilter::Nearest))
    }
    let angle = crate::Live::new(std::f32::consts::FRAC_PI_2);
    let mut rt_live = Runtime::new((surface, angle), view_live, (24.0, 24.0), Env::new(true, 1.0));
    rt_live.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt_live.text.atlas, &rt_live.instances, (24, 24));
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt_live.surfaces, (24, 24));
    let target = Offscreen::new(&gpu.device, 24, 24);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let live_turned = target.read(&gpu.device);
    assert_eq!(px(&live_turned, 12, 6), [255, 0, 0, 255], "live_rotation 90 deg CW top must be red");
    assert_eq!(px(&live_turned, 12, 18), [0, 0, 255, 255], "live_rotation 90 deg CW bottom must be blue");
}

on_each_backend!(
    build_surfaces_precompiles_extra_formats_off_thread_and_handles_late_formats,
    build_surfaces_precompiles_extra_formats_off_thread_and_handles_late_formats_on_metal,
    build_surfaces_precompiles_extra_formats_off_thread_and_handles_late_formats_on
);
fn build_surfaces_precompiles_extra_formats_off_thread_and_handles_late_formats_on(gpu: Gpu) {
    use crate::native_surface::SurfaceDraw;

    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 4,
                height: 4,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [vec![255; 4 * 4 * 4], vec![]],
            },
            1,
        )
        .unwrap();
    let draw = SurfaceDraw::new(surface, [0.0, 0.0, 16.0, 8.0]);

    // 1. Formats already in `self.extra` (e.g. Rgba16Float for HDR/wide-color layers) compile off
    // the UI thread in `build_surfaces`; `prepare_surfaces` hits existing pipelines with 0 compiles.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    renderer.build_surfaces(&gpu.device, std::slice::from_ref(&draw), move || {
        assert!(done_tx.send(()).is_ok());
    });
    done_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("background surface build finished");
    assert_eq!(renderer.uploads.surface_format_compiles, 0);

    renderer.prepare_surfaces(&gpu.device, &gpu.queue, std::slice::from_ref(&draw), (16, 8));
    assert!(!renderer.surfaces_pending());
    assert_eq!(
        renderer.uploads.surface_format_compiles, 0,
        "prepare_surfaces must not compile pre-known extra formats on the UI thread",
    );
    let surfaces = renderer.surfaces.as_ref().expect("surface renderer installed");
    assert!(surfaces.has_format(OFFSCREEN_FORMAT));
    assert!(surfaces.has_format(rune_gpu::TextureFormat::Rgba16Float));

    // Repeating `prepare_surfaces` stays idempotent with zero compiles.
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, std::slice::from_ref(&draw), (16, 8));
    assert_eq!(renderer.uploads.surface_format_compiles, 0);

    // Adding a brand new format after `surfaces` exists compiles lazily once.
    renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    assert_eq!(renderer.uploads.surface_format_compiles, 1);
    assert!(
        renderer
            .surfaces
            .as_ref()
            .expect("surface renderer")
            .has_format(rune_gpu::TextureFormat::Bgra8Unorm),
    );
    renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    assert_eq!(renderer.uploads.surface_format_compiles, 1);

    // 2. A format added AFTER `build_surfaces` started (while the background thread is in flight)
    // is still compiled lazily by `prepare_surfaces`, while pre-known `Rgba16Float` is reused.
    let mut late_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    late_renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let (late_tx, late_rx) = std::sync::mpsc::sync_channel(1);
    late_renderer.build_surfaces(&gpu.device, std::slice::from_ref(&draw), move || {
        assert!(late_tx.send(()).is_ok());
    });
    late_renderer.add_format(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    late_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("background surface build finished");

    late_renderer.prepare_surfaces(&gpu.device, &gpu.queue, std::slice::from_ref(&draw), (16, 8));
    assert_eq!(
        late_renderer.uploads.surface_format_compiles, 1,
        "only the format added after build_surfaces started should compile in prepare_surfaces",
    );
    let late_surfaces = late_renderer.surfaces.as_ref().expect("surface renderer installed");
    assert!(late_surfaces.has_format(OFFSCREEN_FORMAT));
    assert!(late_surfaces.has_format(rune_gpu::TextureFormat::Rgba16Float));
    assert!(late_surfaces.has_format(rune_gpu::TextureFormat::Bgra8Unorm));

    // 3. 8-bit SDR renderer with empty `self.extra` compiles zero extra formats on the UI thread.
    let mut sdr = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let (sdr_tx, sdr_rx) = std::sync::mpsc::sync_channel(1);
    sdr.build_surfaces(&gpu.device, std::slice::from_ref(&draw), move || {
        assert!(sdr_tx.send(()).is_ok());
    });
    sdr_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("sdr background surface build finished");
    sdr.prepare_surfaces(&gpu.device, &gpu.queue, std::slice::from_ref(&draw), (16, 8));
    assert_eq!(sdr.uploads.surface_format_compiles, 0);
    assert!(sdr.surfaces.as_ref().expect("sdr surface renderer").has_format(rune_gpu::TextureFormat::Bgra8Unorm));
}

#[test]
fn native_surface_preserves_el_and_node_size_and_wakes_on_push() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert_eq!(
            std::mem::size_of::<crate::runtime::Node>(),
            136,
            "Node must remain 136 bytes"
        );
    }

    let surface = NativeSurface::new();
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = wakes.clone();
    surface.set_waker(Arc::new(move || {
        w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));

    let mut rt = Runtime::new(
        surface.clone(),
        |s: &NativeSurface, _: &mut Cx<NativeSurface>| {
            el().size(64.0, 36.0).native_surface(s, SurfaceFit::Fit)
        },
        (64.0, 36.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 1);
    assert_eq!(rt.surfaces[0].surface.key(), surface.key());

    let rev_before = surface.revision();
    let frame = ByteFrame {
        width: 8,
        height: 4,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0xff; 8 * 4 * 4], Vec::new()],
    };
    surface.push_bytes(frame, 1).expect("valid frame push");
    assert!(surface.revision() > rev_before);
    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

fn p010_solid_frame(
    width: u32,
    height: u32,
    y_code10: u16,
    cb_code10: u16,
    cr_code10: u16,
    format: Format,
    color: ColorInfo,
) -> ByteFrame {
    let y_bytes = (y_code10 << 6).to_le_bytes();
    let cb_bytes = (cb_code10 << 6).to_le_bytes();
    let cr_bytes = (cr_code10 << 6).to_le_bytes();
    let uv_pair = [cb_bytes[0], cb_bytes[1], cr_bytes[0], cr_bytes[1]];
    let n = (width * height) as usize;
    ByteFrame {
        width,
        height,
        format,
        color,
        planes: [y_bytes.repeat(n), uv_pair.repeat(n / 4)],
    }
}

fn srgb_u8(linear: f32) -> u8 {
    (crate::color::srgb_encode(linear.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[test]
fn p010_byte_frames_render_on_default_wgpu_device() {
    use crate::native_surface::{
        ColorGamut, Matrix, PQ_PEAK_NITS, SurfaceDraw, Transfer, p010_reference, pq_inv_eotf,
        tone_map_bt2390,
    };

    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let adapter_supports_16bit_norm = gpu
        .adapter
        .features()
        .contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM);
    assert_eq!(
        gpu.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM),
        adapter_supports_16bit_norm,
        "default wgpu device must enable TEXTURE_FORMAT_16BIT_NORM whenever the adapter advertises it",
    );
    if !adapter_supports_16bit_norm {
        return;
    }

    let surface = NativeSurface::new();
    let mut atlas = crate::text::Atlas::new();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 16, 16);
    let draw = SurfaceDraw::new(surface.clone(), [0.0, 0.0, 16.0, 16.0]);

    let sdr_bt2020 = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Bt709,
        gamut: ColorGamut::Bt2020,
    };
    let pq_bt2020 = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    let pq_203_code = (64.0 + pq_inv_eotf(203.0 / PQ_PEAK_NITS) * 876.0).round() as u16;

    let cases = [
        ("P010Video BT.2020 SDR", Format::P010Video, [560u16, 420, 640], sdr_bt2020, None),
        ("P010Full BT.2020 SDR", Format::P010Full, [600u16, 380, 680], sdr_bt2020, None),
        (
            "P010Video BT.2020 PQ HDR",
            Format::P010Video,
            [pq_203_code, 512, 512],
            pq_bt2020,
            Some(4000.0_f32),
        ),
    ];

    for (idx, (label, format, codes, color, peak_nits)) in cases.into_iter().enumerate() {
        let frame = p010_solid_frame(16, 16, codes[0], codes[1], codes[2], format, color);
        let id = (idx + 1) as u64;
        if let Some(peak) = peak_nits {
            surface.push_bytes_with_peak_nits(frame, id, peak).unwrap();
        } else {
            surface.push_bytes(frame, id).unwrap();
        }

        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (16, 16));
        renderer.prepare_surfaces(&gpu.device, &gpu.queue, std::slice::from_ref(&draw), (16, 16));
        assert_eq!(
            surface.last_error(),
            None,
            "{label}: P010 import must succeed on default wgpu device",
        );

        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0; 4]);
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let px = target.read(&gpu.device);
        assert_eq!(surface.last_error(), None, "{label}: unexpected post-draw surface error");

        let center = (8 * 16 + 8) * 4;
        let got = [px[center], px[center + 1], px[center + 2], px[center + 3]];
        let ref_lin = p010_reference(codes[0] << 6, codes[1] << 6, codes[2] << 6, format, color);
        let mapped_lin = if let Some(peak) = peak_nits {
            tone_map_bt2390(ref_lin, peak, 1.0)
        } else {
            ref_lin
        };
        let got_rgb = [got[0], got[1], got[2]];
        let want_rgb = [srgb_u8(mapped_lin[0]), srgb_u8(mapped_lin[1]), srgb_u8(mapped_lin[2])];

        assert_ne!(got_rgb, [0, 0, 0], "{label}: rendered frame must not stay black");
        assert_eq!(got[3], 255, "{label}: rendered alpha must be opaque");
        for (ch, (got_ch, want_ch)) in got_rgb.into_iter().zip(want_rgb).enumerate() {
            assert!(
                got_ch.abs_diff(want_ch) <= 2,
                "{label}: channel {ch} mismatch: got {got:?}, want {want_rgb:?}",
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod upload_surfaces_tests {
    use rune_render::damaged;
    use rune_render::upload::surfaces::SurfaceDamagePlan;

    use crate::native_surface::{
        ByteFrame, ColorInfo, Format, NativeSurface, SurfaceDraw, SurfaceFit,
    };
    use crate::pixels::ImageAtlas;
    use crate::render::{
        Instance, KIND_BACKDROP_BLUR, KIND_RECT, KeptDraw, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT,
        Offscreen, Renderer,
    };
    use crate::text::Atlas;

    struct LiveHostHooks;

    impl rune_render::HostDeviceHooks for LiveHostHooks {
        fn is_lost(&self) -> bool {
            false
        }
        fn error_gen(&self) -> u64 {
            0
        }
        fn is_lost_or_terminal_failed(&self) -> bool {
            false
        }
        fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
    }

    fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        #[cfg(target_os = "windows")]
        {
            desc.backends = rune_gpu::Backends::DX12;
        }
        desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
        let instance = rune_gpu::Instance::new(desc);
        let pick = match rune_gpu::pick::pick(&instance, None, false) {
            Ok(pick) => pick,
            Err(err) => {
                rune_gpu::skip_test_without_gpu(&err);
                return None;
            }
        };
        let limits = rune_gpu::Limits::downlevel_defaults()
            .using_resolution(pick.adapter.limits())
            .using_alignment(pick.adapter.limits());
        let (device, queue) = rune_core::task::block_on(pick.adapter.request_device(
            &rune_gpu::DeviceDescriptor {
                label: Some("rune-render-surfaces-test"),
                required_features: rune_gpu::backend::free_features(&pick.adapter),
                required_limits: limits,
                memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                ..Default::default()
            },
        ))
        .ok()?;
        Some((device, queue))
    }

    fn plain_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
        Instance {
            rect,
            radii: [0.0; 4],
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn solid_byte_frame(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
        let mut plane = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            plane.extend_from_slice(&bgra);
        }
        ByteFrame::new(
            width,
            height,
            Format::Bgra,
            ColorInfo::default(),
            [plane, Vec::new()],
        )
    }

    #[test]
    fn prepare_surfaces_preserves_unrelated_layer_render_reuse_and_admits_stationary_fade_stops() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        rune_render::layers::register_layer_effects();
        let size = (128u32, 64u32);
        let mut atlas = Atlas::new();
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));

        // Layer 0 (indices 0..=2): half-opacity isolated layer WITH custom fade_stops, NO surface.
        // Layer 1 (indices 3..=5): half-opacity isolated layer enclosing a NativeSurface at before_instance = 5.
        let spec = LayerSpec {
            opacity: 0.6,
            ..LayerSpec::default()
        };
        let l0_open = Instance::begin_layer([0.0, 0.0, 48.0, 48.0], [0.0, 0.0, 48.0, 48.0], spec)
            .with_fade_stops([0.2, 0.85]);
        let l0_rect = plain_rect([4.0, 4.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0]);
        let l1_open = Instance::begin_layer([64.0, 0.0, 48.0, 48.0], [64.0, 0.0, 112.0, 48.0], spec);
        let l1_rect = plain_rect([68.0, 4.0, 16.0, 16.0], [0.0, 1.0, 0.0, 1.0]);
        let close = Instance::end_layer();
        let instances = [l0_open, l0_rect, close, l1_open, l1_rect, close];

        let surface = NativeSurface::new();
        surface
            .push_bytes(solid_byte_frame(16, 16, [255, 0, 0, 255]), 1)
            .unwrap();
        let draws = [SurfaceDraw {
            fit: SurfaceFit::Fill,
            before_instance: 5,
            clip: [64.0, 0.0, 112.0, 48.0],
            ..SurfaceDraw::new(surface.clone(), [80.0, 8.0, 24.0, 24.0])
        }];

        let target = Offscreen::new(&device, size.0, size.1);

        // Frame 1: initial encode + submit confirms Layer 0's offscreen target and custom fade_stops globals.
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        renderer.submit(&queue, enc);
        rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).unwrap();

        // Stationary custom `fade_stops` layer must now pass `can_keep_unchanged_layers`!
        let staging = renderer.uploads.staging(&device, &queue);
        assert!(
            renderer.can_keep_unchanged_layers(instances.len(), size, &staging),
            "stationary layer with custom fade_stops must keep unchanged layer plan"
        );
        assert!(
            renderer.layers.targets[0]
                .as_ref()
                .unwrap()
                .rendered_sig
                .is_some(),
            "Layer 0 (no surface) must retain its rendered_sig"
        );

        // Frame 2: NativeSurface inside Layer 1 advances! Layer 0's rendered_sig MUST stay intact!
        surface
            .push_bytes(solid_byte_frame(16, 16, [0, 255, 0, 255]), 2)
            .unwrap();
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        assert!(
            renderer.layers.targets[0]
                .as_ref()
                .unwrap()
                .rendered_sig
                .is_some(),
            "advancing a surface in Layer 1 must NOT invalidate unrelated Layer 0"
        );
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        assert!(
            renderer.layers.targets[0].as_ref().unwrap().skip_render,
            "unrelated Layer 0 must skip re-encoding its offscreen pass"
        );
        let passes_before = renderer
            .layer_encode_passes
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut enc2 = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc2, &target.view, [0.0, 0.0, 0.0, 1.0]);
        renderer.submit(&queue, enc2);
        let passes_delta = renderer
            .layer_encode_passes
            .load(std::sync::atomic::Ordering::Relaxed)
            - passes_before;
        assert_eq!(
            passes_delta, 1,
            "only Layer 1 (enclosing the surface) should encode a layer pass"
        );
    }

    #[test]
    fn native_surface_allows_partial_damage_when_stationary_and_localizes_dirty_subrects() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        let size = (128u32, 64u32);
        let clear = [0.0, 0.0, 0.0, 1.0];
        let mut atlas = Atlas::new();
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_retained_damage_policy(damaged::RetainedDamagePolicy::Standard);

        let dst_tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("surface-partial-dst"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let target = Offscreen::from_texture(dst_tex).with_readback(&device);

        let surface = NativeSurface::new();
        surface
            .push_bytes(solid_byte_frame(32, 32, [0, 0, 255, 255]), 1)
            .unwrap();
        let draws = [SurfaceDraw {
            fit: SurfaceFit::Fill,
            before_instance: 1,
            ..SurfaceDraw::new(surface.clone(), [64.0, 16.0, 32.0, 32.0])
        }];
        let mut instances = [
            plain_rect([0.0, 0.0, 128.0, 64.0], [0.1, 0.1, 0.1, 1.0]),
            plain_rect([8.0, 8.0, 16.0, 16.0], [1.0, 1.0, 1.0, 1.0]),
        ];

        // Frame 1: initial whole frame.
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        assert!(matches!(
            renderer.plan_surface_damage(&instances, size),
            SurfaceDamagePlan::Rects(_)
        ));
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc1 = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc1, &target.view, clear);
        assert!(renderer.damage_drawn().is_err());
        renderer.submit(&queue, enc1);

        // Frames 2..=4: surface is unchanged -> 0 surface damage rects, non_spatial_in_place is Ok(()),
        // and partial UI edits prime direct (2), allocate & catch up whole (3), then draw Partial (4)!
        for (step, green) in [(2, 0.4f32), (3, 0.7f32), (4, 0.9f32)] {
            instances[1].fill = [0.0, green, 0.0, 1.0];
            renderer.prepare_surfaces(&device, &queue, &draws, size);
            assert_eq!(
                renderer.plan_surface_damage(&instances, size),
                SurfaceDamagePlan::Unchanged,
                "frame {step}: unchanged NativeSurface must emit Unchanged"
            );
            assert_eq!(renderer.non_spatial_in_place(false), Ok(()));
            renderer.arm_damage_culled(
                &device,
                &queue,
                &instances,
                &[[7, 7, 18, 18]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
            let mut enc = device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, clear);
            let drawn = renderer.damage_drawn();
            renderer.submit(&queue, enc);
            if step < 4 {
                assert_eq!(drawn, Ok(KeptDraw::Whole));
            } else {
                assert_eq!(drawn, Ok(KeptDraw::Partial));
            }
        }

        // Frame 4: sequential ByteFrame with a 4x4 dirty sub-rect [8, 8, 4, 4] inside the 32x32 surface
        // at [64, 16, 32, 32] -> maps to a small localized screen rect around [72..76, 24..28] and draws Partial!
        let mut sub_plane = solid_byte_frame(32, 32, [0, 0, 255, 255]).planes;
        for y in 8..12usize {
            for x in 8..12usize {
                let idx = (y * 32 + x) * 4;
                sub_plane[0][idx..idx + 4].copy_from_slice(&[0, 255, 0, 255]); // green in BGRA
            }
        }
        surface
            .push_dirty_bytes(
                ByteFrame::new(32, 32, Format::Bgra, ColorInfo::default(), sub_plane)
                    .with_predecessor_frame_id(1)
                    .with_dirty_rects(vec![[8, 8, 4, 4]]),
                2,
            )
            .unwrap();
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        let SurfaceDamagePlan::Rects(s_rects) = renderer.plan_surface_damage(&instances, size) else {
            panic!("expected localized SurfaceDamagePlan::Rects");
        };
        assert_eq!(s_rects.len(), 1);
        let r = s_rects[0];
        let xywh = [r[0], r[1], r[2] - r[0], r[3] - r[1]];
        assert!(
            xywh[2] <= 10 && xywh[3] <= 10,
            "expected tight mapped sub-rect, got {xywh:?}"
        );
        renderer.arm_damage_culled(
            &device,
            &queue,
            &instances,
            &[xywh],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc4 = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc4, &target.view, clear);
        let drawn4 = renderer.damage_drawn();
        target.copy(&mut enc4);
        renderer.submit(&queue, enc4);
        assert_eq!(drawn4, Ok(KeptDraw::Partial));
        let px = target.read(&device);
        let center_sub = ((26 * size.0 + 74) * 4) as usize;
        let untouched_surface = ((20 * size.0 + 66) * 4) as usize;
        assert_eq!(
            &px[center_sub..center_sub + 4],
            &[0, 255, 0, 255],
            "dirty sub-rect updated to green"
        );
        assert_eq!(
            &px[untouched_surface..untouched_surface + 4],
            &[255, 0, 0, 255],
            "rest of surface stayed red"
        );

        // Frame 5: shifting `before_instance` (painter order relative to UI instances) without pushing
        // a new frame MUST emit full-footprint surface damage rather than reporting `Unchanged`.
        let reordered_draws = [SurfaceDraw {
            fit: SurfaceFit::Fill,
            before_instance: 2,
            ..SurfaceDraw::new(surface.clone(), [64.0, 16.0, 32.0, 32.0])
        }];
        renderer.prepare_surfaces(&device, &queue, &reordered_draws, size);
        assert!(
            matches!(
                renderer.plan_surface_damage(&instances, size),
                SurfaceDamagePlan::Rects(_)
            ),
            "changing before_instance must invalidate the surface footprint"
        );
        assert_eq!(renderer.first_changed_surface_before(), Some(1));
        let mut enc5 = device.create_command_encoder(&Default::default());
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        renderer.draw(&mut enc5, &target.view, clear);
        renderer.submit(&queue, enc5);

        // Frame 6: enclosing `Kind::Layer` wraps the stationary surface at the same `before_instance = 2`:
        // `plan_surface_damage` detects the enclosing layer membership change!
        let plain_layer = Instance::begin_layer(
            [0.0, 0.0, 128.0, 64.0],
            [0.0, 0.0, 128.0, 64.0],
            LayerSpec {
                opacity: 0.5,
                ..LayerSpec::default()
            },
        );
        let layered_instances = [plain_layer, instances[0], Instance::end_layer()];
        renderer.prepare_surfaces(&device, &queue, &reordered_draws, size);
        assert!(
            matches!(
                renderer.plan_surface_damage(&layered_instances, size),
                SurfaceDamagePlan::Rects(_)
            ),
            "enclosing Kind::Layer membership change must emit surface damage"
        );
    }

    #[test]
    fn changed_surface_under_backdrop_blur_clamps_prefix_and_rejects_partial_halo_redraw() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        rune_render::backdrop_blur::register_backdrop_blur();
        let size = (128u32, 64u32);
        let clear = [0.0, 0.0, 0.0, 1.0];
        let mut atlas = Atlas::new();
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_retained_damage_policy(damaged::RetainedDamagePolicy::Standard);

        let dst_tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("surface-blur-halo-dst"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let target = Offscreen::from_texture(dst_tex);

        // Surface draws at `before_instance = 1` ([40, 16, 24, 24]); `BackdropBlur` at index `1`
        // ([56, 16, 32, 24], radius 12) samples the surface inside its backdrop/halo!
        let surface = NativeSurface::new();
        surface
            .push_bytes(solid_byte_frame(24, 24, [255, 0, 0, 255]), 1)
            .unwrap();
        let draws = [SurfaceDraw {
            fit: SurfaceFit::Fill,
            before_instance: 1,
            ..SurfaceDraw::new(surface.clone(), [40.0, 16.0, 24.0, 24.0])
        }];
        let blur = Instance {
            rect: [56.0, 16.0, 32.0, 24.0],
            radii: [0.0; 4],
            fill: [0.0; 4],
            border: [0.0; 4],
            params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let mut instances = [
            plain_rect([0.0, 0.0, 128.0, 64.0], [0.1, 0.1, 0.1, 1.0]),
            blur,
            plain_rect([4.0, 4.0, 8.0, 8.0], [1.0, 1.0, 1.0, 1.0]),
        ];

        // Frame 1: initial whole frame introducing the surface so subsequent frames see it stationary.
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        let _ = renderer.plan_surface_damage(&instances, size);
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc0 = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc0, &target.view, clear);
        renderer.submit(&queue, enc0);

        // Prime direct, allocate & catch up whole, then draw partial while the surface is stationary.
        for green in [0.4f32, 0.6f32, 0.8f32] {
            instances[2].fill = [0.0, green, 0.0, 1.0];
            renderer.prepare_surfaces(&device, &queue, &draws, size);
            let _ = renderer.plan_surface_damage(&instances, size);
            renderer.arm_damage_culled(
                &device,
                &queue,
                &instances,
                &[[3, 3, 10, 10]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
            let mut enc = device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, clear);
            renderer.submit(&queue, enc);
        }
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));

        // Now advance the NativeSurface underneath/adjacent to the BackdropBlur (`before_instance = 1 <= blur.at = 1`)
        // without changing any `Instance`: `check_armed_in_place` MUST clamp `first_changed` to `1` and
        // decline partial redraw (`Err("backdrop blur")`) so the BackdropBlur re-samples the new surface pixels!
        surface
            .push_bytes(solid_byte_frame(24, 24, [0, 255, 0, 255]), 2)
            .unwrap();
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        let SurfaceDamagePlan::Rects(s_rects) = renderer.plan_surface_damage(&instances, size) else {
            panic!("expected surface damage rects");
        };
        let r = s_rects[0];
        renderer.arm_damage_culled(
            &device,
            &queue,
            &instances,
            &[[r[0], r[1], r[2] - r[0], r[3] - r[1]]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        renderer.note_armed_dirty_image(&instances, renderer.first_changed_surface_before());
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        assert_eq!(
            renderer.damage_drawn(),
            Err("backdrop blur"),
            "changed surface painted before BackdropBlur and intersecting its halo must decline partial redraw"
        );
        renderer.submit(&queue, enc);
    }

    #[test]
    fn frameless_surface_draws_do_not_build_surface_renderer_until_first_frame_arrives() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        let size = (32u32, 32u32);
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let surface = NativeSurface::new();
        let draw = SurfaceDraw::new(surface.clone(), [0.0, 0.0, 16.0, 16.0]);

        let done_fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_flag = done_fired.clone();
        renderer.build_surfaces(&device, std::slice::from_ref(&draw), move || {
            done_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        assert!(
            !renderer.surfaces_pending(),
            "build_surfaces must not start compiling when every draw has latest().is_none()"
        );
        assert!(renderer.surfaces.is_none());
        assert!(renderer.surfaces_building.is_none());
        assert!(!done_fired.load(std::sync::atomic::Ordering::SeqCst));

        renderer.prepare_surfaces(&device, &queue, std::slice::from_ref(&draw), size);
        assert!(
            renderer.surfaces.is_none(),
            "prepare_surfaces must not eagerly construct SurfaceRenderer for frameless draws"
        );

        // Once frame 0 arrives, build_surfaces starts async compilation and fires its follow-up wake,
        // and prepare_surfaces installs SurfaceRenderer once ready.
        surface
            .push_bytes(solid_byte_frame(8, 8, [0, 255, 0, 255]), 1)
            .unwrap();
        let (built_tx, built_rx) = std::sync::mpsc::sync_channel(1);
        renderer.build_surfaces(&device, std::slice::from_ref(&draw), move || {
            built_tx.send(()).ok();
        });
        built_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("build_surfaces must fire follow-up wake once frame 0 triggers pipeline build");
        renderer.prepare_surfaces(&device, &queue, &[draw], size);
        assert!(
            renderer.surfaces.is_some(),
            "prepare_surfaces must construct SurfaceRenderer once a draw has a frame"
        );
        assert!(renderer.surfaces.as_ref().is_some_and(|s| !s.is_empty()));

        // Clearing draws and trimming idle surfaces leaves zero active draws cleanly.
        renderer.prepare_surfaces(&device, &queue, &[], size);
        renderer.trim_unused_surfaces();
        assert!(!renderer.surfaces.as_ref().is_some_and(|s| !s.is_empty()));
        assert!(!renderer.surfaces.as_ref().is_some_and(|s| !s.draws_nothing()));
    }

    #[test]
    fn give_back_and_trim_unused_trim_surfaces_and_retire_idle_completion() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        let size = (32u32, 32u32);
        let clear = [0.0, 0.0, 0.0, 1.0];
        let mut atlas = Atlas::new();
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let dst_tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("surface-trim-dst"),
            size: rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let target = Offscreen::from_texture(dst_tex);
        let instances = [plain_rect([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 0.0, 1.0])];

        let surface = NativeSurface::new();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        surface.set_observer(std::sync::Arc::new(move |t| {
            if t.completed_at.is_some() {
                done_tx.send(t.frame_id).ok();
            }
        }));
        let draws = [SurfaceDraw::new(surface.clone(), [0.0, 0.0, 16.0, 16.0])];

        let draw_frame = |renderer: &mut Renderer, atlas: &mut Atlas, draws: &[SurfaceDraw]| {
            renderer.prepare_surfaces(&device, &queue, draws, size);
            renderer.prepare_ui(&device, &queue, atlas, &instances, size);
            let mut enc = device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, clear);
            renderer.submit(&queue, enc);
        };
        let wait_completion_retired = |renderer: &Renderer| {
            let deadline = rune_core::time::now() + std::time::Duration::from_secs(10);
            while renderer
                .surfaces
                .as_ref()
                .is_some_and(|s| s.completion_spawned())
                && rune_core::time::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(
                !renderer.surfaces.as_ref().unwrap().completion_spawned(),
                "idle video completion worker must retire"
            );
        };

        // Build a 2-slot ByteRing + active completion worker across two frames, then one stationary frame.
        surface
            .push_bytes(solid_byte_frame(16, 16, [255, 0, 0, 255]), 1)
            .unwrap();
        draw_frame(&mut renderer, &mut atlas, &draws);
        assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(1));

        surface
            .push_bytes(solid_byte_frame(16, 16, [0, 255, 0, 255]), 2)
            .unwrap();
        draw_frame(&mut renderer, &mut atlas, &draws);
        assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(2));

        draw_frame(&mut renderer, &mut atlas, &draws);
        assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(2));
        assert!(renderer.surfaces.as_ref().unwrap().completion_spawned());
        assert!(
            renderer.surfaces.as_ref().unwrap().residency().evictable_bytes > 0,
            "2-slot ByteRing should expose an evictable standby slot before trim"
        );

        let mut resident = std::collections::HashMap::new();
        let images = ImageAtlas::default();
        renderer.trim_unused(&mut resident, &images);
        assert_eq!(
            renderer.surfaces.as_ref().unwrap().residency().evictable_bytes,
            0,
            "Renderer::trim_unused must trim idle ByteRing standby slots"
        );

        // Grow back to 2 slots, settle stationary, and verify Renderer::give_back trims surfaces too.
        surface
            .push_bytes(solid_byte_frame(16, 16, [0, 0, 255, 255]), 3)
            .unwrap();
        draw_frame(&mut renderer, &mut atlas, &draws);
        assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(3));
        draw_frame(&mut renderer, &mut atlas, &draws);
        assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(3));
        assert!(renderer.surfaces.as_ref().unwrap().residency().evictable_bytes > 0);
        renderer.give_back(false, &mut resident, &images);
        assert_eq!(
            renderer.surfaces.as_ref().unwrap().residency().evictable_bytes,
            0,
            "Renderer::give_back must trim idle ByteRing standby slots"
        );

        // Clearing draws + give_back retires completion and drops unshown surface residency to zero.
        renderer.prepare_surfaces(&device, &queue, &[], size);
        renderer.give_back(false, &mut resident, &images);
        wait_completion_retired(&renderer);
        assert_eq!(renderer.surfaces.as_ref().unwrap().residency().allocated_bytes, 0);

        // A new surface frame respawns completion cleanly, and clearing + trim_unused retires it again.
        surface
            .push_bytes(solid_byte_frame(16, 16, [255, 255, 0, 255]), 4)
            .unwrap();
        draw_frame(&mut renderer, &mut atlas, &draws);
        assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(4));
        assert!(renderer.surfaces.as_ref().unwrap().completion_spawned());

        renderer.prepare_surfaces(&device, &queue, &[], size);
        renderer.trim_unused(&mut resident, &images);
        wait_completion_retired(&renderer);
        assert_eq!(renderer.surfaces.as_ref().unwrap().residency().allocated_bytes, 0);
    }
}
