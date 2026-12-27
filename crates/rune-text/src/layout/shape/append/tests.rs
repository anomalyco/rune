//! Regression and 0-ULP parity tests for [`super::StreamAppendCache`] (`#12761`).

use std::rc::Rc;
use std::sync::Arc;

use rune_core::tok::TextStyle;

use super::{MIN_APPEND_TEXT_BYTES, take_stream_append_hits};
use crate::engine::breaker::splice::last_rebuilt_lines;
use crate::layout::cache::CACHES_GAUGE;
use crate::{
    Affinity, Alignment, BrokenParagraph, Cursor, FontConfig, Keep, LineHeightMode, Span,
    SpanStyle, TextInput, TextSystem, cursor_from_point, cursor_geometry, range_boxes,
};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn make_ts() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, INTER_SEMI, PLEX])
            .bundled_fonts(false)
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    )
}

fn push_inline_code(
    text: &mut String,
    spans: &mut Vec<Span>,
    styles: &mut Vec<SpanStyle>,
    token: &str,
) {
    let pad_open_start = text.len();
    text.push_str("\u{202f}\u{202f}\u{2066}");
    let pad_open_end = text.len();
    spans.push(Span::new(pad_open_start, pad_open_end).size(9.0));
    styles.push(SpanStyle::new(pad_open_start, pad_open_start + 6).letter_spacing(0.5));

    let code_start = text.len();
    text.push_str(token);
    let code_end = text.len();
    spans.push(Span::new(code_start, code_end).mono().weight(400.0).size(12.0));
    styles.push(SpanStyle::new(code_start, code_end).feature(*b"zero", 1));

    let pad_close_start = text.len();
    text.push_str("\u{2069}\u{202f}\u{202f}");
    let pad_close_end = text.len();
    spans.push(Span::new(pad_close_start, pad_close_end).size(9.0));
    styles.push(SpanStyle::new(pad_close_start + 3, pad_close_end).letter_spacing(0.5));
}

fn push_markdown_chunk(
    text: &mut String,
    spans: &mut Vec<Span>,
    styles: &mut Vec<SpanStyle>,
    idx: usize,
) {
    if !text.is_empty() && !text.ends_with(' ') {
        text.push(' ');
    }
    text.push_str("Amber AV To WA lantern — quiet harbor, “office” signal drift ");
    let b0 = text.len();
    text.push_str("steady bold");
    let b1 = text.len();
    spans.push(Span::new(b0, b1).bold());
    text.push_str(" across the coastal breakwater with ");
    let tok = format!("frame_slot_{idx}");
    push_inline_code(text, spans, styles, &tok);
    text.push_str(" and ");
    let i0 = text.len();
    text.push_str("subtle");
    let i1 = text.len();
    spans.push(Span::new(i0, i1).italic());
    text.push_str(" trailing words for parity…");
}

fn assert_layout_0ulp(
    label: &str,
    a: &BrokenParagraph,
    b: &BrokenParagraph,
    text: &str,
    size: f32,
) {
    assert_eq!(a.len(), b.len(), "{label}: line count");
    assert_eq!(a.width().to_bits(), b.width().to_bits(), "{label}: width");
    assert_eq!(a.full_width().to_bits(), b.full_width().to_bits(), "{label}: full_width");
    assert_eq!(a.height().to_bits(), b.height().to_bits(), "{label}: height");
    assert_eq!(a.shaped.isolate_events, b.shaped.isolate_events, "{label}: isolate_events");
    assert_eq!(
        a.shaped.l1_resettable_clusters, b.shaped.l1_resettable_clusters,
        "{label}: l1_resettable_clusters"
    );
    assert_eq!(a.shaped.runs.len(), b.shaped.runs.len(), "{label}: runs.len");
    for (ri, (ra, rb)) in a.shaped.runs.iter().zip(b.shaped.runs.iter()).enumerate() {
        assert_eq!(
            (
                ra.byte_start,
                ra.byte_end,
                ra.cluster_start,
                ra.cluster_end,
                ra.span_id,
                ra.font_size.to_bits(),
                ra.advance.to_bits(),
                ra.mono_shift_px.to_bits(),
                ra.bidi_level,
                ra.synth_bold,
                ra.flags,
            ),
            (
                rb.byte_start,
                rb.byte_end,
                rb.cluster_start,
                rb.cluster_end,
                rb.span_id,
                rb.font_size.to_bits(),
                rb.advance.to_bits(),
                rb.mono_shift_px.to_bits(),
                rb.bidi_level,
                rb.synth_bold,
                rb.flags,
            ),
            "{label}: run {ri}"
        );
        let (fa, fb) = (&a.shaped.faces[ra.face_id as usize], &b.shaped.faces[rb.face_id as usize]);
        assert_eq!((fa.index, fa.synthesis), (fb.index, fb.synthesis), "{label}: run {ri} face");
        assert_eq!(a.shaped.run_coords(ri), b.shaped.run_coords(ri), "{label}: run {ri} coords");
        for ci in ra.cluster_start as usize..ra.cluster_end as usize {
            let sa = a.shaped.caller_span_id(a.shaped.cluster_style_index(ri, ci));
            let sb = b.shaped.caller_span_id(b.shaped.cluster_style_index(ri, ci));
            assert_eq!(sa, sb, "{label}: cluster {ci} span_id");
        }
    }
    assert_eq!(a.shaped.clusters.len(), b.shaped.clusters.len(), "{label}: clusters.len");
    for (ci, (ca, cb)) in a.shaped.clusters.iter().zip(b.shaped.clusters.iter()).enumerate() {
        assert_eq!(
            (ca.byte_start, a.shaped.cluster_byte_len(ci), ca.flags, ca.advance.to_bits()),
            (cb.byte_start, b.shaped.cluster_byte_len(ci), cb.flags, cb.advance.to_bits()),
            "{label}: cluster {ci}"
        );
        if ca.is_inline_glyph() {
            assert_eq!(ca.glyph_data, cb.glyph_data, "{label}: cluster {ci} inline glyph");
        } else {
            let (gla, glb) = (a.shaped.cluster_glyph_len(ci), b.shaped.cluster_glyph_len(ci));
            assert_eq!(gla, glb, "{label}: cluster {ci} glyph_len");
            for k in 0..gla {
                let (ga, gb) = (
                    a.shaped.glyphs[ca.glyph_data as usize + k],
                    b.shaped.glyphs[cb.glyph_data as usize + k],
                );
                assert_eq!(
                    (ga.id, ga.x.to_bits(), ga.y.to_bits(), ga.advance.to_bits()),
                    (gb.id, gb.x.to_bits(), gb.y.to_bits(), gb.advance.to_bits()),
                    "{label}: cluster {ci} glyph {k}"
                );
            }
        }
    }
    for (li, (la, lb)) in a.lines().zip(b.lines()).enumerate() {
        let (ma, mb) = (la.metrics(), lb.metrics());
        assert_eq!(ma.baseline.to_bits(), mb.baseline.to_bits(), "{label}: line {li} baseline");
        assert_eq!(ma.advance.to_bits(), mb.advance.to_bits(), "{label}: line {li} advance");
        assert_eq!(ma.offset.to_bits(), mb.offset.to_bits(), "{label}: line {li} offset");
        assert_eq!(la.break_reason(), lb.break_reason(), "{label}: line {li} reason");
        assert_eq!(la.text_range(), lb.text_range(), "{label}: line {li} text_range");
    }
    let mut bt = Vec::new();
    let sa = a.borrow_inline_glyphs(&mut bt).0;
    let sb = b.borrow_inline_glyphs(&mut bt).0;
    assert_eq!(sa.is_some(), sb.is_some(), "{label}: has_inline_glyphs");
    if let (Some(sa), Some(sb)) = (sa, sb) {
        assert_eq!(sa.broken_glyphs.len(), sb.broken_glyphs.len(), "{label}: broken_glyphs.len");
        for (i, (ga, gb)) in sa.broken_glyphs.iter().zip(sb.broken_glyphs.iter()).enumerate() {
            assert_eq!(
                (ga.pen_x.to_bits(), ga.y.to_bits(), ga.byte, ga.id, sa.glyph_id(i), ga.run_meta),
                (gb.pen_x.to_bits(), gb.y.to_bits(), gb.byte, gb.id, sb.glyph_id(i), gb.run_meta),
                "{label}: broken_glyph {i}"
            );
        }
    }
    let q1 = text.floor_char_boundary(text.len() / 4);
    let mid = text.floor_char_boundary(text.len() / 2);
    let q3 = text.floor_char_boundary((text.len() * 3) / 4);
    for at in [0, q1, mid, q3, text.len()] {
        let ga = cursor_geometry(&Cursor::from_byte_index(a, at, Affinity::Downstream), a, size);
        let gb = cursor_geometry(&Cursor::from_byte_index(b, at, Affinity::Downstream), b, size);
        assert_eq!(
            (ga.x0.to_bits(), ga.y0.to_bits(), ga.x1.to_bits(), ga.y1.to_bits()),
            (gb.x0.to_bits(), gb.y0.to_bits(), gb.x1.to_bits(), gb.y1.to_bits()),
            "{label}: cursor at {at}"
        );
    }
    let ha = cursor_from_point(a, 140.0, a.height() * 0.5);
    let hb = cursor_from_point(b, 140.0, b.height() * 0.5);
    assert_eq!((ha.index(), ha.affinity()), (hb.index(), hb.affinity()), "{label}: hit-test");
    let (ra, rb) = (range_boxes(a, q1, q3, false), range_boxes(b, q1, q3, false));
    assert_eq!(ra.len(), rb.len(), "{label}: range_boxes len");
    for ((ba, la), (bb, lb)) in ra.iter().zip(rb.iter()) {
        assert_eq!(la, lb, "{label}: range_box line");
        assert_eq!(
            (ba.x0.to_bits(), ba.y0.to_bits(), ba.x1.to_bits(), ba.y1.to_bits()),
            (bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits()),
            "{label}: range_box rect"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_styled(
    ts: &mut TextSystem,
    text: &str,
    spans: &[Span],
    styles: &[SpanStyle],
    style: TextStyle,
    mode: LineHeightMode,
    scale: f32,
    max_width: Option<f32>,
    align: Alignment,
) -> Rc<BrokenParagraph> {
    let mut input = TextInput::plain(text, spans, style);
    input.span_styles = styles;
    input.line_height_mode = mode;
    ts.layout_input(&input, scale, max_width, align, Keep::Cached)
}

#[test]
fn streamed_styled_markdown_paragraph_matches_cold_0ulp() {
    let style = TextStyle::new(14.0, 400.0);
    for (mode, scale, align) in [
        (LineHeightMode::Absolute, 1.0, Alignment::Start),
        (LineHeightMode::Relative, 1.25, Alignment::Start),
        (LineHeightMode::Absolute, 1.0, Alignment::Justify),
    ] {
        let (mut text, mut spans, mut styles) = (String::new(), Vec::new(), Vec::new());
        let mut idx = 0usize;
        while text.len() < MIN_APPEND_TEXT_BYTES + 400 {
            push_markdown_chunk(&mut text, &mut spans, &mut styles, idx);
            idx += 1;
        }
        let mut ts = make_ts();
        let l0 = layout_styled(&mut ts, &text, &spans, &styles, style, mode, scale, Some(420.0), align);
        assert_eq!(ts.stream_append.slot_count(), 1);
        assert_eq!(ts.incremental_edit.slot_count(), 0);
        assert!(ts.stream_append.gauge_bytes() > 0);
        if procwatch::gauges_enabled() {
            assert!(CACHES_GAUGE.get() >= ts.stream_append.gauge_bytes() as i64);
        }
        assert_eq!(Arc::strong_count(&l0.shaped), 1);
        drop(l0);
        ts.end_commit();

        for step in 0..8 {
            let _ = take_stream_append_hits();
            match step {
                // Split kerning pair and ligature right across the append boundary.
                2 => text.push_str(" A"),
                3 => text.push_str("V f"),
                4 => text.push_str("fi tail"),
                _ => {
                    push_markdown_chunk(&mut text, &mut spans, &mut styles, idx);
                    idx += 1;
                }
            }
            let shaped_before = ts.shaped;
            let got = layout_styled(&mut ts, &text, &spans, &styles, style, mode, scale, Some(420.0), align);
            let (hits, _) = take_stream_append_hits();
            assert_eq!(hits, 1, "mode={mode:?} scale={scale} align={align:?} step={step}: expected append hit");
            assert_eq!(ts.shaped, shaped_before + 1, "tail sub-layout must not double-count shaped");
            assert_eq!(Arc::strong_count(&got.shaped), 1, "Stage-1 Arc must be uniquely owned when cached");
            assert!(
                last_rebuilt_lines() < got.len(),
                "step={step}: expected partial tail rebreak ({} < {})",
                last_rebuilt_lines(),
                got.len()
            );

            let mut cold = make_ts();
            let want = layout_styled(&mut cold, &text, &spans, &styles, style, mode, scale, Some(420.0), align);
            assert_layout_0ulp(&format!("{mode:?}/{scale}/{align:?}/step{step}"), &got, &want, &text, style.size);
            drop(got);
            ts.end_commit();
        }
    }
}

#[test]
fn streamed_append_two_pass_min_content_to_definite_and_zero_weak() {
    let style = TextStyle::new(14.0, 400.0);
    let (mut text, mut spans, mut styles) = (String::new(), Vec::new(), Vec::new());
    let mut idx = 0usize;
    while text.len() < MIN_APPEND_TEXT_BYTES + 400 {
        push_markdown_chunk(&mut text, &mut spans, &mut styles, idx);
        idx += 1;
    }
    let mut ts = make_ts();
    let l0 = layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(380.0), Alignment::Start);
    let mut ref_ts = make_ts();
    let mut ref_in = TextInput::plain(&text, &spans, style);
    ref_in.span_styles = &styles;
    ref_in.line_height_mode = LineHeightMode::Absolute;
    ref_in.redacted = true;
    let l_ref = ref_ts.layout_input(&ref_in, 1.0, Some(380.0), Alignment::Start, Keep::Cached);
    assert_eq!(ref_ts.stream_append.slot_count(), 0);
    assert_eq!(Rc::weak_count(&l0), Rc::weak_count(&l_ref), "must add 0 Weak handles");
    drop(l0);
    ts.end_commit();

    push_markdown_chunk(&mut text, &mut spans, &mut styles, idx);
    let _ = take_stream_append_hits();
    let _min = layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(0.0), Alignment::Start);
    let def = layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(380.0), Alignment::Start);
    let (hits, same_commit) = take_stream_append_hits();
    assert_eq!(hits, 1, "MinContent pass must hit Stage-1 append");
    assert_eq!(same_commit, 1, "Definite pass must hit Stage-2 same-commit rebreak");

    let mut cold = make_ts();
    let want = layout_styled(&mut cold, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(380.0), Alignment::Start);
    assert_layout_0ulp("min_to_def", &def, &want, &text, style.size);
}

#[test]
fn streamed_append_extends_trailing_span_and_handles_unclosed_lri() {
    let style = TextStyle::new(14.0, 400.0);
    let (mut text, mut spans, mut styles) = (String::new(), Vec::new(), Vec::new());
    let mut idx = 0usize;
    while text.len() < MIN_APPEND_TEXT_BYTES + 400 {
        push_markdown_chunk(&mut text, &mut spans, &mut styles, idx);
        idx += 1;
    }
    let bold_start = text.len();
    text.push_str(" open_bold");
    let bold_idx = spans.len();
    spans.push(Span::new(bold_start, text.len()).bold());
    let style_idx = styles.len();
    styles.push(SpanStyle::new(bold_start, text.len()).letter_spacing(0.25));

    let mut ts = make_ts();
    drop(layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start));
    ts.end_commit();

    // Extend the trailing bold span and SpanStyle.
    text.push_str("_continued word");
    spans[bold_idx].end = text.len() as u32;
    styles[style_idx] = styles[style_idx].with_range(bold_start as u32, text.len() as u32);
    let _ = take_stream_append_hits();
    let got = layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
    assert_eq!(take_stream_append_hits().0, 1);
    let mut cold = make_ts();
    let want = layout_styled(&mut cold, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
    assert_layout_0ulp("extend_trailing_span", &got, &want, &text, style.size);
    drop(got);
    ts.end_commit();

    // Open an unclosed LRI with trailing spaces, then append text and close it with PDI.
    text.push_str(" \u{2066}partial   ");
    let got1 = layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
    let mut cold1 = make_ts();
    let want1 = layout_styled(&mut cold1, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
    assert_layout_0ulp("unclosed_lri_open", &got1, &want1, &text, style.size);
    drop(got1);
    ts.end_commit();

    text.push_str("done\u{2069} after");
    let got2 = layout_styled(&mut ts, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
    let mut cold2 = make_ts();
    let want2 = layout_styled(&mut cold2, &text, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
    assert_layout_0ulp("unclosed_lri_closed", &got2, &want2, &text, style.size);
}

#[test]
fn streamed_append_fails_closed_and_respects_secret_and_trim() {
    let style = TextStyle::new(14.0, 400.0);
    let (mut base, mut spans, mut styles) = (String::new(), Vec::new(), Vec::new());
    let mut idx = 0usize;
    while base.len() < MIN_APPEND_TEXT_BYTES + 400 {
        push_markdown_chunk(&mut base, &mut spans, &mut styles, idx);
        idx += 1;
    }

    // Secret, redacted, and plain 1-run strings retain 0 B.
    {
        let mut ts = make_ts();
        let mut inp = TextInput::plain(&base, &spans, style);
        inp.span_styles = &styles;
        let _ = ts.layout_input(&inp, 1.0, Some(400.0), Alignment::Start, Keep::Secret);
        assert_eq!((ts.stream_append.slot_count(), ts.stream_append.gauge_bytes()), (0, 0));
        inp.redacted = true;
        let _ = ts.layout_input(&inp, 1.0, Some(400.0), Alignment::Start, Keep::Cached);
        assert_eq!((ts.stream_append.slot_count(), ts.stream_append.gauge_bytes()), (0, 0));
        let plain = "plain word ".repeat(150);
        let _ = ts.layout_rich(&plain, &[], style, 1.0, Some(400.0));
        assert_eq!((ts.stream_append.slot_count(), ts.stream_append.gauge_bytes()), (0, 0));
    }

    let check_miss = |label: &str, t: &str, sp: &[Span], st: &[SpanStyle]| {
        let mut ts = make_ts();
        drop(layout_styled(&mut ts, &base, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start));
        ts.end_commit();
        let _ = take_stream_append_hits();
        let got = layout_styled(&mut ts, t, sp, st, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
        assert_eq!(take_stream_append_hits().0, 0, "{label}: must fail closed to full layout");
        let mut cold = make_ts();
        let want = layout_styled(&mut cold, t, sp, st, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start);
        assert_layout_0ulp(label, &got, &want, t, style.size);
    };

    // Non-append: mid-paragraph replacement and truncation.
    let mut mid_edit = base.clone();
    mid_edit.replace_range(0..5, "Zebra");
    mid_edit.push_str(" extra");
    check_miss("mid_edit", &mid_edit, &spans, &styles);

    let shorter_end = base.floor_char_boundary(base.len() - 10);
    let shorter_spans: Vec<Span> = spans.iter().filter(|s| (s.end as usize) <= shorter_end).cloned().collect();
    let shorter_styles: Vec<SpanStyle> = styles.iter().filter(|s| (s.end() as usize) <= shorter_end).cloned().collect();
    check_miss("truncate", &base[..shorter_end], &shorter_spans, &shorter_styles);

    // Bidi / RTL / RLI / newline / tab appends.
    check_miss("rtl_append", &format!("{base} \u{0645}\u{0631}\u{062d}\u{0628}\u{0627}"), &spans, &styles);
    check_miss("rli_append", &format!("{base} \u{2067}x\u{2069}"), &spans, &styles);
    check_miss("newline_append", &format!("{base}\nsecond"), &spans, &styles);
    check_miss("tab_append", &format!("{base}\ttabbed"), &spans, &styles);

    // Prefix span mutation and prefix SpanStyle mutation.
    let mut mod_spans = spans.clone();
    mod_spans[0].weight = Some(500.0);
    check_miss("prefix_span_mut", &format!("{base} more"), &mod_spans, &styles);

    let mut mod_styles = styles.clone();
    mod_styles[0] = mod_styles[0].clone().letter_spacing(1.5);
    check_miss("prefix_style_mut", &format!("{base} more"), &spans, &mod_styles);

    // Relative line-height mode: adding the first mono span when prefix has a smaller non-mono span.
    {
        let mut t = "alpha beta gamma delta ".repeat(60);
        let mut sp = vec![Span::new(0, 5).size(10.0), Span::new(600, 610).bold()];
        let mut ts = make_ts();
        drop(layout_styled(&mut ts, &t, &sp, &[], style, LineHeightMode::Relative, 1.0, Some(400.0), Alignment::Start));
        ts.end_commit();
        let m0 = t.len();
        t.push_str("code_now");
        sp.push(Span::new(m0, t.len()).mono());
        let _ = take_stream_append_hits();
        let got = layout_styled(&mut ts, &t, &sp, &[], style, LineHeightMode::Relative, 1.0, Some(400.0), Alignment::Start);
        assert_eq!(take_stream_append_hits().0, 0, "first mono span in Relative mode must fail closed");
        let mut cold = make_ts();
        let want = layout_styled(&mut cold, &t, &sp, &[], style, LineHeightMode::Relative, 1.0, Some(400.0), Alignment::Start);
        assert_layout_0ulp("relative_first_mono", &got, &want, &t, style.size);
    }

    // Idle rest and release_hidden clear retained slots and gauge bytes.
    {
        let mut ts = make_ts();
        drop(layout_styled(&mut ts, &base, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start));
        assert!(ts.stream_append.gauge_bytes() > 0);
        ts.end_commit();
        ts.rest_held_only();
        assert_eq!((ts.stream_append.slot_count(), ts.stream_append.gauge_bytes()), (0, 0));

        drop(layout_styled(&mut ts, &base, &spans, &styles, style, LineHeightMode::Absolute, 1.0, Some(400.0), Alignment::Start));
        assert!(ts.stream_append.gauge_bytes() > 0);
        ts.release_hidden();
        assert_eq!((ts.stream_append.slot_count(), ts.stream_append.gauge_bytes()), (0, 0));
    }
}
