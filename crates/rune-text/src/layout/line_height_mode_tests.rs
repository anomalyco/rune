//! Tests for [`LineHeightMode`] on [`RichLayoutOptions`], [`TextInput`], and [`SpanStyle`],
//! height floor skipping in [`layout_height_with_mode`] / [`spec_height_with_mode`], and per-run
//! `glyph_run.baseline()` tracking for decorations and inline boxes under
//! [`LineHeightMode::TopAligned`].

use std::ops::Range;
use std::rc::Rc;

use crate::{Alignment, PositionedItem};
use rune_core::tok::TextStyle;

use crate::layout::box_decos::span_box_decorations;
use crate::layout::span::flatten_span_styles;
use crate::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/web/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn run_baseline(layout: &crate::BrokenParagraph, range: Range<usize>) -> f32 {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.start < range.end && range.start < r.end {
                return gr.baseline();
            }
        }
    }
    panic!("no glyph run overlapping {range:?}");
}

#[test]
fn defaults_and_span_style_has_effect_and_flattening() {
    assert_eq!(LineHeightMode::default(), LineHeightMode::Relative);
    assert_eq!(RichLayoutOptions::default(), RichLayoutOptions::new());
    assert_eq!(
        RichLayoutOptions::default(),
        RichLayoutOptions::new().line_height_mode(LineHeightMode::Relative)
    );

    let empty_mode = SpanStyle::new(0, 4);
    assert_eq!(empty_mode.span_line_height_mode(), None);
    assert!(!empty_mode.has_effect());

    let mode_only = SpanStyle::new(0, 4).line_height_mode(LineHeightMode::Absolute);
    assert_eq!(mode_only.span_line_height_mode(), Some(LineHeightMode::Absolute));
    assert!(mode_only.has_effect());

    let zero_len = SpanStyle::new(3, 3).line_height_mode(LineHeightMode::TopAligned);
    assert!(!zero_len.has_effect());

    let moved = mode_only.with_range(2, 6);
    assert_eq!(moved.range(), 2..6);
    assert_eq!(moved.span_line_height_mode(), Some(LineHeightMode::Absolute));

    // Overlapping styles: later line-height mode wins on the overlap while preserving family.
    let flat = flatten_span_styles(&[
        SpanStyle::new(0, 10)
            .family(SpanFamily::Mono)
            .line_height_mode(LineHeightMode::Absolute),
        SpanStyle::new(4, 8).line_height_mode(LineHeightMode::TopAligned),
    ]);
    assert_eq!(flat.len(), 3);
    assert_eq!(flat[0].range(), 0..4);
    assert_eq!(flat[0].span_family(), Some(&SpanFamily::Mono));
    assert_eq!(flat[0].span_line_height_mode(), Some(LineHeightMode::Absolute));
    assert_eq!(flat[1].range(), 4..8);
    assert_eq!(flat[1].span_family(), Some(&SpanFamily::Mono));
    assert_eq!(flat[1].span_line_height_mode(), Some(LineHeightMode::TopAligned));
    assert_eq!(flat[2].range(), 8..10);
    assert_eq!(flat[2].span_line_height_mode(), Some(LineHeightMode::Absolute));

    // Adjacent equal modes coalesce; distinct modes stay separate.
    let coalesced = flatten_span_styles(&[
        SpanStyle::new(0, 3).line_height_mode(LineHeightMode::FontMetrics),
        SpanStyle::new(3, 6).line_height_mode(LineHeightMode::FontMetrics),
        SpanStyle::new(6, 9).line_height_mode(LineHeightMode::Absolute),
    ]);
    assert_eq!(coalesced.len(), 2);
    assert_eq!(coalesced[0].range(), 0..6);
    assert_eq!(coalesced[0].span_line_height_mode(), Some(LineHeightMode::FontMetrics));
    assert_eq!(coalesced[1].range(), 6..9);
    assert_eq!(coalesced[1].span_line_height_mode(), Some(LineHeightMode::Absolute));
}

#[test]
fn shape_key_leaves_default_bit_identical_and_keys_modes_apart() {
    let style = TextStyle::new(12.0, 400.0).lh(20.0);
    let base = shape_key("small BIG", &[], style, 1.0, false, &[]);
    assert_eq!(mix_line_height_mode(base, LineHeightMode::Relative), base);

    let k_abs = mix_line_height_mode(base, LineHeightMode::Absolute);
    let k_fm = mix_line_height_mode(base, LineHeightMode::FontMetrics);
    let k_top = mix_line_height_mode(base, LineHeightMode::TopAligned);
    assert_ne!(k_abs, base);
    assert_ne!(k_fm, base);
    assert_ne!(k_top, base);
    assert_ne!(k_abs, k_fm);
    assert_ne!(k_abs, k_top);
    assert_ne!(k_fm, k_top);

    let k_span_abs = mix_span_styles(base, &[SpanStyle::new(6, 9).line_height_mode(LineHeightMode::Absolute)]);
    let k_span_top = mix_span_styles(base, &[SpanStyle::new(6, 9).line_height_mode(LineHeightMode::TopAligned)]);
    assert_ne!(k_span_abs, base);
    assert_ne!(k_span_top, base);
    assert_ne!(k_span_abs, k_span_top);

    // Default and explicit Relative share the exact cached Rc.
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let l_def = ts.layout_rich_with("hello", &[], style, 1.0, None, RichLayoutOptions::new());
    let l_rel = ts.layout_rich_with(
        "hello",
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().line_height_mode(LineHeightMode::Relative),
    );
    assert!(Rc::ptr_eq(&l_def, &l_rel));
}

#[test]
fn four_paragraph_modes_on_mixed_size_line() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let text = "small BIG";
    let spans = [Span::new(6, 9).size(24.0)];
    let style = TextStyle::new(12.0, 400.0).lh(20.0);

    let lay = |ts: &mut TextSystem, mode: LineHeightMode| {
        ts.layout_rich_with(
            text,
            &spans,
            style,
            1.0,
            None,
            RichLayoutOptions::new().line_height_mode(mode),
        )
    };

    let l_rel = lay(&mut ts, LineHeightMode::Relative);
    let l_abs = lay(&mut ts, LineHeightMode::Absolute);
    let l_fm = lay(&mut ts, LineHeightMode::FontMetrics);
    let l_top = lay(&mut ts, LineHeightMode::TopAligned);

    // Relative scales the 24pt span by 20/12 (~40px).
    assert!(
        (l_rel.height() - 40.0).abs() <= 1.5,
        "Relative expected ~40px, got {}",
        l_rel.height()
    );
    // Absolute keeps 20px line height on both runs around a shared baseline: shorter than Relative,
    // taller than TopAligned (20px) because 24pt over + 12pt under > 20px.
    assert!(
        l_abs.height() < l_rel.height() - 8.0,
        "Absolute {} should be much shorter than Relative {}",
        l_abs.height(),
        l_rel.height()
    );
    assert!(
        l_abs.height() > 20.0,
        "Absolute {} should expand past 20px on shared baseline union",
        l_abs.height()
    );
    // TopAligned aligns both 20px run boxes to y=0, keeping total height at 20px.
    assert!(
        (l_top.height() - 20.0).abs() <= 1.0,
        "TopAligned expected ~20px, got {}",
        l_top.height()
    );
    // FontMetrics uses each run's own metrics (~29px for Inter 24pt), between TopAligned and Relative.
    assert!(
        l_fm.height() > l_top.height() && l_fm.height() < l_rel.height(),
        "FontMetrics {} should sit between TopAligned {} and Relative {}",
        l_fm.height(),
        l_top.height(),
        l_rel.height()
    );

    // Relative, Absolute, and FontMetrics share one baseline across small and BIG runs.
    for (name, l) in [("Relative", &l_rel), ("Absolute", &l_abs), ("FontMetrics", &l_fm)] {
        let b_small = run_baseline(l, 0..5);
        let b_big = run_baseline(l, 6..9);
        assert!(
            (b_small - b_big).abs() < 1e-3,
            "{name} should share baseline: small={b_small}, big={b_big}"
        );
    }

    // TopAligned gives the larger 24pt run a lower baseline than the 12pt run so both line boxes
    // sit flush against the top of the line.
    let top_small = run_baseline(&l_top, 0..5);
    let top_big = run_baseline(&l_top, 6..9);
    assert!(
        top_big > top_small + 1.0,
        "TopAligned BIG baseline ({top_big}) should sit below small baseline ({top_small})"
    );

    // Hit-testing and selection range boxes work consistently across all four modes.
    for l in [&l_rel, &l_abs, &l_fm, &l_top] {
        let boxes = range_boxes(l, 6, 9, false);
        assert_eq!(boxes.len(), 1);
        let mid_x = (boxes[0].0.x0 + boxes[0].0.x1) * 0.5;
        let mid_y = (boxes[0].0.y0 + boxes[0].0.y1) * 0.5;
        let hit = TextFlow::Single(l).hit(mid_x, mid_y);
        assert!((6..=9).contains(&hit.index), "hit index {} outside BIG range", hit.index);
    }
}

#[test]
fn font_metrics_skips_line_px_floor_on_non_empty_layouts_and_measures() {
    let _guard = with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    // Intentionally huge line_height so any floor to style.line_px() is unmistakable.
    let style = TextStyle::new(12.0, 400.0).lh(48.0);
    let fm_opts = RichLayoutOptions::new().line_height_mode(LineHeightMode::FontMetrics);

    let l_fm = ts.layout_rich_with("hello", &[], style, 1.0, None, fm_opts);
    assert!(l_fm.height() > 0.0 && l_fm.height() < 24.0, "unexpected raw height {}", l_fm.height());

    // Default helpers still floor to style.line_px(); `_with_mode(FontMetrics)` skips the floor.
    assert_eq!(layout_height(&l_fm, style, 1.0), 48.0);
    assert!(layout_height_with_mode(&l_fm, style, 1.0, LineHeightMode::FontMetrics) < 24.0);
    assert_eq!(spec_height(&l_fm, style, 1.0, true), 48.0);
    assert!(spec_height_with_mode(&l_fm, style, 1.0, true, LineHeightMode::FontMetrics) < 24.0);

    // Empty layout still floors to style.line_px() * scale so it doesn't collapse to zero.
    let l_empty = ts.layout_rich_with("", &[], style, 1.0, None, fm_opts);
    assert_eq!(
        spec_height_with_mode(&l_empty, style, 1.0, true, LineHeightMode::FontMetrics),
        48.0
    );

    // Public measurement helpers honor FontMetrics floor skipping too.
    let (_, h_rel) = measure_with("hello", &[], style, None, RichLayoutOptions::new());
    let (_, h_fm) = measure_with("hello", &[], style, None, fm_opts);
    let (_, h_styled) = measure_styled("hello", &[], &[], style, None, fm_opts);
    let (_, h_inline) = measure_inline_with(
        "hi  ok",
        &[],
        &[(3, InlineBox::new(10.0, 10.0))],
        style,
        None,
        fm_opts,
    );
    assert_eq!(h_rel, 48.0);
    assert!(h_fm < 24.0, "measure_with FontMetrics height={h_fm}");
    assert_eq!(h_fm, h_styled);
    assert!(h_inline < 24.0, "measure_inline_with FontMetrics height={h_inline}");
}

#[test]
fn per_span_line_height_mode_overrides_paragraph_mode() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let text = "small BIG";
    let spans = [Span::new(6, 9).size(36.0)];
    let style = TextStyle::new(12.0, 400.0).lh(24.0);

    // Baseline Relative paragraph: 36pt span scales to 36 * (24/12) = 72px.
    let l_rel = ts.layout_rich_styled(text, &spans, &[], style, 1.0, None, RichLayoutOptions::new());
    // Override only BIG to FontMetrics -> uses ~44px metrics instead of 72px.
    let l_span_fm = ts.layout_rich_styled(
        text,
        &spans,
        &[SpanStyle::new(6, 9).line_height_mode(LineHeightMode::FontMetrics)],
        style,
        1.0,
        None,
        RichLayoutOptions::new(),
    );
    // Override only BIG to Absolute -> 24px box around shared baseline, shorter than FontMetrics.
    let l_span_abs = ts.layout_rich_styled(
        text,
        &spans,
        &[SpanStyle::new(6, 9).line_height_mode(LineHeightMode::Absolute)],
        style,
        1.0,
        None,
        RichLayoutOptions::new(),
    );
    // Override only BIG to TopAligned -> 24px box flush with top of 24px line.
    let l_span_top = ts.layout_rich_styled(
        text,
        &spans,
        &[SpanStyle::new(6, 9).line_height_mode(LineHeightMode::TopAligned)],
        style,
        1.0,
        None,
        RichLayoutOptions::new(),
    );
    assert!(l_rel.height() > l_span_fm.height() + 10.0);
    assert!(l_span_fm.height() > l_span_abs.height() + 4.0);
    assert!(l_span_abs.height() > l_span_top.height());
    assert!((l_span_top.height() - 24.0).abs() <= 1.0);
    assert!(run_baseline(&l_span_top, 6..9) > run_baseline(&l_span_top, 0..5) + 2.0);

    // Reverse: TopAligned paragraph with BIG overridden back to Relative restores 72px height and
    // baseline alignment for BIG while keeping unspanned "small" flush against the top of the line.
    let l_top_with_rel = ts.layout_rich_styled(
        text,
        &spans,
        &[SpanStyle::new(6, 9).line_height_mode(LineHeightMode::Relative)],
        style,
        1.0,
        None,
        RichLayoutOptions::new().line_height_mode(LineHeightMode::TopAligned),
    );
    assert!(
        (l_top_with_rel.height() - l_rel.height()).abs() <= 1.5,
        "expected BIG Relative override to restore ~{}px line height, got {}",
        l_rel.height(),
        l_top_with_rel.height()
    );
    let b_small = run_baseline(&l_top_with_rel, 0..5);
    let b_big = run_baseline(&l_top_with_rel, 6..9);
    assert!(
        b_small + 15.0 < b_big,
        "unspanned small ({b_small}) should remain top-aligned well above BIG baseline ({b_big})"
    );
}

#[test]
fn top_aligned_decorations_and_inline_range_boxes_track_per_run_baseline() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let text = "small BIG";
    let style = TextStyle::new(12.0, 400.0).lh(24.0);
    let spans = [
        Span::new(0, 5).underline(Color::WHITE).bg(Color::WHITE, 0.0),
        Span::new(6, 9).size(30.0).underline(Color::WHITE).bg(Color::WHITE, 0.0),
    ];
    let scale = 1.0;
    let origin = [10.0, 20.0];
    let layout = ts.layout_rich_with(
        text,
        &spans,
        style,
        scale,
        None,
        RichLayoutOptions::new().line_height_mode(LineHeightMode::TopAligned),
    );

    let b_small = run_baseline(&layout, 0..5);
    let b_big = run_baseline(&layout, 6..9);
    assert!(b_big > b_small + 2.0, "expected distinct baselines: {b_small} vs {b_big}");

    // Underlines follow each run's own `glyph_run.baseline()`.
    let mut decos = Vec::new();
    ts.decorations(&layout, &spans, scale, origin, &mut decos);
    let uls: Vec<(f32, f32)> = decos.iter().filter(|d| d.radius == 0.0).map(|d| (d.rect[1], d.rect[3])).collect();
    let (off_small, h_small) = crate::underline_metrics(12.0 * scale, scale, None, None);
    let (off_big, h_big) = crate::underline_metrics(30.0 * scale, scale, None, None);
    assert_eq!(uls.len(), 2, "expected 2 underlines, got {uls:?}");
    assert_eq!(uls[0], ((origin[1] + b_small + off_small).round(), h_small));
    assert_eq!(uls[1], ((origin[1] + b_big + off_big).round(), h_big));

    // Strikethrough, double underline, double strike, and overline all track run baseline.
    let mut strikes_small = Vec::new();
    let mut strikes_big = Vec::new();
    ts.strike_decorations(&layout, &spans, &[(0, 5, None)], Color::WHITE, scale, origin, &mut strikes_small);
    ts.strike_decorations(&layout, &spans, &[(6, 9, None)], Color::WHITE, scale, origin, &mut strikes_big);
    assert_eq!(strikes_small.len(), 1);
    assert_eq!(strikes_big.len(), 1);

    // Double underline sits below each run's own baseline.
    let mut dul_small = Vec::new();
    let mut dul_big = Vec::new();
    ts.double_underline_decorations(&layout, &spans, &[(0, 5, None)], Color::WHITE, scale, origin, &mut dul_small);
    ts.double_underline_decorations(&layout, &spans, &[(6, 9, None)], Color::WHITE, scale, origin, &mut dul_big);
    assert_eq!(dul_small.len(), 2);
    assert_eq!(dul_big.len(), 2);
    assert!(
        dul_big[0].rect[1] > dul_small[0].rect[1] + 2.0,
        "double underline should follow per-run baseline: small={}, big={}",
        dul_small[0].rect[1],
        dul_big[0].rect[1]
    );

    // Highlights (both single-range scan and multi-range HighlightLine cache) track per-run baseline.
    let hls = [
        TextHighlight::new(0..5, Color::WHITE),
        TextHighlight::new(6..9, Color::WHITE),
    ];
    let mut hl_single = Vec::new();
    ts.highlight_decorations(&layout, &hls[1..2], text.len(), scale, origin, &mut hl_single);
    let mut hl_multi = Vec::new();
    ts.highlight_decorations(&layout, &hls, text.len(), scale, origin, &mut hl_multi);
    assert_eq!(hl_single.len(), 1);
    assert_eq!(hl_multi.len(), 2);
    assert_eq!(hl_single[0].rect[1], hl_multi[1].rect[1]);

    // `inline_range_boxes` bottom edge reflects per-run `baseline + descent`.
    let flow = TextFlow::Single(&layout);
    let ib_small = flow.inline_range_boxes(0, 5);
    let ib_big = flow.inline_range_boxes(6, 9);
    assert_eq!(ib_small.len(), 1);
    assert_eq!(ib_big.len(), 1);
    assert!(
        ib_big[0].y1 > ib_small[0].y1 + 4.0,
        "BIG inline box bottom {} should sit below small {}",
        ib_big[0].y1,
        ib_small[0].y1
    );

    // `span_box_decorations` uses per-run `baseline`.
    let boxes = [
        SpanBoxRun { start: 0, end: 5, style: SpanBox::new().bg(Color::WHITE) },
        SpanBoxRun { start: 6, end: 9, style: SpanBox::new().bg(Color::WHITE) },
    ];
    let mut sb_out = Vec::new();
    span_box_decorations(&layout, &boxes, style.size, scale, origin, &mut sb_out);
    assert_eq!(sb_out.len(), 2);
    assert!(
        sb_out[1].rect[1] + sb_out[1].rect[3] > sb_out[0].rect[1] + sb_out[0].rect[3] + 4.0,
        "BIG span box bottom should sit below small: {:?} vs {:?}",
        sb_out[0].rect,
        sb_out[1].rect
    );
}

#[test]
fn multi_paragraph_layout_honors_and_invalidates_line_height_mode() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let content = "first line\nsecond line";
    let style = TextStyle::new(12.0, 400.0).lh(44.0);

    let in_rel = TextInput {
        by_paragraph: true,
        line_height_mode: LineHeightMode::Relative,
        ..TextInput::plain(content, &[], style)
    };
    let in_fm = TextInput {
        by_paragraph: true,
        line_height_mode: LineHeightMode::FontMetrics,
        ..TextInput::plain(content, &[], style)
    };

    let l_rel = ts.layout_text(&in_rel, false, 1.0, Some(300.0), Alignment::Start, None);
    let l_fm = ts.layout_text(&in_fm, false, 1.0, Some(300.0), Alignment::Start, Some(&l_rel));

    let h_rel = l_rel.view().spec_height_with_mode(style, 1.0, true, LineHeightMode::Relative);
    let h_fm = l_fm.view().spec_height_with_mode(style, 1.0, true, LineHeightMode::FontMetrics);
    assert!((h_rel - 88.0).abs() <= 1.0, "Relative 2-line expected ~88, got {h_rel}");
    assert!(h_fm > 0.0 && h_fm < 44.0, "FontMetrics 2-line expected <44, got {h_fm}");
}