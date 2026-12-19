use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bytemuck::Zeroable;

use crate::image::ColorGamut;
use crate::pixels::{Backing, DirtyImages};
use crate::render::{
    Instance, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP, pack_u64_f32,
};
use crate::window::Presented;
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{
    Color, Cx, El, Env, Live, Pixels, PixelsWrap, Runtime, SurfaceFit, Tx, col, el, text,
};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 };
const ROW_BG: Color = Color { r: 0.16, g: 0.2, b: 0.26, a: 1.0 };
const CLEAR: [f32; 4] = [0.1, 0.12, 0.16, 1.0];

fn solid_rgba(w: u32, h: u32, c: [u8; 4]) -> Vec<u8> {
    c.repeat((w * h) as usize)
}

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

fn drain_all_uploads<S: 'static>(rt: &mut Runtime<S>) -> Vec<(usize, [u32; 4], Vec<u8>)> {
    let mut out = Vec::new();
    let core = rt.core_mut();
    for p in 0..core.images.pages.len() {
        core.images.drain_page_uploads(p, false, |x, y, w, h, bytes| {
            out.push((p, [x, y, w, h], bytes.to_vec()));
        });
    }
    out
}

#[test]
fn pixels_only_same_size_update_skips_build_and_updates_cpu_and_gpu_uploads() {
    struct St {
        stream: Pixels,
        steady: Pixels,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut list = col().key("root").size(320.0, 240.0).fill(BG);
        for i in 0..48u32 {
            list = list.child(
                el().key(format!("row-{i}"))
                    .size(200.0, 4.0)
                    .fill(ROW_BG),
            );
        }
        list.child(
            el().key("stream")
                .absolute(40.0, 50.0)
                .size(32.0, 32.0)
                .pixels(&st.stream),
        )
        .child(
            el().key("steady")
                .absolute(200.0, 140.0)
                .size(32.0, 32.0)
                .pixels(&st.steady),
        )
    }

    let mut fb = solid_rgba(16, 16, [255, 0, 0, 255]);
    let stream = Pixels::from_rgba(16, 16, fb.clone());
    let steady = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [0, 0, 255, 255]));
    let cfg = surface_config(320, 240);

    let mut rt = Runtime::new(
        St { stream: stream.clone(), steady: steady.clone() },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    assert!(!rt.frame(0.0));
    drain_all_uploads(&mut rt);
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);

    let paint0 = rt.core().paint_count();
    let total_nodes = rt.core().tree.nodes.len() as u32;
    let stream_inst = rt
        .core()
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Image) && q.rect[0] == 40.0)
        .copied()
        .expect("stream KIND_IMAGE");
    let steady_inst = rt
        .core()
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Image) && q.rect[0] == 200.0)
        .copied()
        .expect("steady KIND_IMAGE");
    let stream_slot = [
        stream_inst.uv[0] as u32,
        stream_inst.uv[1] as u32,
        stream_inst.uv[2] as u32,
        stream_inst.uv[3] as u32,
    ];
    let stream_page = stream_inst.params[0] as usize;

    // 1. CPU-backed same-size `Pixels::set`: skips full `build()`, updates slot bytes in place,
    //    records only the updated slot as dirty, and invalidates `Presented::unchanged`.
    let green = solid_rgba(16, 16, [0, 255, 0, 255]);
    stream.set(16, 16, green.clone());
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().paint_count(), paint0, "same-size Pixels::set must skip full build()");
    assert_eq!(rt.core().paint.fast.or_init().pixels_build_skips, 1);
    assert_eq!(
        (rt.core().cache_counts().paint_hits, rt.core().cache_counts().paint_misses),
        (total_nodes, 0),
    );
    assert!(rt.core().images.all_shown_current());
    assert!(
        !presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None),
        "dirty image page must make Presented::unchanged return false"
    );
    match rt.core().images.dirty_images() {
        DirtyImages::Rects(rects) => {
            assert_eq!(rects.len(), 1);
            assert_eq!(rects[0].page, stream_page);
            assert_eq!(rects[0].rect, stream_slot);
            assert_eq!(rects[0].slot, stream_slot);
        }
        other => panic!("expected DirtyImages::Rects for same-size update, got {other:?}"),
    }
    let page = &rt.core().images.pages[stream_page];
    let off = (stream_slot[1] as usize * page.width as usize + stream_slot[0] as usize) * 4;
    assert_eq!(&page.data()[off..off + 4], &[0, 255, 0, 255]);
    drain_all_uploads(&mut rt);

    // 2. GPU-backed `Pixels::update_rects`: skips full `build()` and uploads ONLY the 4x3 patch.
    rt.core_mut().images.set_backing(Backing::Gpu);
    drain_all_uploads(&mut rt);
    fb = green;
    for y in 6..9usize {
        for x in 4..8usize {
            let at = (y * 16 + x) * 4;
            fb[at..at + 4].copy_from_slice(&[240, 120, 30, 255]);
        }
    }
    stream.update_rects(16, 16, &fb, &[[4, 6, 4, 3]]);
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().paint_count(), paint0, "update_rects must skip full build()");
    assert_eq!(rt.core().paint.fast.or_init().pixels_build_skips, 2);
    match rt.core().images.dirty_images() {
        DirtyImages::Rects(rects) => {
            assert_eq!(rects.len(), 1);
            assert_eq!(rects[0].page, stream_page);
            assert_eq!(rects[0].rect, [stream_slot[0] + 4, stream_slot[1] + 6, 4, 3]);
            assert_eq!(rects[0].slot, stream_slot);
        }
        other => panic!("expected DirtyImages::Rects for update_rects, got {other:?}"),
    }
    let uploads = drain_all_uploads(&mut rt);
    assert_eq!(uploads.len(), 1, "GPU upload must contain only the single 4x3 dirty patch");
    assert_eq!(uploads[0].0, stream_page);
    assert_eq!(uploads[0].1, [stream_slot[0] + 4, stream_slot[1] + 6, 4, 3]);
    assert_eq!(uploads[0].2, [240, 120, 30, 255].repeat(12));
    assert_eq!(rt.core().images.dirty_images(), DirtyImages::None);

    // 3. Same-size `Pixels::set_shared` and consecutive streaming updates all skip full `build()`.
    for step in 0..4u8 {
        let shared: Arc<[u8]> = solid_rgba(16, 16, [step * 40, 200, 100, 255]).into();
        stream.set_shared(16, 16, shared);
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().paint_count(), paint0, "shared step {step} must skip build()");
        let uploads = drain_all_uploads(&mut rt);
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].1, stream_slot);
    }
    assert_eq!(rt.core().paint.fast.or_init().pixels_build_skips, 6);
    // Steady sibling's instance and slot never moved.
    assert_eq!(
        rt.core()
            .instances
            .iter()
            .find(|q| q.kind() == Some(crate::render::Kind::Image) && q.rect[0] == 200.0)
            .map(bytemuck::bytes_of),
        Some(bytemuck::bytes_of(&steady_inst)),
    );
}

#[test]
fn pixels_only_update_scopes_damage_strictly_to_image_rect_subrects_and_wrap() {
    struct St {
        stream: Pixels,
        steady: Pixels,
        wrapped: Pixels,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        el().key("root")
            .size(400.0, 300.0)
            .fill(BG)
            .child(
                el().key("stream")
                    .absolute(40.0, 50.0)
                    .size(32.0, 32.0)
                    .pixels(&st.stream),
            )
            .child(
                el().key("steady")
                    .absolute(200.0, 150.0)
                    .size(32.0, 32.0)
                    .pixels(&st.steady),
            )
            .child(
                el().key("wrapped")
                    .absolute(300.0, 40.0)
                    .size(64.0, 64.0)
                    .pixels_wrap(&st.wrapped, [0.0, 0.0, 16.0, 16.0], PixelsWrap::Repeat),
            )
    }

    let size = (400u32, 300u32);
    let mut fb = solid_rgba(16, 16, [255, 0, 0, 255]);
    let stream = Pixels::from_rgba(16, 16, fb.clone());
    let steady = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [0, 0, 255, 255]));
    let mut wrap_fb = solid_rgba(16, 16, [40, 40, 40, 255]);
    let wrapped = Pixels::from_rgba(16, 16, wrap_fb.clone());

    let mut rt = Runtime::new(
        St { stream: stream.clone(), steady: steady.clone(), wrapped: wrapped.clone() },
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    drain_all_uploads(&mut rt);

    let prev = rt.core().instances.clone();
    let stream_idx = prev
        .iter()
        .position(|q| q.kind() == Some(crate::render::Kind::Image) && q.rect[0] == 40.0)
        .expect("stream instance index");
    let mut damage = Damage::default();
    let atlas = GlyphAtlas::of(&rt.core().text.atlas);
    assert!(matches!(
        damage.plan_with_images_and_whole(None, &prev, size, CLEAR, 1, atlas, rt.core().fade_stops(), true, false, &[]).plan,
        Plan::All("no previous frame"),
    ));

    // 1. Full same-size update on `stream`: damages ONLY `(39..73, 49..83)`, never the whole window
    //    or `steady` at `(200, 150)`.
    let paint0 = rt.core().paint_count();
    fb = solid_rgba(16, 16, [0, 255, 0, 255]);
    stream.set(16, 16, fb.clone());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), paint0);
    let dirty = rt.core().images.dirty_images();
    assert!(!dirty.is_whole() && !dirty.is_none());
    let planned = damage.plan_with_images_and_whole(
        Some(&prev),
        &rt.core().instances,
        size,
        CLEAR,
        1,
        GlyphAtlas::of(&rt.core().text.atlas),
        rt.core().fade_stops(),
        true,
        false,
        dirty.as_rects(),
    );
    assert_eq!(planned.first_dirty_image, Some(stream_idx));
    match planned.plan {
        Plan::Part { draw, present } => {
            assert_eq!(draw, vec![[39, 49, 34, 34]]);
            assert_eq!(present, vec![[39, 49, 73, 83]]);
        }
        other => panic!("expected scoped partial damage for same-size Pixels::set, got {other:?}"),
    }
    drain_all_uploads(&mut rt);

    // 2. Partial `update_rects` (2x2 patch at texels (6..8, 8..10) on 16x16 drawn at 32x32):
    //    maps strictly to a sub-rect inside `(40..72, 50..82)` with bilinear + AA padding.
    for y in 8..10usize {
        for x in 6..8usize {
            let at = (y * 16 + x) * 4;
            fb[at..at + 4].copy_from_slice(&[255, 255, 0, 255]);
        }
    }
    stream.update_rects(16, 16, &fb, &[[6, 8, 2, 2]]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), paint0);
    let dirty_sub = rt.core().images.dirty_images();
    let planned_sub = damage.plan_with_images_and_whole(
        Some(&prev),
        &rt.core().instances,
        size,
        CLEAR,
        1,
        GlyphAtlas::of(&rt.core().text.atlas),
        rt.core().fade_stops(),
        true,
        false,
        dirty_sub.as_rects(),
    );
    match planned_sub.plan {
        Plan::Part { draw, .. } => {
            assert_eq!(draw.len(), 1);
            let [x, y, w, h] = draw[0];
            assert!(x >= 40 && y >= 50 && x + w <= 72 && y + h <= 82, "sub-rect {draw:?} must stay inside image quad");
            assert!(w < 32 && h < 32, "sub-rect {draw:?} must be strictly smaller than the full 32x32 image");
            // 2x scaled patch [6..8, 8..10] -> screen [52..56, 66..70] must be fully covered.
            assert!(x <= 52 && x + w >= 56 && y <= 66 && y + h >= 70, "sub-rect {draw:?} must cover updated pixels");
        }
        other => panic!("expected sub-rect partial damage for update_rects, got {other:?}"),
    }
    drain_all_uploads(&mut rt);

    // 3. Partial `update_rects` on a wrapped (`PixelsWrap::Repeat`) image damages the full tiled quad.
    wrap_fb[0..4].copy_from_slice(&[200, 100, 50, 255]);
    wrapped.update_rects(16, 16, &wrap_fb, &[[0, 0, 1, 1]]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), paint0);
    let dirty_wrap = rt.core().images.dirty_images();
    let planned_wrap = damage.plan_with_images_and_whole(
        Some(&prev),
        &rt.core().instances,
        size,
        CLEAR,
        1,
        GlyphAtlas::of(&rt.core().text.atlas),
        rt.core().fade_stops(),
        true,
        false,
        dirty_wrap.as_rects(),
    );
    match planned_wrap.plan {
        Plan::Part { draw, .. } => {
            assert_eq!(draw, vec![[299, 39, 66, 66]], "wrapped image sub-rect must damage full tiled quad");
        }
        other => panic!("expected full-quad damage for wrapped image, got {other:?}"),
    }
}

#[test]
fn pixels_dimension_gamut_clear_or_other_state_dirty_falls_back_to_full_build() {
    struct St {
        px: Pixels,
        aspect_px: Pixels,
        op: Live<f32>,
        rev: Rc<Cell<u64>>,
        tick: u32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        col()
            .key("root")
            .size(240.0, 160.0)
            .fill(BG)
            .child(el().key("fixed").size(32.0, 32.0).pixels(&st.px))
            .child(el().key("aspect").w(40.0).pixels_fit(&st.aspect_px, SurfaceFit::Fit))
            .child(el().key("live-op").size(16.0, 16.0).fill(ROW_BG).live_opacity(&st.op))
            .child(
                el().key("shape")
                    .size(40.0, 12.0)
                    .shape_with_rev(Rc::clone(&rev), move |_, _, sh| {
                        sh.rect([0.0, 0.0, 4.0 + rev.get() as f32 * 4.0, 8.0], Color::WHITE)
                    }),
            )
            .child(text(format!("tick {}", st.tick)).key("lbl"))
    }

    let px = Pixels::from_rgba(16, 16, solid_rgba(16, 16, [255, 0, 0, 255]));
    let aspect_px = Pixels::from_rgba(8, 8, solid_rgba(8, 8, [0, 255, 0, 255]));
    let op = Live::new(1.0f32);
    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        St { px: px.clone(), aspect_px: aspect_px.clone(), op: op.clone(), rev: Rc::clone(&rev), tick: 0 },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    drain_all_uploads(&mut rt);

    // Baseline same-size update skips build.
    let p0 = rt.core().paint_count();
    px.set(16, 16, solid_rgba(16, 16, [0, 200, 100, 255]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p0, "baseline same-size update skips build");
    drain_all_uploads(&mut rt);

    // 1. Dimension change (same aspect 1:1, 16x16 -> 32x32) forces full build.
    px.set(32, 32, solid_rgba(32, 32, [0, 0, 255, 255]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p0 + 1, "dimension change must trigger full build");
    drain_all_uploads(&mut rt);

    // 2. Dimension + aspect change on pixel_aspect image triggers relayout + full build.
    let p1 = rt.core().paint_count();
    aspect_px.set(16, 8, solid_rgba(16, 8, [255, 255, 0, 255]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p1 + 1, "aspect ratio change must trigger full build");
    drain_all_uploads(&mut rt);

    // 3. Gamut change (Srgb -> DisplayP3) at same dimensions forces full build.
    let p2 = rt.core().paint_count();
    px.set_gamut(32, 32, solid_rgba(32, 32, [255, 0, 0, 255]), ColorGamut::DisplayP3);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p2 + 1, "gamut change must trigger full build");
    drain_all_uploads(&mut rt);

    // 4. Clear to empty (0x0) and refill both force full build.
    let p3 = rt.core().paint_count();
    px.set(0, 0, Vec::new());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p3 + 1, "clearing Pixels to empty must trigger full build");
    px.set(16, 16, solid_rgba(16, 16, [10, 20, 30, 255]));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p3 + 2, "refilling empty Pixels must trigger full build");
    drain_all_uploads(&mut rt);

    // 5. Concurrent `Live<f32>` change alongside same-size `Pixels::set` forces full build.
    let p4 = rt.core().paint_count();
    px.set(16, 16, solid_rgba(16, 16, [40, 50, 60, 255]));
    op.set(0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p4 + 1, "concurrent Live<f32> change must trigger full build");
    drain_all_uploads(&mut rt);

    // 6. Concurrent passive `shape_with_rev` bump in Live mode forces full build.
    let p5 = rt.core().paint_count();
    px.set(16, 16, solid_rgba(16, 16, [70, 80, 90, 255]));
    rev.set(1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p5 + 1, "concurrent passive shape bump in Live mode must trigger full build");
    drain_all_uploads(&mut rt);

    // 7. Concurrent view commit alongside same-size `Pixels::set` forces full build.
    let p6 = rt.core().paint_count();
    px.set(16, 16, solid_rgba(16, 16, [100, 110, 120, 255]));
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), p6 + 1, "concurrent commit must trigger full build");

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn damage_falls_back_whole_when_dirty_image_is_in_cached_turned_or_blurred_layer() {
    let size = (200u32, 160u32);
    let dirty = [crate::pixels::DirtyAtlasRect {
        page: 0,
        rect: [0, 0, 16, 16],
        slot: [0, 0, 16, 16],
    }];
    let bg = Instance {
        rect: [0.0, 0.0, 200.0, 160.0],
        fill: CLEAR,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let img = Instance {
        rect: [20.0, 20.0, 32.0, 32.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };

    let plan_for = |instances: &[Instance]| -> Plan {
        let mut dmg = Damage::default();
        let atlas = GlyphAtlas::default();
        assert!(matches!(dmg.plan_with_images_and_whole(None, instances, size, CLEAR, 1, atlas, [0.0; 2], true, false, &[]).plan, Plan::All(_)));
        dmg.plan_with_images_and_whole(Some(instances), instances, size, CLEAR, 1, atlas, [0.0; 2], true, false, &dirty).plan
    };

    // 1. Inside cached `Kind::Layer` (`params[3] == 1.0`) -> whole frame (`Plan::All("image")`).
    let mut cached_open = Instance::begin_layer([10.0, 10.0, 60.0, 60.0], NO_CLIP, LayerSpec::default());
    cached_open.params[3] = 1.0;
    cached_open.radii = pack_u64_f32(1);
    cached_open.uv = pack_u64_f32(42);
    assert_eq!(plan_for(&[bg, cached_open, img, Instance::end_layer()]), Plan::All("image"));

    // 2. Inside blurred `Kind::Layer` (`blur > 0.0`) -> whole frame (`Plan::All("image")`).
    let blurred_open = Instance::begin_layer(
        [10.0, 10.0, 60.0, 60.0],
        NO_CLIP,
        LayerSpec { blur: 6.0, ..Default::default() },
    );
    assert_eq!(plan_for(&[bg, blurred_open, img, Instance::end_layer()]), Plan::All("image"));

    // 3. Inside rotated `Kind::Layer` (`border[1] != 0.0`) -> whole frame (`Plan::All("image")`).
    let mut turned_open = Instance::begin_layer([10.0, 10.0, 60.0, 60.0], NO_CLIP, LayerSpec::default());
    turned_open.border = [0.7, 0.7, 36.0, 36.0];
    assert_eq!(plan_for(&[bg, turned_open, img, Instance::end_layer()]), Plan::All("image"));

    // 4. Inside plain in-place opacity `Kind::Layer` with tighter clip -> scoped partial damage!
    let plain_open = Instance::begin_layer(
        [10.0, 10.0, 60.0, 60.0],
        [24.0, 24.0, 48.0, 48.0],
        LayerSpec { opacity: 0.75, ..Default::default() },
    );
    match plan_for(&[bg, plain_open, img, Instance::end_layer()]) {
        Plan::Part { draw, .. } => {
            assert_eq!(draw, vec![[23, 23, 26, 26]], "plain opacity layer clip must tightly scope image damage");
        }
        other => panic!("expected scoped partial damage for plain opacity layer, got {other:?}"),
    }
}