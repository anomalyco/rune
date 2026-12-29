use crate::render::{KIND_GLYPH, KIND_RECT, KIND_SEGMENT};
use crate::text::Icon;
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollPos, ScrollSpec, col, el, icon, text};
use std::{cell::Cell, rc::Rc};

const SCALE: f32 = 1.9799978;
const VIEW_H: f32 = 896.5869;
const GROWTH: f32 = 394.;
static SVG: Icon = Icon::svg(
    "window-origin-square",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="currentColor"/></svg>"#,
);

#[derive(Clone, Copy)]
struct Shape {
    expanded: bool,
    tail: f32,
    overscan: f32,
}

struct State {
    shape: Shape,
    lazy: bool,
    outer_lazy: bool,
    snap: bool,
    scroll: Rc<Cell<Option<ScrollPos>>>,
}

fn row(s: &State, i: usize) -> El {
    let h = match i {
        78 if s.shape.expanded => 32. + GROWTH,
        98 => 32. + s.shape.tail,
        99 => 28.,
        _ => 32.,
    };
    let row = col().key(format!("row-{i}")).h(h);
    if i != 95 {
        return row;
    }
    row.child(
        col()
            .h(28.)
            .pt(6.)
            .pixel_snap(s.snap)
            .child(icon(&SVG, 16.).key("svg").color(Color::WHITE))
            .child(
                el().key("solid")
                    .size(16., 16.)
                    .absolute(32., 6.)
                    .fill(Color::WHITE),
            ),
    )
}

fn process(s: &State) -> El {
    let inner = col()
        .key("steps")
        .w_full()
        .growth(GrowthSpec::default())
        .instant_changes()
        .virtual_overscan(s.shape.overscan, 0.25);
    let shape = (
        s.shape.expanded,
        s.shape.tail.to_bits(),
        s.shape.overscan.to_bits(),
    );
    let inner = if s.lazy {
        inner.virtual_rows_version(shape).virtual_rows(
            100,
            32.,
            |_: &State, i| format!("row-{i}").into(),
            row,
        )
    } else {
        inner.children((0..100).map(|i| row(s, i)))
    };
    col().key("process").w_full().pt(32.).child(inner)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let outer = col()
        .w_full()
        .pt(138.)
        .pb(68.)
        .growth(GrowthSpec::default())
        .instant_changes();
    let version = (
        s.shape.expanded,
        s.shape.tail.to_bits(),
        s.shape.overscan.to_bits(),
    );
    let outer = if s.outer_lazy {
        outer.virtual_rows_version(version).virtual_rows(
            1,
            3200.,
            |_: &State, _| "process".into(),
            |s, _| process(s),
        )
    } else {
        outer.child(process(s))
    };
    let scroll = s.scroll.clone();
    col().pt(54.).child(
        col()
            .key("scroll")
            .size(260., VIEW_H)
            .scroll(ScrollSpec::stick_bottom())
            .scroll_anchor()
            .on_scroll_offset(move |p| scroll.set(Some(p)))
            .child(outer),
    )
}

fn advance(rt: &mut Runtime<State>) {
    for _ in 0..40 {
        rt.frame(1. / 60.);
    }
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

fn start(tail: f32, lazy: bool, outer_lazy: bool, snap: bool) -> Runtime<State> {
    let s = State {
        shape: Shape {
            expanded: false,
            tail: 0.0,
            overscan: 2.,
        },
        lazy,
        outer_lazy,
        snap,
        scroll: Rc::default(),
    };
    let mut rt = Runtime::new(s, view, (300., 1030.), Env::new(true, SCALE));
    rt.frame(0.0);
    rt.update(move |s, tx| {
        s.shape.tail = tail;
        tx.instant();
    });
    advance(&mut rt);
    rt
}

fn start_cold(tail: f32, lazy: bool, outer_lazy: bool, snap: bool) -> Runtime<State> {
    let s = State {
        shape: Shape {
            expanded: false,
            tail,
            overscan: 2.,
        },
        lazy,
        outer_lazy,
        snap,
        scroll: Rc::default(),
    };
    let mut rt = Runtime::new(s, view, (300., 1030.), Env::new(true, SCALE));
    advance(&mut rt);
    rt
}

#[derive(Debug)]
struct Sample {
    head: f32,
    target_y: f32,
    offset: f32,
    svg_y: f32,
    solid_y: f32,
}

fn sample(rt: &Runtime<State>, pinned: bool) -> Sample {
    let p = rt.state.scroll.get().unwrap();
    assert_eq!(rt.scroll_pinned("scroll"), Some(pinned));
    if pinned {
        assert_eq!(p.max, p.offset);
    }
    let elements = rt.elements();
    let get = |key: &str| {
        elements
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap()
    };
    let list = get("steps");
    let first = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("row-")))
        .unwrap();
    let paint_y = |key: &str, kind| {
        let element = get(key);
        assert!(element.visible[3] > 15., "probe must remain visible");
        let [x, y, w, h] = element.rect.map(|p| p * SCALE);
        let nodes = rt.spatial_nodes();
        let mut quads = rt.instances.iter().filter_map(|q| {
            let off = nodes.get(usize::from(q.spatial_id())).map_or([0.0; 2], |n| n.offset);
            let [a, b, c, d] = [q.rect[0] + off[0], q.rect[1] + off[1], q.rect[2], q.rect[3]];
            (q.kind() == crate::render::Kind::from_f32(kind)
                && ((a + c / 2.) - (x + w / 2.)).abs() < 2.
                && ((b + d / 2.) - (y + h / 2.)).abs() < 2.)
                .then_some(b)
        });
        let y = quads.next().expect("probe paint instance");
        assert!(quads.next().is_none(), "ambiguous probe instance");
        y
    };
    Sample {
        head: first.target[1] - list.target[1],
        target_y: get("svg").target[1],
        offset: p.offset[1],
        svg_y: paint_y("svg", KIND_GLYPH),
        solid_y: paint_y("solid", KIND_RECT),
    }
}

fn delta(a: &Sample, b: &Sample) -> [f32; 2] {
    [b.svg_y - a.svg_y, b.solid_y - a.solid_y]
}

fn same_screen(a: &Sample, b: &Sample, growth: f32) {
    assert_eq!(b.target_y - a.target_y, growth);
    assert_eq!(b.offset - a.offset, growth);
}

#[test]
fn virtual_window_is_not_visible_motion() {
    let mut failures = Vec::new();
    for (name, lazy, outer_lazy, snap, tail, overscan, growth) in [
        ("inner window moves, outer eager", true, false, false, 64., 2., GROWTH),
        ("inner window moves, both lazy", true, true, false, 64., 2., GROWTH),
        ("inner window moves, default snapping", true, true, true, 64., 2., GROWTH),
        ("window-only change", true, false, false, 64., 1., 0.),
        ("window-only change, default snapping", true, false, true, 64., 1., 0.),
        ("same mount start", true, false, false, 0., 2., GROWTH),
        ("eager inner", false, false, false, 64., 2., GROWTH),
        ("no change", true, false, false, 64., 2., 0.),
    ] {
        let mut rt = start(tail, lazy, outer_lazy, snap);
        let initial = sample(&rt, true);
        if name != "no change" {
            rt.update(move |s, _| {
                s.shape.expanded = growth > 0.;
                s.shape.overscan = overscan;
            });
        }
        advance(&mut rt);
        let forward = sample(&rt, true);
        same_screen(&initial, &forward, growth);
        if ["same mount start", "eager inner", "no change"].contains(&name) {
            assert_eq!(initial.head, forward.head, "{name}");
        } else {
            assert_ne!(initial.head, forward.head, "{name}");
        }
        if name != "no change" {
            rt.update(|s, _| {
                s.shape.expanded = false;
                s.shape.overscan = 2.;
            });
        }
        advance(&mut rt);
        let reverse = sample(&rt, true);
        same_screen(&initial, &reverse, 0.);
        if delta(&initial, &forward) != [0.; 2] {
            failures.push(format!("{name}: forward {:?}", delta(&initial, &forward)));
        }
        if delta(&initial, &reverse) != [0.; 2] {
            failures.push(format!("{name}: round trip {:?}", delta(&initial, &reverse)));
        }
    }
    let mut detached = start(64., true, false, false);
    let max = sample(&detached, true).offset;
    detached.update(move |_, tx| tx.scroll_to_y("scroll", max - 150.));
    advance(&mut detached);
    let a = sample(&detached, false);
    detached.update(|s, _| s.shape.overscan = 1.);
    advance(&mut detached);
    let b = sample(&detached, false);
    same_screen(&a, &b, 0.);
    assert_ne!(a.head, b.head);
    if delta(&a, &b) != [0.; 2] {
        failures.push(format!("detached, window-only change {:?}", delta(&a, &b)));
    }
    let mut control = start(0., true, true, false);
    let mut reflow = start(0., true, true, false);
    let baseline = sample(&control, true);
    control.update(|s, _| s.shape.tail = 64.);
    reflow.update(|s, _| {
        s.shape.tail = 64.;
        s.shape.expanded = true;
        s.shape.overscan = 1.;
    });
    advance(&mut control);
    advance(&mut reflow);
    let a = sample(&control, true);
    let b = sample(&reflow, true);
    assert_eq!(a.offset - baseline.offset, 64.);
    assert_eq!(a.target_y, baseline.target_y);
    assert!((a.svg_y - baseline.svg_y + 64. * SCALE).abs() < 0.04);
    assert!((a.solid_y - baseline.solid_y + 64. * SCALE).abs() < 0.04);
    same_screen(&a, &b, GROWTH);
    assert_ne!(a.head, b.head);
    if delta(&a, &b) != [0.; 2] {
        failures.push(format!(
            "same real tail growth, with/without extra reflow {:?}",
            delta(&a, &b)
        ));
    }
    assert!(failures.is_empty(), "window-dependent paint: {failures:?}");
}

#[test]
fn real_tail_growth_still_moves_the_probe() {
    let mut rt = start(0., true, false, false);
    let before = sample(&rt, true);
    rt.update(|s, _| s.shape.tail = 64.);
    advance(&mut rt);
    let after = sample(&rt, true);
    assert_eq!(after.target_y, before.target_y);
    assert_eq!(after.offset - before.offset, 64.);
    for movement in delta(&before, &after) {
        assert!((movement + 64. * SCALE).abs() < 0.04, "{movement}");
    }
}

#[test]
fn real_scroll_still_moves_the_probe() {
    for spatial in [false, true] {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        let mut rt = start(64., true, false, false);
        let end = sample(&rt, true).offset;
        rt.update(move |_, tx| tx.scroll_to_y("scroll", end - 150.));
        advance(&mut rt);
        let before = sample(&rt, false);
        rt.update(move |_, tx| tx.scroll_to_y("scroll", end - 190.));
        advance(&mut rt);
        let after = sample(&rt, false);
        assert_eq!(after.target_y, before.target_y);
        assert_eq!(after.offset - before.offset, -40.);
        // With spatial nodes enabled, the scrollport's shared `SpatialNode::offset` rounds to
        // whole device pixels at rest even when a descendant sets `pixel_snap(false)`.
        let expected = if spatial {
            let s = f64::from(SCALE);
            ((-f64::from(after.offset) * s).round() - (-f64::from(before.offset) * s).round()) as f32
        } else {
            40. * SCALE
        };
        for movement in delta(&before, &after) {
            assert!((movement - expected).abs() < 0.04, "spatial={spatial}: {movement} vs {expected}");
        }
    }
}

/// Guardrail: directly sampled `virtual_rows` with a non-virtual sibling footer must neither
/// double-compensate its own rows nor shift its sibling when its mount window slides, across
/// both box-snap modes and glyph/text quads.
#[test]
fn direct_virtual_stack_window_slide_preserves_rows_and_sibling() {
    struct Direct {
        overscan: f32,
        expanded: bool,
        snap: bool,
    }
    fn dview(s: &Direct, _: &mut Cx<Direct>) -> El {
        let list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(s.overscan, 0.25)
            .virtual_rows_version((s.overscan.to_bits(), s.expanded))
            .virtual_rows(
                100,
                32.,
                |_: &Direct, i| format!("drow-{i}").into(),
                |s, i| {
                    let h = if i == 78 && s.expanded { 32. + GROWTH } else { 32. };
                    let r = col().key(format!("drow-{i}")).h(h);
                    if i != 95 {
                        return r;
                    }
                    r.child(
                        col()
                            .h(28.)
                            .pt(6.)
                            .pixel_snap(s.snap)
                            .child(icon(&SVG, 16.).key("dsvg").color(Color::WHITE))
                            .child(el().key("dsolid").size(16., 16.).absolute(24., 6.).fill(Color::WHITE))
                            .child(text("Fixed").key("dtext").absolute(48., 6.)),
                    )
                },
            );
        let footer = col()
            .key("footer")
            .w_full()
            .h(48.)
            .pt(8.)
            .pixel_snap(s.snap)
            .child(el().key("fsolid").size(16., 16.).fill(Color::WHITE));
        col().pt(54.).child(
            col()
                .key("scroll")
                .size(260., VIEW_H)
                .scroll(ScrollSpec::stick_bottom())
                .child(col().w_full().instant_changes().child(list).child(footer)),
        )
    }
    for snap in [false, true] {
        let mut rt = Runtime::new(
            Direct { overscan: 2., expanded: false, snap },
            dview,
            (300., 1030.),
            Env::new(true, SCALE),
        );
        for _ in 0..40 { rt.frame(1. / 60.); }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let probe = |rt: &Runtime<Direct>| {
            let els = rt.elements();
            let get = |k: &str| els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(k)).unwrap();
            let list = get("list");
            let first = els.iter().find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("drow-"))).unwrap();
            let head = first.target[1] - list.target[1];
            let quad_y = |k: &str, kind| {
                let e = get(k);
                let [x, y, w, h] = e.rect.map(|v| v * SCALE);
                rt.instances
                    .iter()
                    .find(|q| {
                        let [a, b, c, d] = q.rect;
                        q.kind() == crate::render::Kind::from_f32(kind)
                            && ((a + c / 2.) - (x + w / 2.)).abs() < 2.
                            && ((b + d / 2.) - (y + h / 2.)).abs() < 2.
                    })
                    .unwrap()
                    .rect[1]
            };
            let te = get("dtext");
            let [tx, ty, tw, th] = te.rect.map(|v| v * SCALE);
            let glyphs: Vec<f32> = rt.instances
                .iter()
                .filter(|q| {
                    q.kind() == Some(crate::render::Kind::Glyph)
                        && q.rect[0] >= tx - 2. && q.rect[0] <= tx + tw + 2.
                        && q.rect[1] >= ty - 2. && q.rect[1] <= ty + th + 2.
                })
                .map(|q| q.rect[1])
                .collect();
            assert!(!glyphs.is_empty(), "expected text glyphs");
            (head, quad_y("dsvg", KIND_GLYPH), quad_y("dsolid", KIND_RECT), quad_y("fsolid", KIND_RECT), glyphs)
        };
        let p0 = probe(&rt);
        rt.update(|s, _| s.overscan = 1.);
        for _ in 0..40 { rt.frame(1. / 60.); }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let p1 = probe(&rt);
        assert_ne!(p0.0, p1.0, "snap={snap}: expected direct virtual head change");
        assert_eq!(p0.1, p1.1, "snap={snap}: direct svg moved");
        assert_eq!(p0.2, p1.2, "snap={snap}: direct solid moved");
        assert_eq!(p0.3, p1.3, "snap={snap}: sibling footer moved");
        assert_eq!(p0.4, p1.4, "snap={snap}: direct text glyphs moved");

        // Also test compensated reflow + window change + scale change recovery.
        rt.update(|s, _| { s.expanded = true; s.overscan = 2.; });
        for _ in 0..40 { rt.frame(1. / 60.); }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let p2 = probe(&rt);
        assert_eq!(p0.1, p2.1, "snap={snap}: direct svg moved on reflow");
        assert_eq!(p0.2, p2.2, "snap={snap}: direct solid moved on reflow");
        assert_eq!(p0.3, p2.3, "snap={snap}: sibling footer moved on reflow");
        assert_eq!(p0.4, p2.4, "snap={snap}: direct text glyphs moved on reflow");
    }
}
/// Guardrail: changing the virtual mount window under a scaled or rotated child wrapper and
/// across a scale change (`Env::scale`) keeps visible probes invariant on identical layout/scroll.
#[test]
fn virtual_window_slide_invariant_under_scale_change_and_transforms() {
    let mut rt = start(64., true, false, false);
    // Change scale to another non-dyadic factor and settle.
    let new_scale = 1.6300015f32;
    rt.set_viewport((300., 1030.), new_scale);
    advance(&mut rt);
    let paint_y = |rt: &Runtime<State>, key: &str, kind: f32| {
        let els = rt.elements();
        let e = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap();
        let [x, y, w, h] = e.rect.map(|p| p * new_scale);
        rt.instances
            .iter()
            .find(|q| {
                let [a, b, c, d] = q.rect;
                q.kind() == crate::render::Kind::from_f32(kind)
                    && ((a + c / 2.) - (x + w / 2.)).abs() < 2.
                    && ((b + d / 2.) - (y + h / 2.)).abs() < 2.
            })
            .unwrap()
            .rect[1]
    };
    let head = |rt: &Runtime<State>| {
        let els = rt.elements();
        let list = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("steps")).unwrap();
        let first = els.iter().find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("row-"))).unwrap();
        first.target[1] - list.target[1]
    };
    let h0 = head(&rt);
    let (svg0, solid0) = (paint_y(&rt, "svg", KIND_GLYPH), paint_y(&rt, "solid", KIND_RECT));
    rt.update(|s, _| s.shape.overscan = 1.);
    advance(&mut rt);
    assert_ne!(h0, head(&rt), "mount window must shift after scale change");
    assert_eq!(svg0, paint_y(&rt, "svg", KIND_GLYPH));
    assert_eq!(solid0, paint_y(&rt, "solid", KIND_RECT));

    // Scaled, direct-rotated leaf, and turned-layer probe inside a nested virtual row.
    #[derive(Clone, Copy, Debug)]
    enum TxMode {
        Scale,
        RotateLeaf,
        RotateLayer,
    }
    #[derive(Clone, Copy)]
    struct TxState {
        overscan: f32,
        mode: TxMode,
        snap: bool,
    }
    fn tx_view(s: &TxState, _: &mut Cx<TxState>) -> El {
        let inner = col()
            .key("steps")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(s.overscan, 0.25)
            .virtual_rows_version(s.overscan.to_bits())
            .virtual_rows(
                100,
                32.,
                |_: &TxState, i| format!("row-{i}").into(),
                |s, i| {
                    let r = col().key(format!("row-{i}")).h(32.);
                    if i != 95 {
                        return r;
                    }
                    let probe = el()
                        .key("solid")
                        .size(16., 16.)
                        .fill(Color::WHITE)
                        .pixel_snap(s.snap);
                    let probe = match s.mode {
                        TxMode::Scale => probe.scale(1.025),
                        TxMode::RotateLeaf => probe.rotate(0.02),
                        TxMode::RotateLayer => probe.rotate(0.02).child(el().size(4., 4.).fill(Color::BLACK)),
                    };
                    r.child(col().h(28.).pt(6.).child(probe))
                },
            );
        col().pt(54.).child(
            col()
                .key("scroll")
                .size(260., VIEW_H)
                .scroll(ScrollSpec::stick_bottom())
                .child(col().w_full().pt(138.).pb(68.).growth(GrowthSpec::default()).instant_changes().child(col().key("process").pt(32.).child(inner))),
        )
    }
    for (mode, snap) in [
        (TxMode::Scale, true),
        (TxMode::Scale, false),
        (TxMode::RotateLeaf, false),
        (TxMode::RotateLayer, false),
    ] {
        let mut rt = Runtime::new(TxState { overscan: 2., mode, snap }, tx_view, (300., 1030.), Env::new(true, SCALE));
        for _ in 0..40 { rt.frame(1. / 60.); }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let expected_kind = match mode {
            TxMode::RotateLeaf => KIND_SEGMENT,
            TxMode::Scale | TxMode::RotateLayer => KIND_RECT,
        };
        let read = |rt: &Runtime<TxState>| {
            let els = rt.elements();
            let list = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("steps")).unwrap();
            let first = els.iter().find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("row-"))).unwrap();
            let e = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("solid")).unwrap();
            let [x, y, w, h] = e.rect.map(|p| p * SCALE);
            if matches!(mode, TxMode::RotateLayer) {
                assert!(
                    rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer) && (q.border[1] - 0.02).abs() < 1e-4),
                    "rotated subtree probe must open a turned layer",
                );
            }
            let qy = rt.instances.iter().find(|q| {
                let [a, b, c, d] = q.rect;
                q.kind() == crate::render::Kind::from_f32(expected_kind)
                    && q.fill[0] > 0.5
                    && ((a + c / 2.) - (x + w / 2.)).abs() < 4.
                    && ((b + d / 2.) - (y + h / 2.)).abs() < 4.
            }).unwrap().rect[1];
            (first.target[1] - list.target[1], qy)
        };
        let (ha, ya) = read(&rt);
        rt.update(|s, _| s.overscan = 1.);
        for _ in 0..40 { rt.frame(1. / 60.); }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let (hb, yb) = read(&rt);
        assert_ne!(ha, hb, "mode={mode:?} snap={snap}: mount window must shift");
        assert_eq!(ya, yb, "mode={mode:?} snap={snap}: transformed probe moved");
    }
}

/// Guardrail: unit check that nested scroll-viewport phase composition preserves exact
/// `snap_phase_err` introduced by an enclosing virtual list origin.
#[test]
fn virtual_window_remount_and_rebuild_agree_with_eager_control() {
    for (label, starter) in [
        ("warm", start as fn(f32, bool, bool, bool) -> Runtime<State>),
        ("cold", start_cold as fn(f32, bool, bool, bool) -> Runtime<State>),
    ] {
        for snap in [false, true] {
            let eager = starter(64., false, false, snap);
            let mut lazy = starter(64., true, false, snap);
            let mut both = starter(64., true, true, snap);
            let se = sample(&eager, true);
            let sl = sample(&lazy, true);
            let sb = sample(&both, true);
            assert_eq!(delta(&se, &sl), [0.; 2], "{label} snap={snap}: lazy must match eager");
            assert_eq!(delta(&se, &sb), [0.; 2], "{label} snap={snap}: both-lazy must match eager");
            // Scroll up and back down via remount path (no view version change) and compare with eager.
            let max = sl.offset;
            lazy.update(move |_, tx| tx.scroll_to_y("scroll", max - 400.));
            advance(&mut lazy);
            lazy.update(move |_, tx| tx.scroll_to_y("scroll", max));
            advance(&mut lazy);
            let sl_after = sample(&lazy, true);
            assert_eq!(delta(&se, &sl_after), [0.; 2], "{label} snap={snap}: remount round trip must match eager");
            both.update(|s, _| s.shape.overscan = 1.);
            advance(&mut both);
            assert_eq!(delta(&se, &sample(&both, true)), [0.; 2], "{label} snap={snap}: rebuild overscan must match eager");
        }
    }
}