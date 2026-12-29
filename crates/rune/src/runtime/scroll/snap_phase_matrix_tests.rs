use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollPos, ScrollSpec, col, el, text};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Default,
    NoBoxSnap,
    SameFooter,
    Replace,
    Append,
    GrowFooter,
    GrowFooterAndPad,
    GrowFooterAndPadNoBoxSnap,
    Animated,
    ZoomBefore,
    ZoomWith,
    Instant,
    ScaledLabel,
    RotatedLabel,
    NestedOuter,
    NestedInner,
    NestedBoth,
    Detached,
}

#[derive(Clone, Copy)]
struct Config {
    case: Case,
    scale: f32,
    inset: f32,
    delta: f32,
}

#[derive(Clone, Copy, Default)]
struct Shape {
    outer: f32,
    inner: f32,
    footer: f32,
    replaced: bool,
    append: bool,
    pad: f32,
}

struct State {
    cfg: Config,
    shape: Shape,
    scroll: Rc<Cell<Option<ScrollPos>>>,
    inner_scroll: Rc<Cell<Option<ScrollPos>>>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    use Case::*;
    let Config { case, inset, .. } = s.cfg;
    let p = s.shape;
    let title = col()
        .key("title")
        .w_full()
        .h(28.)
        .child(text("Fixed title").key("ink").absolute(0., inset));
    let title = match case {
        NoBoxSnap | GrowFooterAndPadNoBoxSnap => title.pixel_snap(false),
        ScaledLabel => title.scale(1.025),
        RotatedLabel => title.rotate(0.02),
        _ => title,
    };
    let stack = || {
        let rows = col().w_full().growth(GrowthSpec::default());
        if case == Animated { rows } else { rows.instant_changes() }
    };
    let title = if matches!(case, NestedOuter | NestedInner | NestedBoth) {
        let inner_scroll = s.inner_scroll.clone();
        col()
            .key("inner")
            .w_full()
            .h(165.)
            .scroll(ScrollSpec::stick_bottom())
            .on_scroll_offset(move |p| inner_scroll.set(Some(p)))
            .child(stack().pb(33.3).child(el().key("inner-before").h(230. + p.inner)).child(title))
    } else {
        title
    };
    let spacer = el().key("spacer").h(300. + p.outer);
    let spacer = if case == Detached { spacer.no_scroll_anchor() } else { spacer };
    let mut rows = stack().pb(43.90625 + p.pad).child(spacer).child(title);
    if p.footer > 0. {
        rows = rows.child(el().key(if p.replaced { "new-footer" } else { "footer" }).h(p.footer));
    }
    if p.append {
        rows = rows.child(el().key("appended").h(11.25));
    }
    let scroll = s.scroll.clone();
    let viewport = col()
        .key("outer")
        .size(300., 310.)
        .scroll(ScrollSpec::stick_bottom())
        .on_scroll_offset(move |p| scroll.set(Some(p)));
    let viewport = if case == Detached { viewport.scroll_anchor() } else { viewport };
    col().size(300., 420.).pt(40.25).child(viewport.child(rows))
}

fn start(cfg: Config, shape: Shape) -> Runtime<State> {
    use Case::*;
    let scale = if matches!(cfg.case, ZoomBefore | ZoomWith) { 1.6 } else { cfg.scale };
    let mut rt = Runtime::new(
        State { cfg, shape, scroll: Rc::default(), inner_scroll: Rc::default() },
        view,
        (300., 420.),
        Env::new(true, scale),
    );
    rt.frame(0.);
    if cfg.case == Detached {
        rt.update(|_, tx| tx.scroll_to_y("outer", 290.));
        for _ in 0..90 {
            rt.frame(1. / 120.);
        }
    }
    rt
}

#[derive(Debug)]
struct Sample {
    offset: f64,
    max: f64,
    target_y: f64,
    screen_y: f32,
    spacer_h: f32,
    glyphs: Vec<f32>,
}

fn sample(rt: &Runtime<State>) -> Sample {
    let pinned = rt.state.cfg.case != Case::Detached;
    let outer = rt.state.scroll.get().unwrap();
    assert_eq!(rt.scroll_pinned("outer"), Some(pinned));
    if pinned {
        assert!((outer.offset[1] - outer.max[1]).abs() < 0.001);
    } else {
        assert!(outer.max[1] - outer.offset[1] > 10.);
    }
    let inner = rt.state.inner_scroll.get().map_or(0., |p| {
        assert_eq!(rt.scroll_pinned("inner"), Some(true));
        assert!((p.offset[1] - p.max[1]).abs() < 0.001);
        f64::from(p.offset[1])
    });
    let els = rt.elements();
    let ink = els.iter().find(|e| e.key.as_deref() == Some("ink")).unwrap();
    let spacer = els.iter().find(|e| e.key.as_deref() == Some("spacer")).unwrap();
    assert!(ink.rect[3] > 0. && ink.visible[3] >= ink.rect[3] - 0.01);
    let nodes = rt.spatial_nodes();
    let glyphs: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
        .map(|q| q.rect[1] + nodes.get(usize::from(q.spatial_id())).map_or(0.0, |n| n.offset[1]))
        .collect();
    assert_eq!(glyphs.len(), 10, "the label must remain painted: {ink:?}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    Sample {
        offset: f64::from(outer.offset[1]) + inner,
        max: f64::from(outer.max[1]),
        target_y: f64::from(ink.target[1]),
        screen_y: ink.rect[1],
        spacer_h: spacer.rect[3],
        glyphs,
    }
}

fn run(cfg: Config) -> usize {
    use Case::*;
    let c = cfg.case;
    let footer = match c {
        SameFooter | Replace | Append | GrowFooter | GrowFooterAndPad
        | GrowFooterAndPadNoBoxSnap => 18.,
        _ => 0.,
    };
    let init = Shape { footer, ..Shape::default() };
    let (mut a, mut b) = (start(cfg, init), start(cfg, init));
    if c == ZoomBefore {
        for rt in [&mut a, &mut b] {
            rt.set_viewport((300., 420.), cfg.scale);
            rt.frame(0.);
        }
    }
    let initial = sample(&a);
    assert_eq!(initial.glyphs, sample(&b).glyphs);
    let extra_pad =
        if matches!(c, GrowFooterAndPad | GrowFooterAndPadNoBoxSnap) { 1.5 } else { 0. };
    let shared = Shape {
        footer: footer
            + if matches!(c, GrowFooter | GrowFooterAndPad | GrowFooterAndPadNoBoxSnap) {
                11.25
            } else {
                0.
            },
        replaced: c == Replace,
        append: c == Append,
        pad: extra_pad,
        ..init
    };
    let tail_delta = shared.footer - init.footer + extra_pad + if shared.append { 11.25 } else { 0. };
    let mut count = 0;
    for open in [true, false] {
        let delta = if open { cfg.delta } else { 0. };
        a.update(move |s, _| s.shape = shared);
        b.update(move |s, _| {
            s.shape = Shape {
                outer: if c == NestedInner { 0. } else { delta },
                inner: if matches!(c, NestedInner | NestedBoth) { delta } else { 0. },
                ..shared
            }
        });
        if c == ZoomWith && open {
            for rt in [&mut a, &mut b] {
                rt.set_viewport((300., 420.), cfg.scale);
            }
        }
        let last = if c == Animated { 119 } else { 0 };
        let mut compared = 0;
        let mut first = None;
        for frame in 0..=last {
            let dt = if frame == 0 { 0. } else { 1. / 120. };
            a.frame(dt);
            b.frame(dt);
            let (x, y) = (sample(&a), sample(&b));
            let expected = f64::from(delta) * if c == NestedBoth { 2. } else { 1. };
            let offset_delta = y.offset - x.offset;
            if c == Animated {
                let landed = (y.spacer_h - x.spacer_h - delta).abs() * cfg.scale < 0.04;
                if frame != last && !landed {
                    continue;
                }
                assert!(landed, "spacer did not land");
            }
            assert_eq!(a.input_scale(), cfg.scale);
            assert_eq!(a.input_scale(), b.input_scale());
            assert!((x.offset - initial.offset - f64::from(tail_delta)).abs() < 0.001);
            assert!(
                (offset_delta - expected).abs() < 0.001,
                "{c:?}: bad scroll delta: {offset_delta} vs {expected}"
            );
            assert!(
                ((y.target_y - x.target_y) - offset_delta).abs() < 0.001,
                "{c:?}: not a compensated reflow"
            );
            let box_delta_px = (y.screen_y - x.screen_y).abs() * cfg.scale;
            if frame != last && box_delta_px >= 0.04 {
                continue;
            }
            assert!(box_delta_px < 0.04, "{c:?}: box moved substantially");
            if tail_delta > 0. {
                for (before, after) in initial.glyphs.iter().zip(&x.glyphs) {
                    assert!((after - before + tail_delta * cfg.scale).abs() <= 1.);
                }
            } else if c == ZoomWith {
                assert_ne!(x.glyphs, initial.glyphs, "the control must render at the new scale");
            } else {
                assert_eq!(x.glyphs, initial.glyphs, "the control must remain stationary");
            }
            compared += 1;
            if x.glyphs != y.glyphs {
                count += 1;
                let dy: Vec<_> = x.glyphs.iter().zip(&y.glyphs).map(|(a, b)| b - a).collect();
                first.get_or_insert((frame, x.screen_y, y.screen_y, x.glyphs[0], y.glyphs[0], dy));
            }
            if frame == last {
                println!(
                    "{c:?} open={open} compared={compared} glyph_y={}/{} offsets={:.6}/{:.6} max={:.6}/{:.6} control_dy={} first_mismatch={first:?}",
                    x.glyphs[0],
                    y.glyphs[0],
                    x.offset,
                    y.offset,
                    x.max,
                    y.max,
                    x.glyphs[0] - initial.glyphs[0]
                );
            }
        }
    }
    count
}

#[test]
fn compensated_pinned_reflow_must_not_add_glyph_motion() {
    use Case::*;
    let mut failed = Vec::new();
    for case in [
        Default,
        NoBoxSnap,
        SameFooter,
        Replace,
        Append,
        GrowFooter,
        GrowFooterAndPad,
        GrowFooterAndPadNoBoxSnap,
        Animated,
        ZoomBefore,
        ZoomWith,
        Instant,
        ScaledLabel,
        RotatedLabel,
        NestedOuter,
        NestedInner,
        NestedBoth,
    ] {
        let (scale, inset, delta) = match case {
            Default | NoBoxSnap | GrowFooterAndPadNoBoxSnap | RotatedLabel => (1.8, 4.157986, 8.375),
            NestedOuter | NestedInner | NestedBoth => (1.25, 3.90625 + 51. / (64. * 1.25), 394.),
            _ => (1.8, 3.90625, 8.375),
        };
        let n = run(Config { case, scale, inset, delta });
        if n != 0 {
            failed.push((case, n));
        }
    }
    assert!(failed.is_empty(), "cases with extra glyph movement (case, frames): {failed:?}");
}

#[test]
fn compensated_pinned_reflow_keeps_detached_reading_anchor() {
    let cfg = Config { case: Case::Detached, scale: 1.8, inset: 3.90625, delta: 8.375 };
    let mut rt = start(cfg, Shape { footer: 280., ..Shape::default() });
    let before = sample(&rt);
    assert!((before.offset - 290.).abs() < 0.001);
    for outer in [cfg.delta, 0.] {
        rt.update(move |s, _| s.shape.outer = outer);
        for _ in 0..120 {
            rt.frame(1. / 120.);
            let after = sample(&rt);
            assert!((after.screen_y - before.screen_y).abs() * cfg.scale < 0.04);
            assert_eq!(after.glyphs, before.glyphs);
        }
        let after = sample(&rt);
        assert!((after.max - before.max - f64::from(outer)).abs() < 0.001);
        assert!(
            (after.offset - before.offset - f64::from(outer)).abs() * f64::from(cfg.scale) < 0.04
        );
    }
}

#[test]
fn compensated_pinned_reflow_sweep_across_scales_and_subpixel_insets() {
    use Case::*;
    let scales = [1.1f32, 1.25, 1.3333334, 1.5, 1.6, 1.75, 1.8, 1.98, 2.25, 2.3];
    let cases = [
        (Default, 8.375f32),
        (NoBoxSnap, 8.375),
        (GrowFooterAndPadNoBoxSnap, 8.375),
        (ZoomWith, 8.375),
        (ScaledLabel, 8.375),
        (RotatedLabel, 8.375),
        (NestedBoth, 394.0),
    ];
    let mut failed = Vec::new();
    for &scale in &scales {
        for step in 0..16 {
            let inset = if step == 0 {
                4.157986
            } else {
                3.90625 + (step as f32) / (16.0 * scale)
            };
            for &(case, delta) in &cases {
                if case == ZoomWith && (scale - 1.6).abs() < 1e-4 {
                    continue;
                }
                let n = run(Config { case, scale, inset, delta });
                if n != 0 {
                    failed.push((case, scale, inset, n));
                }
            }
        }
    }
    assert!(failed.is_empty(), "sweep failures (case, scale, inset, frames): {failed:?}");
}

#[test]
fn pixel_snap_false_keeps_unquantized_fill_edges_while_cancelling_reflow() {
    use crate::Color;

    struct St {
        extra: f32,
        inset: f32,
    }
    fn v(s: &St, _: &mut Cx<St>) -> El {
        let rows = col()
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .pb(43.90625)
            .child(el().key("sp").h(300.0 + s.extra))
            .child(
                col()
                    .key("card")
                    .w_full()
                    .h(28.0)
                    .pixel_snap(false)
                    .child(
                        el().key("chip")
                            .size(40.0, 10.0)
                            .fill(Color::WHITE)
                            .absolute(0.0, s.inset),
                    ),
            );
        col()
            .size(300.0, 420.0)
            .pt(40.25)
            .child(col().key("vp").size(300.0, 310.0).scroll(ScrollSpec::stick_bottom()).child(rows))
    }
    let inset = 4.157986f32;
    let scale = 1.8f32;
    let (mut a, mut b) = (
        Runtime::new(St { extra: 0.0, inset }, v, (300.0, 420.0), Env::new(true, scale)),
        Runtime::new(St { extra: 0.0, inset }, v, (300.0, 420.0), Env::new(true, scale)),
    );
    a.frame(0.0);
    b.frame(0.0);
    let chip_y = |rt: &Runtime<St>| {
        rt.instances
            .iter()
            .find(|q| q.kind() == Some(crate::render::Kind::Rect) && (q.rect[2] - 40.0 * scale).abs() < 1.0)
            .map(|q| q.rect[1])
            .unwrap()
    };
    let y0 = chip_y(&a);
    // Must stay off the 1/64 px quantized grid (not rounded by box snapping).
    assert!(
        (y0 * 64.0 - (y0 * 64.0).round()).abs() > 1e-3,
        "pixel_snap(false) box edge was unexpectedly quantized: {y0}"
    );
    b.update(|s, _| s.extra = 8.375);
    a.frame(0.0);
    b.frame(0.0);
    let (ya, yb) = (chip_y(&a), chip_y(&b));
    assert_eq!(ya, y0);
    assert!(
        (ya - yb).abs() < 1e-4,
        "pixel_snap(false) fill drifted across compensated reflow: {ya} vs {yb}"
    );
    assert_eq!(a.paint_keep_mismatches(), 0);
    assert_eq!(b.paint_keep_mismatches(), 0);
}

#[test]
fn combined_animated_scaled_rotated_and_zoom_reflow_stay_locked() {
    #[derive(Clone, Copy)]
    struct Combo {
        animated: bool,
        no_snap: bool,
        scale_label: bool,
        rotate_label: bool,
        zoom_with: bool,
        nested: bool,
        outer_scale: bool,
    }
    struct St {
        c: Combo,
        extra: f32,
        inset: f32,
    }
    fn v(s: &St, _: &mut Cx<St>) -> El {
        let mut title = col()
            .key("title")
            .w_full()
            .h(28.0)
            .child(text("Fixed title").key("ink").absolute(0.0, s.inset));
        if s.c.no_snap {
            title = title.pixel_snap(false);
        }
        if s.c.scale_label {
            title = title.scale(1.025);
        }
        if s.c.rotate_label {
            title = title.rotate(0.02);
        }
        let stack = || {
            let r = col().w_full().growth(GrowthSpec::default());
            if s.c.animated { r } else { r.instant_changes() }
        };
        let body = if s.c.nested {
            col()
                .key("inner")
                .w_full()
                .h(165.0)
                .scroll(ScrollSpec::stick_bottom())
                .child(stack().pb(33.3).child(el().key("ib").h(230.0 + s.extra)).child(title))
        } else {
            title
        };
        let rows = stack().pb(43.90625).child(el().key("sp").h(300.0 + s.extra)).child(body);
        let mut vp = col().key("outer").size(300.0, 310.0).scroll(ScrollSpec::stick_bottom()).child(rows);
        if s.c.outer_scale {
            vp = vp.scale(1.025);
        }
        col().size(300.0, 420.0).pt(40.25).child(vp)
    }
    let glyphs = |rt: &Runtime<St>| -> Vec<f32> {
        rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).map(|q| q.rect[1]).collect()
    };
    let combos = [
        (Combo { animated: true, no_snap: true, scale_label: false, rotate_label: false, zoom_with: false, nested: false, outer_scale: false }, 1.8f32, 4.157986f32, 8.375f32),
        (Combo { animated: true, no_snap: false, scale_label: true, rotate_label: false, zoom_with: false, nested: false, outer_scale: false }, 1.8, 3.90625, 8.375),
        (Combo { animated: true, no_snap: false, scale_label: false, rotate_label: true, zoom_with: false, nested: false, outer_scale: false }, 1.8, 4.157986, 8.375),
        (Combo { animated: true, no_snap: false, scale_label: false, rotate_label: false, zoom_with: true, nested: false, outer_scale: false }, 1.8, 3.90625, 8.375),
        (Combo { animated: false, no_snap: false, scale_label: true, rotate_label: true, zoom_with: false, nested: false, outer_scale: false }, 1.8, 4.157986, 8.375),
        (Combo { animated: false, no_snap: true, scale_label: false, rotate_label: false, zoom_with: false, nested: true, outer_scale: false }, 1.25, 3.90625 + 51.0 / (64.0 * 1.25), 394.0),
        (Combo { animated: false, no_snap: false, scale_label: true, rotate_label: false, zoom_with: false, nested: true, outer_scale: false }, 1.25, 3.90625 + 51.0 / (64.0 * 1.25), 394.0),
        (Combo { animated: false, no_snap: false, scale_label: false, rotate_label: false, zoom_with: false, nested: false, outer_scale: true }, 1.8, 3.90625, 8.375),
    ];
    for (idx, (c, scale, inset, delta)) in combos.into_iter().enumerate() {
        let init_s = if c.zoom_with { 1.6 } else { scale };
        let (mut a, mut b) = (
            Runtime::new(St { c, extra: 0.0, inset }, v, (300.0, 420.0), Env::new(true, init_s)),
            Runtime::new(St { c, extra: 0.0, inset }, v, (300.0, 420.0), Env::new(true, init_s)),
        );
        a.frame(0.0);
        b.frame(0.0);
        assert_eq!(glyphs(&a), glyphs(&b), "combo {idx} initial");
        for open in [true, false] {
            b.update(move |s, _| s.extra = if open { delta } else { 0.0 });
            if c.zoom_with && open {
                a.set_viewport((300.0, 420.0), scale);
                b.set_viewport((300.0, 420.0), scale);
            }
            let frames = if c.animated { 120 } else { 1 };
            for f in 0..frames {
                let dt = if f == 0 { 0.0 } else { 1.0 / 120.0 };
                a.frame(dt);
                b.frame(dt);
            }
            assert_eq!(a.paint_keep_mismatches(), 0);
            assert_eq!(b.paint_keep_mismatches(), 0);
            let (ga, gb) = (glyphs(&a), glyphs(&b));
            assert_eq!(ga.len(), 10, "combo {idx} open={open} glyph count");
            assert_eq!(ga, gb, "combo {idx} open={open} glyph mismatch");
        }
    }
}

#[test]
fn phase_triple_preserves_unwrapped_sum_across_wrap_seams() {
    use super::{add_phase_px, combine_phase_triple, pair_phase_triple};
    let deltas = [15.075f64, 0.495, -0.5, 492.5, -15.075, -0.495, 0.5, -492.5];
    let (mut phase, mut shift, mut expected) = (0.0f64, 0i64, 0.0f64);
    for d in deltas {
        add_phase_px(&mut phase, &mut shift, d);
        expected += d;
        for quant in [-0.015f64, 0.0, 0.015] {
            let (r, e, k) = pair_phase_triple(phase, quant, shift);
            assert!((e + k as f64 - expected).abs() < 1e-9, "d={d} q={quant}: {e} + {k} != {expected}");
            assert!((-0.5..0.5).contains(&r));
        }
    }
    assert_eq!((phase, shift), (0.0, 0));
    let a = pair_phase_triple(0.5, 0.0, 492);
    let b = pair_phase_triple(0.5, 0.0, 492);
    let c = combine_phase_triple(a, b);
    assert_eq!(c, (0.0, 0.0, 985));
}