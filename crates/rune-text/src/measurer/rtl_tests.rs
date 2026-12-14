//! RTL and mixed BiDi caret, hit-testing, and line-edge tests for [`CustomTextLayout`] when
//! providers omit `MeasuredLine::carets` (`carets: Vec::new()`).

use parley::layout::Affinity;

use crate::{CustomTextLayout, LineEnd, MeasuredLine, MeasuredText, VisualCluster};

fn line_without_carets(
    bytes: std::ops::Range<usize>,
    end: LineEnd,
    advance: f32,
    clusters: Vec<VisualCluster>,
) -> MeasuredLine {
    MeasuredLine {
        bytes,
        end,
        top: 0.0,
        height: 20.0,
        baseline: 16.0,
        advance,
        full_advance: advance,
        clusters,
        carets: Vec::new(),
    }
}

#[test]
fn custom_empty_carets_reversed_span_rtl_caret_and_hit() {
    for scale in [1.0f32, 2.0f32] {
        // Reversed-span RTL "שלום": each cluster carries x.start > x.end (leading -> trailing).
        let layout = CustomTextLayout::new(
            MeasuredText {
                lines: vec![line_without_carets(
                    0..8,
                    LineEnd::EndOfText,
                    40.0,
                    vec![
                        VisualCluster { bytes: 0..2, x: 40.0..30.0 },
                        VisualCluster { bytes: 2..4, x: 30.0..20.0 },
                        VisualCluster { bytes: 4..6, x: 20.0..10.0 },
                        VisualCluster { bytes: 6..8, x: 10.0..0.0 },
                    ],
                )],
            },
            scale,
        );

        assert_eq!(layout.caret(0, Affinity::Downstream, 1.0).x0, f64::from(40.0 * scale));
        assert_eq!(layout.caret(2, Affinity::Downstream, 1.0).x0, f64::from(30.0 * scale));
        assert_eq!(layout.caret(4, Affinity::Downstream, 1.0).x0, f64::from(20.0 * scale));
        assert_eq!(layout.caret(6, Affinity::Downstream, 1.0).x0, f64::from(10.0 * scale));
        assert_eq!(layout.caret(8, Affinity::Downstream, 1.0).x0, 0.0);
        // Mid-cluster byte 1 inside 'ש' (0..2): Downstream -> right leading edge, Upstream -> left trailing edge.
        assert_eq!(layout.caret(1, Affinity::Downstream, 1.0).x0, f64::from(40.0 * scale));
        assert_eq!(layout.caret(1, Affinity::Upstream, 1.0).x0, f64::from(30.0 * scale));

        assert_eq!(layout.hit(-5.0 * scale, 10.0 * scale).index, 8);
        assert_eq!(layout.hit(45.0 * scale, 10.0 * scale).index, 0);
        let hit_r = layout.hit(38.0 * scale, 10.0 * scale);
        assert_eq!((hit_r.index, hit_r.before), (0, Some(0)));
        let hit_l = layout.hit(32.0 * scale, 10.0 * scale);
        assert_eq!((hit_l.index, hit_l.before), (2, Some(0)));

        // Single-cluster reversed-span RTL "ש" (0..2 @ 10..0).
        let single = CustomTextLayout::new(
            MeasuredText {
                lines: vec![line_without_carets(
                    0..2,
                    LineEnd::EndOfText,
                    10.0,
                    vec![VisualCluster { bytes: 0..2, x: 10.0..0.0 }],
                )],
            },
            scale,
        );
        assert_eq!(single.caret(0, Affinity::Downstream, 1.0).x0, f64::from(10.0 * scale));
        assert_eq!(single.caret(2, Affinity::Downstream, 1.0).x0, 0.0);
        assert_eq!(single.hit(8.0 * scale, 10.0 * scale).index, 0);
        assert_eq!(single.hit(2.0 * scale, 10.0 * scale).index, 2);
    }
}

#[test]
fn custom_empty_carets_visual_order_rtl_hard_break_and_soft_wrap() {
    // Visual-order ascending-span RTL "שלום": clusters listed left-to-right with x.start < x.end.
    let clusters = vec![
        VisualCluster { bytes: 6..8, x: 0.0..10.0 },
        VisualCluster { bytes: 4..6, x: 10.0..20.0 },
        VisualCluster { bytes: 2..4, x: 20.0..30.0 },
        VisualCluster { bytes: 0..2, x: 30.0..40.0 },
    ];

    let hard = CustomTextLayout::new(
        MeasuredText {
            lines: vec![line_without_carets(0..8, LineEnd::HardBreak, 40.0, clusters.clone())],
        },
        1.0,
    );
    assert_eq!(hard.line_edge_with_affinity(0, Affinity::Downstream, true), (8, Affinity::Downstream));
    assert_eq!(hard.caret(0, Affinity::Downstream, 1.0).x0, 40.0);
    assert_eq!(hard.caret(2, Affinity::Downstream, 1.0).x0, 30.0);
    assert_eq!(hard.caret(8, Affinity::Downstream, 1.0).x0, 0.0);
    assert_eq!(hard.hit(45.0, 10.0).index, 0);
    assert_eq!(hard.hit(-5.0, 10.0).index, 8);
    assert_eq!(hard.hit(38.0, 10.0).index, 0);
    assert_eq!(hard.hit(32.0, 10.0).index, 2);
    assert_eq!(hard.hit(2.0, 10.0).index, 8);

    // Soft-wrapped RTL line preserves Upstream affinity and `before` at the left logical end.
    let soft = CustomTextLayout::new(
        MeasuredText {
            lines: vec![
                line_without_carets(0..8, LineEnd::SoftWrap, 40.0, clusters),
                MeasuredLine {
                    bytes: 8..10,
                    end: LineEnd::EndOfText,
                    top: 20.0,
                    height: 20.0,
                    baseline: 36.0,
                    advance: 10.0,
                    full_advance: 10.0,
                    clusters: vec![VisualCluster { bytes: 8..10, x: 30.0..40.0 }],
                    carets: Vec::new(),
                },
            ],
        },
        1.0,
    );
    let left_out = soft.hit(-5.0, 10.0);
    assert_eq!((left_out.index, left_out.side, left_out.before), (8, Affinity::Upstream, Some(6)));
    let left_in = soft.hit(2.0, 10.0);
    assert_eq!((left_in.index, left_in.side, left_in.before), (8, Affinity::Upstream, Some(6)));
    assert_eq!(soft.caret(8, Affinity::Upstream, 1.0).x0, 0.0);
}

#[test]
fn custom_empty_carets_mixed_bidi_hi_shalom() {
    // Mixed BiDi "Hi שלום": LTR "Hi " (0..3 @ 0..30) followed visually by RTL "שלום" (3..11 @ 30..70).
    let layout = CustomTextLayout::new(
        MeasuredText {
            lines: vec![line_without_carets(
                0..11,
                LineEnd::EndOfText,
                70.0,
                vec![
                    VisualCluster { bytes: 0..1, x: 0.0..10.0 },
                    VisualCluster { bytes: 1..2, x: 10.0..20.0 },
                    VisualCluster { bytes: 2..3, x: 20.0..30.0 },
                    VisualCluster { bytes: 9..11, x: 30.0..40.0 },
                    VisualCluster { bytes: 7..9, x: 40.0..50.0 },
                    VisualCluster { bytes: 5..7, x: 50.0..60.0 },
                    VisualCluster { bytes: 3..5, x: 60.0..70.0 },
                ],
            )],
        },
        1.0,
    );

    // LTR prefix carets advance left-to-right; BiDi boundary byte 3 honors Upstream vs Downstream.
    assert_eq!(layout.caret(0, Affinity::Downstream, 1.0).x0, 0.0);
    assert_eq!(layout.caret(2, Affinity::Downstream, 1.0).x0, 20.0);
    assert_eq!(layout.caret(3, Affinity::Upstream, 1.0).x0, 30.0);
    assert_eq!(layout.caret(3, Affinity::Downstream, 1.0).x0, 70.0);
    // RTL run carets advance right-to-left from x=70 down to x=30.
    assert_eq!(layout.caret(5, Affinity::Downstream, 1.0).x0, 60.0);
    assert_eq!(layout.caret(7, Affinity::Downstream, 1.0).x0, 50.0);
    assert_eq!(layout.caret(9, Affinity::Downstream, 1.0).x0, 40.0);
    assert_eq!(layout.caret(11, Affinity::Downstream, 1.0).x0, 30.0);

    // Hit-testing respects per-run direction on both sides of the BiDi boundary.
    assert_eq!(layout.hit(-5.0, 10.0).index, 0);
    assert_eq!(layout.hit(80.0, 10.0).index, 3);
    assert_eq!(layout.hit(2.0, 10.0).index, 0);
    assert_eq!(layout.hit(8.0, 10.0).index, 1);
    assert_eq!(layout.hit(32.0, 10.0).index, 11);
    assert_eq!(layout.hit(38.0, 10.0).index, 9);
    assert_eq!(layout.hit(62.0, 10.0).index, 5);
    assert_eq!(layout.hit(68.0, 10.0).index, 3);

    // Split BiDi boundary round-trip: trailing half of ' ' (x=28) hits byte 3 Upstream so the
    // caret stays at x=30, while leading half of 'ש' (x=68) hits byte 3 Downstream at x=70.
    let hit_space_trail = layout.hit(28.0, 10.0);
    assert_eq!((hit_space_trail.index, hit_space_trail.side, hit_space_trail.before), (3, Affinity::Upstream, Some(2)));
    assert_eq!(layout.caret(hit_space_trail.index, hit_space_trail.side, 1.0).x0, 30.0);

    let hit_shin_lead = layout.hit(68.0, 10.0);
    assert_eq!((hit_shin_lead.index, hit_shin_lead.side, hit_shin_lead.before), (3, Affinity::Downstream, Some(3)));
    assert_eq!(layout.caret(hit_shin_lead.index, hit_shin_lead.side, 1.0).x0, 70.0);
}
