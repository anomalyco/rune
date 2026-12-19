use std::borrow::Cow;

use crate::text::{BareIcon, CaseSource, PillChip, Replace};
use crate::{Color, TextCase};

use super::*;

fn replaced_pill(start: u32, end: u32, label: &str) -> PillChip {
    PillChip {
        start,
        end,
        icon: None,
        icon_anim_rate: None,
        icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: Some(Box::new(BareIcon {
            size: 12.0,
            gap: 0.0,
            radius: 0.0,
            image: None,
            replace: Some(Replace {
                width: 12.0,
                ascent: 10.0,
                descent: 2.0,
                rise: 0.0,
                bleed: 0.0,
            }),
            label: Some(label.to_owned()),
            help: None,
        })),
    }
}

#[test]
fn extract_slice_preserves_order_and_overlap_rules_across_inline_and_spilled_cuts() {
    let authored: String = (0..14).map(|i| format!("x{i:02}y")).collect();
    let len = authored.len() as u32;
    assert_eq!(len, 56);

    let a11y_reps: Vec<(u32, u32, String)> = (0..10u32)
        .map(|i| {
            let label = if i == 3 {
                String::new()
            } else {
                format!("[R{i}]")
            };
            (i * 4 + 1, i * 4 + 3, label)
        })
        .collect();
    let uncopied = vec![(0, 12), (48, 52)];
    let pills = vec![
        replaced_pill(9, 11, "OVERLAP"),
        replaced_pill(41, 43, "IMG"),
    ];

    let expected_spoken = "[R0][R1][R2]xyx[R4]yx[R5]yx[R6]yx[R7]yx[R8]yx[R9]yxIMGyx11yx13y";
    let expected_a11y_only =
        "x[R0]yx[R1]yx[R2]yxyx[R4]yx[R5]yx[R6]yx[R7]yx[R8]yx[R9]yx10yx11yx12yx13y";
    let a11y_only = Extract {
        authored: true,
        drop_uncopied: false,
        labels: false,
        a11y_ranges: true,
    };

    // Direct (non-source-cuts) path: spilled (> 8 cuts), inline sub-slice, a11y-only, mid-cut,
    // and borrowed empty-cuts sub-slice.
    let mut direct = TextSpec::new(TextStr::from(authored.clone()));
    direct.cold.a11y_replacements = a11y_reps.clone();
    direct.cold.uncopied = uncopied.clone();
    direct.cold.pills = pills.clone();

    assert_eq!(
        direct.extract_slice(0, len, Extract::SPOKEN).as_deref(),
        Some(expected_spoken)
    );
    assert_eq!(
        direct.extract_slice(0, len, a11y_only).as_deref(),
        Some(expected_a11y_only)
    );
    assert_eq!(
        direct.extract_slice(36, len, Extract::SPOKEN).as_deref(),
        Some("x[R9]yxIMGyx11yx13y")
    );
    assert_eq!(
        direct.extract_slice(2, 6, Extract::SPOKEN).as_deref(),
        Some("[R1]")
    );
    assert!(matches!(
        direct.extract_slice(44, 48, Extract::SPOKEN),
        Some(Cow::Borrowed("x11y"))
    ));

    // Source-cuts path across all three source/display storage combinations.
    let (shown, src) = CaseSource::new(TextCase::Uppercase, authored);
    for (use_src_a11y, use_src_uncopied) in [(true, true), (true, false), (false, true)] {
        let mut spec = TextSpec::new(TextStr::from(shown.clone()));
        spec.cold.source = Some(Box::new(src.clone()));
        spec.cold.pills = pills.clone();
        if use_src_a11y {
            spec.cold.source_a11y_replacements = a11y_reps.clone();
        } else {
            spec.cold.a11y_replacements = a11y_reps.clone();
        }
        if use_src_uncopied {
            spec.cold.source_uncopied = uncopied.clone();
        } else {
            spec.cold.uncopied = uncopied.clone();
        }
        assert_eq!(
            spec.extract_slice(0, len, Extract::SPOKEN).as_deref(),
            Some(expected_spoken),
            "use_src_a11y={use_src_a11y} use_src_uncopied={use_src_uncopied}"
        );
        assert_eq!(
            spec.extract_slice(36, len, Extract::SPOKEN).as_deref(),
            Some("x[R9]yxIMGyx11yx13y")
        );
        assert_eq!(
            spec.extract_slice(2, 6, Extract::SPOKEN).as_deref(),
            Some("[R1]")
        );
        assert!(matches!(
            spec.extract_slice(44, 48, Extract::SPOKEN),
            Some(Cow::Borrowed("x11y"))
        ));
    }
}

#[test]
fn apply_case_ring_split_reuses_and_spills_inline_bounds() {
    let c = Color::WHITE;

    // Inline path (4 unique bounds <= 8).
    let mut small = TextSpec::new(TextStr::from("a".repeat(10)));
    small.spans = SharedSpans::from_vec(vec![Span::new(0, 10).bold()]);
    small.cold.rings = vec![(3, 7, c, 1.0), (3, 7, c, 1.0)];
    small.apply_case();
    let small_ranges: Vec<(u32, u32)> = small.spans.iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(small_ranges, vec![(0, 3), (3, 7), (7, 10)]);
    assert!(small.spans.iter().all(|s| s.weight == Some(600.0)));

    // Spill past 8 on span 0, then reuse cleared buffer on spans 1..=3.
    let mut spec = TextSpec::new(TextStr::from("a".repeat(50)));
    spec.spans = SharedSpans::from_vec(vec![
        Span::new(0, 30).bold(),
        Span::new(30, 40).italic(),
        Span::new(40, 40),
        Span::new(40, 50).mono(),
    ]);
    spec.cold.rings = vec![
        (20, 24, c, 1.0),
        (4, 8, c, 1.0),
        (12, 16, c, 1.0),
        (8, 28, c, 1.0),
        (2, 6, c, 1.0),
        (10, 14, c, 1.0),
        (18, 22, c, 1.0),
        (0, 30, c, 1.0),
        (33, 37, c, 1.0),
        (44, 44, c, 1.0),
        (44, 44, c, 1.0),
        (40, 50, c, 1.0),
    ];
    spec.apply_case();

    let got: Vec<(u32, u32, Option<f32>, bool, bool)> = spec
        .spans
        .iter()
        .map(|s| (s.start, s.end, s.weight, s.italic, s.mono))
        .collect();
    let mut expected = Vec::new();
    for w in [0u32, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 30].windows(2) {
        expected.push((w[0], w[1], Some(600.0), false, false));
    }
    for (a, b) in [(30, 33), (33, 37), (37, 40)] {
        expected.push((a, b, None, true, false));
    }
    for (a, b) in [(40, 44), (44, 50)] {
        expected.push((a, b, None, false, true));
    }
    assert_eq!(got, expected);
}
