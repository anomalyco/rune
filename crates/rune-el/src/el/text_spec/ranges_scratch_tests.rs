use std::borrow::Cow;
use std::rc::Rc;

use crate::text::{BareIcon, CaseSource, ColorSpan, PillChip, Replace};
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

#[test]
fn apply_case_preserves_shared_spans_when_rings_do_not_split() {
    let (w, b) = (Color::WHITE, Color::BLACK);

    // Aligned, spanning, boundary zero-width, boundary inverted, and disjoint rings keep ColorShared zero-copy.
    let mut color_spec = TextSpec::new(TextStr::from("a".repeat(20)));
    let shared_colors = SharedSpans::from_color_shared(Rc::from([
        ColorSpan::new(0, 4, w),
        ColorSpan::new(4, 10, b),
    ]));
    color_spec.spans = shared_colors.clone();
    color_spec.cold.rings = vec![
        (0, 4, w, 1.0),
        (0, 10, w, 1.0),
        (4, 4, w, 1.0),
        (10, 4, w, 1.0),
        (12, 18, w, 1.0),
    ];
    color_spec.apply_case();
    assert!(color_spec.spans.is_color_shared());
    assert!(color_spec.spans.ptr_eq(&shared_colors));

    // Aligned rings combined with case projection also keep ColorShared compact.
    let mut cased = TextSpec::new(TextStr::from("abcdefghij"));
    cased.spans = shared_colors.clone();
    cased.cold.rings = vec![(0, 4, w, 1.0), (4, 10, w, 1.0)];
    cased.set_case(Some(TextCase::Uppercase));
    cased.apply_case();
    assert!(cased.spans.is_color_shared());
    assert_eq!(cased.content_str(), "ABCDEFGHIJ");
    let cased_ranges: Vec<(u32, u32)> = cased.spans.as_color_spans().unwrap().iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(cased_ranges, vec![(0, 4), (4, 10)]);

    // Shared Rc<[Span]> stays zero-copy when no ring strictly splits a span.
    let mut full_spec = TextSpec::new(TextStr::from("a".repeat(10)));
    let shared_full = SharedSpans::from_shared(Rc::from([Span::new(0, 5).bold(), Span::new(5, 10).italic()]));
    full_spec.spans = shared_full.clone();
    full_spec.cold.rings = vec![(0, 5, w, 1.0), (5, 10, w, 1.0), (5, 5, w, 1.0)];
    full_spec.apply_case();
    assert!(full_spec.spans.ptr_eq(&shared_full));

    // Empty spans with rings stay empty.
    let mut empty = TextSpec::new(TextStr::from("a".repeat(10)));
    empty.cold.rings = vec![(2, 6, w, 1.0)];
    empty.apply_case();
    assert!(empty.spans.is_empty());
}

#[test]
fn apply_case_splits_color_shared_and_preserves_span_fields() {
    let (w, b) = (Color::WHITE, Color::BLACK);

    // Strictly splitting only the middle ColorSpan materializes exact sub-spans with colors intact.
    let mut spec = TextSpec::new(TextStr::from("a".repeat(15)));
    spec.spans = SharedSpans::from_color_shared(Rc::from([
        ColorSpan::new(0, 3, w),
        ColorSpan::new(3, 12, b),
        ColorSpan::new(12, 15, w),
    ]));
    spec.cold.rings = vec![(6, 9, w, 1.0)];
    spec.apply_case();
    assert!(!spec.spans.is_color_shared());
    let got: Vec<(u32, u32, Option<Color>)> = spec.spans.iter().map(|s| (s.start, s.end, s.color)).collect();
    assert_eq!(
        got,
        vec![
            (0, 3, Some(w)),
            (3, 6, Some(b)),
            (6, 9, Some(b)),
            (9, 12, Some(b)),
            (12, 15, Some(w)),
        ]
    );

    // All styling fields are cloned onto every split sub-segment.
    let styled = Span {
        start: 0,
        end: 12,
        weight: Some(700.0),
        mono: true,
        size: Some(15.0),
        color: Some(w),
        bg: Some(b),
        bg_pad: 2.5,
        underline: Some(w),
        italic: true,
    };
    let mut one = TextSpec::new(TextStr::from("a".repeat(12)));
    one.spans = SharedSpans::from_vec(vec![styled.clone()]);
    one.cold.rings = vec![(8, 10, w, 1.0), (2, 5, w, 1.0), (5, 8, w, 1.0)];
    one.apply_case();
    let expected: Vec<Span> = [(0, 2), (2, 5), (5, 8), (8, 10), (10, 12)]
        .into_iter()
        .map(|(start, end)| Span { start, end, ..styled.clone() })
        .collect();
    assert_eq!(one.spans.as_slice(), expected.as_slice());
}

#[test]
fn apply_case_ring_split_handles_unsorted_overlapping_and_degenerate_ranges() {
    let c = Color::WHITE;

    // Zig-zag unsorted/overlapping spans + duplicate, zero-width, and inverted rings.
    let mut spec = TextSpec::new(TextStr::from("a".repeat(30)));
    spec.spans = SharedSpans::from_vec(vec![
        Span::new(10, 20).bold(),
        Span::new(0, 15).italic(),
        Span::new(5, 12).mono(),
        Span::new(20, 30),
        Span::new(2, 4).bold(),
    ]);
    spec.cold.rings = vec![
        (3, 7, c, 1.0),
        (7, 3, c, 1.0),
        (14, 18, c, 1.0),
        (14, 18, c, 1.0),
        (14, 14, c, 1.0),
    ];
    spec.apply_case();
    let got: Vec<(u32, u32, Option<f32>, bool, bool)> = spec
        .spans
        .iter()
        .map(|s| (s.start, s.end, s.weight, s.italic, s.mono))
        .collect();
    assert_eq!(
        got,
        vec![
            (10, 14, Some(600.0), false, false),
            (14, 18, Some(600.0), false, false),
            (18, 20, Some(600.0), false, false),
            (0, 3, None, true, false),
            (3, 7, None, true, false),
            (7, 14, None, true, false),
            (14, 15, None, true, false),
            (5, 7, None, false, true),
            (7, 12, None, false, true),
            (20, 30, None, false, false),
            (2, 3, Some(600.0), false, false),
            (3, 4, Some(600.0), false, false),
        ]
    );

    // Zero-width and inverted rings inside a span still split at their endpoints (matching legacy bounds).
    let mut inv_ring = TextSpec::new(TextStr::from("a".repeat(10)));
    inv_ring.spans = SharedSpans::from_vec(vec![Span::new(0, 10).bold()]);
    inv_ring.cold.rings = vec![(7, 3, c, 1.0), (5, 5, c, 1.0)];
    inv_ring.apply_case();
    let inv_ranges: Vec<(u32, u32)> = inv_ring.spans.iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(inv_ranges, vec![(0, 3), (3, 5), (5, 7), (7, 10)]);

    // Zero-width spans drop and inverted spans normalize to (end, start) when rings are present.
    let mut degen = TextSpec::new(TextStr::from("a".repeat(10)));
    degen.spans = SharedSpans::from_vec(vec![Span::new(4, 4).bold(), Span::new(8, 2).italic()]);
    degen.cold.rings = vec![(4, 6, c, 1.0)];
    degen.apply_case();
    let degen_got: Vec<(u32, u32, bool)> = degen.spans.iter().map(|s| (s.start, s.end, s.italic)).collect();
    assert_eq!(degen_got, vec![(2, 8, true)]);
}

#[test]
fn has_display_projection_fast_path_for_hard_breaks() {
    for sample in ["plain", "non\u{00A0}breaking", "already…elided", "\u{2066}iso\u{2069}"] {
        let mut s = TextSpec::new(TextStr::from(sample));
        s.truncate = true;
        assert!(s.collapses_hard_breaks());
        assert!(!s.has_display_projection(), "unexpected projection for {sample:?}");
        assert!(s.cold.get().is_none(), "must stay zero-TextCold for {sample:?}");

        s.truncate = false;
        s.truncate_fade = true;
        assert!(s.collapses_hard_breaks());
        assert!(!s.has_display_projection());
    }

    let mut with_break = TextSpec::new(TextStr::from("a\u{2028}b"));
    assert!(!with_break.collapses_hard_breaks());
    assert!(!with_break.has_display_projection(), "nowrap without truncate does not collapse");
    with_break.truncate = true;
    assert!(with_break.collapses_hard_breaks());
    assert!(with_break.has_display_projection());
    with_break.wrap = true;
    assert!(!with_break.collapses_hard_breaks(), "wrap overrides truncate");
    assert!(!with_break.has_display_projection());
}

#[test]
fn replace_content_clears_stale_source_and_handles_redacted() {
    let mut spec = TextSpec::new(TextStr::from("first\nsecond"));
    spec.truncate = true;
    spec.apply_case();
    assert_eq!(spec.content_str(), "first second");
    assert!(spec.cold.source.is_some());

    spec.replace_content(TextStr::from("plain"));
    assert_eq!(spec.content_str(), "plain");
    assert_eq!(spec.source_text(), "plain");
    assert!(spec.cold.source.is_none());
    assert!(spec.shape().is_none());
    spec.apply_case();
    assert!(spec.cold.source.is_none());

    // Redacted replacement also clears and drops stale source (buffer zeroing is verified by
    // `watch_release` in `rune::el::text_tests`).
    let mut secret = TextSpec::new(TextStr::from("top-secret-alpha-beta"));
    secret.set_case(Some(TextCase::Uppercase));
    secret.apply_case();
    assert!(secret.cold.source.is_some());
    secret.redacted = true;
    secret.cold.secure_concealed = true;
    secret.replace_content(TextStr::from("next-secret"));
    assert_eq!(secret.content_str(), "next-secret");
    assert!(secret.cold.source.is_none());
    assert!(!secret.cold.secure_concealed);
}

#[test]
fn apply_case_remaps_color_shared_and_snapshots_uncopied_across_hard_breaks() {
    let (w, b) = (Color::WHITE, Color::BLACK);
    let shared = SharedSpans::from_color_shared(Rc::from([
        ColorSpan::new(0, 2, w),
        ColorSpan::new(2, 4, b),
        ColorSpan::new(6, 8, w),
    ]));
    let mut spec = TextSpec::new(TextStr::from("\n\nab\r\ncd\n"));
    spec.truncate = true;
    spec.spans = shared.clone();
    spec.apply_case();
    assert_eq!(spec.content_str(), "ab cd");
    assert!(spec.spans.is_color_shared());
    assert!(!spec.spans.ptr_eq(&shared), "shared Rc must not be mutated in place");
    let orig: Vec<(u32, u32)> = shared.as_color_spans().unwrap().iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(orig, vec![(0, 2), (2, 4), (6, 8)]);
    let mapped: Vec<(u32, u32)> = spec.spans.as_color_spans().unwrap().iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(mapped, vec![(0, 2), (3, 5)]);

    // Leading/trailing breaks collapse to "" even with empty `concealed`/`replacements`, so
    // `source_uncopied` and `source_a11y_replacements` must be snapshotted before remapping.
    let authored = "\n\u{2066}hi\u{2069}\n";
    let mut iso = TextSpec::new(TextStr::from(authored));
    iso.truncate_fade = true;
    iso.cold.uncopied = vec![(1, 4), (6, 9)];
    iso.cold.a11y_replacements = vec![(4, 6, "hello".into())];
    iso.apply_case();
    assert_eq!(iso.content_str(), "\u{2066}hi\u{2069}");
    assert!(iso.cold.source.as_ref().unwrap().has_concealed());
    assert_eq!(iso.cold.source_uncopied, vec![(1, 4), (6, 9)]);
    assert_eq!(iso.cold.source_a11y_replacements, vec![(4, 6, "hello".into())]);
    let copied = iso
        .extract_slice(
            0,
            iso.content.len() as u32,
            Extract { authored: true, drop_uncopied: true, labels: false, a11y_ranges: false },
        )
        .unwrap();
    assert_eq!(copied, "\nhi\n");
    let spoken = iso
        .extract_slice(
            0,
            iso.content.len() as u32,
            Extract { authored: true, drop_uncopied: true, labels: false, a11y_ranges: true },
        )
        .unwrap();
    assert_eq!(spoken, "\nhello\n");
}

#[test]
fn truncate_and_nowrap_unseal_memo_isolated_text() {
    use crate::Direction;
    use crate::el::text;
    use crate::memo::Built;

    let (built, _) = Built::new(text("a\nb").isolate(0..1, Direction::Ltr), 1.0, false, None);
    let cached = built.root.text.as_ref().unwrap();
    assert!(cached.flags.has_sealed_isolates());

    let trunc = built.placeholder(None).truncate();
    let ts = trunc.text.as_deref().unwrap();
    assert!(!ts.flags.has_sealed_isolates());
    assert_eq!(ts.content_str(), "a\nb");
    assert_eq!(ts.cold.isolates_slice(), &[(0, 1, Direction::Ltr)]);
    assert!(ts.collapses_hard_breaks());

    let fade = built.placeholder(None).truncate_fade();
    assert!(!fade.text.as_deref().unwrap().flags.has_sealed_isolates());
    assert!(cached.flags.has_sealed_isolates(), "cached memo root must remain sealed");

    let (wrapped, _) = Built::new(text("a\nb").isolate(0..1, Direction::Ltr).truncate().wrap(), 1.0, false, None);
    assert!(wrapped.root.text.as_ref().unwrap().flags.has_sealed_isolates());
    let nowrapped = wrapped.placeholder(None).nowrap();
    let nw = nowrapped.text.as_deref().unwrap();
    assert!(!nw.flags.has_sealed_isolates());
    assert!(nw.collapses_hard_breaks());
}

#[test]
fn apply_case_preserves_authored_cuts_inside_interior_break_run() {
    let mut spec = TextSpec::new(TextStr::from("a\n\nb"));
    spec.truncate = true;
    spec.cold.uncopied = vec![(1, 2)];
    spec.cold.a11y_replacements = vec![(1, 2, "SEP".into())];
    spec.apply_case();
    assert_eq!(spec.content_str(), "a b");
    assert!(!spec.cold.source.as_ref().unwrap().has_concealed());
    assert_eq!(spec.cold.source_uncopied, vec![(1, 2)]);
    assert_eq!(spec.cold.source_a11y_replacements, vec![(1, 2, "SEP".into())]);

    let copied = spec
        .extract_slice(0, 3, Extract { authored: true, drop_uncopied: true, labels: false, a11y_ranges: false })
        .unwrap();
    assert_eq!(copied, "a\nb", "uncopied(1..2) must drop only the first newline, not the whole collapsed run");

    let spoken = spec
        .extract_slice(0, 3, Extract { authored: true, drop_uncopied: false, labels: false, a11y_ranges: true })
        .unwrap();
    assert_eq!(spoken, "aSEP\nb", "a11y_replace(1..2) must replace only the first newline");
}

#[test]
fn apply_case_is_idempotent_when_already_projected_and_collapses_revealed_secure() {
    // Calling `apply_case` twice on uppercase-truncated text must not overwrite `source` with `"A B"`.
    let mut spec = TextSpec::new(TextStr::from("a\nb"));
    spec.truncate = true;
    spec.set_case(Some(TextCase::Uppercase));
    spec.apply_case();
    assert_eq!(spec.content_str(), "A B");
    assert_eq!(spec.source_text(), "a\nb");
    spec.apply_case();
    assert_eq!(spec.content_str(), "A B");
    assert_eq!(spec.source_text(), "a\nb");

    // Revealed secure text collapses hard breaks and remaps spans without retaining `source`.
    let mut rev = TextSpec::new(TextStr::from("a\r\nb"));
    rev.redacted = true;
    rev.truncate_fade = true;
    rev.cold.secure_revealed = true;
    rev.spans = SharedSpans::from_vec(vec![Span::new(3, 4).bold()]);
    rev.apply_case();
    assert_eq!(rev.content_str(), "a b");
    assert!(rev.content.capacity() > 0, "revealed secure content must remain heap-owned for wiping");
    assert!(rev.cold.source.is_none(), "revealed secure text must never retain CaseSource");
    let sr: Vec<(u32, u32)> = rev.spans.iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(sr, vec![(2, 3)]);

    // Pre-existing `source` on a newly redacted spec is cleared and dropped.
    spec.redacted = true;
    spec.apply_case();
    assert!(spec.cold.source.is_none());
}
