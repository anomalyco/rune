//! Unit, Naga WGSL validation, CPU fallback, lifecycle, and headless `Offscreen` GPU tests for
//! progressive scroll-fade blur (`ScrollFade::blur`).

use super::scroll_fade_blur::{
    LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, ScrollFadeBlurEdge,
    ScrollFadeBlurUniforms, StripLayout, composite_source, compute_strip_layout, pass1_source,
};
use crate::color::srgb_decode;
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene as CpuScene, Target as CpuTarget};
use crate::render::{Gpu, Instance, LayerSpec, OFFSCREEN_FORMAT, Offscreen, Renderer, pack_u64_f32, unpack_fade};
use crate::runtime::Node;
use crate::{Color, Cx, El, Env, Runtime, ScrollFade, ScrollSpec, Tx, col, el, row};

fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn scroll_fade_blur_size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
    assert_eq!(std::mem::size_of::<LayerSpec>(), 16, "LayerSpec must remain 16 bytes");
    assert_eq!(
        std::mem::size_of::<ScrollFadeBlurUniforms>(),
        64,
        "ScrollFadeBlurUniforms ABI must remain 64 bytes"
    );
}

#[test]
fn scroll_fade_blur_wgsl_validates_with_naga() {
    for (label, wgsl) in [("pass1", pass1_source()), ("composite", composite_source())] {
        rune_wgsl::parse_and_validate_with_caps(
            &wgsl,
            rune_wgsl::WgslCapabilities::empty(),
        )
        .unwrap_or_else(|e| panic!("scroll_fade_blur {label} WGSL validation failed: {e}"));
    }
}

#[test]
fn scroll_fade_blur_api_clamping_quadratic_curve_and_strip_partition() {
    let zero_view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .scroll_fade(ScrollFade::strength(48.0).blur(f32::NAN))
            .children((0..20).map(|i| el().key(format!("r{i}")).w_full().h(30.0)))
    };
    let mut rt = Runtime::new((), zero_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 100.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().layer_scroll_fade_blurs().is_empty(), "NaN blur must stay off");

    // Quadratic curve `sigma(d) = sigma_edge * d^2` across depth d in 0..=1.
    let mut edges = [ScrollFadeBlurEdge::default(); 4];
    edges[1] = ScrollFadeBlurEdge { strip_width_px: 48.0, sigma_edge_px: 8.0 };
    let draw = LayerScrollFadeBlurDraw::new(0, [10.0, 20.0, 210.0, 320.0], edges).expect("active top blur");
    assert!(approx(draw.eval_sigma(1, [50.0, 20.0]), 8.0, 1e-5), "d=1 at top edge");
    assert!(approx(draw.eval_sigma(1, [50.0, 32.0]), 8.0 * 0.75 * 0.75, 1e-5), "d=0.75");
    assert!(approx(draw.eval_sigma(1, [50.0, 44.0]), 8.0 * 0.5 * 0.5, 1e-5), "d=0.5");
    assert!(approx(draw.eval_sigma(1, [50.0, 56.0]), 8.0 * 0.25 * 0.25, 1e-5), "d=0.25");
    assert!(approx(draw.eval_sigma(1, [50.0, 68.0]), 0.0, 1e-5), "d=0 at inner end");
    assert!(approx(draw.eval_sigma(1, [50.0, 100.0]), 0.0, 1e-5), "d=0 past inner end");

    // Strip layout: disjoint integer partition with strip-sized capture bounds.
    let layout = StripLayout::from_draw(&draw);
    assert_eq!(layout.active_count(), 1);
    let top = layout.strips[1].expect("top strip");
    assert_eq!(top.vis_rect, [10.0, 20.0, 210.0, 68.0]);
    assert_eq!(top.cap_rect, [10.0, 20.0, 210.0, 70.0], "3*8=24 <= 48 so capture stays strip-sized (+2px margin)");
    assert_eq!(layout.interior, Some([10.0, 68.0, 210.0, 320.0]));

    // Large sigma exceeding strip width expands inward capture margin while clamping to viewport.
    let mut wide_edges = [ScrollFadeBlurEdge::default(); 4];
    wide_edges[1] = ScrollFadeBlurEdge { strip_width_px: 30.0, sigma_edge_px: 20.0 };
    let wide = compute_strip_layout([0.0, 0.0, 200.0, 300.0], wide_edges);
    let wt = wide.strips[1].expect("wide top strip");
    assert_eq!(wt.vis_rect, [0.0, 0.0, 200.0, 30.0]);
    assert_eq!(wt.cap_rect, [0.0, 0.0, 200.0, 62.0], "3*20 + 2 = 62 px inward capture");

    // Short viewport with both top & bottom strips splits cleanly at midpoint with zero overlap.
    let mut both = [ScrollFadeBlurEdge::default(); 4];
    both[1] = ScrollFadeBlurEdge { strip_width_px: 48.0, sigma_edge_px: 6.0 };
    both[3] = ScrollFadeBlurEdge { strip_width_px: 48.0, sigma_edge_px: 6.0 };
    let tight = compute_strip_layout([0.0, 0.0, 100.0, 60.0], both);
    assert_eq!(tight.active_count(), 2);
    let t1 = tight.strips[1].expect("top").vis_rect;
    let t3 = tight.strips[3].expect("bottom").vis_rect;
    assert_eq!(t1[3], t3[1], "top and bottom meet cleanly at midpoint");
    assert_eq!(tight.interior, None, "no interior when strips cover entire short viewport");
}

#[test]
fn scroll_fade_blur_strength_feather_with_end_reduced_transparency_and_zero_overhead() {
    #[derive(Default)]
    struct State {
        fade: Option<ScrollFade>,
    }
    let view = |s: &State, _: &mut Cx<State>| {
        let mut vp = col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(el().key("hdr").w_full().h(48.0).fill(srgb_color(0.1, 0.1, 0.9)).sticky_top(0.0))
            .children((0..20).map(|i| {
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(30.0)
                    .fill(if i % 2 == 0 { srgb_color(0.9, 0.2, 0.2) } else { srgb_color(0.2, 0.8, 0.2) })
            }));
        if let Some(f) = s.fade {
            vp = vp.scroll_fade(f);
        }
        vp
    };

    // 1. Plain alpha-only ScrollFade (blur == 0.0): zero LayerScrollFadeBlurDraw, zero blur markers.
    let mut rt = Runtime::new(
        State { fade: Some(ScrollFade::strength(48.0).stops(&[(0.25, 0.0), (0.5, 0.26), (0.75, 0.74)])) },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 100.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().layer_scroll_fade_blurs().is_empty());
    assert!(!rt.core().instances.iter().any(|i| i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM));

    // 2. With blur on start edge only (`with_end` without `.blur(..)`):
    let mut rt_blur = Runtime::new(
        State {
            fade: Some(
                ScrollFade::strength(48.0)
                    .full_at(20.0)
                    .stops(&[(0.25, 0.0), (0.5, 0.26), (0.75, 0.74)])
                    .blur(8.0)
                    .with_end(ScrollFade::strength(24.0)),
            ),
        },
        view,
        (200.0, 200.0),
        Env::new(true, 2.0),
    );
    rt_blur.frame(0.0);
    assert!(rt_blur.core().layer_scroll_fade_blurs().is_empty(), "scroll 0 must allocate zero blur strips");

    // At scroll 10 pt (half of full_at 20 pt, scale 2.0): sigma_edge_px = 8 * 2 * 0.5 = 8.0 px.
    rt_blur.update(|_, tx| tx.scroll_to_instant("list", 0.0, 10.0));
    rt_blur.frame(1.0 / 60.0);
    assert_eq!(rt_blur.core().layer_scroll_fade_blurs().len(), 1);
    let d_half = &rt_blur.core().layer_scroll_fade_blurs()[0];
    assert!(approx(d_half.edges[1].sigma_edge_px, 8.0, 1e-3), "half strength sigma: {:?}", d_half.edges[1]);
    assert!(approx(d_half.edges[1].strip_width_px, 96.0, 1e-3), "48 pt * 2x = 96 px");
    assert_eq!(d_half.edges[3].sigma_edge_px, 0.0, "end without .blur() must not blur");
    assert!(d_half.exempt_ranges.is_empty(), "direct sticky child closes sfb scope before painting");

    // At scroll 60 pt (full strength): sigma_edge_px = 8 * 2 * 1.0 = 16.0 px.
    rt_blur.update(|_, tx| tx.scroll_to_instant("list", 0.0, 60.0));
    rt_blur.frame(2.0 / 60.0);
    let d_full = &rt_blur.core().layer_scroll_fade_blurs()[0];
    assert!(approx(d_full.edges[1].sigma_edge_px, 16.0, 1e-3));
    assert_eq!(
        rt_blur.core().instances[d_full.layer_instance as usize].uv,
        pack_u64_f32(d_full.state_hash),
        "marker uv packs canonical state hash"
    );

    // Reduced Transparency skips blur while preserving the alpha fade.
    rt_blur.set_system_reduced_transparency(true);
    rt_blur.frame(3.0 / 60.0);
    assert!(rt_blur.core().layer_scroll_fade_blurs().is_empty(), "reduced transparency disables blur");
    assert!(
        rt_blur.core().instances.iter().any(|i| i.fade != [0; 4]),
        "alpha fade still applies under reduced transparency"
    );
    rt_blur.set_system_reduced_transparency(false);
    rt_blur.frame(4.0 / 60.0);
    assert_eq!(rt_blur.core().layer_scroll_fade_blurs().len(), 1);

    // Scrolling back to 0 releases blur completely.
    rt_blur.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt_blur.frame(5.0 / 60.0);
    assert!(rt_blur.core().layer_scroll_fade_blurs().is_empty());

    // 3. Feather fade scales both width and strength by `min(hidden, max) / max`.
    let mut rt_feather = Runtime::new(
        State { fade: Some(ScrollFade::feather(40.0).blur(10.0).with_end(ScrollFade::feather(20.0))) },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_feather.frame(0.0);
    assert!(rt_feather.core().layer_scroll_fade_blurs().is_empty());
    rt_feather.update(|_, tx| tx.scroll_to_instant("list", 0.0, 20.0));
    rt_feather.frame(1.0 / 60.0);
    let df = &rt_feather.core().layer_scroll_fade_blurs()[0];
    assert!(approx(df.edges[1].strip_width_px, 20.0, 1e-3), "feather width = hidden (20)");
    assert!(approx(df.edges[1].sigma_edge_px, 5.0, 1e-3), "feather sigma = 10 * (20/40) = 5");
}

#[test]
fn scroll_fade_blur_cpu_fallback_hit_testing_and_captures() {
    let view = |with_blur: &bool, _: &mut Cx<bool>| {
        let fade = if *with_blur {
            ScrollFade::strength(48.0).blur(7.7).with_end(ScrollFade::strength(16.0))
        } else {
            ScrollFade::strength(48.0).with_end(ScrollFade::strength(16.0))
        };
        col().key("root").size(200.0, 200.0).child(
            col()
                .key("vp")
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .scroll_fade(fade)
                .child(el().key("hdr").w_full().h(32.0).fill(srgb_color(0.1, 0.2, 0.8)).sticky_top(0.0))
                .children((0..15).map(|i| {
                    el().key(format!("row-{i}"))
                        .w_full()
                        .h(30.0)
                        .fill(srgb_color(0.8, 0.2, 0.2))
                })),
        )
    };

    let mut rt_plain = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
    let mut rt_blur = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
    rt_plain.frame(0.0);
    rt_blur.frame(0.0);
    rt_plain.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 80.0));
    rt_blur.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 80.0));
    rt_plain.frame(1.0 / 60.0);
    rt_blur.frame(1.0 / 60.0);

    // Hit testing and layout are completely unchanged by `ScrollFade::blur`.
    let plain_layout: Vec<_> = rt_plain.elements().into_iter().map(|e| (e.path, e.rect)).collect();
    let blur_layout: Vec<_> = rt_blur.elements().into_iter().map(|e| (e.path, e.rect)).collect();
    assert_eq!(plain_layout, blur_layout, "element paths and rects must be unchanged");
    for (x, y) in [(100.0, 16.0), (100.0, 40.0), (100.0, 120.0), (100.0, 192.0)] {
        let plain_pick = rt_plain.element_at(x, y);
        let blur_pick = rt_blur.element_at(x, y);
        assert!(blur_pick.is_some(), "expected element at ({x}, {y})");
        assert_eq!(plain_pick, blur_pick, "element_at({x}, {y}) must be unchanged");
    }

    // CPU fallback reports degradable `NeedsGpu::ScrollFadeBlur` and paints degraded cleanly.
    assert!(NeedsGpu::ScrollFadeBlur.is_degradable());
    assert_eq!(NeedsGpu::ScrollFadeBlur.name(), "ScrollFadeBlur");
    let scene = CpuScene::new(
        &rt_blur.instances,
        &rt_blur.text.atlas,
        &rt_blur.images,
        (200, 200),
        [0.0, 0.0, 0.0, 1.0],
    )
    .fade_stops(rt_blur.fade_stops()).spatial_nodes(rt_blur.spatial_nodes());
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::ScrollFadeBlur));
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 200 * 200 * 4];
    let err = painter.paint(&scene, &mut CpuTarget::new(&mut buf, 200, 200)).unwrap_err();
    assert_eq!(err, NeedsGpu::ScrollFadeBlur);
    painter
        .paint(&scene.degraded(true), &mut CpuTarget::new(&mut buf, 200, 200))
        .expect("degraded CPU paint succeeds");

    // Scaled & subtree captures carry `layer_scroll_fade_blurs` without mutating live frame state.
    let live_before = rt_blur.layer_scroll_fade_blurs().to_vec();
    let scaled = rt_blur.paint_at_scale(2.0).expect("scaled frame captures scroll fade blur");
    assert_eq!(scaled.layer_scroll_fade_blurs.len(), 1);
    assert!(approx(scaled.layer_scroll_fade_blurs[0].edges[1].sigma_edge_px, 7.7 * 2.0, 1e-3));

    let capture = rt_blur.core_mut().prepare_subtree_capture("vp").expect("subtree capture succeeds");
    assert_eq!(capture.layer_scroll_fade_blurs.len(), 1);
    assert_eq!(rt_blur.layer_scroll_fade_blurs(), live_before.as_slice());
}

#[test]
fn scroll_fade_blur_nested_sticky_header_exempt_range() {
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .scroll_fade(ScrollFade::strength(48.0).blur(7.7).with_end(ScrollFade::strength(16.0)))
            .child(
                col()
                    .key("wrapper")
                    .w_full()
                    .child(el().key("nested-hdr").w_full().h(32.0).fill(srgb_color(0.0, 0.0, 1.0)).sticky_top(0.0))
                    .children((0..15).map(|i| el().key(format!("r{i}")).w_full().h(30.0).fill(srgb_color(1.0, 0.0, 0.0)))),
            )
    };
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 90.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().layer_scroll_fade_blurs().len(), 1);
    let d = &rt.core().layer_scroll_fade_blurs()[0];
    assert_eq!(d.exempt_ranges.len(), 1, "nested sticky header recorded as exempt range");
    assert_eq!(d.exempt_ranges[0].edge_mask, 1 << 1, "exempt on top edge");
    assert!(d.exempt_ranges[0].end > d.exempt_ranges[0].start);
}

#[test]
fn scroll_fade_blur_cached_and_snapshot_preserve_alpha_fade() {
    fn cached_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("cached").size(200.0, 200.0).cache().child(
            col()
                .key("vp")
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .scroll_fade(ScrollFade::strength(48.0).blur(7.7))
                .children((0..15).map(|i| {
                    el().key(format!("row-{i}"))
                        .w_full()
                        .h(30.0)
                        .fill(srgb_color(0.8, 0.2, 0.2))
                })),
        )
    }
    let mut rt_cached = Runtime::new((), cached_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_cached.frame(0.0);
    rt_cached.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 80.0));
    rt_cached.frame(1.0 / 60.0);
    assert!(rt_cached.core().layer_scroll_fade_blurs().is_empty(), "cached scroll view skips blur layer");
    assert!(!rt_cached.core().instances.iter().any(|i| i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM));
    assert!(
        rt_cached.core().instances.iter().any(|i| approx(unpack_fade(i.fade).0[1], 48.0, 0.5)),
        "cached scroll view must retain top alpha fade when blur layer is skipped"
    );

    fn snapshot_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .scroll_fade(ScrollFade::strength(48.0).blur(7.7))
            .children((0..15).map(|i| {
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(30.0)
                    .fill(srgb_color(0.8, 0.2, 0.2))
            }))
    }
    let mut rt_snap = Runtime::new((), snapshot_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_snap.frame(0.0);
    rt_snap.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 80.0));
    let snap = rt_snap.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(
        snap.diagnostics.iter().any(|d| d.feature == "soft_clip" && d.element_key.as_deref() == Some("vp")),
        "frame snapshot must preserve soft_clip fade when blur layer is skipped: {:?}",
        snap.diagnostics
    );
}

#[test]
fn scroll_fade_blur_gpu_progressive_isolation_zero_alpha_zone_sticky_and_lifecycle() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 200;
    const H: u32 = 300;
    struct ViewState {
        blur_sigma: f32,
        with_sticky: bool,
    }
    fn view(s: &ViewState, _: &mut Cx<ViewState>) -> El {
        let bg = srgb_color(0.1, 0.2, 0.35);
        let stripe_a = srgb_color(1.0, 0.0, 0.0);
        let stripe_b = srgb_color(0.0, 1.0, 0.0);
        let sticky_col = srgb_color(0.0, 0.0, 1.0);
        let mut fade = ScrollFade::strength(48.0)
            .stops(&[(0.25, 0.0), (0.5, 0.26), (0.75, 0.74)])
            .with_end(ScrollFade::strength(16.0));
        if s.blur_sigma > 0.0 {
            fade = fade.blur(s.blur_sigma);
        }
        let mut vp = col()
            .key("vp")
            .size(W as f32, H as f32)
            .scroll(ScrollSpec::default())
            .scroll_fade(fade);
        if s.with_sticky {
            vp = vp.child(el().key("hdr").size(40.0, 24.0).fill(sticky_col).sticky_top(0.0));
        }
        vp = vp.children((0..25).map(|i| {
            row()
                .key(format!("row-{i}"))
                .size(W as f32, 32.0)
                .child(el().size(100.0, 32.0).fill(stripe_a))
                .child(el().size(100.0, 32.0).fill(stripe_b))
        }));
        el().size(W as f32, H as f32).fill(bg).child(vp)
    }

    let mut rt_blur = Runtime::new(
        ViewState { blur_sigma: 7.7, with_sticky: true },
        view,
        (W as f32, H as f32),
        Env::new(true, 1.0),
    );
    let mut rt_plain = Runtime::new(
        ViewState { blur_sigma: 0.0, with_sticky: true },
        view,
        (W as f32, H as f32),
        Env::new(true, 1.0),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::new(&gpu.device, W, H);

    // 1. At scroll 0: ZERO targets, ZERO bytes, ZERO extra passes.
    rt_blur.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_blur);
    let stats_zero = renderer.layer_stats();
    assert_eq!(stats_zero.targets, 0, "scroll 0 must allocate 0 strip targets");
    assert_eq!(stats_zero.bytes, 0, "scroll 0 must use 0 strip bytes");
    assert_eq!(stats_zero.extra_passes, 0, "scroll 0 must run 0 extra passes");

    // 2. Scroll down 120 pt so top fade is at full strength (`s = 1.0`).
    rt_blur.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    rt_blur.frame(1.0 / 60.0);
    rt_plain.frame(0.0);
    rt_plain.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    rt_plain.frame(1.0 / 60.0);

    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_blur);
    let img_blur = target.read(&gpu.device);
    let stats_scrolled = renderer.layer_stats();
    assert_eq!(stats_scrolled.targets, 1, "one active blurred edge -> 1 strip target");
    assert_eq!(stats_scrolled.extra_passes, 2, "Pass 0 capture + Pass 1 fade-axis blur");
    let full_vp_bytes = u64::from(W.div_ceil(64) * 64) * u64::from(H.div_ceil(64) * 64) * 4 * 2;
    assert!(
        stats_scrolled.bytes < full_vp_bytes,
        "strip textures ({}) must be strictly smaller than full-viewport target pair ({full_vp_bytes})",
        stats_scrolled.bytes
    );

    // 3. Second identical frame at rest reuses the encoded strip (0 extra passes!).
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_blur);
    assert_eq!(renderer.layer_stats().extra_passes, 0, "unchanged resting strip skips re-encoding");

    // Render plain alpha-only reference for comparison.
    let mut renderer_plain = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer_plain.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_plain);
    let img_plain = target.read(&gpu.device);

    // 4a. Zero-alpha stop zone (`0..0.25` -> y = 0..11, outside sticky badge x >= 50) stays 100% clear!
    let bg_ref = pixel_at(&img_plain, W, 150, 4);
    let zero_zone = pixel_at(&img_blur, W, 150, 4);
    assert_eq!(zero_zone, bg_ref, "0..0.25 zero-alpha zone must have zero bleed from blurred rows below");

    // 4b. Sticky badge (`x=0..40, y=0..24`) stays 100% sharp blue and unfaded!
    let sticky_px = pixel_at(&img_blur, W, 20, 12);
    let sticky_plain = pixel_at(&img_plain, W, 20, 12);
    assert_eq!(sticky_px, sticky_plain, "sticky header must stay sharp and unfaded over blurred strip");
    assert!(sticky_px[2] > 230 && sticky_px[0] < 20, "sticky header pixel is crisp blue: {sticky_px:?}");

    // 4c. Contrast boundary at x = 100 inside the mid-fade strip (y = 26):
    let plain_left = pixel_at(&img_plain, W, 99, 26);
    let blur_left = pixel_at(&img_blur, W, 99, 26);
    let plain_right = pixel_at(&img_plain, W, 100, 26);
    let blur_right = pixel_at(&img_blur, W, 100, 26);
    assert!(
        blur_left[1] > plain_left[1] + 5,
        "blurred strip left of seam should gain green from blur: blur={blur_left:?} plain={plain_left:?}"
    );
    assert!(
        blur_right[0] > plain_right[0] + 5,
        "blurred strip right of seam should gain red from blur: blur={blur_right:?} plain={plain_right:?}"
    );

    // 4d. Interior below the fade strip (`y = 120 >= 48`) stays 100% sharp!
    let int_left = pixel_at(&img_blur, W, 98, 120);
    let int_right = pixel_at(&img_blur, W, 101, 120);
    assert_eq!(int_left, pixel_at(&img_plain, W, 98, 120), "interior left of seam must stay sharp");
    assert_eq!(int_right, pixel_at(&img_plain, W, 101, 120), "interior right of seam must stay sharp");

    // 5. Scrolling back to 0 immediately releases strip targets!
    rt_blur.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 0.0));
    rt_blur.frame(2.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_blur);
    let stats_reset = renderer.layer_stats();
    assert_eq!(stats_reset.targets, 0, "scrolling back to 0 must release strip targets immediately");
    assert_eq!(stats_reset.bytes, 0, "scrolling back to 0 must release strip VRAM immediately");
}

#[test]
fn scroll_fade_blur_gpu_horizontal_scroll_x() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 240;
    const H: u32 = 120;
    fn view(with_blur: &bool, _: &mut Cx<bool>) -> El {
        let bg = srgb_color(0.05, 0.05, 0.08);
        let top_col = srgb_color(1.0, 0.0, 0.0);
        let bot_col = srgb_color(0.0, 1.0, 0.0);
        let mut fade = ScrollFade::strength(48.0).with_end(ScrollFade::strength(16.0));
        if *with_blur {
            fade = fade.blur(7.7);
        }
        el().size(W as f32, H as f32).fill(bg).child(
            row()
                .key("hscroll")
                .size(W as f32, H as f32)
                .scroll_x()
                .scroll_fade(fade)
                .children((0..20).map(|i| {
                    col()
                        .key(format!("col-{i}"))
                        .size(40.0, H as f32)
                        .child(el().size(40.0, 60.0).fill(top_col))
                        .child(el().size(40.0, 60.0).fill(bot_col))
                })),
        )
    }

    let mut rt_blur = Runtime::new(true, view, (W as f32, H as f32), Env::new(true, 1.0));
    let mut rt_plain = Runtime::new(false, view, (W as f32, H as f32), Env::new(true, 1.0));
    rt_blur.frame(0.0);
    rt_plain.frame(0.0);
    rt_blur.update(|_, tx| tx.scroll_to_instant("hscroll", 120.0, 0.0));
    rt_plain.update(|_, tx| tx.scroll_to_instant("hscroll", 120.0, 0.0));
    rt_blur.frame(1.0 / 60.0);
    rt_plain.frame(1.0 / 60.0);

    let target = Offscreen::new(&gpu.device, W, H);
    let mut ren_b = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ren_b.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_blur);
    let img_b = target.read(&gpu.device);

    let mut ren_p = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ren_p.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_plain);
    let img_p = target.read(&gpu.device);

    // At x = 22 (inside left 48px strip), red/green horizontal seam at y = 60 blurs vertically.
    let blur_above = pixel_at(&img_b, W, 22, 59);
    let plain_above = pixel_at(&img_p, W, 22, 59);
    assert!(
        blur_above[1] > plain_above[1] + 5,
        "horizontal scroll left strip should blur across y=60 seam: blur={blur_above:?} plain={plain_above:?}"
    );
    // Interior (`x = 120 >= 48`) stays sharp.
    assert_eq!(pixel_at(&img_b, W, 120, 58), pixel_at(&img_p, W, 120, 58));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_fade_blur_give_back_all_releases_strips_and_slabs() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    const W: u32 = 200;
    const H: u32 = 300;
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("vp")
            .size(W as f32, H as f32)
            .scroll(ScrollSpec::default())
            .scroll_fade(ScrollFade::strength(48.0).blur(7.7).with_end(ScrollFade::strength(16.0)))
            .children((0..25).map(|i| {
                el().key(format!("row-{i}"))
                    .size(W as f32, 32.0)
                    .fill(srgb_color(0.8, 0.2, 0.2))
            }))
    };
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    rt.frame(1.0 / 60.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let core = rt.core_mut();
    renderer.set_fade_stops(core.fade_stops());
    renderer.set_layer_scroll_fade_blurs(core.layer_scroll_fade_blurs());
    renderer.prepare(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (W, H));

    assert!(renderer.layers_fx().scroll_fade_blur.has_targets(), "scrolled blur edge allocates strip targets");
    assert_eq!(renderer.layer_stats().targets, 1);
    assert_ne!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));

    // Visible idle rest (`all = false`) releases ephemeral strip targets and unpins LayerSlabs.
    renderer.give_back(false, &mut core.text.atlas.resident_caches, &core.images);
    assert!(!renderer.layers_fx().scroll_fade_blur.has_targets(), "visible idle rest must release strip targets");
    assert_eq!(renderer.layer_stats().targets, 0);
    assert_eq!(renderer.layer_stats().bytes, 0);
    assert_eq!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));
    assert_eq!(renderer.layers_fx().slabs.capacity(), 0);
    assert!(renderer.residency().check_invariants());

    // Resuming after give_back(false) recreates strip targets and slabs cleanly.
    renderer.set_layer_scroll_fade_blurs(core.layer_scroll_fade_blurs());
    renderer.prepare(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (W, H));
    assert!(renderer.layers_fx().scroll_fade_blur.has_targets());

    // Hidden/minimized rest (`all = true`) releases strip targets and unpins LayerSlabs.
    renderer.give_back(true, &mut core.text.atlas.resident_caches, &core.images);
    assert!(!renderer.layers_fx().scroll_fade_blur.has_targets(), "give_back(true) must release strip targets");
    assert_eq!(renderer.layer_stats().targets, 0);
    assert_eq!(renderer.layer_stats().bytes, 0);
    assert_eq!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));
    assert_eq!(renderer.layers_fx().slabs.capacity(), 0);
    assert!(renderer.residency().check_invariants());

    // Resuming after give_back(true) recreates strip targets and slabs cleanly.
    renderer.set_layer_scroll_fade_blurs(core.layer_scroll_fade_blurs());
    renderer.prepare(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (W, H));
    assert!(renderer.layers_fx().scroll_fade_blur.has_targets());
    assert_eq!(renderer.layer_stats().targets, 1);
    assert_ne!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));
}

#[test]
fn scroll_fade_blur_gpu_child_drop_shadow_and_reach_only_halo_visible_in_strip() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 240;
    const H: u32 = 240;

    fn view(&shadow_alpha: &f32, _: &mut Cx<f32>) -> El {
        let white = srgb_color(1.0, 1.0, 1.0);
        let shadow = Color { r: 0.0, g: 0.0, b: 0.0, a: shadow_alpha };
        // Direct-overlap card inside top strip + reach-only card below cap_rect casting shadow upward.
        let canvas = el()
            .size(W as f32, 600.0)
            .child(
                el().key("direct-card")
                    .absolute(20.0, 108.0)
                    .size(60.0, 32.0)
                    .fill(white)
                    .drop_shadow(28.0, 0.0, 4.0, shadow),
            )
            .child(
                el().key("reach-card")
                    .absolute(130.0, 180.0)
                    .size(60.0, 30.0)
                    .fill(white)
                    .drop_shadow(0.0, -34.0, 4.0, shadow),
            );
        el().size(W as f32, H as f32).fill(white).child(
            col()
                .key("vp")
                .size(W as f32, H as f32)
                .scroll(ScrollSpec::default())
                .scroll_fade(ScrollFade::strength(64.0).blur(4.0))
                .child(canvas),
        )
    }

    let mut rt = Runtime::new(1.0f32, view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 100.0));
    rt.frame(1.0 / 60.0);

    let target = Offscreen::new(&gpu.device, W, H);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let img = target.read(&gpu.device);

    let bg = pixel_at(&img, W, 10, 54);
    let direct_shadow = pixel_at(&img, W, 94, 30);
    let reach_shadow = pixel_at(&img, W, 160, 54);
    assert!(
        direct_shadow[1] + 25 < bg[1],
        "direct child drop shadow must render into blurred strip: shadow={direct_shadow:?} bg={bg:?}",
    );
    assert!(
        reach_shadow[1] + 25 < bg[1],
        "reach-only child drop shadow must expand overlap bounds and render into blurred strip: shadow={reach_shadow:?} bg={bg:?}",
    );

    // Updating the child drop shadow must invalidate strip reuse rather than keeping a stale strip.
    rt.update(|a, tx| {
        tx.instant();
        *a = 0.0;
    });
    rt.frame(2.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let img2 = target.read(&gpu.device);
    let cleared_direct = pixel_at(&img2, W, 94, 30);
    let cleared_reach = pixel_at(&img2, W, 160, 54);
    assert!(
        cleared_direct[1] > 235 && cleared_reach[1] > 235,
        "clearing child drop shadow must refresh blurred strip: direct={cleared_direct:?} reach={cleared_reach:?}",
    );
}

#[test]
fn scroll_fade_blur_gpu_nested_scroll_fade_blur_stays_visible_with_inner_fade() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 240;
    const H: u32 = 240;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let inner = col()
            .key("inner")
            .size(200.0, 140.0)
            .scroll(ScrollSpec::default())
            .scroll_fade(ScrollFade::strength(32.0).blur(6.0))
            .children((0..15).map(|i| {
                el().key(format!("in-{i}"))
                    .size(200.0, 32.0)
                    .fill(srgb_color(1.0, 0.0, 0.0))
            }));
        el().size(W as f32, H as f32).fill(srgb_color(0.0, 0.0, 0.0)).child(
            col()
                .key("outer")
                .size(W as f32, H as f32)
                .scroll(ScrollSpec::default())
                .scroll_fade(ScrollFade::strength(48.0).blur(6.0))
                .child(el().size(W as f32, 120.0))
                .child(inner)
                .child(el().size(W as f32, 400.0)),
        )
    }

    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant("outer", 0.0, 96.0);
        tx.scroll_to_instant("inner", 0.0, 64.0);
    });
    rt.frame(1.0 / 60.0);

    let target = Offscreen::new(&gpu.device, W, H);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);

    let sfb_count = renderer
        .layers_fx()
        .planner
        .dispositions
        .iter()
        .filter(|d| matches!(d, super::plan::Disposition::ScrollFadeBlur { .. }))
        .count();
    assert_eq!(
        sfb_count, 1,
        "only outer scroll viewport may take Disposition::ScrollFadeBlur: {:?}",
        renderer.layers_fx().planner.dispositions,
    );
    assert!(
        renderer
            .layers_fx()
            .planner
            .dispositions
            .iter()
            .any(|d| matches!(d, super::plan::Disposition::Render { .. })),
        "downgraded inner scroll_fade_blur must render offscreen to preserve its fade: {:?}",
        renderer.layers_fx().planner.dispositions,
    );

    let img = target.read(&gpu.device);
    let inner_top = pixel_at(&img, W, 100, 26);
    let inner_strip = pixel_at(&img, W, 100, 46);
    let inner_body = pixel_at(&img, W, 100, 80);
    assert!(inner_strip[0] > 70, "nested scroll_fade_blur content must remain visible inside outer strip: {inner_strip:?}");
    assert!(
        inner_top[0] + 40 < inner_strip[0],
        "nested scroll_fade_blur must preserve its own top fade: top={inner_top:?} lower={inner_strip:?}",
    );
    assert!(inner_body[0] > 230, "nested body in sharp interior must stay bright red: {inner_body:?}");
}

#[test]
fn scroll_fade_blur_gpu_child_custom_fade_stops_binds_on_frame_zero() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const W: u32 = 200;
    const H: u32 = 200;

    let pack_stops = |[(t1, a1), (t2, a2), (t3, a3)]: [(f32, f32); 3]| -> [f32; 2] {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 200.0).round() as u32;
        let lo = q(t1) | (q(a1) << 8) | (q(t2) << 16);
        let hi = q(a2) | (q(t3) << 8) | (q(a3) << 16);
        [lo as f32, hi as f32]
    };
    let opaque_stops = pack_stops([(0.25, 0.95), (0.5, 0.98), (0.75, 1.0)]);
    let zero_stops = pack_stops([(0.25, 0.0), (0.5, 0.0), (0.75, 0.0)]);

    let sfb = LayerScrollFadeBlurDraw::new(
        0,
        [0.0, 0.0, W as f32, H as f32],
        [
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge { strip_width_px: 64.0, sigma_edge_px: 4.0 },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("active top strip");

    let build_instances = |child_stops: [f32; 2]| -> Vec<Instance> {
        let mut outer = Instance::begin_layer(
            [0.0, 0.0, W as f32, H as f32],
            [0.0, 0.0, W as f32, H as f32],
            LayerSpec::default(),
        );
        outer.params[3] = LAYER_SCROLL_FADE_BLUR_PARAM;
        outer.uv = pack_u64_f32(sfb.state_hash);

        let child_clip = [20.0, 16.0, 180.0, 100.0];
        let mut child_open = Instance::begin_layer(
            [20.0, 16.0, 160.0, 84.0],
            child_clip,
            LayerSpec::default(),
        )
        .with_fade_stops(child_stops);
        child_open.fade = crate::render::pack_fade(
            [0.0, crate::render::STOP_FADE_BIAS + 40.0, 0.0, 0.0],
            child_clip,
            child_clip,
        );
        let child_rect = Instance {
            rect: [20.0, 16.0, 160.0, 84.0],
            fill: [0.0, 1.0, 0.0, 1.0],
            params: [0.0, crate::render::KIND_RECT, 0.0, 1.0],
            clip: crate::render::NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        };
        vec![outer, child_open, child_rect, Instance::end_layer(), Instance::end_layer()]
    };

    let target = Offscreen::new(&gpu.device, W, H);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();

    // Frame 0: frame-wide stops are opaque while child overrides with zero-alpha stops.
    let instances0 = build_instances(zero_stops);
    renderer.set_fade_stops(opaque_stops);
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&sfb));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances0, (W, H));
    let mut enc0 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc0, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut enc0);
    let _ = renderer.submit(&gpu.queue, enc0);
    let img0 = target.read(&gpu.device);
    let faded_px = pixel_at(&img0, W, 100, 32);
    let solid_px = pixel_at(&img0, W, 100, 80);
    assert!(
        faded_px[1] <= 15,
        "child with_fade_stops custom curve must bind on Frame 0 inside blurred strip: {faded_px:?}",
    );
    assert!(
        solid_px[1] > 230,
        "child body past its fade zone must stay solid green: {solid_px:?}",
    );

    // Frame 1: switching child's custom fade stops to opaque must update the blurred strip immediately.
    let instances1 = build_instances(opaque_stops);
    renderer.set_fade_stops(opaque_stops);
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&sfb));
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances1, (W, H));
    let mut enc1 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut enc1);
    let _ = renderer.submit(&gpu.queue, enc1);
    let img1 = target.read(&gpu.device);
    let updated_px = pixel_at(&img1, W, 100, 32);
    assert!(
        updated_px[1] > 180,
        "updating child custom fade_stops must refresh blurred strip: {updated_px:?}",
    );
}
