use crate::Affinity;
use rune_core::color::Color;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn by_line_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        content,
        spans,
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[],
        span_boxes: &[],
        inline_boxes: &[],
        line_widgets: &[],
        no_wrap_ranges: &[],
        span_styles: &[],
        element_features: &[],
        mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
        line_height_mode: crate::LineHeightMode::Relative,
        text_indent: 0.0,
        hanging_indent: crate::HangingIndent::None,
        line_layouts: &[],
        style,
        shape_key: None,
        wrap_anywhere: true,
        pretty: false,
        total_fit: false,
        redacted: false, masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
        by_line: true,
        by_paragraph: true,
        dir: TextDir::Fixed(Flow::Ltr), language: None,
    }
}

fn unwrap_paragraphs(tl: &TextLayout) -> &Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => {
            panic!("expected TextLayout::Paragraphs")
        }
    }
}

fn emitted_glyph_colors(
    ts: &mut TextSystem,
    flow: TextFlow<'_>,
    spans: &[Span],
    base_color: Color,
    scale: f32,
) -> Vec<([f32; 4], u32, Color)> {
    let mut out = Vec::new();
    let mut quads = Vec::new();
    for piece in flow.pieces() {
        if !piece.shaped || piece.is_blank() {
            continue;
        }
        let piece_spans = piece.spans(spans);
        ts.set_glyph_inks(base_color, &piece_spans);
        quads.clear();
        ts.glyphs_for_layout(piece.layout, scale, [piece.x, piece.y], true, &mut quads);
        for q in &quads {
            let color = q
                .ink
                .checked_sub(1)
                .and_then(|idx| piece_spans.get(idx as usize))
                .and_then(|sp| sp.color)
                .unwrap_or(base_color);
            out.push((q.rect, piece.content(q.byte as usize) as u32, color));
        }
    }
    out
}

fn assert_flows_identical(
    got_ts: &mut TextSystem,
    got_tl: &TextLayout,
    want_ts: &mut TextSystem,
    want_tl: &TextLayout,
    spans: &[Span],
    text_len: usize,
    scale: f32,
) {
    let got_pl = unwrap_paragraphs(got_tl);
    let want_pl = unwrap_paragraphs(want_tl);
    assert_eq!(got_pl.width, want_pl.width, "width");
    assert_eq!(got_pl.full_width, want_pl.full_width, "full_width");
    assert_eq!(got_pl.height, want_pl.height, "height");
    assert_eq!(
        got_pl.disjoint_spans, want_pl.disjoint_spans,
        "disjoint_spans"
    );
    assert_eq!(
        got_pl.paragraphs.len(),
        want_pl.paragraphs.len(),
        "paragraph count"
    );
    for (i, (gp, wp)) in got_pl
        .resolved_paragraphs()
        .zip(want_pl.resolved_paragraphs())
        .enumerate()
    {
        assert_eq!(
            (
                gp.start,
                gp.end,
                gp.y,
                gp.height,
                gp.widths,
                gp.flow(),
                gp.is_shaped(),
                gp.lines,
            ),
            (
                wp.start,
                wp.end,
                wp.y,
                wp.height,
                wp.widths,
                wp.flow(),
                wp.is_shaped(),
                wp.lines,
            ),
            "paragraph {i} geometry mismatch",
        );
    }

    let got_flow = got_tl.view();
    let want_flow = want_tl.view();
    for probe in [0, text_len / 3, (text_len * 2) / 3, text_len] {
        let gc = got_flow.caret(probe, Affinity::Downstream, 2.0);
        let wc = want_flow.caret(probe, Affinity::Downstream, 2.0);
        assert_eq!(
            (gc.x0, gc.y0, gc.x1, gc.y1),
            (wc.x0, wc.y0, wc.x1, wc.y1),
            "caret at {probe}"
        );
    }
    let got_boxes = got_flow.range_boxes(0, text_len, false);
    let want_boxes = want_flow.range_boxes(0, text_len, false);
    assert_eq!(got_boxes.len(), want_boxes.len(), "selection box count");
    for (gb, wb) in got_boxes.iter().zip(&want_boxes) {
        assert_eq!(
            (gb.0.x0, gb.0.y0, gb.0.x1, gb.0.y1, gb.1),
            (wb.0.x0, wb.0.y0, wb.0.x1, wb.0.y1, wb.1),
        );
    }
    let got_inline = got_flow.inline_range_boxes(0, text_len.min(128));
    let want_inline = want_flow.inline_range_boxes(0, text_len.min(128));
    assert_eq!(
        got_inline.len(),
        want_inline.len(),
        "inline range box count"
    );
    for (gi, wi) in got_inline.iter().zip(&want_inline) {
        assert_eq!((gi.x0, gi.y0, gi.x1, gi.y1), (wi.x0, wi.y0, wi.x1, wi.y1));
    }

    let base_ink = Color {
        r: 0.9,
        g: 0.9,
        b: 0.92,
        a: 1.0,
    };
    let got_glyphs = emitted_glyph_colors(got_ts, got_flow, spans, base_ink, scale);
    let want_glyphs = emitted_glyph_colors(want_ts, want_flow, spans, base_ink, scale);
    assert_eq!(
        got_glyphs, want_glyphs,
        "emitted glyph quads, byte offsets, and resolved colors"
    );

    let mut got_decos = Vec::new();
    let mut want_decos = Vec::new();
    for (gp, wp) in got_flow.pieces().zip(want_flow.pieces()) {
        let gs = gp.spans(spans);
        let ws = wp.spans(spans);
        assert_eq!(gs.as_ref(), ws.as_ref(), "piece sliced spans");
        got_ts.decorations(gp.layout, &gs, scale, [gp.x, gp.y], &mut got_decos);
        want_ts.decorations(wp.layout, &ws, scale, [wp.x, wp.y], &mut want_decos);
    }
    assert_eq!(got_decos.len(), want_decos.len(), "decoration count");
    for (gd, wd) in got_decos.iter().zip(&want_decos) {
        assert_eq!(
            (gd.rect, gd.color, gd.radius),
            (wd.rect, wd.color, wd.radius)
        );
    }
}

#[test]
fn span_proof_packs_into_paragraph_layout_padding_with_zero_size_growth() {
    #[allow(dead_code)]
    struct ParagraphLayoutWithoutProof {
        id: types::ParagraphLayoutId,
        paragraphs: Rc<Vec<Paragraph>>,
        line_widgets: Vec<PlacedLineWidget>,
        width: f32,
        full_width: f32,
        height: f32,
        max_width: Option<f32>,
        align: Alignment,
        text_indent: f32,
        text_indent_px: f32,
        hanging_indent: HangingIndent,
        line_layouts: Box<[LineLayout]>,
        scale: f32,
        code_block: crate::CodeBlockLayout,
        whole: u64,
        shaped_epoch: u64,
        newline: f32,
        blank_box: [f32; 3],
        disjoint_spans: bool,
        keyed: Option<Keyed>,
        lazy: Option<Rc<Lazy>>,
    }

    assert_eq!(std::mem::size_of::<SpanProof>(), 1);
    assert!(std::mem::size_of::<Option<SpanProof>>() <= 2);
    assert_eq!(
        std::mem::size_of::<ParagraphLayout>(),
        std::mem::size_of::<ParagraphLayoutWithoutProof>(),
        "SpanProof must pack into ParagraphLayout's existing alignment padding with zero byte growth",
    );
}

#[test]
fn color_only_sorted_disjoint_spans_skip_layout_scan_with_identical_layout_and_inks() {
    let palette = [
        Color {
            r: 0.78,
            g: 0.47,
            b: 0.87,
            a: 1.0,
        },
        Color {
            r: 0.38,
            g: 0.69,
            b: 0.94,
            a: 1.0,
        },
        Color {
            r: 0.60,
            g: 0.76,
            b: 0.47,
            a: 1.0,
        },
        Color {
            r: 0.88,
            g: 0.61,
            b: 0.40,
            a: 1.0,
        },
    ];
    let mut code = String::new();
    let mut certified = CertifiedSpans::new();
    reset_span_proof_stats();
    for line_idx in 0..80usize {
        let line_start = code.len();
        let line = format!(
            "fn compute_{line_idx:03}(alpha: usize, beta: usize) -> usize {{ alpha + beta * {line_idx} }}\n"
        );
        code.push_str(&line);
        // Push 6 strictly sorted, non-overlapping (including touching) colour-only token spans per line.
        let cuts = [0, 2, 3, 14, 15, 27, 29, 40, 45, 50];
        for (ti, pair) in cuts.chunks_exact(2).enumerate() {
            let a = line_start + pair[0];
            let b = line_start + pair[1];
            certified.push(Span::new(a, b).color(palette[(line_idx + ti) % palette.len()]));
        }
    }
    let build_stats = reset_span_proof_stats();
    assert_eq!(build_stats.classified, certified.len() as u64);
    assert!(certified.is_paint_only_and_disjoint());

    let style = TextStyle::new(13.0, 400.0).mono();
    let scale = 2.0;
    let max_w = Some(360.0 * scale);

    // Certified hash and layout must scan 0 spans and allocate 0 layout spans.
    let hash_cert = crate::text_hash_certified(&code, &certified, style, scale, max_w);
    let shape_cert = crate::shape_key_certified(&code, &certified, style, scale, true, &[]);
    let mut ts_cert = local_text_system();
    let spec = by_line_input(&code, &certified, style);
    let tl_cert = ts_cert.layout_text_certified(
        &spec,
        &certified,
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let cert_stats = reset_span_proof_stats();
    assert_eq!(
        cert_stats.scanned, 0,
        "certified paint-only disjoint layout must scan 0 spans"
    );
    assert_eq!(
        cert_stats.allocated, 0,
        "certified paint-only disjoint layout must clone 0 layout spans"
    );
    assert_eq!(tl_cert.span_proof(), Some(certified.proof()));
    assert_eq!(tl_cert.view().span_proof(), Some(certified.proof()));

    // Uncertified reference layout scans all spans and produces bit-identical geometry and glyph inks.
    let hash_ref = crate::text_hash(&code, &certified, style, scale, max_w);
    let shape_ref = crate::shape_key(&code, &certified, style, scale, true, &[]);
    assert_eq!(
        hash_cert, hash_ref,
        "certified text_hash must match uncertified text_hash"
    );
    assert_eq!(
        shape_cert, shape_ref,
        "certified shape_key must match uncertified shape_key"
    );

    let mut ts_ref = local_text_system();
    let tl_ref = ts_ref.layout_text(&spec, false, scale, max_w, Alignment::Start, None);
    let ref_stats = reset_span_proof_stats();
    assert!(
        ref_stats.scanned >= certified.len() as u64,
        "uncertified path must scan spans"
    );
    assert_eq!(ref_stats.allocated, 0);

    assert_flows_identical(
        &mut ts_cert,
        &tl_cert,
        &mut ts_ref,
        &tl_ref,
        &certified,
        code.len(),
        scale,
    );

    // Drain both deferred wrapped `by_line` layouts and re-check full shaped glyph-ink parity
    // before recolouring, keeping the initial deferred certified-vs-uncertified check above.
    let drain = |ts: &mut TextSystem, tl: TextLayout| match tl {
        TextLayout::Paragraphs(mut pl) if pl.waiting() => {
            let moved = ts.fill_paragraphs_in_place(
                &mut pl,
                std::time::Duration::MAX,
                (0.0, f32::INFINITY),
                f32::INFINITY,
            );
            assert_eq!(moved, Some(false), "filling wrapped certified layout must not shift height");
            assert!(!pl.waiting());
            TextLayout::Paragraphs(pl)
        }
        other => other,
    };
    let tl_cert = drain(&mut ts_cert, tl_cert);
    let tl_ref = drain(&mut ts_ref, tl_ref);
    assert_flows_identical(
        &mut ts_cert,
        &tl_cert,
        &mut ts_ref,
        &tl_ref,
        &certified,
        code.len(),
        scale,
    );

    // Recolouring tokens with another certified colour-only span set reuses shaped paragraph
    // geometry in place while updating emitted glyph colours.
    let recolored: CertifiedSpans = certified
        .iter()
        .enumerate()
        .map(|(i, s)| {
            Span::new(s.start as usize, s.end as usize).color(palette[(i + 2) % palette.len()])
        })
        .collect();
    assert!(recolored.is_paint_only_and_disjoint());
    reset_span_proof_stats();
    let recolor_spec = by_line_input(&code, &recolored, style);
    let tl_recolored = ts_cert.layout_text_certified(
        &recolor_spec,
        &recolored,
        false,
        scale,
        max_w,
        Alignment::Start,
        Some(&tl_cert),
    );
    let recolor_stats = reset_span_proof_stats();
    assert_eq!(recolor_stats.scanned, 0);
    assert_eq!(recolor_stats.allocated, 0);
    let p_before = unwrap_paragraphs(&tl_cert);
    let p_after = unwrap_paragraphs(&tl_recolored);
    for (a, b) in p_before.paragraphs.iter().zip(p_after.paragraphs.iter()) {
        assert!(
            Rc::ptr_eq(&a.layout, &b.layout),
            "recolouring must reuse shaped paragraph layouts"
        );
    }
    let base_ink = Color {
        r: 0.9,
        g: 0.9,
        b: 0.92,
        a: 1.0,
    };
    let glyphs_before =
        emitted_glyph_colors(&mut ts_cert, tl_cert.view(), &certified, base_ink, scale);
    let glyphs_after = emitted_glyph_colors(
        &mut ts_cert,
        tl_recolored.view(),
        &recolored,
        base_ink,
        scale,
    );
    assert_eq!(glyphs_before.len(), glyphs_after.len());
    assert!(
        glyphs_before
            .iter()
            .zip(&glyphs_after)
            .any(|(a, b)| a.0 == b.0 && a.1 == b.1 && a.2 != b.2),
        "recoloured certified spans must emit updated glyph colours over reused geometry",
    );
}

#[test]
fn single_weighted_italic_decorated_or_non_disjoint_span_invalidates_proof_and_matches_parley() {
    let c1 = Color {
        r: 0.80,
        g: 0.45,
        b: 0.85,
        a: 1.0,
    };
    let c2 = Color {
        r: 0.35,
        g: 0.72,
        b: 0.92,
        a: 1.0,
    };
    let c3 = Color {
        r: 0.95,
        g: 0.55,
        b: 0.35,
        a: 1.0,
    };
    let code = "# Heading Title Line\nlet value = compute(alpha, beta);\nreturn value + 1;\n";
    let heading_end = code.find('\n').unwrap();
    let line2_start = heading_end + 1;

    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(260.0 * scale);

    // Plain layout baseline (zero layout-affecting spans) to confirm shaping differences.
    let mut ts_plain = local_text_system();
    let tl_plain = ts_plain.layout_text(
        &by_line_input(code, &[], style),
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let plain_h0_adv = unwrap_paragraphs(&tl_plain).paragraphs[0]
        .layout
        .get(0)
        .unwrap()
        .metrics()
        .advance;

    let cases: Vec<(&str, Span, bool)> = vec![
        (
            "heading_weight_700",
            Span::new(0, heading_end).color(c1).weight(700.0),
            true,
        ),
        (
            "italic",
            Span::new(0, heading_end).color(c1).italic(),
            false,
        ),
        ("mono", Span::new(0, heading_end).color(c1).mono(), true),
        (
            "size_20",
            Span::new(0, heading_end).color(c1).size(20.0),
            true,
        ),
        (
            "background",
            Span::new(0, heading_end).color(c1).bg(Color::BLACK, 3.0),
            false,
        ),
        (
            "underline",
            Span::new(0, heading_end).color(c1).underline(Color::WHITE),
            false,
        ),
    ];

    for (label, special, changes_advance) in cases {
        let mut certified = CertifiedSpans::new();
        certified.push(special);
        for off in (0..24usize).step_by(4) {
            let a = line2_start + off;
            let b = (a + 3).min(code.len());
            if a < b {
                certified.push(Span::new(a, b).color(c2));
            }
        }
        assert!(
            !certified.is_paint_only(),
            "{label}: layout-affecting span must immediately clear paint_only proof",
        );
        assert!(
            certified.is_sorted_disjoint(),
            "{label}: strictly ordered spans must retain sorted_disjoint proof",
        );

        reset_span_proof_stats();
        let mut ts_cert = local_text_system();
        let spec = by_line_input(code, &certified, style);
        let tl_cert = ts_cert.layout_text_certified(
            &spec,
            &certified,
            false,
            scale,
            max_w,
            Alignment::Start,
            None,
        );
        let stats = reset_span_proof_stats();
        assert!(
            stats.scanned >= certified.len() as u64,
            "{label}: must scan spans for layout attributes"
        );
        assert_eq!(
            stats.allocated, 1,
            "{label}: must extract the 1 layout-affecting span"
        );
        assert_eq!(
            tl_cert.span_proof().map(SpanProof::is_paint_only),
            Some(false),
            "{label}"
        );

        let mut ts_ref = local_text_system();
        let tl_ref = ts_ref.layout_text(&spec, false, scale, max_w, Alignment::Start, None);
        assert_flows_identical(
            &mut ts_cert,
            &tl_cert,
            &mut ts_ref,
            &tl_ref,
            &certified,
            code.len(),
            scale,
        );

        if changes_advance {
            let shaped_adv = unwrap_paragraphs(&tl_cert).paragraphs[0]
                .layout
                .get(0)
                .unwrap()
                .metrics()
                .advance;
            assert!(
                (shaped_adv - plain_h0_adv).abs() > 0.25,
                "{label}: Parley shaping must alter advance ({shaped_adv} vs plain {plain_h0_adv})",
            );
        }
    }

    // Overlapping and unsorted colour-only spans (> 8 spans to exercise binary-search gating in
    // `spans_in`), tested against a `TextSystem` already warmed with plain text of the same words.
    let mut overlapping = CertifiedSpans::new();
    for i in 0..10usize {
        let a = line2_start + i * 2;
        let b = (a + 5).min(code.len());
        overlapping.push(Span::new(a, b).color(if i % 2 == 0 { c1 } else { c3 }));
    }
    assert!(
        overlapping.is_paint_only(),
        "overlapping colour-only spans stay paint_only"
    );
    assert!(
        !overlapping.is_sorted_disjoint(),
        "overlap must clear sorted_disjoint"
    );

    let mut unsorted = CertifiedSpans::new();
    unsorted.push(Span::new(line2_start + 10, line2_start + 14).color(c1));
    unsorted.push(Span::new(line2_start, line2_start + 4).color(c2));
    for i in 0..8usize {
        let a = line2_start + 15 + i * 2;
        let b = (a + 1).min(code.len());
        if a < b {
            unsorted.push(Span::new(a, b).color(c3));
        }
    }
    assert!(unsorted.is_paint_only());
    assert!(
        !unsorted.is_sorted_disjoint(),
        "unsorted order must clear sorted_disjoint"
    );

    for (label, non_disjoint) in [("overlapping", &overlapping), ("unsorted", &unsorted)] {
        let mut ts_warm = local_text_system();
        // Warm the ParagraphLayout cache with plain text (disjoint_spans = true).
        let _ = ts_warm.layout_text(
            &by_line_input(code, &[], style),
            false,
            scale,
            max_w,
            Alignment::Start,
            None,
        );

        let spec = by_line_input(code, non_disjoint, style);
        let tl_cert = ts_warm.layout_text_certified(
            &spec,
            non_disjoint,
            false,
            scale,
            max_w,
            Alignment::Start,
            None,
        );
        assert!(
            !unwrap_paragraphs(&tl_cert).disjoint_spans,
            "{label}: ParagraphLayout cache hit must not retain stale disjoint_spans=true",
        );
        assert_eq!(
            tl_cert.span_proof().map(SpanProof::is_sorted_disjoint),
            Some(false),
            "{label}"
        );

        let mut ts_ref = local_text_system();
        let tl_ref = ts_ref.layout_text(&spec, false, scale, max_w, Alignment::Start, None);
        assert_flows_identical(
            &mut ts_warm,
            &tl_cert,
            &mut ts_ref,
            &tl_ref,
            non_disjoint,
            code.len(),
            scale,
        );
    }
}

#[test]
fn mutation_merge_tab_remap_range_edit_and_font_epoch_invalidate_proof() {
    let c1 = Color {
        r: 0.75,
        g: 0.45,
        b: 0.88,
        a: 1.0,
    };
    let c2 = Color {
        r: 0.40,
        g: 0.75,
        b: 0.55,
        a: 1.0,
    };
    let code = "alpha\tbeta\ngamma delta\n";
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;

    let make_certified = || -> CertifiedSpans {
        [
            Span::new(0, 5).color(c1),
            Span::new(6, 10).color(c2),
            Span::new(11, 16).color(c1),
        ]
        .into_iter()
        .collect()
    };

    // 1. Mutable element/slice/vec access invalidates proof; mutating weight=700 shapes bold.
    let mut mutated = make_certified();
    assert!(mutated.is_paint_only_and_disjoint());
    mutated.get_mut(0).unwrap().weight = Some(700.0);
    assert_eq!(
        mutated.proof(),
        SpanProof::UNCERTIFIED,
        "get_mut must clear SpanProof"
    );

    reset_span_proof_stats();
    let mut ts_mut = local_text_system();
    let spec_mut = by_line_input(code, &mutated, style);
    let tl_mut = ts_mut.layout_text_certified(
        &spec_mut,
        &mutated,
        false,
        scale,
        None,
        Alignment::Start,
        None,
    );
    let mut_stats = reset_span_proof_stats();
    assert!(
        mut_stats.scanned >= mutated.len() as u64,
        "uncertified mutated spans must be scanned"
    );
    assert_eq!(mut_stats.allocated, 1);

    let mut ts_ref = local_text_system();
    let tl_ref = ts_ref.layout_text(&spec_mut, false, scale, None, Alignment::Start, None);
    assert_flows_identical(
        &mut ts_mut,
        &tl_mut,
        &mut ts_ref,
        &tl_ref,
        &mutated,
        code.len(),
        scale,
    );

    let mut slice_mut = make_certified();
    let _ = slice_mut.as_mut_slice();
    assert_eq!(
        slice_mut.proof(),
        SpanProof::UNCERTIFIED,
        "as_mut_slice must clear SpanProof"
    );

    let mut vec_mut = make_certified();
    let _ = vec_mut.vec_mut();
    assert_eq!(
        vec_mut.proof(),
        SpanProof::UNCERTIFIED,
        "vec_mut must clear SpanProof"
    );

    // 2. Merging overlapping spans flattens intervals and invalidates the previous proof.
    let mut merged = make_certified();
    merged.merge([Span::new(3, 8).color(c2).italic()]);
    assert_eq!(
        merged.proof(),
        SpanProof::UNCERTIFIED,
        "merge must clear SpanProof"
    );
    let recert = merged.recertify();
    assert!(
        !recert.is_paint_only(),
        "recertify must detect merged italic span"
    );
    assert!(
        recert.is_sorted_disjoint(),
        "flattened merged spans are disjoint"
    );

    // 3. Tab offset remapping invalidates proof and shifts byte ranges accurately.
    let mut tab_shifted = make_certified();
    // Simulate expanding `\t` at byte 5 from 1 byte to 4 bytes (+3 shift past byte 5).
    tab_shifted.remap_ranges(|s, e| {
        let shift = |b: u32| if b > 5 { b + 3 } else { b };
        (shift(s), shift(e))
    });
    assert_eq!(
        tab_shifted.proof(),
        SpanProof::UNCERTIFIED,
        "remap_ranges must clear SpanProof"
    );
    assert_eq!((tab_shifted[0].start, tab_shifted[0].end), (0, 5));
    assert_eq!((tab_shifted[1].start, tab_shifted[1].end), (9, 13));
    assert_eq!((tab_shifted[2].start, tab_shifted[2].end), (14, 19));

    // 4. Range replacement drops collapsed spans, shifts trailing spans, and invalidates proof;
    //    pure insertion at a shared boundary `p..p` keeps adjacent `0..p` and `p..n` disjoint.
    let mut edited = make_certified();
    edited.replace_byte_range(5..11, 2);
    assert_eq!(
        edited.proof(),
        SpanProof::UNCERTIFIED,
        "replace_byte_range must clear SpanProof"
    );
    assert_eq!(
        edited.len(),
        2,
        "span wholly inside replaced range 5..11 must drop"
    );
    assert_eq!((edited[0].start, edited[0].end), (0, 5));
    assert_eq!((edited[1].start, edited[1].end), (7, 12));
    assert!(edited.recertify().is_paint_only_and_disjoint());

    let mut touching: CertifiedSpans = [Span::new(0, 5).color(c1), Span::new(5, 10).color(c2)]
        .into_iter()
        .collect();
    assert!(touching.is_paint_only_and_disjoint());
    touching.replace_byte_range(5..5, 3);
    assert_eq!(touching.proof(), SpanProof::UNCERTIFIED);
    assert_eq!((touching[0].start, touching[0].end), (0, 5));
    assert_eq!((touching[1].start, touching[1].end), (8, 13));
    assert!(
        touching.recertify().is_paint_only_and_disjoint(),
        "pure insertion at touching span boundary must preserve disjointness",
    );

    // 5. Font epoch bump discards cached/prev ParagraphLayout across certified layouts.
    let fresh_spans = make_certified();
    let mut ts_epoch = local_text_system();
    let spec_clean = by_line_input(code, &fresh_spans, style);
    let tl_old_epoch = ts_epoch.layout_text_certified(
        &spec_clean,
        &fresh_spans,
        false,
        scale,
        None,
        Alignment::Start,
        None,
    );
    let old_ptr = unwrap_paragraphs(&tl_old_epoch).paragraphs[0]
        .layout
        .clone();
    ts_epoch.paragraphs.clear();
    ts_epoch.shaped_epoch = ts_epoch.shaped_epoch.wrapping_add(1);
    let tl_new_epoch = ts_epoch.layout_text_certified(
        &spec_clean,
        &fresh_spans,
        false,
        scale,
        None,
        Alignment::Start,
        Some(&tl_old_epoch),
    );
    let new_ptr = &unwrap_paragraphs(&tl_new_epoch).paragraphs[0].layout;
    assert!(
        !Rc::ptr_eq(&old_ptr, new_ptr),
        "bumping shaped_epoch must invalidate reuse of old-epoch certified paragraphs",
    );
}

#[test]
fn single_line_certified_layouts_keep_fixed_ltr_rtl_and_auto_direction_keys_distinct() {
    let c1 = Color {
        r: 0.78,
        g: 0.47,
        b: 0.87,
        a: 1.0,
    };
    let c2 = Color {
        r: 0.38,
        g: 0.69,
        b: 0.94,
        a: 1.0,
    };
    let neutral = "(123 + 456)";
    let certified: CertifiedSpans = [Span::new(1, 4).color(c1), Span::new(7, 10).color(c2)]
        .into_iter()
        .collect();
    assert!(certified.is_paint_only_and_disjoint());

    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(240.0 * scale);

    // `!by_paragraph`: Auto, Fixed(Ltr), and Fixed(Rtl) must populate three distinct `layouts`
    // cache entries (no double-XOR cancellation back to Auto) and scan 0 spans.
    let mut ts_single = local_text_system();
    reset_span_proof_stats();
    let make_single = |dir: TextDir| TextInput {
        by_paragraph: false,
        by_line: false,
        dir,
        ..by_line_input(neutral, &certified, style)
    };
    let tl_auto = ts_single.layout_text_certified(
        &make_single(TextDir::Auto),
        &certified,
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let tl_ltr = ts_single.layout_text_certified(
        &make_single(TextDir::Fixed(Flow::Ltr)),
        &certified,
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let tl_rtl = ts_single.layout_text_certified(
        &make_single(TextDir::Fixed(Flow::Rtl)),
        &certified,
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let single_stats = reset_span_proof_stats();
    assert_eq!(single_stats.scanned, 0);
    assert_ne!(
        tl_auto.address(),
        tl_ltr.address(),
        "!by_paragraph Auto vs Fixed(Ltr)"
    );
    assert_ne!(
        tl_auto.address(),
        tl_rtl.address(),
        "!by_paragraph Auto vs Fixed(Rtl)"
    );
    assert_ne!(
        tl_ltr.address(),
        tl_rtl.address(),
        "!by_paragraph Fixed(Ltr) vs Fixed(Rtl)"
    );

    // `by_paragraph && !by_line` single-paragraph fast path: Fixed(Ltr) and Fixed(Rtl) must also
    // apply `hash::directed` once and never collide with an already-cached `Auto` layout.
    let mut ts_para = local_text_system();
    let _ = ts_para.layout_for_spec(&make_single(TextDir::Auto), scale, max_w, Alignment::Start);
    let auto_cached =
        ts_para.layout_for_spec(&make_single(TextDir::Auto), scale, max_w, Alignment::Start);
    let auto_addr = Rc::as_ptr(&auto_cached) as usize;

    reset_span_proof_stats();
    let make_one_para = |dir: TextDir| TextInput {
        by_paragraph: true,
        by_line: false,
        dir,
        ..by_line_input(neutral, &certified, style)
    };
    let para_ltr = ts_para.layout_text_certified(
        &make_one_para(TextDir::Fixed(Flow::Ltr)),
        &certified,
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let para_rtl = ts_para.layout_text_certified(
        &make_one_para(TextDir::Fixed(Flow::Rtl)),
        &certified,
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let para_stats = reset_span_proof_stats();
    assert_eq!(para_stats.scanned, 0);
    assert_ne!(
        para_ltr.address(),
        auto_addr,
        "single-para Fixed(Ltr) must not double-XOR to Auto"
    );
    assert_ne!(
        para_rtl.address(),
        auto_addr,
        "single-para Fixed(Rtl) must not double-XOR to Auto"
    );
    assert_ne!(
        para_ltr.address(),
        para_rtl.address(),
        "single-para Fixed(Ltr) vs Fixed(Rtl)"
    );
    assert_eq!(para_ltr.view().flow(), Flow::Ltr);
    assert_eq!(para_rtl.view().flow(), Flow::Rtl);
}
