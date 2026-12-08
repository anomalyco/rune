//! Deterministic unit tests for `CpuPainter`'s bounded `El::cache()` offscreen layer raster cache.

use std::collections::HashMap;

use bytemuck::Zeroable;

use super::{CpuPainter, Scene, Target, paint};
use crate::pixels::ImageAtlas;
use crate::render::{Blend, Instance, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP, pack_u64_f32};
use crate::text::TextSystem;
use crate::{Color, Cx, El, Env, Live, Runtime, Tx, col, el};

fn rect_inst(bounds: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        fill,
        clip,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn cache_scope(
    node: u64,
    sig: u64,
    bounds: [f32; 4],
    clip: [f32; 4],
    spec: LayerSpec,
    children: &[Instance],
) -> Vec<Instance> {
    let mut open = Instance::begin_layer(bounds, clip, spec);
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(node);
    open.uv = pack_u64_f32(sig);
    let mut out = Vec::with_capacity(children.len() + 2);
    out.push(open);
    out.extend_from_slice(children);
    out.push(Instance::end_layer());
    out
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn reference_paint(scene: &Scene<'_>) -> Vec<u8> {
    let (w, h) = scene.size;
    let mut out = vec![0u8; w as usize * h as usize * 4];
    let _report = paint(scene, &mut Target::new(&mut out, w, h), 1).expect("reference paint");
    out
}

#[test]
fn cache_hit_on_live_offset_matches_uncached_exactly_with_zero_rerasterization() {
    type State = (Live<[f32; 2]>, bool);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut card = col()
            .size(48.0, 32.0)
            .padding(4.0)
            .gap(2.0)
            .fill(if s.1 {
                Color { r: 0.12, g: 0.28, b: 0.65, a: 1.0 }
            } else {
                Color { r: 0.12, g: 0.28, b: 0.65, a: 0.6 }
            })
            .child(el().size(30.0, 10.0).fill(Color { r: 0.9, g: 0.2, b: 0.15, a: 1.0 }))
            .child(el().size(20.0, 10.0).fill(Color { r: 0.1, g: 0.85, b: 0.35, a: 0.5 }));
        card = card.cache();
        el().size(128.0, 96.0)
            .fill(Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 })
            .padding(8.0)
            .child(el().size(64.0, 48.0).live_offset(&s.0).child(card))
    }

    for opaque in [true, false] {
        // Test both synced resident_caches (elided instances) and standalone unsynced calls.
        for sync_resident in [true, false] {
            let pan = Live::new([0.0, 0.0]);
            let mut rt = Runtime::new(
                (pan.clone(), opaque),
                view,
                (128.0, 96.0),
                Env::new(true, 1.0),
            );
            let mut rt_ref = Runtime::new(
                (pan.clone(), opaque),
                view,
                (128.0, 96.0),
                Env::new(true, 1.0),
            );
            let mut painter = CpuPainter::new(2);
            let mut buf = vec![0u8; 128 * 96 * 4];

            rt.frame(0.0);
            rt_ref.frame(0.0);
            {
                let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 96), rt.clear_color());
                let _p = painter.paint(&scene, &mut Target::new(&mut buf, 128, 96)).expect("frame 1");
            }
            if sync_resident {
                painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
            }
            let s1 = painter.layer_cache_stats();
            assert_eq!(s1.entries, 1, "opaque={opaque} sync={sync_resident}");
            assert_eq!(s1.misses, 1);
            assert_eq!(s1.hits, 0);
            assert!(s1.rasterized_primitives >= 3);
            let initial_prims = s1.rasterized_primitives;

            let ref1 = reference_paint(&Scene::new(
                &rt_ref.instances,
                &rt_ref.text.atlas,
                &rt_ref.images,
                (128, 96),
                rt_ref.clear_color(),
            ));
            let diff1 = max_channel_diff(&buf, &ref1);
            assert!(
                diff1 <= u8::from(!opaque),
                "frame 1 opaque={opaque} sync={sync_resident} max_diff={diff1}"
            );

            for (step, delta) in [[7.0, 3.0], [24.0, 18.0], [40.0, 29.0], [0.0, 0.0]].into_iter().enumerate() {
                pan.set(delta);
                rt.frame(1.0 / 60.0);
                rt_ref.frame(1.0 / 60.0);
                if sync_resident {
                    // Window bg rect + [KIND_LAYER, KIND_LAYER_END] => inner card primitives elided!
                    assert_eq!(
                        rt.instances.len(),
                        3,
                        "step={step} opaque={opaque}: cached card must elide inner primitives"
                    );
                }
                // Simulate Wayland double-buffered swap (`forget()`) on step 1: cache must stay warm!
                if step == 1 {
                    painter.forget();
                    buf.fill(0x33);
                }
                {
                    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 96), rt.clear_color());
                    let _p = painter.paint(&scene, &mut Target::new(&mut buf, 128, 96)).expect("pan paint");
                }
                if sync_resident {
                    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
                }
                let st = painter.layer_cache_stats();
                assert_eq!(st.misses, 1, "step={step}: must not re-rasterize on live_offset pan");
                assert_eq!(st.hits, step as u64 + 1, "step={step}: expected cache hit");
                assert_eq!(
                    st.rasterized_primitives, initial_prims,
                    "step={step}: zero inner primitives re-rasterized on pan"
                );
                let want = reference_paint(&Scene::new(
                    &rt_ref.instances,
                    &rt_ref.text.atlas,
                    &rt_ref.images,
                    (128, 96),
                    rt_ref.clear_color(),
                ));
                let diff = max_channel_diff(&buf, &want);
                if opaque {
                    assert_eq!(diff, 0, "step={step} delta={delta:?} opaque must match byte-for-byte");
                } else {
                    assert!(diff <= 1, "step={step} delta={delta:?} translucent diff={diff}");
                }
            }
        }
    }
}

#[test]
fn cache_hit_on_live_scale_composites_clipped_alpha_and_settles_crisp() {
    fn view(zoom: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        el().size(160.0, 120.0)
            .fill(Color { r: 0.05, g: 0.05, b: 0.1, a: 1.0 })
            .padding(16.0)
            .child(
                // Clipped viewport pane `[16, 16, 116, 96]`.
                el().size(100.0, 80.0)
                    .clip_soft(0.0)
                    .fill(Color { r: 0.1, g: 0.15, b: 0.2, a: 1.0 })
                    .child(
                        el().size(64.0, 48.0)
                            .origin(0.0, 0.0)
                            .live_scale(zoom)
                            .child(
                                el().size(48.0, 32.0)
                                    .cache()
                                    .opacity(0.75)
                                    .fill(Color { r: 0.9, g: 0.25, b: 0.2, a: 0.8 })
                                    .child(el().size(20.0, 16.0).fill(Color::WHITE)),
                            ),
                    ),
            )
    }

    let zoom = Live::new(1.0);
    let mut rt = Runtime::new(zoom.clone(), view, (160.0, 120.0), Env::new(true, 1.0));
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; 160 * 120 * 4];

    // Frame 1: initial raster at 1.0x.
    rt.frame(0.0);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (160, 120), rt.clear_color());
        let _p = painter.paint(&scene, &mut Target::new(&mut buf, 160, 120)).expect("frame 1");
    }
    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    let s1 = painter.layer_cache_stats();
    assert_eq!((s1.entries, s1.misses, s1.hits), (1, 1, 0));
    let bytes_1x = s1.bytes;
    let prims_1x = s1.rasterized_primitives;
    // Pixel outside the clipped pane `[16..116, 16..96]` keeps outer dark background.
    let outside_px = [buf[(4 * 160 + 4) * 4], buf[(4 * 160 + 4) * 4 + 1], buf[(4 * 160 + 4) * 4 + 2], buf[(4 * 160 + 4) * 4 + 3]];

    // Frames 2 & 3: active live_scale zoom gesture (dt < STATIC_SCALE_SETTLE = 0.1s).
    for (idx, k) in [1.5f32, 2.2].into_iter().enumerate() {
        zoom.set(k);
        rt.frame(0.016);
        {
            let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (160, 120), rt.clear_color());
            let _p = painter.paint(&scene, &mut Target::new(&mut buf, 160, 120)).expect("zoom frame");
        }
        painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
        let st = painter.layer_cache_stats();
        assert_eq!(st.misses, 1, "zoom {k}x must reuse cached raster during gesture");
        assert_eq!(st.hits, idx as u64 + 1);
        assert_eq!(st.rasterized_primitives, prims_1x);
        assert_eq!(st.bytes, bytes_1x, "still holds 1x raster while settling");

        // Clipped pixel to the right of pane (`x = 122, y = 30`) must remain untouched background.
        let right = (30 * 160 + 122) * 4;
        assert_eq!(&buf[right..right + 4], &outside_px, "zoom {k}x must respect outer clip");
        // Inside scaled translucent red region (`x = 16 + 35*k` clamped inside pane): blended with bg.
        let probe = (24 * 160 + 24) * 4;
        assert!(buf[probe + 2] > outside_px[2] + 40, "scaled cached layer drew blended pixel");
        assert_eq!(buf[probe + 3], 255, "opaque window background keeps alpha 255");
    }

    // Frame 4: scale settles (dt >= 0.1s) -> crisp re-rasterization at 2.2x, replacing old 1x entry!
    rt.frame(0.15);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (160, 120), rt.clear_color());
        let _p = painter.paint(&scene, &mut Target::new(&mut buf, 160, 120)).expect("settled frame");
    }
    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    let s4 = painter.layer_cache_stats();
    assert_eq!(s4.entries, 1, "old 1x raster for same node_id must be evicted on settle");
    assert_eq!(s4.misses, 2, "settled zoom re-rasterizes crisp");
    assert!(s4.bytes > bytes_1x, "settled 2.2x raster replaces smaller 1x raster");

    // Frame 5: steady at 2.2x hits the new crisp cache.
    rt.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (160, 120), rt.clear_color());
        let _p = painter.paint(&scene, &mut Target::new(&mut buf, 160, 120)).expect("steady 2.2x");
    }
    let s5 = painter.layer_cache_stats();
    assert_eq!(s5.misses, 2);
}

#[test]
fn non_elided_extreme_scale_ratio_rerasterizes_crisp() {
    let text = TextSystem::default();
    let images = ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 256 * 256 * 4];
    let clear = [0.0, 0.0, 0.0, 1.0];

    let f1 = cache_scope(
        9,
        77,
        [0.0, 0.0, 20.0, 20.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([0.0, 0.0, 20.0, 20.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP)],
    );
    painter.paint(&Scene::new(&f1, &text.atlas, &images, (256, 256), clear), &mut Target::new(&mut buf, 256, 256)).unwrap();
    assert_eq!(painter.layer_cache_stats().misses, 1);

    // 2.0x non-elided (within [0.25, 4.0]): hits cache and composites bilinearly.
    let f2 = cache_scope(
        9,
        77,
        [0.0, 0.0, 40.0, 40.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([0.0, 0.0, 40.0, 40.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP)],
    );
    painter.paint(&Scene::new(&f2, &text.atlas, &images, (256, 256), clear), &mut Target::new(&mut buf, 256, 256)).unwrap();
    assert_eq!((painter.layer_cache_stats().hits, painter.layer_cache_stats().misses), (1, 1));

    // 5.0x non-elided (exceeds SCALE_RATIO_MAX = 4.0): evicts stale and re-rasterizes at 100x100.
    let f3 = cache_scope(
        9,
        77,
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([0.0, 0.0, 100.0, 100.0], [0.0, 1.0, 0.0, 1.0], NO_CLIP)],
    );
    painter.paint(&Scene::new(&f3, &text.atlas, &images, (256, 256), clear), &mut Target::new(&mut buf, 256, 256)).unwrap();
    assert_eq!(painter.layer_cache_stats().misses, 2);
    assert_eq!(painter.layer_cache_stats().bytes, 100 * 100 * 4);
    assert_eq!(&buf[(50 * 256 + 50) * 4..][..4], &[0, 255, 0, 255]);
}

#[test]
fn cache_invalidates_on_inner_change_and_handles_sibling_recolour() {
    struct S {
        inner: Color,
        badge: Live<Color>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(96.0, 64.0)
            .fill(Color::BLACK)
            .child(
                el().size(48.0, 48.0)
                    .absolute(4.0, 8.0)
                    .cache()
                    .fill(s.inner)
                    .child(el().size(16.0, 16.0).fill(Color::WHITE)),
            )
            .child(
                // Overlaps the same tile (64x32) as the cached layer so `recoloured()` repaints it!
                el().size(12.0, 12.0)
                    .absolute(44.0, 12.0)
                    .live_fill(&s.badge),
            )
    }

    let badge = Live::new(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 });
    let mut rt = Runtime::new(
        S { inner: Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }, badge: badge.clone() },
        view,
        (96.0, 64.0),
        Env::new(true, 1.0),
    );
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 96 * 64 * 4];

    rt.frame(0.0);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (96, 64), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 96, 64)).unwrap();
    }
    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    assert_eq!(&buf[(30 * 96 + 20) * 4..][..4], &[0, 0, 255, 255]); // red in BGRA

    // Recolour overlapping sibling -> triggers `CpuPainter::recoloured()` fast path!
    // Must composite the resident cached layer cleanly without losing its pixels.
    badge.set(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 });
    rt.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (96, 64), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 96, 64)).unwrap();
    }
    assert_eq!(&buf[(30 * 96 + 20) * 4..][..4], &[0, 0, 255, 255], "cached layer preserved across sibling recolour");
    assert_eq!(&buf[(16 * 96 + 48) * 4..][..4], &[0, 255, 0, 255], "sibling badge recoloured to green");
    assert_eq!(painter.layer_cache_stats().misses, 1);

    // Mutate inner cached primitive via commit (settle default fill transition) -> signature
    // changes -> invalidates & replaces entry!
    rt.update(|s, _| s.inner = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 });
    rt.settle_all();
    rt.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (96, 64), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 96, 64)).unwrap();
        let want = reference_paint(&scene);
        assert_eq!(buf, want, "invalidated cached layer must match fresh uncached paint");
    }
    assert_eq!(&buf[(30 * 96 + 20) * 4..][..4], &[255, 0, 0, 255], "updated to blue in BGRA");
    let st = painter.layer_cache_stats();
    assert_eq!(st.entries, 1, "stale signature for same node evicted");
    assert_eq!(st.misses, 2, "inner primitive change must re-rasterize");
}

#[test]
fn partially_offscreen_and_clipped_layer_panning_reveals_exact_pixels_never_blank() {
    fn view(pan: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>) -> El {
        // 160x120 four-quadrant canvas starting partially off-screen at (-80, -40) inside 128x96 window.
        let canvas = el()
            .size(160.0, 120.0)
            .cache()
            .child(el().absolute(0.0, 0.0).size(80.0, 60.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }))
            .child(el().absolute(80.0, 0.0).size(80.0, 60.0).fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }))
            .child(el().absolute(0.0, 60.0).size(80.0, 60.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }))
            .child(el().absolute(80.0, 60.0).size(80.0, 60.0).fill(Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 }));
        el().size(128.0, 96.0)
            .fill(Color::BLACK)
            .child(el().size(160.0, 120.0).live_offset(pan).child(canvas))
    }

    let pan = Live::new([-80.0, -40.0]);
    let mut rt = Runtime::new(pan.clone(), view, (128.0, 96.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new(pan.clone(), view, (128.0, 96.0), Env::new(true, 1.0));
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; 128 * 96 * 4];

    // Frame 1: top-left red quadrant is completely off-screen.
    rt.frame(0.0);
    rt_ref.frame(0.0);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 96), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 128, 96)).unwrap();
    }
    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    assert!(
        painter.layer_cache_stats().bytes >= 160 * 120 * 4,
        "cached full unclipped 160x120 (+AA pad) bounds, got {}",
        painter.layer_cache_stats().bytes,
    );
    let prims = painter.layer_cache_stats().rasterized_primitives;
    // Green quadrant is visible at (10, 10).
    assert_eq!(&buf[(10 * 128 + 10) * 4..][..4], &[0, 255, 0, 255]);

    // Frame 2: pan to (0, 0), exposing the previously off-screen red and blue quadrants!
    pan.set([0.0, 0.0]);
    rt.frame(0.016);
    rt_ref.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 96), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 128, 96)).unwrap();
    }
    let want = reference_paint(&Scene::new(
        &rt_ref.instances,
        &rt_ref.text.atlas,
        &rt_ref.images,
        (128, 96),
        rt_ref.clear_color(),
    ));
    assert_eq!(buf, want, "newly exposed quadrants must match uncached paint byte-for-byte");
    assert_eq!(&buf[(10 * 128 + 10) * 4..][..4], &[0, 0, 255, 255], "red quadrant revealed cleanly");
    assert_eq!(&buf[(70 * 128 + 10) * 4..][..4], &[255, 0, 0, 255], "blue quadrant revealed cleanly");
    assert_eq!(painter.layer_cache_stats().hits, 1);
    assert_eq!(painter.layer_cache_stats().misses, 1);
    assert_eq!(painter.layer_cache_stats().rasterized_primitives, prims);

    // Frame 3: pan completely off-screen, then back on-screen -> stays cached and hits!
    pan.set([-500.0, -500.0]);
    rt.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 96), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 128, 96)).unwrap();
    }
    assert_eq!(&buf[(10 * 128 + 10) * 4..][..4], &[0, 0, 0, 255]);
    pan.set([0.0, 0.0]);
    rt.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 96), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 128, 96)).unwrap();
    }
    assert_eq!(buf, want);
    assert_eq!(painter.layer_cache_stats().misses, 1);
}

#[test]
fn lru_budget_cap_eviction_and_rest_trim_cleanup() {
    let text = TextSystem::default();
    let images = ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    // Each 32x32 BGRA8 layer is 4096 bytes. Cap at 8192 bytes (holds exactly 2 layers).
    painter.set_cache_budget(8192);
    let mut buf = vec![0u8; 128 * 64 * 4];
    let mut resident = HashMap::new();
    let clear = [0.0, 0.0, 0.0, 1.0];

    let card = |node: u64, x: f32, color: [f32; 4]| {
        cache_scope(
            node,
            1,
            [x, 0.0, 32.0, 32.0],
            NO_CLIP,
            LayerSpec::default(),
            &[rect_inst([x, 0.0, 32.0, 32.0], color, NO_CLIP)],
        )
    };

    // 1. Oversized layer (64x64 = 16384 > 8192) falls back to per-tile rendering cleanly.
    let big = cache_scope(
        99,
        1,
        [0.0, 0.0, 64.0, 64.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([0.0, 0.0, 64.0, 64.0], [1.0, 0.0, 1.0, 1.0], NO_CLIP)],
    );
    painter.paint(&Scene::new(&big, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    assert_eq!(painter.layer_cache_stats().entries, 0);
    assert_eq!(painter.layer_cache_stats().bytes, 0);
    assert_eq!(&buf[(10 * 128 + 10) * 4..][..4], &[255, 0, 255, 255]);

    // 2. Insert A, then B, then re-touch A (so B is LRU), then insert C -> B evicted, A & C kept.
    let a = card(1, 0.0, [1.0, 0.0, 0.0, 1.0]);
    let b = card(2, 32.0, [0.0, 1.0, 0.0, 1.0]);
    let c = card(3, 64.0, [0.0, 0.0, 1.0, 1.0]);
    for f in [&a, &b, &a, &c] {
        painter.paint(&Scene::new(f, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
        assert!(painter.layer_cache_stats().bytes <= 8192);
    }
    painter.sync_resident_caches(&mut resident);
    assert_eq!(resident.len(), 2);
    assert!(resident.contains_key(&1), "recently touched A kept");
    assert!(!resident.contains_key(&2), "least-recently-used B evicted");
    assert!(resident.contains_key(&3), "newly inserted C kept");

    // 3. Same-frame 3 visible layers exceeding budget: active hits stay, 3rd falls back cleanly.
    let mut all_three = Vec::new();
    all_three.extend_from_slice(&a);
    all_three.extend_from_slice(&b);
    all_three.extend_from_slice(&c);
    painter.paint(&Scene::new(&all_three, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    assert_eq!(painter.layer_cache_stats().bytes, 8192, "budget strictly respected");
    assert_eq!(&buf[(10 * 128 + 10) * 4..][..4], &[0, 0, 255, 255]);
    assert_eq!(&buf[(10 * 128 + 42) * 4..][..4], &[0, 255, 0, 255]);
    assert_eq!(&buf[(10 * 128 + 74) * 4..][..4], &[255, 0, 0, 255]);

    // 4. `trim_unused()` keeps unshown entry during 3-frame grace, drops on 4th untouched frame.
    painter.paint(&Scene::new(&a, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    painter.sync_resident_caches(&mut resident);
    assert_eq!(resident.len(), 2);
    for _ in 0..2 {
        painter.paint(&Scene::new(&a, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
        painter.trim_unused(&mut resident);
    }
    // Wait: identical frames hit `recoloured()` memcmp fast-path; nudge A's x to advance frame_stamp.
    for dx in [1.0, 2.0, 3.0] {
        let shifted = card(1, dx, [1.0, 0.0, 0.0, 1.0]);
        painter.paint(&Scene::new(&shifted, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    }
    painter.trim_unused(&mut resident);
    assert_eq!(painter.layer_cache_stats().entries, 1, "unshown C evicted after grace window");
    assert!(resident.contains_key(&1));
    assert!(!resident.contains_key(&3));

    // 5. `give_back(false)` drops unshown immediately while keeping active entry; `give_back(true)` frees all.
    painter.paint(&Scene::new(&c, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    painter.sync_resident_caches(&mut resident);
    assert_eq!(painter.layer_cache_stats().entries, 2);
    let dropped_active = painter.give_back(false, &mut resident);
    assert!(!dropped_active);
    assert_eq!(painter.layer_cache_stats().entries, 1, "idle rest drops unshown A, keeps active C");
    assert!(resident.contains_key(&3));

    let dropped_all = painter.give_back(true, &mut resident);
    assert!(dropped_all, "hidden rest reports active entry dropped");
    assert_eq!(painter.layer_cache_stats().entries, 0);
    assert_eq!(painter.layer_cache_stats().bytes, 0);
    assert!(resident.is_empty());
}

#[test]
fn cached_layer_handles_nested_parent_rounded_clip_plus_lighter_and_image_invalidation() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let text = TextSystem::default();
    let mut images = ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 96 * 64 * 4];
    let clear = [0.1, 0.1, 0.1, 1.0];

    // 1. PlusLighter cached layer stays uncached (exact f16 fallback) and never enters resident_caches.
    let additive = cache_scope(
        10,
        1,
        [8.0, 8.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec { opacity: 0.8, blend: Blend::PlusLighter, ..Default::default() },
        &[
            rect_inst([8.0, 8.0, 32.0, 32.0], [0.7, 0.2, 0.0, 0.7], NO_CLIP),
            rect_inst([8.0, 8.0, 32.0, 32.0], [0.7, 0.2, 0.0, 0.7], NO_CLIP),
        ],
    );
    let s_add = Scene::new(&additive, &text.atlas, &images, (96, 64), clear);
    painter.paint(&s_add, &mut Target::new(&mut buf, 96, 64)).unwrap();
    assert_eq!(painter.layer_cache_stats().entries, 0, "PlusLighter must stay uncached");
    assert_eq!(buf, reference_paint(&s_add));

    // 2. Cached layer with rounded clip nested inside an outer translucent layer (`depth > 0`).
    let mut inner_open = Instance::begin_layer([12.0, 12.0, 40.0, 32.0], [12.0, 12.0, 52.0, 44.0], LayerSpec { opacity: 0.9, ..Default::default() });
    inner_open.round_clip_corners([8.0; 4]);
    inner_open.params[3] = 1.0;
    inner_open.radii = pack_u64_f32(20);
    inner_open.uv = pack_u64_f32(5);
    let nested = vec![
        Instance::begin_layer([0.0, 0.0, 96.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        inner_open,
        rect_inst([12.0, 12.0, 40.0, 32.0], [0.2, 0.8, 0.4, 1.0], NO_CLIP),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let s_nested = Scene::new(&nested, &text.atlas, &images, (96, 64), clear);
    painter.paint(&s_nested, &mut Target::new(&mut buf, 96, 64)).unwrap();
    assert!(max_channel_diff(&buf, &reference_paint(&s_nested)) <= 1);
    assert_eq!(painter.layer_cache_stats().entries, 1);

    // 3. Cached layer containing a `Kind::Image` invalidates when texels are rewritten in place.
    let img_px = crate::Pixels::from_rgba(4, 4, [255u8, 0, 0, 255].repeat(16));
    let slot = images.place(&img_px, [16.0, 16.0]).expect("place image");
    let img_inst = Instance {
        rect: [4.0, 4.0, 16.0, 16.0],
        fill: [1.0; 4],
        uv: slot.rect.map(|v| v as f32),
        clip: NO_CLIP,
        params: [slot.page as f32, KIND_IMAGE, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let img_frame = cache_scope(30, 1, [4.0, 4.0, 16.0, 16.0], NO_CLIP, LayerSpec::default(), &[img_inst]);
    painter.paint(&Scene::new(&img_frame, &text.atlas, &images, (96, 64), clear), &mut Target::new(&mut buf, 96, 64)).unwrap();
    assert_eq!(&buf[(10 * 96 + 10) * 4..][..4], &[0, 0, 255, 255]); // RGBA red -> BGRA red
    let misses_before = painter.layer_cache_stats().misses;

    // Rewrite texels to RGBA blue in place (simulating an updated/animated atlas slot).
    let page = &mut images.pages[slot.page];
    let pw = page.width as usize;
    for y in slot.rect[1] as usize..(slot.rect[1] + slot.rect[3]) as usize {
        for x in slot.rect[0] as usize..(slot.rect[0] + slot.rect[2]) as usize {
            let at = (y * pw + x) * 4;
            page.data[at..at + 4].copy_from_slice(&[0, 0, 255, 255]);
        }
    }
    page.dirty = Some((slot.rect[1], slot.rect[1] + slot.rect[3]));
    painter.paint(&Scene::new(&img_frame, &text.atlas, &images, (96, 64), clear), &mut Target::new(&mut buf, 96, 64)).unwrap();
    assert_eq!(painter.layer_cache_stats().misses, misses_before + 1, "dirty image texels invalidate cache");
    assert_eq!(&buf[(10 * 96 + 10) * 4..][..4], &[255, 0, 0, 255]); // RGBA blue -> BGRA blue
}

#[test]
fn dense_cached_canvas_pan_and_zoom_skips_binning_and_rerasterizing_inner_primitives() {
    let text = TextSystem::default();
    let images = ImageAtlas::default();
    let mut painter = CpuPainter::new(2);
    let (vw, vh) = (256u32, 192u32);
    let mut buf = vec![0u8; vw as usize * vh as usize * 4];
    let clear = [0.05, 0.05, 0.05, 1.0];

    const N: usize = 2_000;
    let build_children = |ox: f32, oy: f32| -> Vec<Instance> {
        (0..N)
            .map(|k| {
                let x = ox + ((k * 17) % 180) as f32;
                let y = oy + ((k * 31) % 120) as f32;
                rect_inst([x, y, 4.0, 4.0], [0.8, (k % 255) as f32 / 255.0, 0.2, 1.0], NO_CLIP)
            })
            .collect()
    };

    // Frame 1: miss -> rasterizes all 2,000 primitives once into a 192x128 cached bitmap.
    let f1 = cache_scope(1, 42, [16.0, 16.0, 192.0, 128.0], NO_CLIP, LayerSpec::default(), &build_children(16.0, 16.0));
    let p1 = painter.paint(&Scene::new(&f1, &text.atlas, &images, (vw, vh), clear), &mut Target::new(&mut buf, vw, vh)).unwrap();
    assert_eq!(painter.layer_cache_stats().misses, 1);
    assert_eq!(painter.layer_cache_stats().rasterized_primitives, N as u64);
    assert!(p1.report.binned <= 32, "only composite LayerEnd is binned into window tiles, got {}", p1.report.binned);

    // 5 pans (non-elided: all 2,000 inner primitives still present in slice) + 5 zooms (elided).
    for step in 1..=5 {
        let (ox, oy) = (16.0 + step as f32 * 5.0, 16.0 + step as f32 * 3.0);
        let fp = cache_scope(1, 42, [ox, oy, 192.0, 128.0], NO_CLIP, LayerSpec::default(), &build_children(ox, oy));
        let pp = painter.paint(&Scene::new(&fp, &text.atlas, &images, (vw, vh), clear), &mut Target::new(&mut buf, vw, vh)).unwrap();
        assert!(pp.report.binned <= 32, "step {step}: inner primitives must not be binned on hit");
    }
    for step in 1..=5 {
        let scale = 1.0 + step as f32 * 0.15;
        let fz = cache_scope(1, 42, [16.0, 16.0, 192.0 * scale, 128.0 * scale], NO_CLIP, LayerSpec::default(), &[]);
        let pz = painter.paint(&Scene::new(&fz, &text.atlas, &images, (vw, vh), clear), &mut Target::new(&mut buf, vw, vh)).unwrap();
        assert!(pz.report.binned <= 32);
    }
    let st = painter.layer_cache_stats();
    assert_eq!(st.misses, 1);
    assert_eq!(st.hits, 10);
    assert_eq!(st.rasterized_primitives, N as u64, "zero inner primitives re-rasterized across 10 pan/zoom frames");
}

#[test]
fn elided_cache_hit_survives_dirty_image_degraded_atlas_reset_and_fade_stops() {
    let text = TextSystem::default();
    let mut images = ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 64 * 4];
    let clear = [0.0, 0.0, 0.0, 1.0];

    // Seed an image slot whose `dirty` rows are never cleared (CPU-only windows never upload to GPU).
    let img_px = crate::Pixels::from_rgba(4, 4, [255u8, 64, 0, 255].repeat(16));
    let slot = images.place(&img_px, [16.0, 16.0]).expect("place image");
    assert!(images.pages[slot.page].dirty.is_some(), "CPU-only image page keeps dirty rows");
    let img_inst = Instance {
        rect: [8.0, 8.0, 16.0, 16.0],
        fill: [1.0; 4],
        uv: slot.rect.map(|v| v as f32),
        clip: NO_CLIP,
        params: [slot.page as f32, KIND_IMAGE, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let full = cache_scope(
        50,
        9001,
        [8.0, 8.0, 32.0, 24.0],
        NO_CLIP,
        LayerSpec::default(),
        &[
            rect_inst([8.0, 8.0, 32.0, 24.0], [0.2, 0.8, 0.3, 1.0], NO_CLIP),
            img_inst,
        ],
    );
    painter.paint(&Scene::new(&full, &text.atlas, &images, (64, 64), clear), &mut Target::new(&mut buf, 64, 64)).unwrap();
    let expected_img = [buf[(12 * 64 + 12) * 4], buf[(12 * 64 + 12) * 4 + 1], buf[(12 * 64 + 12) * 4 + 2], buf[(12 * 64 + 12) * 4 + 3]];
    let expected_rect = [buf[(12 * 64 + 32) * 4], buf[(12 * 64 + 32) * 4 + 1], buf[(12 * 64 + 32) * 4 + 2], buf[(12 * 64 + 32) * 4 + 3]];
    assert_eq!(expected_img, [0, 64, 255, 255]);
    assert_eq!(painter.layer_cache_stats().misses, 1);

    // Elided frame (`!has_children`) translated while simultaneously:
    //   1. `ImagePage::dirty` is still `Some(...)`,
    //   2. `scene.degraded` flips `false -> true -> false`,
    //   3. `scene.atlas_resets` bumps,
    //   4. `scene.fade_stops` changes.
    // None of these may reject the elided hit or blank/strobe the cached layer!
    for (step, (degraded, resets, stops)) in [
        (false, 0u64, [0.0f32, 0.0]),
        (true, 0, [0.0, 0.0]),
        (true, 3, [0.25, 0.75]),
        (false, 7, [0.5, 1.0]),
    ]
    .into_iter()
    .enumerate()
    {
        let dx = (step as f32 + 1.0) * 4.0;
        let elided = cache_scope(50, 9001, [8.0 + dx, 8.0, 32.0, 24.0], NO_CLIP, LayerSpec::default(), &[]);
        let mut scene = Scene::new(&elided, &text.atlas, &images, (64, 64), clear)
            .degraded(degraded)
            .fade_stops(stops);
        scene.atlas_resets = resets;
        painter.paint(&scene, &mut Target::new(&mut buf, 64, 64)).unwrap();
        let ix = (12 + dx as usize) * 4 + 12 * 64 * 4;
        let rx = (32 + dx as usize) * 4 + 12 * 64 * 4;
        assert_eq!(&buf[ix..ix + 4], &expected_img, "step {step}: elided layer image pixel must not blank");
        assert_eq!(&buf[rx..rx + 4], &expected_rect, "step {step}: elided layer rect pixel must not blank");
        let st = painter.layer_cache_stats();
        assert_eq!(st.entries, 1, "step {step}: elided entry stays resident");
        assert_eq!(st.misses, 1, "step {step}: no extra miss on elided hit");
        assert_eq!(st.hits, step as u64 + 1, "step {step}: elided hit counted");
    }
}

#[test]
fn layer_with_inner_backdrop_blur_or_degraded_modifiers_is_not_cached() {
    let text = TextSystem::default();
    let images = ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 64 * 4];
    let mut resident = HashMap::new();
    let clear = [0.1, 0.2, 0.3, 1.0];

    // 1. Inner `BackdropBlur` painted in degraded mode must NOT be cached or marked resident.
    let blur_inst = Instance {
        rect: [10.0, 10.0, 20.0, 20.0],
        fill: [1.0, 1.0, 1.0, 0.5],
        clip: NO_CLIP,
        params: [6.0, crate::render::KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let with_blur = cache_scope(
        61,
        1,
        [8.0, 8.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([8.0, 8.0, 32.0, 32.0], [0.8, 0.1, 0.1, 1.0], NO_CLIP), blur_inst],
    );
    let s1 = Scene::new(&with_blur, &text.atlas, &images, (64, 64), clear).degraded(true);
    painter.paint(&s1, &mut Target::new(&mut buf, 64, 64)).unwrap();
    painter.sync_resident_caches(&mut resident);
    assert_eq!(painter.layer_cache_stats().entries, 0, "inner BackdropBlur must not be cached");
    assert!(resident.is_empty(), "inner BackdropBlur must not enter resident_caches");

    // 2. Blurred outer `Kind::Layer` (`params[2] > 0`) in degraded mode must NOT be cached.
    let blurred_scope = cache_scope(
        62,
        1,
        [8.0, 8.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec { blur: 4.0, ..Default::default() },
        &[rect_inst([8.0, 8.0, 32.0, 32.0], [0.1, 0.8, 0.1, 1.0], NO_CLIP)],
    );
    let s2 = Scene::new(&blurred_scope, &text.atlas, &images, (64, 64), clear).degraded(true);
    painter.paint(&s2, &mut Target::new(&mut buf, 64, 64)).unwrap();
    painter.sync_resident_caches(&mut resident);
    assert_eq!(painter.layer_cache_stats().entries, 0, "degraded blurred layer must not be cached");
    assert!(resident.is_empty());

    // 3. Turned outer `Kind::Layer` (`border[1] != 0`) in degraded mode must NOT be cached.
    let mut turned_scope = cache_scope(
        63,
        1,
        [8.0, 8.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([8.0, 8.0, 32.0, 32.0], [0.1, 0.1, 0.8, 1.0], NO_CLIP)],
    );
    turned_scope[0] = turned_scope[0].turned(0.4, [24.0, 24.0]);
    let s3 = Scene::new(&turned_scope, &text.atlas, &images, (64, 64), clear).degraded(true);
    painter.paint(&s3, &mut Target::new(&mut buf, 64, 64)).unwrap();
    painter.sync_resident_caches(&mut resident);
    assert_eq!(painter.layer_cache_stats().entries, 0, "degraded turned layer must not be cached");
    assert!(resident.is_empty());

    // 4. Inner `El::shader` (`params[3] == LAYER_SHADER_PARAM`) in degraded mode must NOT be cached.
    let mut inner_shader = Instance::begin_layer([8.0, 8.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
    inner_shader.params[3] = crate::render::LAYER_SHADER_PARAM;
    let with_shader = cache_scope(
        64,
        1,
        [8.0, 8.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec::default(),
        &[
            inner_shader,
            rect_inst([8.0, 8.0, 32.0, 32.0], [0.8, 0.4, 0.1, 1.0], NO_CLIP),
            Instance::end_layer(),
        ],
    );
    let s4 = Scene::new(&with_shader, &text.atlas, &images, (64, 64), clear).degraded(true);
    painter.paint(&s4, &mut Target::new(&mut buf, 64, 64)).unwrap();
    painter.sync_resident_caches(&mut resident);
    assert_eq!(painter.layer_cache_stats().entries, 0, "inner El::shader must not be cached");
    assert!(resident.is_empty());
}

#[test]
fn cached_layer_under_ancestor_turning_0_to_90_stays_visible() {
    fn view(angle: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        el().size(96.0, 96.0)
            .fill(Color::BLACK)
            .padding(24.0)
            .child(
                el().size(48.0, 48.0)
                    .live_rotation(angle)
                    .child(
                        el().size(48.0, 48.0)
                            .cache()
                            .fill(Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 }),
                    ),
            )
    }

    let angle = Live::new(0.0f32);
    let mut rt = Runtime::new(angle.clone(), view, (96.0, 96.0), Env::new(true, 1.0));
    rt.set_renderer_kind(crate::RendererKind::Cpu);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 96 * 96 * 4];

    // Frame 1 at 0°: populates CPU layer cache & `resident_caches`.
    rt.frame(0.0);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (96, 96), rt.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buf, 96, 96)).unwrap();
    }
    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    assert_eq!(painter.layer_cache_stats().entries, 1, "cached upright at 0°");
    assert!(!rt.text.atlas.resident_caches.is_empty());
    let center = (48 * 96 + 48) * 4;
    assert!(buf[center + 2] > 200, "red center visible at 0°");

    // Frame 2: ancestor rotates to 90° (`FRAC_PI_2`) -> must NOT elide child under CPU turned layer!
    angle.set(std::f32::consts::FRAC_PI_2);
    rt.frame(0.016);
    {
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (96, 96), rt.clear_color());
        assert_eq!(scene.needs_gpu(), None, "quarter turn paints on CpuPainter");
        painter.paint(&scene, &mut Target::new(&mut buf, 96, 96)).unwrap();
    }
    assert!(buf[center + 2] > 200, "cached child under 90° turned ancestor must stay visible, not blank: {:?}", &buf[center..center + 4]);
}

#[test]
fn evict_lru_preserves_inactive_warm_entries_when_active_plus_needed_exceeds_budget() {
    let text = TextSystem::default();
    let images = ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    // Budget fits two 32x32 layers (8192 bytes). A 48x32 layer is 6144 bytes.
    painter.set_cache_budget(8192);
    let mut buf = vec![0u8; 128 * 64 * 4];
    let clear = [0.0, 0.0, 0.0, 1.0];

    let a = cache_scope(1, 1, [0.0, 0.0, 32.0, 32.0], NO_CLIP, LayerSpec::default(), &[rect_inst([0.0, 0.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP)]);
    let b = cache_scope(2, 1, [32.0, 0.0, 32.0, 32.0], NO_CLIP, LayerSpec::default(), &[rect_inst([32.0, 0.0, 32.0, 32.0], [0.0, 1.0, 0.0, 1.0], NO_CLIP)]);
    let mut ab = a.clone();
    ab.extend_from_slice(&b);
    painter.paint(&Scene::new(&ab, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    assert_eq!(painter.layer_cache_stats().entries, 2);

    // Frame 2: A is active (4096 B), B is inactive warm (4096 B), and C needs 6144 B.
    // `active_bytes (4096) + needed (6144) = 10240 > 8192`, so C cannot fit even after dropping B.
    // Pre-check must keep warm B intact instead of evicting it uselessly!
    let c = cache_scope(3, 1, [64.0, 0.0, 48.0, 32.0], NO_CLIP, LayerSpec::default(), &[rect_inst([64.0, 0.0, 48.0, 32.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP)]);
    let mut ac = a.clone();
    ac.extend_from_slice(&c);
    painter.paint(&Scene::new(&ac, &text.atlas, &images, (128, 64), clear), &mut Target::new(&mut buf, 128, 64)).unwrap();
    let mut resident = HashMap::new();
    painter.sync_resident_caches(&mut resident);
    assert!(resident.contains_key(&1), "active A kept");
    assert!(resident.contains_key(&2), "inactive warm B must NOT be evicted when C cannot fit");
    assert!(!resident.contains_key(&3), "C fell back to per-tile rendering");
    assert_eq!(&buf[(10 * 128 + 80) * 4..][..4], &[255, 0, 0, 255], "C still rendered via fallback");
}

#[test]
fn cpu_takes_atlases_back_invalidates_runtime_when_resident_caches_were_nonempty() {
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(32.0, 32.0).fill(Color::WHITE),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.core().stale(), "clean after frame");
    rt.core_mut().text.atlas.resident_caches.insert(123, 456);
    crate::window::cpu_takes_atlases_back(rt.core_mut());
    assert!(rt.core().text.atlas.resident_caches.is_empty(), "resident_caches cleared");
    assert!(rt.core().stale(), "runtime must be invalidated when resident_caches were present before atlas.invalidate()");
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn warm_frame_with_elided_scope_does_not_poison_gpu_cache() {
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let size = (64u32, 64u32);
    let mut renderer = crate::render::Renderer::new(&gpu.device, format);

    // 1. Warm with a CPU-elided `[Kind::Layer, Kind::LayerEnd]` scope carrying `(node=77, sig=88)`.
    let elided = cache_scope(77, 88, [8.0, 8.0, 32.0, 32.0], NO_CLIP, LayerSpec::default(), &[]);
    crate::window::warm_frame::warm_frame(&gpu, &mut renderer, format, true, size, &elided);

    // 2. Real first GPU frame with the full un-elided red rect under the SAME `(node=77, sig=88)`:
    //    must rasterize the rect instead of hitting an empty poisoned warm-frame texture!
    let full = cache_scope(
        77,
        88,
        [8.0, 8.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec::default(),
        &[rect_inst([8.0, 8.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP)],
    );
    let mut atlas = crate::text::Atlas::new();
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &full, size);
    assert_eq!(renderer.layer_stats().extra_passes, 1, "GPU must rasterize the un-elided cache instead of hitting poisoned warm texture");
    let target = crate::render::Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let px = target.read(&gpu.device);
    let at = (20 * 64 + 20) * 4;
    assert_eq!(&px[at..at + 4], &[0, 0, 255, 255], "GPU rendered solid red BGRA pixel, not empty poisoned cache");
}