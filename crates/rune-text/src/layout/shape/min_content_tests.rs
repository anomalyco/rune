//! Unit tests for width-only horizontal `MinContent` width computation and incremental `MinTop2`
//! updates (`#9373`).

#![forbid(unsafe_code)]

use rune_core::tok::TextStyle;

use super::super::incremental::take_incremental_hits;
use super::{MinTop2, scan_min_content_width, take_min_width_hits};
use crate::engine::breaker::splice::last_rebuilt_lines;
use crate::paragraphs::ParagraphLayout;
use crate::{
    Alignment, FontConfig, HangingIndent, Keep, Span, TextDir, TextInput, TextLayout, TextSystem,
};
use rune_text_types::edit::hints::{clear_edit_hints, fx_hash_bytes};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn isolated_inter() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .bundled_fonts(false)
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    )
}

fn next_model_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0x9373_0000_0001);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn note_hint(text: &str, model: u64, rev: u64) {
    ParagraphLayout::note_edit_hint(
        text.as_ptr().addr(),
        text.len(),
        model,
        rev,
        fx_hash_bytes(text.as_bytes()),
        None,
    );
}

fn cold_min_width(text: &str, style: TextStyle, scale: f32, wrap_anywhere: bool) -> f32 {
    let mut ts = isolated_inter();
    let mut spec = TextInput::plain(text, &[], style);
    spec.wrap_anywhere = wrap_anywhere;
    ts.layout_for_spec(&spec, scale, Some(0.0), Alignment::Start)
        .width()
}

fn has_zero_width_entry(ts: &TextSystem) -> bool {
    ts.layouts.values().any(|e| e.value.max_width == Some(0.0))
}

#[test]
fn min_top2_promotes_runner_up_and_fails_closed_when_unknown() {
    let mut t = MinTop2::EMPTY;
    for w in [40.0_f32, 60.0, 100.0, 60.0, 60.0, 20.0] {
        t.push(w);
    }
    assert_eq!(t.max().to_bits(), 100.0_f32.to_bits());

    // Splitting sole max (100 -> 50 + 50) promotes surviving second (60, count 3) without rescan.
    assert!(t.remove(100.0).is_some());
    assert!(t.promote_if_empty().is_some());
    t.push(50.0);
    t.push(50.0);
    assert_eq!(t.max().to_bits(), 60.0_f32.to_bits());

    // Adding 80 restores exact second_known (second = 60, count 3).
    t.push(80.0);
    assert_eq!(t.max().to_bits(), 80.0_f32.to_bits());
    assert!(t.remove(80.0).is_some());
    assert!(t.promote_if_empty().is_some());
    assert_eq!(t.max().to_bits(), 60.0_f32.to_bits());

    // Removing all remaining 60s while second_known == false must fail closed to None.
    assert!(t.remove(60.0).is_some());
    assert!(t.remove(60.0).is_some());
    assert!(t.remove(60.0).is_some());
    assert!(t.promote_if_empty().is_none());

    // Removing every line from a known-empty-second table resets to EMPTY (0.0).
    let mut small = MinTop2::EMPTY;
    small.push(42.0);
    assert!(small.remove(42.0).is_some());
    assert!(small.promote_if_empty().is_some());
    assert_eq!(small.max().to_bits(), 0.0_f32.to_bits());
}

#[test]
fn scan_min_content_width_matches_width_zero_layout_zero_ulp() {
    let prose =
        "In the morning everyone went to the park to watch a game and have some tea. ".repeat(6);
    let ligs =
        "find first workflow -> arrow => fat-arrow hyphenated-word alpha/beta/gamma. ".repeat(6);
    let trailing = format!("{}     ", "alpha beta gamma delta epsilon zeta ".repeat(10));
    let nbsp = "non\u{00a0}breaking\u{00a0}phrase separated by spaces and punctuation. ".repeat(6);
    let accented = "caf\u{00e9} r\u{00e9}sum\u{00e9} na\u{00ef}ve separated by spaces. ".repeat(10);
    let tabs = "col1\tcol2\tindented\twords with spaces and punctuation, ready! ".repeat(6);
    let unbroken = "W".repeat(512);

    let cases: &[(&str, &str)] = &[
        ("prose", &prose),
        ("ligs", &ligs),
        ("trailing", &trailing),
        ("nbsp", &nbsp),
        ("accented", &accented),
        ("tabs", &tabs),
        ("unbroken", &unbroken),
    ];

    for (label, text) in cases {
        for mono in [false, true] {
            let style = if mono {
                TextStyle::new(13.0, 400.0).mono().lh(18.0)
            } else {
                TextStyle::new(14.0, 400.0).lh(20.0)
            };
            for scale in [1.0_f32, 1.25, 1.333, 2.0] {
                for wrap_anywhere in [false, true] {
                    let mut ts = isolated_inter();
                    let mut spec = TextInput::plain(text, &[], style);
                    spec.wrap_anywhere = wrap_anywhere;
                    let def =
                        ts.layout_for_spec(&spec, scale, Some(320.0 * scale), Alignment::Start);
                    let expected = cold_min_width(text, style, scale, wrap_anywhere);
                    let Some(scanned) = scan_min_content_width(&def.shaped, wrap_anywhere) else {
                        assert!(
                            (*label == "accented" || (*label == "tabs" && mono))
                                && def.shaped.runs.len() > 1,
                            "{label} mono={mono} s={scale} wa={wrap_anywhere}: expected scan (runs={})",
                            def.shaped.runs.len(),
                        );
                        let resolved = ts
                            .layout_for_spec(&spec, scale, Some(0.0), Alignment::Start)
                            .width();
                        assert_eq!(
                            resolved.to_bits(),
                            expected.to_bits(),
                            "{label} mono={mono} s={scale} wa={wrap_anywhere}: fallback {resolved} vs {expected}",
                        );
                        continue;
                    };
                    assert_eq!(
                        scanned.max().to_bits(),
                        expected.to_bits(),
                        "{label} mono={mono} s={scale} wa={wrap_anywhere}: {} vs {expected}",
                        scanned.max(),
                    );
                }
            }
        }
    }
}

#[test]
fn incremental_width_only_probe_skips_width_zero_layout_and_tracks_edits_zero_ulp() {
    clear_edit_hints();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0_f32;
    let def_w = 440.0_f32;
    let sentence = "In the morning everyone went to the park to watch a game and have some tea. ";
    let mut text = sentence.repeat(360); // ~27 KB
    // Insert a sole widest word near the middle so we can split it and verify O(changed) promotion.
    let widest_word = "supercalifragilisticexpialidocious";
    let mid_pos = text.len() / 2;
    let mid_insert = text[..mid_pos].rfind(' ').map_or(0, |p| p + 1);
    text.insert_str(mid_insert, &format!("{widest_word} "));

    let mut ts = isolated_inter();
    let model = next_model_id();
    let mut rev = 1u64;

    fn make_spec(s: &str) -> TextInput<'_> {
        TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(crate::Flow::Ltr)),
            ..TextInput::plain(s, &[], TextStyle::new(14.0, 400.0).lh(20.0))
        }
    }

    // 1. Opening probe shapes once at None (no width-0 BrokenParagraph), then Definite moves in place.
    note_hint(&text, model, rev);
    let _ = take_min_width_hits();
    let open_w = ts
        .try_measure_min_content_width_only(&make_spec(&text), scale, None)
        .expect("opening width-only probe");
    assert_eq!(take_min_width_hits(), (0, 0, 1));
    assert_eq!(
        open_w.to_bits(),
        cold_min_width(&text, style, scale, false).to_bits()
    );
    assert!(
        !has_zero_width_entry(&ts),
        "opening probe must not cache a width-0 layout"
    );

    // Repeat probe in the same commit hits the slot's cached MinTop2 in O(1).
    let repeat_w = ts
        .try_measure_min_content_width_only(&make_spec(&text), scale, None)
        .expect("repeat probe");
    assert_eq!(repeat_w.to_bits(), open_w.to_bits());
    assert_eq!(take_min_width_hits(), (1, 0, 0));

    let def0 = ts.layout_text(
        &make_spec(&text),
        true,
        scale,
        Some(def_w),
        Alignment::Start,
        None,
    );
    let TextLayout::Single(def0_bp) = def0 else {
        panic!("expected single-paragraph layout")
    };
    assert!(def0_bp.len() > 200);
    drop(def0_bp);
    ts.end_commit();

    // 2. End edits hit incremental MinTop2 update, rebuild <= 8 definite lines, and hit Definite cache in O(1).
    let _ = take_min_width_hits();
    let _ = take_incremental_hits();
    let rebroken_before = ts.rebroken;
    let mut total_inc_hits = 0usize;
    for ch in "ae wkphost a".chars() {
        text.push(ch);
        rev += 1;
        note_hint(&text, model, rev);
        let w = ts
            .try_measure_min_content_width_only(&make_spec(&text), scale, Some(def_w))
            .expect("end edit width-only probe");
        let (c_hits, i_hits, s_hits) = take_min_width_hits();
        assert_eq!(
            (c_hits, s_hits),
            (0, 0),
            "end edit '{ch}' must update MinTop2 without rescan"
        );
        assert_eq!(i_hits, 1);
        total_inc_hits += i_hits;
        assert!(
            !has_zero_width_entry(&ts),
            "end edit '{ch}' must never insert width-0 layout"
        );
        assert_eq!(
            w.to_bits(),
            cold_min_width(&text, style, scale, false).to_bits()
        );
        assert!(
            last_rebuilt_lines() <= 8,
            "end edit '{ch}' rebuilt {} lines",
            last_rebuilt_lines()
        );

        let def_tl = ts.layout_text(
            &make_spec(&text),
            true,
            scale,
            Some(def_w),
            Alignment::Start,
            None,
        );
        drop(def_tl);
        ts.end_commit();
    }
    assert_eq!(total_inc_hits, 12);
    assert_eq!(take_incremental_hits().0, 12);
    assert_eq!(
        ts.rebroken, rebroken_before,
        "predicted definite width must hit cache with 0 rebreaks"
    );

    // 3. Split the sole widest word unequally: MinTop2 promotes runner-up with 0 full rescans.
    let split_at = text.find(widest_word).expect("widest word") + 12;
    text.insert(split_at, ' ');
    rev += 1;
    note_hint(&text, model, rev);
    let _ = take_min_width_hits();
    let split_w = ts
        .try_measure_min_content_width_only(&make_spec(&text), scale, Some(def_w))
        .expect("split sole max");
    assert_eq!(
        take_min_width_hits(),
        (0, 1, 0),
        "splitting sole widest word must promote runner-up without rescan"
    );
    assert!(
        split_w < open_w,
        "splitting sole widest word must shrink min-content width"
    );
    assert_eq!(
        split_w.to_bits(),
        cold_min_width(&text, style, scale, false).to_bits()
    );
    assert!(!has_zero_width_entry(&ts));
    ts.end_commit();

    // 4. Simultaneous resize (wrong predicted_width 440 -> actual 340) + middle join (removes both
    //    max and second in one edit window, exercising fail-closed single-pass rescan).
    assert_eq!(text.remove(split_at), ' ');
    rev += 1;
    note_hint(&text, model, rev);
    let _ = take_min_width_hits();
    let join_w = ts
        .try_measure_min_content_width_only(&make_spec(&text), scale, Some(def_w))
        .expect("join back");
    assert_eq!(take_min_width_hits(), (0, 0, 1));
    assert_eq!(join_w.to_bits(), open_w.to_bits());
    let resized = ts.layout_text(
        &make_spec(&text),
        true,
        scale,
        Some(340.0),
        Alignment::Start,
        None,
    );
    let TextLayout::Single(resized_bp) = resized else {
        panic!("expected single")
    };
    assert_eq!(resized_bp.max_width, Some(340.0));
    drop(resized_bp);
    assert!(!has_zero_width_entry(&ts));
    ts.end_commit();

    // 5. After `rest_held_only()` clears incremental slots, first edit with `predicted_width` still
    //    avoids creating a width-0 BrokenParagraph and matches cold width bit-for-bit.
    ts.rest_held_only();
    text.insert_str(0, "lead ");
    rev += 1;
    note_hint(&text, model, rev);
    let _ = take_min_width_hits();
    let post_rest_w = ts
        .try_measure_min_content_width_only(&make_spec(&text), scale, Some(340.0))
        .expect("post-rest probe");
    assert_eq!(take_min_width_hits(), (0, 0, 1));
    assert_eq!(
        post_rest_w.to_bits(),
        cold_min_width(&text, style, scale, false).to_bits()
    );
    assert!(!has_zero_width_entry(&ts));

    // 5b. A direct `layout_text` edit bypassing the width-only probe invalidates `min_content_top2`
    //     so a subsequent probe never returns a stale cached width.
    let giant = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
    text.push_str(&format!(" {giant}"));
    rev += 1;
    note_hint(&text, model, rev);
    let bypassed = ts.layout_text(
        &make_spec(&text),
        true,
        scale,
        Some(340.0),
        Alignment::Start,
        None,
    );
    drop(bypassed);
    ts.end_commit();
    let _ = take_min_width_hits();
    let after_bypass = ts
        .try_measure_min_content_width_only(&make_spec(&text), scale, Some(340.0))
        .expect("post-bypass probe");
    assert_eq!(take_min_width_hits(), (0, 0, 1));
    assert_eq!(
        after_bypass.to_bits(),
        cold_min_width(&text, style, scale, false).to_bits()
    );
    assert!(after_bypass > open_w);

    // 6. Direct `Some(0.0)` call after a definite layout skips `rebreak_incremental_from` cleanly
    //    and still produces the exact width-0 layout.
    let def_direct = ts.layout_input(
        &TextInput::plain(&text, &[], style),
        scale,
        Some(340.0),
        Alignment::Start,
        Keep::Cached,
    );
    drop(def_direct);
    ts.end_commit();
    text.push('z');
    rev += 1;
    note_hint(&text, model, rev);
    let direct_min = ts.layout_input(
        &TextInput::plain(&text, &[], style),
        scale,
        Some(0.0),
        Alignment::Start,
        Keep::Cached,
    );
    assert_eq!(
        direct_min.width().to_bits(),
        cold_min_width(&text, style, scale, false).to_bits()
    );
    clear_edit_hints();
}

#[test]
fn width_only_probe_fails_closed_for_ineligible_inputs() {
    let mut ts = isolated_inter();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let long = "alpha beta gamma delta epsilon zeta eta theta ".repeat(8);
    assert!(long.len() >= 256);

    assert!(
        ts.try_measure_min_content_width_only(&TextInput::plain("short", &[], style), 1.0, None)
            .is_none()
    );

    let multi = format!("{long}\n{long}");
    let multi_bp = TextInput {
        by_paragraph: true,
        ..TextInput::plain(&multi, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&multi_bp, 1.0, None)
            .is_none()
    );
    assert!(
        ts.try_measure_min_content_width_only(&TextInput::plain(&multi, &[], style), 1.0, None)
            .is_none()
    );

    let rtl = "שלום עולם ".repeat(40);
    let rtl_in = TextInput {
        dir: TextDir::Fixed(crate::Flow::Rtl),
        ..TextInput::plain(&rtl, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&rtl_in, 1.0, None)
            .is_none()
    );

    let mixed_bidi = format!("{long} שלום");
    assert!(
        ts.try_measure_min_content_width_only(
            &TextInput::plain(&mixed_bidi, &[], style),
            1.0,
            None
        )
        .is_none()
    );

    let bold = [Span::new(0, 5).bold()];
    assert!(
        ts.try_measure_min_content_width_only(&TextInput::plain(&long, &bold, style), 1.0, None)
            .is_none()
    );

    let redacted = TextInput {
        redacted: true,
        ..TextInput::plain(&long, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&redacted, 1.0, None)
            .is_none()
    );

    let pretty = TextInput {
        pretty: true,
        ..TextInput::plain(&long, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&pretty, 1.0, None)
            .is_none()
    );

    let hang = TextInput {
        hanging_indent: HangingIndent::Points(16.0),
        ..TextInput::plain(&long, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&hang, 1.0, None)
            .is_none()
    );

    let indent = TextInput {
        text_indent: 12.0,
        ..TextInput::plain(&long, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&indent, 1.0, None)
            .is_none()
    );

    let by_line = TextInput {
        by_paragraph: true,
        by_line: true,
        ..TextInput::plain(&long, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&by_line, 1.0, None)
            .is_none()
    );

    let total_fit = TextInput {
        total_fit: true,
        ..TextInput::plain(&long, &[], style)
    };
    assert!(
        ts.try_measure_min_content_width_only(&total_fit, 1.0, None)
            .is_none()
    );
}

fn cold_min_width_spec(spec: &TextInput<'_>, scale: f32) -> f32 {
    let mut ts = isolated_inter();
    ts.layout_for_spec(spec, scale, Some(0.0), Alignment::Start)
        .width()
}

fn assert_probe_or_fallback_matches_cold(
    ts: &mut TextSystem,
    spec: &TextInput<'_>,
    scale: f32,
    predicted_width: Option<f32>,
    label: &str,
) -> Option<f32> {
    let probed = ts.try_measure_min_content_width_only(spec, scale, predicted_width);
    let resolved = probed.unwrap_or_else(|| {
        ts.layout_for_spec(spec, scale, Some(0.0), Alignment::Start)
            .width()
    });
    let expected = cold_min_width_spec(spec, scale);
    assert_eq!(
        resolved.to_bits(),
        expected.to_bits(),
        "{label}: resolved {resolved} (probed={probed:?}) != cold {expected}",
    );
    probed
}

#[test]
fn min_content_cold_parity_cjk_empty_font_size_rtl_and_bidi() {
    clear_edit_hints();
    let style_14 = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut ts = isolated_inter();
    let model = next_model_id();
    let mut rev = 1u64;

    // 1. CJK (pure and mixed with ASCII) across scales and wrap_anywhere modes.
    let cjk = "日本語のテキスト折り返しテスト、漢字とひらがなとカタカナ。".repeat(12);
    let cjk_mixed = "日本語のテスト alpha beta 漢字とカタカナ。".repeat(12);
    for (label, text) in [("cjk", &cjk), ("cjk_mixed", &cjk_mixed)] {
        for scale in [1.0_f32, 1.5] {
            for wrap_anywhere in [false, true] {
                let mut spec = TextInput::plain(text, &[], style_14);
                spec.wrap_anywhere = wrap_anywhere;
                assert_probe_or_fallback_matches_cold(
                    &mut ts,
                    &spec,
                    scale,
                    Some(320.0 * scale),
                    &format!("{label} s={scale} wa={wrap_anywhere}"),
                );
                let mut scan_ts = isolated_inter();
                let def =
                    scan_ts.layout_for_spec(&spec, scale, Some(320.0 * scale), Alignment::Start);
                if let Some(scanned) = scan_min_content_width(&def.shaped, wrap_anywhere) {
                    let expected = cold_min_width_spec(&spec, scale);
                    assert_eq!(
                        scanned.max().to_bits(),
                        expected.to_bits(),
                        "{label} scan s={scale} wa={wrap_anywhere}",
                    );
                }
            }
        }
    }

    // 2. Empty text (both initially and after warming the slot with a long paragraph).
    let empty_spec = TextInput::plain("", &[], style_14);
    assert!(
        assert_probe_or_fallback_matches_cold(&mut ts, &empty_spec, 1.0, None, "empty").is_none()
    );
    let long = "alpha beta gamma supercalifragilistic delta epsilon zeta. ".repeat(8);
    assert!(long.len() >= 256);
    note_hint(&long, model, rev);
    let long_14 = TextInput::plain(&long, &[], style_14);
    let probed_14 =
        assert_probe_or_fallback_matches_cold(&mut ts, &long_14, 1.0, Some(320.0), "long 14pt")
            .expect("long LTR paragraph must hit width-only probe");
    ts.end_commit();
    rev += 1;
    note_hint("", model, rev);
    assert!(
        assert_probe_or_fallback_matches_cold(
            &mut ts,
            &empty_spec,
            1.0,
            Some(320.0),
            "empty after warm",
        )
        .is_none()
    );
    ts.end_commit();

    // 3. Font-size change on the same text and TextSystem (up, down, and non-positive fail-closed).
    let style_24 = TextStyle::new(24.0, 400.0).lh(32.0);
    let style_10 = TextStyle::new(10.0, 400.0).lh(14.0);
    let style_0 = TextStyle::new(0.0, 400.0);
    for (label, style, scale) in [
        ("font 24pt", style_24, 1.0_f32),
        ("font 10pt", style_10, 1.0),
        ("font 18pt@1.25", TextStyle::new(18.0, 400.0).lh(24.0), 1.25),
    ] {
        rev += 1;
        note_hint(&long, model, rev);
        let spec = TextInput::plain(&long, &[], style);
        let w = assert_probe_or_fallback_matches_cold(&mut ts, &spec, scale, Some(320.0), label)
            .expect("font-size change must still hit width-only probe");
        if label == "font 24pt" {
            assert!(w > probed_14, "24pt ({w}) must exceed 14pt ({probed_14})");
        } else if label == "font 10pt" {
            assert!(
                w < probed_14,
                "10pt ({w}) must be narrower than 14pt ({probed_14})"
            );
        }
        ts.end_commit();
    }
    let zero_spec = TextInput::plain(&long, &[], style_0);
    assert!(
        assert_probe_or_fallback_matches_cold(&mut ts, &zero_spec, 1.0, None, "font 0pt").is_none()
    );

    // 4. RTL (Hebrew and Arabic, Fixed RTL and Plaintext) fails closed and matches cold width.
    let hebrew = "שלום עולם בדיקת רוחב מינימלי טקסט עברי ארוך. ".repeat(12);
    let arabic = "مرحبا بالعالم اختبار العرض الأدنى للنص العربي الطويل. ".repeat(12);
    for (label, text, dir, by_para) in [
        (
            "hebrew fixed",
            &hebrew,
            TextDir::Fixed(crate::Flow::Rtl),
            false,
        ),
        ("hebrew plain bp", &hebrew, TextDir::Plaintext(None), true),
        (
            "arabic fixed",
            &arabic,
            TextDir::Fixed(crate::Flow::Rtl),
            false,
        ),
    ] {
        rev += 1;
        note_hint(text, model, rev);
        let spec = TextInput {
            dir,
            by_paragraph: by_para,
            ..TextInput::plain(text, &[], style_14)
        };
        assert!(
            assert_probe_or_fallback_matches_cold(&mut ts, &spec, 1.0, Some(320.0), label)
                .is_none()
        );
    }

    // 5. BiDi (mixed LTR + RTL with LTR and RTL leads): cold probes fail closed in an isolated
    //    system, while warm replay on the shared system may reuse a cached width-0 layout across
    //    equivalent `BaseDirection::Ltr` specs (`Plaintext` and `Fixed(Ltr)` on LTR-leading
    //    single-paragraph text) only via a cache hit `(1, 0, 0)` and with bit-exact width.
    let bidi_ltr = format!("{long} שלום עולם trailing words");
    let bidi_rtl = format!("שלום עולם {long} בדיקה");
    for (label, text, dir) in [
        ("bidi ltr plain", &bidi_ltr, TextDir::Plaintext(None)),
        (
            "bidi ltr fixed",
            &bidi_ltr,
            TextDir::Fixed(crate::Flow::Ltr),
        ),
        ("bidi rtl plain", &bidi_rtl, TextDir::Plaintext(None)),
    ] {
        for wrap_anywhere in [false, true] {
            let mut spec = TextInput {
                dir,
                ..TextInput::plain(text, &[], style_14)
            };
            spec.wrap_anywhere = wrap_anywhere;

            let mut cold_ts = isolated_inter();
            let _ = take_min_width_hits();
            let cold_probed = assert_probe_or_fallback_matches_cold(
                &mut cold_ts,
                &spec,
                1.0,
                Some(320.0),
                &format!("{label} cold wa={wrap_anywhere}"),
            );
            assert!(
                cold_probed.is_none(),
                "{label} cold wa={wrap_anywhere} must fail closed"
            );
            assert_eq!(take_min_width_hits(), (0, 0, 0));

            let warm_probed = assert_probe_or_fallback_matches_cold(
                &mut ts,
                &spec,
                1.0,
                Some(320.0),
                &format!("{label} warm wa={wrap_anywhere}"),
            );
            let hits = take_min_width_hits();
            if warm_probed.is_some() {
                assert_eq!(
                    hits,
                    (1, 0, 0),
                    "{label} warm wa={wrap_anywhere} must answer only from width-0 cache"
                );
            } else {
                assert_eq!(hits, (0, 0, 0));
            }
        }
    }
    clear_edit_hints();
}
