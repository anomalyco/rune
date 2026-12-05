use std::borrow::Cow;

use rune_core::tok::TextStyle;
use unicode_segmentation::UnicodeSegmentation;

use super::{MiddleFit, MiddleTruncate, fit_middle, fit_middle_by};
use crate::{advance, with_fonts};

fn style() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(16.0)
}

fn unit_measure(s: &str) -> f32 {
    s.graphemes(true).count() as f32 * 10.0
}

#[test]
fn middle_truncate_defaults_builders_and_literals() {
    let def = MiddleTruncate::default();
    assert_eq!(def, MiddleTruncate::new());
    assert_eq!(def.tail_graphemes, None);
    assert_eq!(def.ellipsis_str(), "…");
    assert!(def.is_default());

    let tailored = MiddleTruncate::tail(7).ellipsis("...");
    assert_eq!(tailored.tail_graphemes, Some(7));
    assert_eq!(tailored.ellipsis_str(), "...");
    assert!(!tailored.is_default());

    let literal = MiddleTruncate {
        tail_graphemes: Some(7),
        ellipsis: Cow::Owned(String::from("...")),
    };
    assert_eq!(tailored, literal);

    let reset = tailored.even().ellipsis(MiddleTruncate::DEFAULT_ELLIPSIS);
    assert!(reset.is_default());

    let zero = MiddleTruncate::new().tail_graphemes(0);
    assert_eq!(zero.tail_graphemes, Some(0));
    assert!(!zero.is_default());
}

#[test]
fn fit_middle_empty_and_fitting_inputs_borrow_unchanged() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let s = style();
    let opts = MiddleTruncate::tail(4).ellipsis("...");

    let empty = fit_middle("", s, 100.0, &opts);
    assert_eq!(empty, MiddleFit { head: 0, tail: 0, truncated: false, width: 0.0 });
    assert!(matches!(empty.format("", "..."), Cow::Borrowed("")));

    let label = "report.pdf";
    let full = advance(label, s);
    for w in [full, full + 50.0, f32::INFINITY] {
        let fit = fit_middle(label, s, w, &opts);
        assert!(!fit.truncated, "width {w} should fit {label:?}");
        assert_eq!(fit.head, label.len());
        assert_eq!(fit.tail, label.len());
        assert_eq!(fit.prefix(label), label);
        assert_eq!(fit.suffix(label), "");
        assert_eq!(fit.width, full);
        assert!(matches!(fit.format(label, "..."), Cow::Borrowed(b) if b == label));
    }
}

#[test]
fn fit_middle_ascii_preserves_requested_tail_and_shrinks_prefix() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let s = style();
    let text = "quarterly_financial_report_v3.pdf";
    let opts = MiddleTruncate::tail(7).ellipsis("...");
    let min_tail_w = advance("..._v3.pdf", s);
    let full_w = advance(text, s);
    assert!(min_tail_w < full_w);

    let mut saw_prefix_and_tail = false;
    let mut prev_head = 0usize;
    let mut w = min_tail_w + 1.0;
    while w < full_w - 1.0 {
        let fit = fit_middle(text, s, w, &opts);
        assert!(fit.truncated, "expected truncation at w={w}");
        assert_eq!(fit.suffix(text), "_v3.pdf", "tail lost at w={w}");
        assert!(fit.head < fit.tail, "must hide at least one grapheme at w={w}");
        assert!(fit.head >= prev_head, "prefix should grow monotonically: {} < {} at w={w}", fit.head, prev_head);
        prev_head = fit.head;
        let formatted = fit.format(text, opts.ellipsis_str());
        assert!(matches!(formatted, Cow::Owned(_)));
        assert!(formatted.ends_with("..._v3.pdf"), "{formatted}");
        assert_eq!(fit.width, advance(&formatted, s));
        assert!(fit.width <= w, "width {} exceeded max {w} for {formatted:?}", fit.width);
        if fit.head > 0 {
            saw_prefix_and_tail = true;
        }
        w += 8.0;
    }
    assert!(saw_prefix_and_tail, "expected intermediate widths to keep both prefix and tail");

    // Path tail preservation (`src/components/.../Button.tsx`).
    let path = "src/components/navigation/sidebar/Button.tsx";
    let leaf = "/Button.tsx";
    let path_opts = MiddleTruncate::tail(leaf.graphemes(true).count()).ellipsis("...");
    let mid_w = (advance(".../Button.tsx", s) + advance(path, s)) * 0.5;
    let fit = fit_middle(path, s, mid_w, &path_opts);
    assert!(fit.truncated);
    assert_eq!(fit.suffix(path), leaf);
    assert!(fit.prefix(path).starts_with("src/"));
    assert!(fit.width <= mid_w);
}

#[test]
fn fit_middle_falls_back_to_end_truncation_when_narrower_than_ellipsis_plus_tail() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let s = style();
    let text = "quarterly_financial_report_v3.pdf";
    let opts = MiddleTruncate::tail(14).ellipsis("...");
    let tail = &text[text.len() - 14..];
    let ellipsis_w = advance("...", s);
    let tail_total_w = advance(&format!("...{tail}"), s);
    let narrow_w = ellipsis_w + (tail_total_w - ellipsis_w) * 0.4;

    let fit = fit_middle(text, s, narrow_w, &opts);
    assert!(fit.truncated);
    assert_eq!(fit.tail, text.len(), "fallback must be end truncation (empty suffix)");
    assert!(fit.head > 0, "expected non-empty prefix at narrow_w={narrow_w}");
    assert!(fit.format(text, "...").ends_with("..."));
    assert!(fit.width <= narrow_w);

    // Narrower than even 1 grapheme + ellipsis: keeps ellipsis alone.
    let tiny = fit_middle(text, s, ellipsis_w + 0.1, &opts);
    assert!(tiny.truncated);
    assert_eq!(tiny.head, 0);
    assert_eq!(tiny.tail, text.len());
    assert_eq!(tiny.format(text, "..."), "...");

    // Zero, negative, NaN, and -inf widths clamp to 0.0.
    for bad in [0.0, -25.0, f32::NAN, f32::NEG_INFINITY] {
        let r = fit_middle(text, s, bad, &opts);
        assert!(r.truncated);
        assert_eq!((r.head, r.tail), (0, text.len()));
        assert_eq!(r.width, ellipsis_w);
    }
}

#[test]
fn fit_middle_tail_longer_than_or_equal_to_string() {
    let text = "report.pdf";
    let n = text.graphemes(true).count();
    for tail_g in [n, n + 1, n + 100, usize::MAX] {
        let opts = MiddleTruncate::tail(tail_g).ellipsis("...");
        // Fits whole string -> uncut.
        let uncut = fit_middle_by(text, 200.0, &opts, unit_measure);
        assert!(!uncut.truncated);
        assert_eq!(uncut.format(text, "..."), text);

        // Overflows -> falls back cleanly to end truncation without panicking.
        let cut = fit_middle_by(text, 70.0, &opts, unit_measure);
        assert!(cut.truncated);
        assert_eq!(cut.tail, text.len());
        assert_eq!(cut.format(text, "..."), "repo...");
        assert_eq!(cut.width, 70.0);
    }
}

#[test]
fn fit_middle_zero_tail_performs_end_truncation_with_custom_ellipsis() {
    let text = "quarterly_report.pdf";
    let opts_ascii = MiddleTruncate::tail(0).ellipsis("...");
    let fit = fit_middle_by(text, 90.0, &opts_ascii, unit_measure);
    assert!(fit.truncated);
    assert_eq!(fit.tail, text.len());
    assert_eq!(fit.format(text, "..."), "quarte...");

    let opts_unicode = MiddleTruncate::tail(0);
    let fit_u = fit_middle_by(text, 90.0, &opts_unicode, unit_measure);
    assert!(fit_u.truncated);
    assert_eq!(fit_u.tail, text.len());
    assert_eq!(fit_u.format(text, "…"), "quarterl…");

    // Trims trailing whitespace right before ellipsis.
    let spaced = "hello   world";
    let fit_s = fit_middle_by(spaced, 90.0, &opts_ascii, unit_measure);
    assert_eq!(fit_s.format(spaced, "..."), "hello...");
}

#[test]
fn fit_middle_custom_ellipsis_lengths_including_empty_and_multibyte() {
    let text = "abcdefghij.rs";
    for (ellipsis, budget, expected) in [
        ("...", 100.0, "abc...j.rs"),
        ("..", 100.0, "abcd..j.rs"),
        (" ⋯ ", 100.0, "abc ⋯ j.rs"),
        ("", 100.0, "abcdefj.rs"),
        ("•••", 100.0, "abc•••j.rs"),
    ] {
        // Tail of 4 graphemes: "j.rs" -> width 40.
        let opts = MiddleTruncate::tail(4).ellipsis(ellipsis);
        let fit = fit_middle_by(text, budget, &opts, unit_measure);
        assert!(fit.truncated, "ellipsis={ellipsis:?}");
        assert_eq!(fit.format(text, ellipsis), expected, "ellipsis={ellipsis:?}");
        assert_eq!(fit.suffix(text), "j.rs");
        assert!(fit.width <= budget);
    }

    // Real shaper check with multi-byte and empty ellipsis.
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let s = style();
    let long = "very_long_attachment_filename_final_v3.pdf";
    for ellipsis in ["...", " ⋯ ", "»", ""] {
        let opts = MiddleTruncate::tail(7).ellipsis(ellipsis);
        let mid_w = (advance(&format!("{ellipsis}_v3.pdf"), s) + advance(long, s)) * 0.5;
        let fit = fit_middle(long, s, mid_w, &opts);
        assert!(fit.truncated);
        assert_eq!(fit.suffix(long), "_v3.pdf");
        let out = fit.format(long, ellipsis);
        assert!(out.contains(ellipsis));
        assert!(fit.width <= mid_w);
        assert_eq!(fit.width, advance(&out, s));
    }
}

#[test]
fn fit_middle_multibyte_utf8_cjk_combining_and_emoji_respect_grapheme_boundaries() {
    // CJK filename: each kanji is 3 UTF-8 bytes, counted as 1 grapheme cluster.
    let cjk = "東京大阪名古屋福岡札幌_第3版.pdf";
    let cjk_opts = MiddleTruncate::tail(8).ellipsis("...");
    let fit_cjk = fit_middle_by(cjk, 140.0, &cjk_opts, unit_measure);
    assert_eq!(fit_cjk.suffix(cjk), "_第3版.pdf");
    assert_eq!(fit_cjk.format(cjk, "..."), "東京大..._第3版.pdf");

    // Combining accent: `e\u{0301}` is 1 grapheme cluster (3 UTF-8 bytes).
    let accented = "re\u{0301}sume\u{0301}_final_cafe\u{0301}.pdf";
    let acc_opts = MiddleTruncate::tail(8).ellipsis("…");
    let fit_acc = fit_middle_by(accented, 130.0, &acc_opts, unit_measure);
    assert_eq!(fit_acc.suffix(accented), "cafe\u{0301}.pdf");
    assert_eq!(fit_acc.prefix(accented), "re\u{0301}su");

    // ZWJ family emoji and flag sequences are single grapheme clusters.
    let emoji = "alpha_👨‍👩‍👧‍👦_beta_🇯🇵_👩‍👩‍👧‍👦.png";
    let bounds: Vec<usize> = emoji
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([emoji.len()])
        .collect();
    let emoji_opts = MiddleTruncate::tail(5).ellipsis("...");
    let fit_em = fit_middle_by(emoji, 140.0, &emoji_opts, unit_measure);
    assert_eq!(fit_em.suffix(emoji), "👩‍👩‍👧‍👦.png");
    assert!(bounds.contains(&fit_em.head) && bounds.contains(&fit_em.tail));

    // Real shaper sweep across mixed scripts (ZWJ emoji, combining, RTL, flags, Devanagari, CJK).
    let mixed = "👩‍👩‍👧‍👦 cafe\u{301} 東京 שלום 🇯🇵 नमस्ते e\u{301}e\u{301} 👩‍👩‍👧‍👦.pdf";
    let mixed_bounds: Vec<usize> = mixed
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([mixed.len()])
        .collect();
    // Pin thread-scoped default fonts so concurrent tests calling TextSystem::new with other
    // sans families cannot swap the process-wide measurer between fit_middle() and advance().
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let s = style();
    let full_w = advance(mixed, s);
    for tail in [None, Some(0), Some(5), Some(12), Some(99)] {
        let opts = MiddleTruncate { tail_graphemes: tail, ellipsis: Cow::Borrowed("...") };
        let mut w = 0.0f32;
        while w <= full_w + 10.0 {
            let fit = fit_middle(mixed, s, w, &opts);
            assert!(mixed.is_char_boundary(fit.head) && mixed.is_char_boundary(fit.tail));
            assert!(
                mixed_bounds.contains(&fit.head) && mixed_bounds.contains(&fit.tail),
                "tail={tail:?} w={w}: split inside grapheme ({}, {})",
                fit.head,
                fit.tail
            );
            assert!(fit.head <= fit.tail);
            if fit.truncated {
                let out = fit.format(mixed, "...");
                assert_eq!(fit.width, advance(&out, s), "tail={tail:?} w={w} out={out:?}");
            }
            w += 11.0;
        }
    }
}

#[test]
fn fit_middle_even_split_and_explicit_tail_whitespace() {
    // Default even split keeps prefix and suffix within 1 grapheme of each other.
    let text = "abcdefghijklmnopqrstuvwxyz";
    let fit = fit_middle_by(text, 100.0, &MiddleTruncate::default(), unit_measure);
    assert!(fit.truncated);
    let h = fit.prefix(text).graphemes(true).count();
    let t = fit.suffix(text).graphemes(true).count();
    assert!(h.abs_diff(t) <= 1, "head={h} tail={t}");
    assert_eq!(fit.format(text, "…"), "abcde…wxyz");

    // Explicit tail preserves a leading space in the tail, while trimming trailing space in prefix.
    let doc = "hello   world v3.pdf";
    let opts = MiddleTruncate::tail(7).ellipsis("...");
    // Suffix is exact 7 graphemes: " v3.pdf".
    // Budget 150 -> 5 prefix graphemes + 3 ellipsis + 7 tail = 15 graphemes.
    let fit_doc = fit_middle_by(doc, 160.0, &opts, unit_measure);
    assert_eq!(fit_doc.suffix(doc), " v3.pdf");
    assert!(!fit_doc.prefix(doc).ends_with(' '), "prefix should trim trailing spaces: {:?}", fit_doc.prefix(doc));
    assert_eq!(fit_doc.format(doc, "..."), "hello... v3.pdf");
}

#[test]
fn fit_middle_single_grapheme_overflow_and_fit() {
    let opts = MiddleTruncate::tail(3).ellipsis("...");
    let fit_ok = fit_middle_by("👨‍👩‍👧‍👦", 10.0, &opts, unit_measure);
    assert!(!fit_ok.truncated);

    let fit_cut = fit_middle_by("👨‍👩‍👧‍👦", 5.0, &opts, unit_measure);
    assert!(fit_cut.truncated);
    assert_eq!((fit_cut.head, fit_cut.tail), (0, "👨‍👩‍👧‍👦".len()));
    assert_eq!(fit_cut.format("👨‍👩‍👧‍👦", "..."), "...");
}
