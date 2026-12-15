use rune::render::{KIND_RECT, KIND_TRIANGLE};
use rune::{Align, Cx, El, Env, Runtime, el};

use super::{DEFAULT_ARROW_SIZE, Popover, arrow_span, arrow_span_inset};
use crate::{Kit, Placement, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn target_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("missing element keyed {key:?}")).target
}

fn approx4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= eps)
}

#[derive(Clone, Copy)]
enum AnchorMode {
    Key((f32, f32), (f32, f32)),
    Rect([f32; 4]),
    At(f32, f32),
}

struct ArrowCase {
    anchor: AnchorMode,
    placement: Placement,
    pop_size: (f32, f32),
    arrow_inset: Option<f32>,
    theme_inset: Option<f32>,
    inset_before_arrow: bool,
    reduced_motion: bool,
}

impl ArrowCase {
    fn base() -> Self {
        Self {
            anchor: AnchorMode::Key((376.0, 40.0), (24.0, 24.0)),
            placement: Placement::Bottom,
            pop_size: (200.0, 80.0),
            arrow_inset: None,
            theme_inset: None,
            inset_before_arrow: false,
            reduced_motion: false,
        }
    }
}

fn arrow_view(s: &ArrowCase, cx: &mut Cx<ArrowCase>) -> El {
    if s.reduced_motion {
        cx.reduced_motion(true);
    }
    let mut k = Kit::neutral(true);
    k.metrics.popover_arrow_inset = s.theme_inset;
    let mut layer = Vec::new();
    let mut pop = Popover::new("tip")
        .label("Coach mark")
        .placement(s.placement)
        .gutter(4.0)
        .width(s.pop_size.0)
        .padding(0.0)
        .open(true)
        .child(el().w(s.pop_size.0).h(s.pop_size.1));
    match s.anchor {
        AnchorMode::Key(..) => pop = pop.anchor_key("target"),
        AnchorMode::Rect(r) => pop = pop.anchor_rect(r),
        AnchorMode::At(x, y) => pop = pop.at(x, y),
    }
    if s.inset_before_arrow {
        if let Some(ins) = s.arrow_inset {
            pop = pop.arrow_inset(ins);
        }
        pop = pop.arrow_size(DEFAULT_ARROW_SIZE).arrow(true);
    } else {
        pop = pop.arrow(true).arrow_size(DEFAULT_ARROW_SIZE);
        if let Some(ins) = s.arrow_inset {
            pop = pop.arrow_inset(ins);
        }
    }
    pop.build_overlay(&k, &mut layer);
    let mut host = el().w_full().h_full();
    if let AnchorMode::Key(pos, size) = s.anchor {
        host = host.child(el().key("target").absolute(pos.0, pos.1).size(size.0, size.1));
    }
    root(host, layer)
}

#[test]
fn arrow_span_inset_matrix() {
    // 0.0 inset matches arrow_span across alignments, anchors, narrow edges, pills, and invalid inputs.
    for edge in [0.0, -10.0, f32::NAN, 20.0, 30.0, 200.0] {
        for radius in [-2.0, 0.0, 6.0, 10.0, 20.0] {
            for size in [-3.0, 0.0, f32::NAN, 6.0] {
                for align in [Align::Start, Align::Center, Align::End] {
                    for anchor in [None, Some(2.0), Some(100.0), Some(198.0), Some(f32::NAN)] {
                        assert_eq!(
                            arrow_span_inset(edge, radius, 0.0, size, align, anchor),
                            arrow_span(edge, radius, size, align, anchor),
                        );
                    }
                }
            }
        }
    }

    // Right-edge 24pt trigger in 400pt window: edge_len=200, r=6, size=6, inset=8 -> center=180.0.
    assert_eq!(arrow_span_inset(200.0, 6.0, 8.0, 6.0, Align::End, Some(188.0)), Some((180.0, 6.0)));
    assert_eq!(arrow_span_inset(200.0, 6.0, 8.0, 6.0, Align::End, None), Some((180.0, 6.0)));
    assert_eq!(arrow_span_inset(200.0, 6.0, 8.0, 6.0, Align::Start, Some(12.0)), Some((20.0, 6.0)));
    assert_eq!(arrow_span_inset(200.0, 6.0, 8.0, 6.0, Align::Start, None), Some((20.0, 6.0)));
    assert_eq!(arrow_span_inset(200.0, 6.0, 8.0, 6.0, Align::Center, Some(100.0)), Some((100.0, 6.0)));

    // Negative, -0.0, NaN, and infinite insets sanitize to 0.0.
    for bad in [-8.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(arrow_span_inset(200.0, 6.0, bad, 6.0, Align::End, Some(196.0)), Some((188.0, 6.0)));
        assert_eq!(arrow_span_inset(200.0, 6.0, bad, 6.0, Align::Start, Some(4.0)), Some((12.0, 6.0)));
    }

    // Large inset on a narrow popover keeps full half-base centred at edge_len * 0.5.
    for align in [Align::Start, Align::Center, Align::End] {
        for anchor in [None, Some(2.0), Some(58.0)] {
            assert_eq!(arrow_span_inset(60.0, 6.0, 40.0, 6.0, align, anchor), Some((30.0, 6.0)));
            assert_eq!(arrow_span_inset(60.0, 6.0, f32::MAX, 6.0, align, anchor), Some((30.0, 6.0)));
        }
    }
    // Flat span narrower than 2 * size caps hb to half the flat span and centres it.
    assert_eq!(arrow_span_inset(20.0, 6.0, 8.0, 6.0, Align::End, Some(19.0)), Some((10.0, 4.0)));

    // Pill edges (2 * cr >= edge_len) still return None regardless of inset.
    assert_eq!(arrow_span_inset(20.0, 10.0, 8.0, 6.0, Align::Center, Some(10.0)), None);
    assert_eq!(arrow_span_inset(20.0, 20.0, 8.0, 6.0, Align::Center, None), None);
    assert_eq!(arrow_span_inset(20.0, f32::INFINITY, 8.0, 6.0, Align::Center, None), None);
}

#[test]
fn runtime_arrow_inset_all_sides_flips_order_and_anchor_modes() {
    let r = Kit::neutral(true).radius.md;
    let inset = 8.0;
    let want_gap = r + inset;

    // Bottom near right edge (24pt trigger flush right in 400pt window).
    let mut rt = Runtime::new(
        ArrowCase { arrow_inset: Some(inset), ..ArrowCase::base() },
        arrow_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(((pop[0] + pop[2]) - (arr[0] + arr[2]) - want_gap).abs() < 0.5, "Bottom right gap: {arr:?} vs {pop:?}");

    // Top near left edge.
    let mut rt = Runtime::new(
        ArrowCase {
            anchor: AnchorMode::Key((0.0, 280.0), (24.0, 24.0)),
            placement: Placement::Top,
            arrow_inset: Some(inset),
            ..ArrowCase::base()
        },
        arrow_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(pop[1] + pop[3] < 280.0, "Top sits above trigger: {pop:?}");
    assert!(((arr[0] - pop[0]) - want_gap).abs() < 0.5, "Top left gap: {arr:?} vs {pop:?}");

    // Right near top edge.
    let mut rt = Runtime::new(
        ArrowCase {
            anchor: AnchorMode::Key((20.0, 2.0), (24.0, 20.0)),
            placement: Placement::Right,
            arrow_inset: Some(inset),
            ..ArrowCase::base()
        },
        arrow_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(pop[0] > 44.0, "Right sits right of trigger: {pop:?}");
    assert!(((arr[1] - pop[1]) - want_gap).abs() < 0.5, "Right top gap: {arr:?} vs {pop:?}");

    // Left near bottom edge.
    let mut rt = Runtime::new(
        ArrowCase {
            anchor: AnchorMode::Key((360.0, 336.0), (24.0, 20.0)),
            placement: Placement::Left,
            arrow_inset: Some(inset),
            ..ArrowCase::base()
        },
        arrow_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(pop[0] + pop[2] < 360.0, "Left sits left of trigger: {pop:?}");
    assert!(((pop[1] + pop[3]) - (arr[1] + arr[3]) - want_gap).abs() < 0.5, "Left bottom gap: {arr:?} vs {pop:?}");

    // Side flip: Bottom near bottom-right flips to Top and keeps arrow_inset on the bottom edge.
    let mut rt = Runtime::new(
        ArrowCase {
            anchor: AnchorMode::Key((376.0, 320.0), (24.0, 24.0)),
            placement: Placement::Bottom,
            arrow_inset: Some(inset),
            ..ArrowCase::base()
        },
        arrow_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(pop[1] + pop[3] < 320.0, "flipped above trigger: {pop:?}");
    assert!((arr[1] + arr[3] - (320.0 - 4.0)).abs() < 0.5, "flipped arrow bottom edge: {arr:?}");
    assert!(((pop[0] + pop[2]) - (arr[0] + arr[2]) - want_gap).abs() < 0.5, "flipped arrow right gap: {arr:?} vs {pop:?}");

    // Builder order independence: arrow_inset before vs after arrow(true) / arrow_size.
    let mut rects = Vec::new();
    for before in [false, true] {
        let mut rt = Runtime::new(
            ArrowCase { arrow_inset: Some(10.0), inset_before_arrow: before, ..ArrowCase::base() },
            arrow_view,
            (400.0, 360.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rects.push(target_of(&rt, "arrow"));
    }
    assert!(approx4(rects[0], rects[1], 1e-3), "order mismatch: {rects:?}");

    // Explicit anchor_rect and virtual point at(x, y) both honor arrow_inset.
    for anchor in [AnchorMode::Rect([376.0, 40.0, 24.0, 24.0]), AnchorMode::At(394.0, 40.0)] {
        let mut rt = Runtime::new(
            ArrowCase { anchor, arrow_inset: Some(inset), ..ArrowCase::base() },
            arrow_view,
            (400.0, 360.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let pop = target_of(&rt, "tip-content");
        let arr = target_of(&rt, "arrow");
        assert!(((pop[0] + pop[2]) - (arr[0] + arr[2]) - want_gap).abs() < 0.5, "anchor mode gap: {arr:?} vs {pop:?}");
    }
}

#[test]
fn runtime_arrow_inset_unmeasured_frame0_shape_with() {
    let r = Kit::neutral(true).radius.md;
    for (placement, inset, from_end) in [
        (Placement::BottomStart, 0.0, false),
        (Placement::BottomStart, 12.0, false),
        (Placement::BottomEnd, 12.0, true),
    ] {
        let mut rt = Runtime::new(
            ArrowCase {
                anchor: AnchorMode::Key((220.0, 180.0), (40.0, 24.0)),
                placement,
                pop_size: (200.0, 60.0),
                arrow_inset: Some(inset),
                reduced_motion: true,
                ..ArrowCase::base()
            },
            arrow_view,
            (600.0, 440.0),
            Env::new(true, 1.0),
        );
        // Single initial frame exercises the unmeasured shape_with strip path.
        rt.frame(0.0);
        let pop = target_of(&rt, "tip-content");
        let arr = target_of(&rt, "arrow");
        assert!((arr[2] - 200.0).abs() < 0.5, "expected full-edge unmeasured strip, got {arr:?}");
        let card = rt
            .instances
            .iter()
            .find(|i| i.params[1] == KIND_RECT && (i.rect[2] - 200.0).abs() < 0.5 && (i.rect[3] - 60.0).abs() < 0.5)
            .expect("popover card rect");
        let tri = rt
            .instances
            .iter()
            .find(|i| i.params[1] == KIND_TRIANGLE && approx4(i.fill, card.fill, 1e-3))
            .expect("frame-0 arrow fill triangle");
        assert!((tri.rect[2] - 2.0 * DEFAULT_ARROW_SIZE).abs() < 0.5, "tri width: {:?}", tri.rect);
        let gap = if from_end {
            (pop[0] + pop[2]) - (tri.rect[0] + tri.rect[2])
        } else {
            tri.rect[0] - pop[0]
        };
        assert!((gap - (r + inset)).abs() < 0.5, "placement={placement:?} inset={inset}: gap={gap} want {}", r + inset);
    }
}

#[test]
fn runtime_arrow_inset_theme_metric_and_zero_override() {
    let r = Kit::neutral(true).radius.md;

    for (theme_inset, arrow_inset, want_inset) in [
        (Some(10.0), None, 10.0),
        (Some(10.0), Some(0.0), 0.0),
        (Some(10.0), Some(14.0), 14.0),
        (Some(-5.0), None, 0.0),
        (Some(f32::NAN), None, 0.0),
        (Some(f32::INFINITY), None, 0.0),
    ] {
        let mut rt = Runtime::new(
            ArrowCase { theme_inset, arrow_inset, ..ArrowCase::base() },
            arrow_view,
            (400.0, 360.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let pop = target_of(&rt, "tip-content");
        let arr = target_of(&rt, "arrow");
        let gap = (pop[0] + pop[2]) - (arr[0] + arr[2]);
        assert!(
            (gap - (r + want_inset)).abs() < 0.5,
            "theme={theme_inset:?} inst={arrow_inset:?}: gap={gap} want {}",
            r + want_inset,
        );
    }

    // Narrow popover with large theme inset keeps full arrow width centred on the edge.
    let mut rt = Runtime::new(
        ArrowCase { pop_size: (40.0, 60.0), theme_inset: Some(30.0), ..ArrowCase::base() },
        arrow_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!((arr[2] - 2.0 * DEFAULT_ARROW_SIZE).abs() < 0.5, "narrow arrow keeps full width: {arr:?}");
    assert!(
        ((arr[0] + arr[2] * 0.5) - (pop[0] + pop[2] * 0.5)).abs() < 0.5,
        "narrow arrow centres on popover edge: {arr:?} vs {pop:?}",
    );
}
