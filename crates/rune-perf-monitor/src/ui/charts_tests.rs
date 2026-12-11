use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, Shape, el};

use super::{ChartOpts, PerfChartKind, budget_dash_count, build_live_shape, build_shape};
use crate::ui::ring::{LiveBar, LiveRing, PLOT_CAPACITY, PixelGrid};
use crate::ui::snapshot::{BinMetrics, FramePoint, PanelSnapshot};
use crate::ui::theme::PerfTheme;

fn make_ring(mode: usize) -> LiveRing {
    let mut ring = LiveRing::new();
    match mode {
        // 0: empty ring
        0 => {}
        // 1: single calm bar, no p995, no alloc
        1 => ring.push(LiveBar {
            work_ms: 2.0,
            p995_ms: -1.0,
            alloc_bytes: None,
        }),
        // 2: partial mixed (calm, breach, over-ceil, p995 gaps/runs, zero + non-zero allocs)
        2 => {
            for i in 0..25 {
                let work_ms = match i % 5 {
                    0 => 0.0,
                    1 => 2.4,
                    2 => 5.0,
                    3 => 6.8,
                    _ => 19.5,
                };
                // Include a flat collinear run (i in 1..=6 at 5.5 ms), a gap (i % 7 == 0),
                // and bends (i >= 8) to exercise both collinear merging and bends in live Histogram.
                let p995_ms = if i % 7 == 0 {
                    -1.0
                } else if i <= 6 {
                    5.5
                } else {
                    4.2 + (i % 4) as f32
                };
                let alloc_bytes = if i % 3 == 0 {
                    Some(0)
                } else if i % 3 == 1 {
                    None
                } else {
                    Some(1024 * (i as u64 + 1))
                };
                ring.push(LiveBar {
                    work_ms,
                    p995_ms,
                    alloc_bytes,
                });
            }
        }
        // 3: full ring all calm, no p995, zero allocs
        3 => {
            for _ in 0..PLOT_CAPACITY {
                ring.push(LiveBar {
                    work_ms: 1.8,
                    p995_ms: -1.0,
                    alloc_bytes: Some(0),
                });
            }
        }
        // 4: full ring all over-ceil breaches, continuous p995, all non-zero allocs
        _ => {
            for i in 0..PLOT_CAPACITY {
                ring.push(LiveBar {
                    work_ms: 22.0 + (i % 7) as f32,
                    p995_ms: 14.0 + (i % 5) as f32,
                    alloc_bytes: Some(2048 * ((i % 11) as u64 + 1)),
                });
            }
        }
    }
    ring
}

#[test]
fn live_bar_charts_emit_constant_arity_across_calm_breach_ceil_p995_and_alloc_transitions() {
    let cases = [
        (PerfChartKind::Histogram, [240.0, 80.0], 1.0),
        (PerfChartKind::Histogram, [240.0, 80.0], 1.5),
        (PerfChartKind::Histogram, [120.0, 48.0], 2.0),
        (PerfChartKind::Alloc, [240.0, 20.0], 1.0),
        (PerfChartKind::Alloc, [240.0, 20.0], 1.5),
        (PerfChartKind::TapeH, [160.0, 24.0], 1.0),
        (PerfChartKind::TapeH, [160.0, 24.0], 2.0),
        (PerfChartKind::TapeV, [28.0, 180.0], 1.0),
        (PerfChartKind::TapeV, [28.0, 180.0], 1.5),
    ];

    for theme in [PerfTheme::dark(), PerfTheme::light()] {
        for (kind, size, scale) in cases {
            let expected_ops = {
                let span = if kind == PerfChartKind::TapeV {
                    size[1]
                } else {
                    size[0]
                };
                let slots = PixelGrid::for_span(span, scale).visible.min(PLOT_CAPACITY);
                match kind {
                    PerfChartKind::Histogram => {
                        1 + 3 * slots
                            + budget_dash_count(size[0], 1.0 / scale)
                            + slots.saturating_sub(1)
                    }
                    PerfChartKind::Alloc => slots,
                    PerfChartKind::TapeH | PerfChartKind::TapeV => 1 + 3 * slots + 1,
                    _ => unreachable!(),
                }
            };

            let mut recycled = Shape::new();
            for mode in 0..5 {
                let ring = make_ring(mode);
                recycled.clear();
                recycled = build_live_shape(
                    kind,
                    &ring,
                    5.0,
                    16.0,
                    &theme,
                    size,
                    scale,
                    &ChartOpts::default(),
                    recycled,
                );
                assert_eq!(
                    recycled.ops.len(),
                    expected_ops,
                    "kind={kind:?} dark={} size={size:?} scale={scale} mode={mode}: op arity drifted",
                    theme.dark
                );
            }
        }
    }
}

#[test]
fn live_bar_charts_keep_constant_gpu_instance_count_and_match_static_bars() {
    struct ChartHarness {
        kind: PerfChartKind,
        size: [f32; 2],
        theme: PerfTheme,
        rev: Rc<Cell<u64>>,
        ring: Rc<RefCell<LiveRing>>,
    }

    fn view(st: &ChartHarness, _: &mut Cx<ChartHarness>) -> El {
        let kind = st.kind;
        let theme = st.theme;
        let ring = Rc::clone(&st.ring);
        el().size(st.size[0], st.size[1]).clip_rounded(4.0).child(
            el().key("chart")
                .size(st.size[0], st.size[1])
                .paint_contained_self()
                .shape_with_rev(Rc::clone(&st.rev), move |size, scale, shape| {
                    build_live_shape(
                        kind,
                        &ring.borrow(),
                        5.0,
                        16.0,
                        &theme,
                        size,
                        scale,
                        &ChartOpts::default(),
                        shape,
                    )
                }),
        )
    }

    let theme = PerfTheme::dark();
    for (kind, size, scale) in [
        (PerfChartKind::Histogram, [240.0, 80.0], 1.0f32),
        (PerfChartKind::Alloc, [240.0, 20.0], 1.5),
        (PerfChartKind::TapeH, [180.0, 24.0], 1.0),
        (PerfChartKind::TapeV, [28.0, 180.0], 1.0),
    ] {
        let rev = Rc::new(Cell::new(0u64));
        let ring = Rc::new(RefCell::new(make_ring(0)));
        let mut rt = Runtime::new(
            ChartHarness {
                kind,
                size,
                theme,
                rev: Rc::clone(&rev),
                ring: Rc::clone(&ring),
            },
            view,
            (size[0], size[1]),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let base_count = rt.instances().len();
        assert!(
            base_count > 0,
            "{kind:?}: must emit fixed-arity instances even when empty"
        );

        for mode in 1..5 {
            *ring.borrow_mut() = make_ring(mode);
            rev.set(mode as u64);
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.instances().len(),
                base_count,
                "kind={kind:?} scale={scale} mode={mode}: GPU instance count must remain constant"
            );
            // Inactive `Op::Hidden` placeholders stay at the chart's own origin with zero extent,
            // zero alpha, and empty clip (`pixel_bounds == [0; 4]`, zero `shift::reach` bloat).
            for inst in rt.instances() {
                if inst.rect[2] == 0.0 && inst.rect[3] == 0.0 && inst.fill[3] == 0.0 {
                    assert_eq!(inst.rect[0], 0.0);
                    assert_eq!(inst.rect[1], 0.0);
                    assert_eq!(inst.clip, [0.0; 4]);
                }
            }
        }
    }

    // Verify visible instances of fixed-arity Histogram/Alloc/TapeH/TapeV (including bars, tips,
    // over-ceiling caps, budget hairline, and non-collinear P99.5 segments) match `build_shape`.
    let mixed = make_ring(2);
    let mut snap = PanelSnapshot::default();
    snap.window.latency.budget_ms = 5.0;
    snap.window.ceil_ms = Some(16.0);
    snap.window.frames = mixed
        .to_vec()
        .into_iter()
        .enumerate()
        .map(|(i, bar)| FramePoint {
            seq: i as u64 + 1,
            at_ms: i as f64 * 16.0,
            work_ms: (bar.work_ms >= 0.0).then_some(f64::from(bar.work_ms)),
            input_to_frame_ms: None,
            ui_alloc_bytes: bar.alloc_bytes,
            rolling_p995: (bar.p995_ms >= 0.0).then_some(BinMetrics {
                lower_ms: f64::from(bar.p995_ms),
                upper_exclusive_ms: None,
            }),
        })
        .collect();

    for (kind, size) in [
        (PerfChartKind::Histogram, [240.0, 80.0]),
        (PerfChartKind::Alloc, [240.0, 20.0]),
        (PerfChartKind::TapeH, [180.0, 24.0]),
        (PerfChartKind::TapeV, [28.0, 180.0]),
    ] {
        let live_shape = build_live_shape(
            kind,
            &mixed,
            5.0,
            16.0,
            &theme,
            size,
            1.0,
            &ChartOpts::default(),
            Shape::new(),
        );
        let static_shape = build_shape(kind, &snap, &theme, size, 1.0, &ChartOpts::default());

        struct StaticShape {
            size: [f32; 2],
            shape: Shape,
        }
        fn static_view(st: &StaticShape, _: &mut Cx<StaticShape>) -> El {
            el().size(st.size[0], st.size[1]).shape(st.shape.clone())
        }

        let mut rt_live = Runtime::new(
            StaticShape {
                size,
                shape: live_shape,
            },
            static_view,
            (size[0], size[1]),
            Env::new(true, 1.0),
        );
        let mut rt_static = Runtime::new(
            StaticShape {
                size,
                shape: static_shape,
            },
            static_view,
            (size[0], size[1]),
            Env::new(true, 1.0),
        );
        rt_live.frame(0.0);
        rt_static.frame(0.0);

        let is_hidden =
            |q: &rune::render::Instance| q.rect[2] == 0.0 && q.rect[3] == 0.0 && q.fill[3] == 0.0;
        if kind == PerfChartKind::Histogram {
            // Live Histogram P99.5 segments must use inline `Op::Segment` (zero per-segment Vec
            // heap allocations) and pre-blended opaque color (zero joint double-blending).
            assert!(
                !rt_live.instances().iter().any(|q| !is_hidden(q)
                    && q.params[1] == rune::render::KIND_SEGMENT
                    && q.fill[3] < 0.9995),
                "Histogram P99.5 segments must be opaque to avoid round-cap joint double-blending"
            );
        }
        let visible_live: Vec<_> = rt_live
            .instances()
            .iter()
            .filter(|q| !is_hidden(q))
            .copied()
            .collect();
        assert_eq!(
            visible_live.len(),
            rt_static.instances().len(),
            "{kind:?}: visible live instance count must match static chart"
        );
        for (a, b) in visible_live.iter().zip(rt_static.instances()) {
            assert_eq!(a.rect, b.rect, "{kind:?}: rect mismatch");
            assert_eq!(a.radii, b.radii, "{kind:?}: radii mismatch");
            assert_eq!(a.fill, b.fill, "{kind:?}: fill mismatch");
            assert_eq!(a.border, b.border, "{kind:?}: border mismatch");
            assert_eq!(a.params, b.params, "{kind:?}: params mismatch");
        }
    }

    // Effective alpha <= 0.0005 on the shape leaf itself (`dim(0.5)` multiplies
    // `0.0008 * 0.5 == 0.0004` inside `push_shape` without opening a group layer) must still
    // preserve constant GPU instance arity and emit zero-extent hidden placeholders.
    struct FadedAllocHarness {
        theme: PerfTheme,
        rev: Rc<Cell<u64>>,
        ring: Rc<RefCell<LiveRing>>,
    }
    fn faded_alloc_view(st: &FadedAllocHarness, _: &mut Cx<FadedAllocHarness>) -> El {
        let theme = st.theme;
        let ring = Rc::clone(&st.ring);
        el().key("faded-alloc")
            .size(120.0, 20.0)
            .dim(0.5)
            .shape_with_rev(Rc::clone(&st.rev), move |size, scale, shape| {
                build_live_shape(
                    PerfChartKind::Alloc,
                    &ring.borrow(),
                    5.0,
                    16.0,
                    &theme,
                    size,
                    scale,
                    &ChartOpts::default(),
                    shape,
                )
            })
    }
    let mut faded_theme = PerfTheme::dark();
    faded_theme.chart_alloc.a = 0.0008;
    let faded_rev = Rc::new(Cell::new(0u64));
    let faded_ring = Rc::new(RefCell::new(make_ring(0)));
    let mut faded_rt = Runtime::new(
        FadedAllocHarness {
            theme: faded_theme,
            rev: Rc::clone(&faded_rev),
            ring: Rc::clone(&faded_ring),
        },
        faded_alloc_view,
        (120.0, 20.0),
        Env::new(true, 1.0),
    );
    faded_rt.frame(0.0);
    let faded_empty_count = faded_rt.instances().len();
    assert!(faded_empty_count > 0);
    *faded_ring.borrow_mut() = make_ring(4);
    faded_rev.set(1);
    faded_rt.frame(1.0 / 60.0);
    assert_eq!(
        faded_rt.instances().len(),
        faded_empty_count,
        "opacity-culled live bars must preserve constant GPU instance arity"
    );
    assert!(
        faded_rt
            .instances()
            .iter()
            .all(|q| q.rect[2] == 0.0 && q.rect[3] == 0.0 && q.clip == [0.0; 4]),
        "every alpha-culled populated slot must emit a zero-extent hidden placeholder"
    );
}
