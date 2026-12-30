//! Unit tests for GPU presence-scale affine hoisting, turned+opacity layer folding guards,
//! hardware bilinear scoping, and retained-exit descendant exclusion.
use crate::render::Instance;
#[cfg(feature = "media")]
use crate::{NativeSurface, SurfaceFit};
use crate::{
    Color, Cx, El, Env, NativeView, RendererKind, Runtime, Spring, SpringPair,
    TextStyle, Transition, col, el, text,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn make_transition() -> Transition {
    Transition::opacity()
        .combined(Transition::scale(0.92))
        .springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.20, 0.0)))
}

#[test]
fn presence_scale_opacity_subtree_uses_single_affine_layer_with_invariant_inner_instances() {
    fn page_view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col()
            .key("root")
            .size(320.0, 240.0)
            .child(el().key("bg").absolute(0.0, 0.0).size(320.0, 240.0).fill(BLUE));
        if *open {
            root = root.child(
                col()
                    .key("detail")
                    .absolute(0.0, 0.0)
                    .size(320.0, 240.0)
                    .padding(16.0)
                    .gap(8.0)
                    .fill(RED)
                    .transition(
                        Transition::opacity()
                            .combined(Transition::scale(0.97))
                            .springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.20, 0.0))),
                    )
                    .child(text("Detail Page").key("title").font(TextStyle::new(16.0, 600.0)).color(Color::WHITE))
                    .child(el().key("btn").size(120.0, 36.0).fill(Color::WHITE).hit()),
            );
        }
        root
    }

    let mut rt = Runtime::new(false, page_view, (320.0, 240.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|open, _| *open = true);

    let mut first_inner: Option<Vec<Instance>> = None;
    let mut observed_frames = 0usize;
    let mut last_scale = 0.0f32;
    let mut last_opacity = 0.0f32;
    for step in 1..=12 {
        rt.frame(1.0 / 60.0);
        let detail = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("detail")).unwrap();
        if detail.opacity <= 0.01 || detail.opacity >= 0.99 || (detail.scale - 1.0).abs() <= 1e-4 {
            continue;
        }
        observed_frames += 1;
        let layer_starts: Vec<usize> = rt
            .instances
            .iter()
            .enumerate()
            .filter_map(|(idx, q)| (q.kind() == Some(crate::render::Kind::Layer)).then_some(idx))
            .collect();
        assert_eq!(layer_starts.len(), 1, "step {step}: opacity + presence scale must fold into ONE layer");
        let start = layer_starts[0];
        let end = rt.instances[start + 1..]
            .iter()
            .position(|q| q.kind() == Some(crate::render::Kind::LayerEnd))
            .map(|rel| start + 1 + rel)
            .expect("matching layer end");
        let marker = rt.instances[start];
        assert!(marker.is_affine_layer(), "step {step}: presence scale must emit affine layer");
        assert!(approx(marker.border[0], detail.scale, 1e-4), "step {step}: affine sx matches ElementInfo::scale");
        assert!(approx(marker.border[3], detail.scale, 1e-4), "step {step}: affine sy matches ElementInfo::scale");
        assert!(approx(marker.fill[3], detail.opacity, 1e-4), "step {step}: folded opacity matches ElementInfo::opacity");
        assert!(
            rt.instances[start + 1..end].iter().any(|q| q.kind() == Some(crate::render::Kind::Glyph)),
            "step {step}: text inside GPU-scaled presence layer stays on crisp glyph atlas",
        );

        let inner = rt.instances[start + 1..end].to_vec();
        if let Some(prev) = &first_inner {
            assert_eq!(
                inner.len(),
                prev.len(),
                "step {step}: inner instance count must stay invariant while opacity/scale animate",
            );
            for (k, (a, b)) in inner.iter().zip(prev.iter()).enumerate() {
                assert_eq!(
                    bytemuck::bytes_of(a),
                    bytemuck::bytes_of(b),
                    "step {step} inst {k}: inner instance bytes must be bit-identical across frames for LayerRenderSig reuse",
                );
            }
            assert!(
                (detail.scale - last_scale).abs() > 1e-4 || (detail.opacity - last_opacity).abs() > 1e-4,
                "step {step}: transition must actually advance between sampled frames",
            );
        } else {
            first_inner = Some(inner);
        }
        last_scale = detail.scale;
        last_opacity = detail.opacity;

        // Exact inverse-matrix hit testing on the scaled button inside the affine layer.
        let btn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("btn")).unwrap();
        assert!(approx(btn.scale, detail.scale, 1e-4), "child ElementInfo::scale reflects hoisted presence scale");
        let cx = btn.rect[0] + btn.rect[2] * 0.5;
        let cy = btn.rect[1] + btn.rect[3] * 0.5;
        assert!(rt.core().top_hit(cx, cy).is_some(), "step {step}: hit inside scaled button");
    }
    assert!(observed_frames >= 4, "must sample multiple animating transition frames, got {observed_frames}");

    // Settle completely: affine layer drops away and inner rects/glyphs sit at the exact same pixels.
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)),
        "settled detail page must emit zero isolated layers",
    );
    let inner_ref = first_inner.as_ref().unwrap();
    // Skip the background sibling rect at index 0.
    let settled_detail = &rt.instances[1..];
    assert_eq!(settled_detail.len(), inner_ref.len(), "settled inner instance count matches cached layer");
    for (k, (a, b)) in settled_detail.iter().zip(inner_ref.iter()).enumerate() {
        assert_eq!(
            bytemuck::bytes_of(a),
            bytemuck::bytes_of(b),
            "settled inst {k}: zero pixel jump between GPU-scaled layer and settled resting frame",
        );
    }

    // CPU renderer must stay off GPU affine layers (`NeedsGpu::TurnedLayer` avoidance).
    let mut cpu_rt = Runtime::new(false, page_view, (320.0, 240.0), Env::new(true, 1.0));
    cpu_rt.set_renderer_kind(RendererKind::Cpu);
    cpu_rt.frame(0.0);
    cpu_rt.update(|open, _| *open = true);
    cpu_rt.frame(2.0 / 60.0);
    assert!(
        cpu_rt.instances.iter().all(|q| !q.is_affine_layer()),
        "CPU renderer must not hoist presence scale onto GPU affine layer",
    );
}

#[test]
fn rotate_with_opacity_folds_into_single_layer() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("card")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .rotate(0.35)
                    .opacity(0.6)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let layers: Vec<&Instance> = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Layer)).collect();
    assert_eq!(layers.len(), 1, "rotate + opacity must fold into one isolated layer");
    assert!(approx(layers[0].fill[3], 0.6, 1e-4), "folded opacity preserved: {}", layers[0].fill[3]);
    assert!(layers[0].layer_transform().is_some(), "rotation transform preserved");
}

#[test]
fn turned_opacity_does_not_fold_across_rounded_clip_or_backdrop_effects() {
    // 1. Rounded clip: overlapping fills inside a turned + opaque rounded-clip group must keep
    //    their inner rounded-clip isolating layer so the completed group clips once.
    let mut rt_round = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("card")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .clip_rounded(12.0)
                    .rotate(0.35)
                    .opacity(0.6)
                    .child(el().size(80.0, 60.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_round.frame(0.0);
    let round_layers: Vec<&Instance> = rt_round.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Layer)).collect();
    assert_eq!(round_layers.len(), 2, "rounded clip must keep separate inner isolating layer");
    assert!(approx(round_layers[0].fill[3], 1.0, 1e-4), "outer turned layer must stay opaque");
    assert!(approx(round_layers[1].fill[3], 0.6, 1e-4), "inner rounded-clip layer carries opacity");
    assert_ne!(round_layers[1].fade[3], 0, "inner layer carries rounded clip corners");

    // 2. Backdrop blur: backdrop blur already received group opacity inside the turned layer, so
    //    folding opacity onto the outer turned layer would double-multiply alpha (0.5 * 0.5).
    let mut rt_blur = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("glass")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .backdrop_blur(8.0)
                    .rotate(0.35)
                    .opacity(0.5)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_blur.frame(0.0);
    let blur_layers: Vec<&Instance> = rt_blur.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Layer)).collect();
    assert_eq!(blur_layers.len(), 2, "backdrop_blur must not fold opacity onto outer turned layer");
    assert!(approx(blur_layers[0].fill[3], 1.0, 1e-4), "outer turned layer must stay opaque to avoid double alpha");
    assert!(approx(blur_layers[1].fill[3], 0.5, 1e-4), "inner opacity layer applies alpha once to children");

    // 3. Backdrop effect with `effect_applies_opacity(true)`: same no-double-alpha invariant.
    //    Include an overlapping box fill (matching `rt_blur` above) so `end_layer` keeps the
    //    inner opacity-only layer instead of folding a lone child primitive inline.
    let mut rt_fx = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("fx")
                    .absolute(40.0, 40.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .effect_backdrop(true)
                    .effect_applies_opacity(true)
                    .rotate(0.35)
                    .opacity(0.5)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_fx.frame(0.0);
    let fx_layers: Vec<&Instance> = rt_fx.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Layer)).collect();
    assert_eq!(fx_layers.len(), 2, "backdrop effect applying opacity must not fold onto outer turned layer");
    assert!(approx(fx_layers[0].fill[3], 1.0, 1e-4), "outer turned layer must stay opaque");
    assert!(approx(fx_layers[1].fill[3], 0.5, 1e-4), "inner layer carries opacity once");
}

#[test]
fn presence_scale_excludes_screen_text_native_view_native_surface_and_scopes_hw_bilinear() {
    // 1. Descendant with `screen_text(true)` must NOT hoist onto GPU affine layer.
    let mut rt_screen = Runtime::new(
        false,
        |open: &bool, _: &mut Cx<bool>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(text("Pinned").font(TextStyle::new(14.0, 500.0)).color(Color::WHITE).screen_text(true)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_screen.frame(0.0);
    rt_screen.update(|open, _| *open = true);
    rt_screen.frame(2.0 / 60.0);
    assert!(
        rt_screen.instances.iter().all(|q| !q.is_affine_layer()),
        "subtree with screen_text(true) descendant must not hoist presence scale onto GPU affine layer",
    );

    // 2. Descendant with OS `NativeView` must NOT hoist onto GPU affine layer.
    let nv = NativeView::new();
    let mut rt_nv = Runtime::new(
        (false, nv),
        |(open, nv): &(bool, NativeView), _: &mut Cx<(bool, NativeView)>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(el().key("host").size(80.0, 40.0).native_view(nv)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_nv.frame(0.0);
    rt_nv.update(|s, _| s.0 = true);
    rt_nv.frame(2.0 / 60.0);
    assert!(
        rt_nv.instances.iter().all(|q| !q.is_affine_layer()),
        "subtree with NativeView descendant must not hoist presence scale onto GPU affine layer",
    );

    // 3. Descendant with `NativeSurface` must NOT hoist onto GPU affine layer.
    #[cfg(feature = "media")]
    {
        let surf = NativeSurface::new();
        let mut rt_surf = Runtime::new(
            (false, surf),
            |(open, surf): &(bool, NativeSurface), _: &mut Cx<(bool, NativeSurface)>| {
                let mut root = col().key("root").size(240.0, 180.0);
                if *open {
                    root = root.child(
                        col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                            .child(el().key("video").size(80.0, 40.0).native_surface(surf, SurfaceFit::Fill)),
                    );
                }
                root
            },
            (240.0, 180.0),
            Env::new(true, 1.0),
        );
        rt_surf.frame(0.0);
        rt_surf.update(|s, _| s.0 = true);
        rt_surf.frame(2.0 / 60.0);
        assert!(
            rt_surf.instances.iter().all(|q| !q.is_affine_layer()),
            "subtree with NativeSurface descendant must not hoist presence scale onto GPU affine layer",
        );
    }

    // 4. Hardware bilinear flag (`fill[0] == 1.0`) is set ONLY on presence-scale turns, never on
    //    legacy `scale_xy` / `skew_xy` / `transform_matrix` affine layers.
    let mut rt_pres = Runtime::new(
        false,
        |open: &bool, _: &mut Cx<bool>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(RED).transition(make_transition())
                        .child(el().size(60.0, 30.0).fill(BLUE)),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_pres.frame(0.0);
    rt_pres.update(|open, _| *open = true);
    rt_pres.frame(2.0 / 60.0);
    let pres_marker = rt_pres.instances.iter().find(|q| q.is_affine_layer()).expect("presence scale affine layer");
    assert_eq!(pres_marker.fill[0], 1.0, "presence-scale affine turn opts into hardware bilinear");

    let mut rt_legacy = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().key("scaled").size(80.0, 60.0).fill(RED).scale_xy(1.2, 0.8)
                    .child(el().size(40.0, 30.0).fill(BLUE)),
            )
        },
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_legacy.frame(0.0);
    let legacy_marker = rt_legacy.instances.iter().find(|q| q.is_affine_layer()).expect("scale_xy affine layer");
    assert_eq!(legacy_marker.fill[0], 0.0, "legacy scale_xy affine layer stays on exact f32 sampling");
}

#[test]
fn exiting_screen_text_descendant_past_present_len_blocks_gpu_presence_scale() {
    let mut rt = Runtime::new(
        0u8,
        |mode: &u8, _: &mut Cx<u8>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *mode >= 1 {
                let mut panel = col()
                    .key("panel")
                    .size(200.0, 120.0)
                    .fill(RED)
                    .transition(make_transition())
                    .child(el().key("keep").size(40.0, 20.0).fill(BLUE));
                if *mode == 1 {
                    panel = panel.child(
                        text("Pinned")
                            .key("pinned")
                            .font(TextStyle::new(14.0, 500.0))
                            .color(Color::WHITE)
                            .screen_text(true)
                            .transition(Transition::opacity()),
                    );
                }
                root = root.child(panel);
            }
            root.child(el().key("after").size(20.0, 20.0).fill(BLUE))
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|mode, _| *mode = 1);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    // Remove the `screen_text` child while `panel` is still mid-presence-scale so `pinned`
    // stays alive as an exiting slot attached to `panel`.
    rt.update(|mode, _| *mode = 2);
    rt.frame(1.0 / 60.0);
    let panel = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("panel")).expect("panel");
    assert!(
        panel.opacity > 0.01 && panel.opacity < 0.99 && (panel.scale - 1.0).abs() > 1e-4,
        "panel must still be mid-presence-scale when pinned exits: opacity={}, scale={}",
        panel.opacity,
        panel.scale,
    );
    assert!(
        rt.core().tree.has_exiting(),
        "exiting screen_text child must remain in exiting slots",
    );
    assert!(
        rt.instances.iter().all(|q| !q.is_affine_layer()),
        "exiting screen_text descendant must block GPU presence-scale hoisting",
    );
}

#[test]
fn default_fade_revived_right_after_exit_starts_never_scales_or_emits_affine_layer() {
    fn view(second: &bool, _: &mut Cx<bool>) -> El {
        let key = if *second { "page-b" } else { "page-a" };
        col().size(320.0, 240.0).child(
            col()
                .key(key)
                .size(200.0, 100.0)
                .child(text(key).font(TextStyle::new(14.0, 400.0)).color(Color::WHITE))
                .child(text("second child").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
        )
    }

    for spatial in [false, true] {
        let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        for exit_dt in [0.0_f64, 0.0005, 0.001, 0.002] {
            let mut rt = Runtime::new(false, view, (320.0, 240.0), Env::new(true, 1.0));
            rt.set_system_reduced_motion(false);
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);

            rt.update(|second, _| *second = true);
            rt.frame(exit_dt);

            rt.update(|second, _| *second = false);
            for (step, dt) in std::iter::repeat_n(0.001_f64, 10)
                .chain(std::iter::repeat_n(1.0 / 60.0, 10))
                .enumerate()
            {
                rt.frame(dt);
                let tag = format!("spatial={spatial} exit_dt={exit_dt} step={step}");
                assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: strict PaintKeep mismatch");
                let page_a = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some("page-a") && !e.exiting)
                    .expect("revived page-a");
                assert_eq!(page_a.scale, 1.0, "{tag}: plain fade must never scale");
                assert!(
                    rt.instances.iter().all(|q| !q.is_affine_layer()),
                    "{tag}: plain fade must not emit an affine layer",
                );
            }
        }
    }
}
