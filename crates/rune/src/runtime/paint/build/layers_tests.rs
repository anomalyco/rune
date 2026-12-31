use super::{rounded_contains, trim_round_mask};
use crate::render::{CONTINUOUS_K, shader_consts, unpack_clip_radii};
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, row, text, text_input};

fn sd_continuous_oracle(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let [c0, c1, c2, c3] = shader_consts::CONTINUOUS_POLY;
    let e = CONTINUOUS_K * r;
    let qx = hx - px.abs();
    let qy = hy - py.abs();
    let vx = e - qx;
    let vy = e - qy;
    if vx <= 0.0 || vy <= 0.0 {
        return (-qx).max(-qy);
    }
    let u = vy.atan2(vx) * (4.0 / shader_consts::CONTINUOUS_PI) - 1.0;
    let u2 = u * u;
    vx.hypot(vy) - e * (c0 + u2 * (c1 + u2 * (c2 + c3 * u2)))
}

fn clip_alpha_oracle(px: f32, py: f32, rect: [f32; 4], radii: Option<[f32; 4]>) -> f32 {
    let mut a = (px - rect[0] + 0.5).clamp(0.0, 1.0)
        * (rect[2] - px + 0.5).clamp(0.0, 1.0)
        * (py - rect[1] + 0.5).clamp(0.0, 1.0)
        * (rect[3] - py + 0.5).clamp(0.0, 1.0);
    if a == 0.0 {
        return 0.0;
    }
    if let Some(radii) = radii
        && radii != [0.0; 4]
    {
        let hx = (rect[2] - rect[0]) * 0.5;
        let hy = (rect[3] - rect[1]) * 0.5;
        let x = px - rect[0] - hx;
        let y = py - rect[1] - hy;
        let r0 = if x > 0.0 {
            if y > 0.0 { radii[2] } else { radii[1] }
        } else if y > 0.0 {
            radii[3]
        } else {
            radii[0]
        };
        let m = hx.min(hy);
        let sd = if r0 < 0.0 {
            sd_continuous_oracle(x, y, hx, hy, (-r0).min(m))
        } else {
            let r = r0.min(m);
            let qx = x.abs() - hx + r;
            let qy = y.abs() - hy + r;
            qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - r
        };
        a *= (0.5 - sd).clamp(0.0, 1.0);
    }
    a
}

fn layer_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count()
}

#[test]
fn reopen_raised_layers_reuses_order_above_scratch() {
    struct S {
        fill: Live<Color>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(120.0, 120.0).clip_rounded(8.0).child(
            col().size(100.0, 100.0).child(
                col().size(80.0, 80.0).child(
                    el().key("raised").size(40.0, 40.0).live_fill(&s.fill).raise(),
                ),
            ),
        )
    }
    let mut rt = Runtime::new(S { fill: Live::new(Color::WHITE) }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let cap = rt.core().paint.order_above.capacity();
    assert!(cap > 0, "raised node warmed order_above scratch");
    assert!(rt.core().paint.order_above.is_empty(), "order_above cleared after build");

    for k in 0..5 {
        rt.state.fill.set(if k % 2 == 0 { Color::BLACK } else { Color::WHITE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.order_above.capacity(), cap, "frame {k}: order_above reused without realloc");
        assert!(rt.core().paint.order_above.is_empty(), "order_above stays cleared");
    }
}

#[test]
fn trim_round_mask_geometry_and_pixel_oracle() {
    let pane = [0.0, 0.0, 200.0, 200.0];

    // Diagonal clearance inside circular corner (padding 6 < radius 16).
    let mut clip = [6.0, 6.0, 194.0, 194.0];
    let mut round = Some((pane, [16.0; 4]));
    assert!(trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(clip, [6.0, 6.0, 194.0, 194.0]);
    assert_eq!(round, None);

    // Padding 5 touches the r=16 corner AA band and must stay unstripped.
    let mut clip = [5.0, 5.0, 195.0, 195.0];
    let mut round = Some((pane, [16.0; 4]));
    assert!(!trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, Some((pane, [16.0; 4])));

    // Continuous corner diagonal clearance via inscribed e = CONTINUOUS_K * r.
    let mut clip = [9.0, 9.0, 191.0, 191.0];
    let mut round = Some((pane, [-16.0; 4]));
    assert!(trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, None);

    // Partial corner trim: below header, above footer, left sidebar, bottom-right pane.
    for (cut, radii, want) in [
        ([0.0, 48.0, 200.0, 200.0], [16.0; 4], [0.0, 0.0, 16.0, 16.0]),
        ([0.0, 0.0, 200.0, 150.0], [16.0; 4], [16.0, 16.0, 0.0, 0.0]),
        ([0.0, 0.0, 80.0, 200.0], [16.0; 4], [16.0, 0.0, 0.0, 16.0]),
        ([80.0, 48.0, 200.0, 200.0], [16.0; 4], [0.0, 0.0, 16.0, 0.0]),
        ([0.0, 48.0, 200.0, 200.0], [-16.0; 4], [0.0, 0.0, -16.0, -16.0]),
    ] {
        let mut c = cut;
        let mut r = Some((pane, radii));
        assert!(!trim_round_mask(&mut c, &mut r, true));
        assert_eq!(r, Some((cut, want)), "cut={cut:?} radii={radii:?}");
        assert_eq!(c, cut);
    }

    // Non-uniform diagonal corners cleared individually.
    let mut clip = [12.0, 0.0, 100.0, 88.0];
    let mut round = Some(([0.0, 0.0, 100.0, 100.0], [12.0, 0.0, 12.0, 0.0]));
    assert!(trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, None);

    // Fractional trimmed edge with remaining non-zero corners is declined to avoid double-AA.
    let mut clip = [0.0, 48.5, 200.0, 200.0];
    let mut round = Some((pane, [16.0; 4]));
    assert!(!trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, Some((pane, [16.0; 4])));

    // Fractional clip clearing all corners strips cleanly (no `sd_rounded` runs).
    let mut clip = [8.5, 8.5, 191.5, 191.5];
    let mut round = Some((pane, [16.0; 4]));
    assert!(trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, None);

    // Non-exact packed mixed radius (uniform 12.3 -> mixed rounds to 12.5) and >254 saturation decline.
    for (mask, rad, cut) in [
        (pane, [12.3; 4], [0.0, 48.0, 200.0, 200.0]),
        ([0.0, 0.0, 800.0, 800.0], [300.0; 4], [0.0, 320.0, 800.0, 800.0]),
    ] {
        let mut c = cut;
        let mut r = Some((mask, rad));
        assert!(!trim_round_mask(&mut c, &mut r, true));
        assert_eq!(r, Some((mask, rad)));
    }

    // Continuous capsule narrowed so half_w < CONTINUOUS_K * r declines quadrant shift.
    let mut clip = [25.0, 0.0, 56.0, 32.0];
    let mut round = Some(([0.0, 0.0, 56.0, 32.0], [-16.0; 4]));
    assert!(!trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, Some(([0.0, 0.0, 56.0, 32.0], [-16.0; 4])));

    // Slice straight across top curved corner declines.
    let mut clip = [0.0, 6.0, 200.0, 200.0];
    let mut round = Some((pane, [16.0; 4]));
    assert!(!trim_round_mask(&mut clip, &mut round, true));
    assert_eq!(round, Some((pane, [16.0; 4])));

    // Pixel oracle across integer circular, continuous, and mixed trims.
    let cases = [
        ([0.0, 0.0, 48.0, 48.0], [12.0; 4], [0.0, 16.0, 48.0, 48.0]),
        ([0.0, 0.0, 48.0, 64.0], [-10.0; 4], [0.0, 20.0, 48.0, 64.0]),
        ([0.0, 0.0, 48.0, 48.0], [16.0; 4], [6.0, 6.0, 42.0, 42.0]),
        ([0.0, 0.0, 48.0, 48.0], [12.0, 0.0, 12.0, 0.0], [12.0, 0.0, 48.0, 36.0]),
        ([8.0, 8.0, 56.0, 40.0], [16.0; 4], [24.0, 0.0, 64.0, 48.0]),
    ];
    for (mask, radii, cut) in cases {
        let mut c = cut;
        let mut r = Some((mask, radii));
        trim_round_mask(&mut c, &mut r, true);
        assert_ne!(r, Some((mask, radii)), "expected trim/strip for mask={mask:?} cut={cut:?}");
        let (got_rect, got_radii) = r.map_or((c, None), |(mr, rr)| (mr, Some(rr)));
        for y in 0..64 {
            for x in 0..64 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let want = clip_alpha_oracle(px, py, cut, None) * clip_alpha_oracle(px, py, mask, Some(radii));
                let got = clip_alpha_oracle(px, py, got_rect, got_radii);
                assert!((want - got).abs() <= 1e-5, "mask={mask:?} cut={cut:?} ({x},{y}): {got} vs {want}");
            }
        }
    }
}

#[test]
fn rounded_contains_geometry_and_pixel_oracle() {
    let outer = ([0.0, 0.0, 200.0, 200.0], [16.0; 4]);
    assert!(rounded_contains(outer, outer));
    assert!(rounded_contains(outer, ([12.0, 60.0, 188.0, 100.0], [8.0; 4])));
    // Concentric r_in = r_out - padding.
    assert!(rounded_contains(outer, ([4.0, 4.0, 196.0, 196.0], [12.0; 4])));
    // Pill with r_in > r_out inset inside outer.
    assert!(rounded_contains(([0.0, 0.0, 200.0, 200.0], [12.0; 4]), ([4.0, 4.0, 196.0, 40.0], [18.0; 4])));
    // Flush top corners matching outer radius.
    assert!(rounded_contains(outer, ([0.0, 0.0, 200.0, 48.0], [16.0, 16.0, 8.0, 8.0])));
    // Continuous outer containing circular inner.
    assert!(rounded_contains(([0.0, 0.0, 200.0, 200.0], [-16.0; 4]), ([10.0, 10.0, 190.0, 190.0], [8.0; 4])));
    // Fractional inner strictly separated (>= 1 px) from fractional outer.
    assert!(rounded_contains(([0.25, 0.25, 200.25, 200.25], [16.0; 4]), ([10.5, 40.5, 189.5, 120.5], [8.0; 4])));

    // Rejections: overlapping arc, complementary corners, protrusion, close fractional edge, NaN.
    assert!(!rounded_contains(outer, ([4.0, 4.0, 196.0, 196.0], [2.0; 4])));
    assert!(!rounded_contains(outer, ([0.0, 4.0, 200.0, 196.0], [16.0; 4])));
    assert!(!rounded_contains(
        ([24.0, 20.0, 104.0, 76.0], [-16.0, -16.0, 0.0, 0.0]),
        ([24.0, 20.0, 104.0, 76.0], [0.0, 0.0, -16.0, -16.0]),
    ));
    assert!(!rounded_contains(([8.0, 8.0, 56.0, 40.0], [16.0; 4]), ([22.0, 0.0, 62.0, 48.0], [10.0; 4])));
    assert!(!rounded_contains(([0.25, 0.0, 200.0, 200.0], [16.0; 4]), ([0.5, 40.0, 180.0, 120.0], [8.0; 4])));
    assert!(!rounded_contains(outer, ([f32::NAN, 10.0, 100.0, 100.0], [8.0; 4])));

    // Pixel oracle for strictly contained nested pairs (circular, concentric, pill, continuous outer).
    let pairs = [
        (([0.0, 0.0, 48.0, 48.0], [16.0; 4]), ([4.0, 4.0, 44.0, 44.0], [12.0; 4])),
        (([0.0, 0.0, 48.0, 48.0], [12.0; 4]), ([4.0, 4.0, 44.0, 36.0], [16.0; 4])),
        (([0.0, 0.0, 48.0, 48.0], [-12.0; 4]), ([8.0, 8.0, 40.0, 40.0], [6.0; 4])),
        (([0.0, 0.0, 48.0, 48.0], [12.0, 0.0, 16.0, 4.0]), ([4.0, 4.0, 44.0, 40.0], [8.0, 2.0, 12.0, 4.0])),
    ];
    for (o, i) in pairs {
        assert!(rounded_contains(o, i), "expected containment for {o:?} vs {i:?}");
        for y in 0..48 {
            for x in 0..48 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let want = clip_alpha_oracle(px, py, o.0, Some(o.1)) * clip_alpha_oracle(px, py, i.0, Some(i.1));
                let got = clip_alpha_oracle(px, py, i.0, Some(i.1));
                assert!((want - got).abs() <= 1e-5, "o={o:?} i={i:?} ({x},{y}): {got} vs {want}");
            }
        }
    }
}

#[test]
fn scroll_viewport_inside_rounded_pane_skips_or_opens_layer_by_geometry() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR8: asserts raw Instance::clip/fade moved onto SpatialNode
    let run = |view: fn(&(), &mut Cx<()>) -> El| {
        let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    };

    // 1. Padded scroll viewport (padding 6 clears r=16 diagonally, outside old central strip).
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().absolute(6.0, 6.0).size(228.0, 188.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().size(228.0, 400.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0, "diagonally clear scroll viewport skips layer");
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(fill.clip, [6.0, 6.0, 234.0, 194.0]);
    assert_eq!(fill.fade[3], 0);

    // 2. Scroll viewport below header inherits trimmed bottom-only radii [0, 0, 16, 16].
    let rt = run(|_, _| {
        col().size(240.0, 200.0).clip_rounded(16.0)
            .child(el().size(240.0, 48.0))
            .child(
                col().size(240.0, 152.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(240.0, 400.0).fill(Color::WHITE)),
            )
    });
    assert_eq!(layer_count(&rt), 0, "scroll viewport below header skips layer");
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(fill.clip, [0.0, 48.0, 240.0, 200.0]);
    assert_eq!(unpack_clip_radii(fill.fade[3]), [0.0, 0.0, 16.0, 16.0]);

    // 3. Left sidebar keeps [16, 0, 0, 16].
    let rt = run(|_, _| {
        row().size(240.0, 200.0).clip_rounded(16.0).child(
            col().size(100.0, 200.0).clip_soft(0.0)
                .child(el().size(100.0, 200.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0, "left sidebar trims right corners without a layer");
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(unpack_clip_radii(fill.fade[3]), [16.0, 0.0, 0.0, 16.0]);

    // 4. Non-uniform diagonal clip_corners cleared individually.
    let rt = run(|_, _| {
        el().size(100.0, 100.0).clip_corners([12.0, 0.0, 12.0, 0.0]).child(
            el().absolute(12.0, 0.0).size(88.0, 88.0).clip_soft(0.0)
                .child(el().size(88.0, 88.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0, "diagonal non-uniform corners cleared without a layer");
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(fill.fade[3], 0);

    // 5. Scroll viewport slicing straight across top r=16 corner requires a layer.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().absolute(0.0, 6.0).size(240.0, 194.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().size(240.0, 400.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt) >= 1, "clip cutting through a rounded corner must open a layer");

    // 6. Continuous corners: below header trims to [0, 0, -16, -16]; y=20 (< 16 * K) isolates.
    let rt_clear = run(|_, _| {
        col().size(240.0, 200.0).continuous_corners().clip_rounded(16.0)
            .child(el().size(240.0, 48.0))
            .child(
                col().size(240.0, 152.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(240.0, 400.0).fill(Color::WHITE)),
            )
    });
    assert_eq!(layer_count(&rt_clear), 0);
    let fill = rt_clear.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(unpack_clip_radii(fill.fade[3]), [0.0, 0.0, -16.0, -16.0]);

    let rt_cut = run(|_, _| {
        el().size(240.0, 200.0).continuous_corners().clip_rounded(16.0).child(
            el().absolute(0.0, 20.0).size(240.0, 180.0).clip_soft(0.0)
                .child(el().size(240.0, 180.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt_cut) >= 1, "continuous corner extent reaches ~24.46 px");
}

#[test]
fn nested_rounded_clips_skip_layer_when_contained_and_isolate_on_overlap() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR8: asserts raw Instance::fade[3] moved onto SpatialNode
    let run = |view: fn(&(), &mut Cx<()>) -> El| {
        let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    };

    // Contained interior card.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().absolute(16.0, 60.0).size(208.0, 44.0).clip_rounded(8.0)
                .child(el().size(208.0, 44.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0);
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(fill.clip, [16.0, 60.0, 224.0, 104.0]);
    assert_eq!(unpack_clip_radii(fill.fade[3]), [8.0; 4]);

    // Concentric r_in = 12 inside r_out = 16 with 4 pt padding.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().absolute(4.0, 4.0).size(232.0, 192.0).clip_rounded(12.0)
                .child(el().size(232.0, 192.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0);

    // Pill r_in = 18 nested inside r_out = 12 with 4 pt padding.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(12.0).child(
            el().absolute(4.0, 4.0).size(232.0, 36.0).clip_rounded(18.0)
                .child(el().size(232.0, 36.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0);

    // Flush top header matching top corners [16, 16, 8, 8].
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().size(240.0, 48.0).clip_corners([16.0, 16.0, 8.0, 8.0])
                .child(el().size(240.0, 48.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0);

    // Zero-radius inner clip inside rounded parent strips both without opening a layer.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().absolute(20.0, 60.0).size(200.0, 60.0).clip_rounded(0.0)
                .child(el().size(200.0, 60.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0);
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(fill.fade[3], 0);

    // Tall rounded card partially scrolled off bottom of rounded scroll pane trims to [8, 8, 0, 0].
    let rt = run(|_, _| {
        col().size(240.0, 200.0).clip_rounded(16.0)
            .child(el().size(240.0, 48.0))
            .child(
                el().size(240.0, 152.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    el().absolute(16.0, 80.0).size(208.0, 140.0).clip_rounded(8.0)
                        .child(el().size(208.0, 140.0).fill(Color::WHITE)),
                ),
            )
    });
    assert_eq!(layer_count(&rt), 0);
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(unpack_clip_radii(fill.fade[3]), [8.0, 8.0, 0.0, 0.0]);

    // Continuous outer containing circular inner keeps inner's positive radii with zero layers.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).continuous_corners().clip_rounded(16.0).child(
            el().absolute(20.0, 60.0).size(200.0, 60.0).clip_rounded(8.0)
                .child(el().size(200.0, 60.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt), 0);
    let fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("fill");
    assert_eq!(unpack_clip_radii(fill.fade[3]), [8.0; 4]);

    // Overlapping small inner radius (pokes past outer r=16 corner) requires a layer.
    let rt = run(|_, _| {
        el().size(240.0, 200.0).clip_rounded(16.0).child(
            el().absolute(4.0, 4.0).size(232.0, 192.0).clip_rounded(2.0)
                .child(el().size(232.0, 192.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt) >= 1, "small inner radius poking past outer corner must isolate");

    // Protruding nested rounded clip requires a layer.
    let rt = run(|_, _| {
        el().child(
            el().absolute(8.0, 8.0).size(48.0, 32.0).clip_rounded(16.0).child(
                el().absolute(14.0, -8.0).size(40.0, 48.0).clip_rounded(10.0)
                    .child(el().size(100.0, 100.0).fill(Color::WHITE)),
            ),
        )
    });
    assert!(layer_count(&rt) >= 1, "protruding nested rounded clip must isolate");

    // Complementary non-uniform corners on the same box require a layer.
    let rt = run(|_, _| {
        el().size(80.0, 56.0).clip_corners([16.0, 16.0, 0.0, 0.0]).child(
            el().size(80.0, 56.0).clip_corners([0.0, 0.0, 16.0, 16.0])
                .child(el().size(80.0, 56.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt) >= 1, "complementary per-corner clips must isolate");
}

#[test]
fn truncated_and_single_line_text_inside_rounded_card_skip_layer_when_clear() {
    // 1. Narrow overflowing `truncate()` label clear of card corners skips layer; glyphs drop mask radii.
    let mut rt_clear = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 84.0).clip_rounded(12.0).fill(Color::BLACK).child(
                text("MMMMMMMM").font(TextStyle::new(20.0, 400.0)).color(Color::WHITE)
                    .absolute(40.0, 30.0).size(4.0, 24.0).truncate(),
            )
        },
        (120.0, 84.0),
        Env::new(true, 1.0),
    );
    rt_clear.frame(0.0);
    assert_eq!(layer_count(&rt_clear), 0, "clear overflowing truncate() label skips layer");
    let card_fill = rt_clear.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("card fill");
    assert_eq!(unpack_clip_radii(card_fill.fade[3]), [12.0; 4]);
    for g in rt_clear.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
        assert_eq!(g.fade[3], 0, "narrowed truncate_clip glyph must not receive recentered mask radii");
    }

    // 2. Narrow overflowing `truncate()` label touching top-left rounded corner isolates when glyphs overflow.
    let mut rt_corner = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 84.0).clip_rounded(16.0).child(
                text("MMMMMMMM").font(TextStyle::new(20.0, 400.0)).color(Color::WHITE)
                    .absolute(2.0, 2.0).size(4.0, 24.0).truncate(),
            )
        },
        (120.0, 84.0),
        Env::new(true, 1.0),
    );
    rt_corner.frame(0.0);
    if rt_corner.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
        assert!(layer_count(&rt_corner) >= 1, "overflowing truncate() touching corner must isolate");
    }

    // 3. `truncate_fade()` inside continuous-corner card clears via inscribed corner_extent arc.
    let mut rt_cont = Runtime::new(
        (),
        |_, _| {
            el().size(160.0, 80.0).continuous_corners().clip_rounded(16.0).child(
                text("MMMMMMMMMMMMMMMMMMMM").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)
                    .absolute(14.0, 24.0).size(120.0, 20.0).truncate_fade(),
            )
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_cont.frame(0.0);
    assert_eq!(layer_count(&rt_cont), 0, "truncate_fade clear of continuous corner arc skips layer");

    // 4. `single_line()` text input: overflowing clear, fitting clear, empty with placeholder, full-width flush, corner overlap.
    let mut rt_in_over = Runtime::new(
        TextEdit::new("MMMMMMMMMMMMMMMMMMMM"),
        |e, _| {
            el().size(160.0, 80.0).clip_rounded(12.0).child(
                text_input(e, TextStyle::new(14.0, 400.0)).single_line()
                    .absolute(20.0, 28.0).size(80.0, 24.0),
            )
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_in_over.frame(0.0);
    assert_eq!(layer_count(&rt_in_over), 0, "clear overflowing single_line input skips layer");
    for g in rt_in_over.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.clip != [0.0, 0.0, 160.0, 80.0]) {
        assert_eq!(g.fade[3], 0, "narrowed single_line glyph must not receive recentered mask radii");
    }

    let mut rt_in_fit = Runtime::new(
        TextEdit::new("hi"),
        |e, _| {
            el().size(160.0, 80.0).clip_rounded(12.0).child(
                text_input(e, TextStyle::new(14.0, 400.0)).single_line()
                    .absolute(20.0, 28.0).size(80.0, 24.0),
            )
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_in_fit.frame(0.0);
    assert_eq!(layer_count(&rt_in_fit), 0, "clear fitting single_line input skips layer");
    for g in rt_in_fit.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.clip == [0.0, 0.0, 160.0, 80.0]) {
        assert_eq!(unpack_clip_radii(g.fade[3]), [12.0; 4], "un-narrowed glyph retains ancestor mask radii");
    }

    let mut rt_in_placeholder = Runtime::new(
        TextEdit::default(),
        |e, _| {
            el().size(160.0, 80.0).clip_rounded(12.0).child(
                text_input(e, TextStyle::new(14.0, 400.0)).single_line()
                    .placeholder("MMMMMMMMMMMMMMMMMMMM", Color::WHITE)
                    .absolute(20.0, 28.0).size(80.0, 24.0),
            )
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_in_placeholder.frame(0.0);
    assert_eq!(layer_count(&rt_in_placeholder), 0, "clear single_line placeholder skips layer");

    let mut rt_in_flush = Runtime::new(
        TextEdit::new("MMMMMMMMMMMMMMMMMMMM"),
        |e, _| {
            el().size(120.0, 32.0).clip_rounded(12.0).child(
                text_input(e, TextStyle::new(14.0, 400.0)).single_line().size(120.0, 32.0),
            )
        },
        (120.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_in_flush.frame(0.0);
    assert_eq!(layer_count(&rt_in_flush), 0, "full-width single_line matching mask skips layer");
    for g in rt_in_flush.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
        assert_eq!(unpack_clip_radii(g.fade[3]), [12.0; 4]);
    }

    let mut rt_in_corner = Runtime::new(
        TextEdit::new("MMMMMMMMMMMM"),
        |e, _| {
            el().size(80.0, 40.0).clip_rounded(20.0).child(
                text_input(e, TextStyle::new(28.0, 700.0)).single_line()
                    .absolute(8.0, 0.0).size(64.0, 40.0),
            )
        },
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_in_corner.frame(0.0);
    if rt_in_corner.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
        assert!(layer_count(&rt_in_corner) >= 1, "single_line input touching rounded corner must isolate");
    }
}

#[test]
fn form_window_with_rounded_pane_scroll_cards_and_labels_opens_zero_layers() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let mut list = col().w_full().px(16.0).py(12.0).gap(8.0);
        for i in 0..12 {
            list = list.child(
                row()
                    .size(388.0, 40.0)
                    .px(10.0)
                    .py(4.0)
                    .gap(6.0)
                    .clip_rounded(8.0)
                    .fill(Color { r: 0.14, g: 0.16, b: 0.2, a: 1.0 })
                    .child(el().size(20.0, 16.0).clip_rounded(6.0).fill(Color::WHITE))
                    .child(
                        text(format!("Very long setting row label #{i:02} that truncates"))
                            .font(TextStyle::new(12.0, 400.0))
                            .w(120.0)
                            .truncate(),
                    )
                    .child(
                        text(format!("Overflowing fade badge text #{i:02}"))
                            .font(TextStyle::new(12.0, 400.0))
                            .w(60.0)
                            .truncate_fade(),
                    )
                    .child(
                        text_input(edit, TextStyle::new(12.0, 400.0))
                            .single_line()
                            .size(80.0, 20.0),
                    ),
            );
        }
        col().size(420.0, 420.0).clip_rounded(16.0)
            .child(el().size(420.0, 44.0).fill(Color { r: 0.1, g: 0.11, b: 0.14, a: 1.0 }))
            .child(
                col().size(420.0, 376.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
    }
    for scale in [1.0, 2.0] {
        let mut rt = Runtime::new(
            TextEdit::new("long-form-field-value-that-overflows"),
            view,
            (420.0, 420.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        assert_eq!(layer_count(&rt), 0, "scale={scale}: form window should open zero KIND_LAYER scopes");
    }
}

#[test]
fn empty_fractional_clip_emits_no_layers_or_rects_for_isolated_turned_or_cached_children() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        el().size(120.0, 120.0)
            .child(
                el().absolute(10.4, 20.4)
                    .size(0.0, 0.0)
                    .clip_soft(0.0)
                    .child(el().size(40.0, 40.0).fill(red))
                    .child(el().size(40.0, 40.0).opacity(0.5).fill(red))
                    .child(el().size(40.0, 40.0).clip_rounded(8.0).fill(red))
                    .child(el().size(40.0, 40.0).rotate(0.4).fill(red))
                    .child(el().size(40.0, 40.0).cache().fill(red)),
            )
            .child(
                el().absolute(10.4, 20.4)
                    .size(0.0, 0.0)
                    .clip_rounded(8.0)
                    .child(el().size(40.0, 40.0).fill(red)),
            )
    }

    for scale in [1.0, 1.5] {
        let mut rt = Runtime::new((), view, (120.0, 120.0), Env::new(true, scale));
        rt.frame(0.0);
        assert_eq!(layer_count(&rt), 0, "scale={scale}: empty fractional clip must emit zero KIND_LAYER scopes");
        let rect_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).count();
        assert_eq!(rect_count, 0, "scale={scale}: empty fractional clip must emit zero KIND_RECT instances");
    }
}

#[test]
fn bordered_rounded_card_with_covering_child_clip_corners_skips_layer() {
    let run_scaled = |scale: f32, view: fn(&(), &mut Cx<()>) -> El| {
        let mut rt = Runtime::new((), view, (300.0, 144.0), Env::new(true, scale));
        rt.frame(0.0);
        rt
    };

    // 1 px bordered clip_rounded(16) card with split top/bottom clip_corners rows.
    let rt1 = run_scaled(1.0, |_, _| {
        col().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0)
            .child(
                el().size(300.0, 72.0).clip_corners([16.0, 16.0, 0.0, 0.0])
                    .child(el().size(300.0, 72.0).fill(Color::WHITE)),
            )
            .child(
                el().size(300.0, 72.0).clip_corners([0.0, 0.0, 16.0, 16.0])
                    .child(el().size(300.0, 72.0).fill(Color::WHITE)),
            )
    });
    assert_eq!(layer_count(&rt1), 0, "1 px bordered card with matching row clip_corners skips layer");
    let top_fill = rt1.instances.iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect == [0.0, 0.0, 300.0, 72.0])
        .expect("top row fill");
    assert_eq!(top_fill.clip, [1.0, 1.0, 299.0, 72.0]);
    assert_eq!(unpack_clip_radii(top_fill.fade[3]), [15.0, 15.0, 0.0, 0.0]);
    let bot_fill = rt1.instances.iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect == [0.0, 72.0, 300.0, 72.0])
        .expect("bottom row fill");
    assert_eq!(bot_fill.clip, [1.0, 72.0, 299.0, 143.0]);
    assert_eq!(unpack_clip_radii(bot_fill.fade[3]), [0.0, 0.0, 15.0, 15.0]);

    // 2 px border and 2x HiDPI stay unisolated.
    let rt2 = run_scaled(1.0, |_, _| {
        col().size(300.0, 144.0).border(2.0, Color::BLACK).clip_rounded(16.0)
            .child(
                el().size(300.0, 72.0).clip_corners([16.0, 16.0, 0.0, 0.0])
                    .child(el().size(300.0, 72.0).fill(Color::WHITE)),
            )
            .child(
                el().size(300.0, 72.0).clip_corners([0.0, 0.0, 16.0, 16.0])
                    .child(el().size(300.0, 72.0).fill(Color::WHITE)),
            )
    });
    assert_eq!(layer_count(&rt2), 0, "2 px bordered card with matching row clip_corners skips layer");

    let rt_hidpi = run_scaled(2.0, |_, _| {
        col().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0)
            .child(
                el().size(300.0, 72.0).clip_corners([16.0, 16.0, 0.0, 0.0])
                    .child(el().size(300.0, 72.0).fill(Color::WHITE)),
            )
            .child(
                el().size(300.0, 72.0).clip_corners([0.0, 0.0, 16.0, 16.0])
                    .child(el().size(300.0, 72.0).fill(Color::WHITE)),
            )
    });
    assert_eq!(layer_count(&rt_hidpi), 0, "2x HiDPI bordered card skips layer");

    // Single-row full-height clip_corners([16; 4]), concentric r_child = 12, and asymmetric border_sides.
    let rt_full = run_scaled(1.0, |_, _| {
        el().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 144.0).clip_corners([16.0; 4])
                .child(el().size(300.0, 144.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt_full), 0, "full-height clip_corners([16; 4]) skips layer");

    let rt_r12 = run_scaled(1.0, |_, _| {
        el().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 144.0).clip_corners([12.0; 4])
                .child(el().size(300.0, 144.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt_r12), 0, "covering child radius 12 skips layer");

    let rt_asym = run_scaled(1.0, |_, _| {
        el().size(300.0, 144.0).border_sides([2.0, 1.0, 1.0, 1.0], Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 144.0).clip_corners([16.0; 4])
                .child(el().size(300.0, 144.0).fill(Color::WHITE)),
        )
    });
    assert_eq!(layer_count(&rt_asym), 0, "asymmetric border_sides([2, 1, 1, 1]) skips layer");

    // Negative cases: tighter child radius 20, extra inner rounded corners [16, 16, 8, 8], and drop_shadow.
    let rt_r20 = run_scaled(1.0, |_, _| {
        el().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 144.0).clip_corners([20.0; 4])
                .child(el().size(300.0, 144.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt_r20) >= 1, "child radius 20 cutting deeper than outer must isolate");

    let rt_inner_r = run_scaled(1.0, |_, _| {
        col().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 72.0).clip_corners([16.0, 16.0, 8.0, 8.0])
                .child(el().size(300.0, 72.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt_inner_r) >= 1, "child clip_corners([16, 16, 8, 8]) must isolate");

    let rt_shadow = run_scaled(1.0, |_, _| {
        el().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 144.0).clip_corners([16.0; 4])
                .drop_shadow(0.0, 4.0, 8.0, Color::BLACK)
                .child(el().size(300.0, 144.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt_shadow) >= 1, "child with drop_shadow must isolate");

    let rt_bordered_child = run_scaled(1.0, |_, _| {
        el().size(300.0, 144.0).border(1.0, Color::BLACK).clip_rounded(16.0).child(
            el().size(300.0, 144.0).border(6.0, Color::BLACK).clip_corners([12.0; 4])
                .child(el().size(300.0, 144.0).fill(Color::WHITE)),
        )
    });
    assert!(layer_count(&rt_bordered_child) >= 1, "bordered child must stay isolated so grandchild clip uses child's own mask");
}

#[test]
fn empty_raised_elements_under_rounded_clip_emit_no_layers() {
    fn empty_view(_: &(), _: &mut Cx<()>) -> El {
        let handles = (0..4).map(|_| {
            row().size(80.0, 28.0).child(el().absolute(0.0, 0.0).size(8.0, 28.0).raise())
        });
        col().size(400.0, 300.0).clip_rounded(16.0).fill(Color::BLACK).child(
            col().size(360.0, 260.0).clip_rounded(8.0).child(row().children(handles)),
        )
    }
    let mut rt = Runtime::new((), empty_view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(layer_count(&rt), 0, "empty raised handles under rounded clips must fold away");

    fn filled_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 300.0).clip_rounded(16.0).fill(Color::BLACK).child(
            el().absolute(0.0, 0.0).size(8.0, 28.0).fill(Color::WHITE).raise(),
        )
    }
    let mut rt_filled = Runtime::new((), filled_view, (400.0, 300.0), Env::new(true, 2.0));
    rt_filled.frame(0.0);
    assert!(layer_count(&rt_filled) >= 1, "drawn raised element keeps its rounded-clip scope");
}
