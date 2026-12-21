//! Tests for per-run `trak` / `SpanStyle::letter_spacing` / zero-size span resolution across
//! bidi format controls (such as Markdown's closing `CodePad` `"\u{2069}\u{202f}\u{202f}"`) at
//! 1× and 2× display scale.

use std::ops::Range;

use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};
use rune_font::FontRef;

use crate::fonts::blob::FontBlob;
use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};
use crate::fonts::trak::{Traks, font_trak};
use crate::layout::shape_styles::SpanLetterSpacings;
use crate::{RichLayoutOptions, Span, SpanStyle, TextSystem, text_width};

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

/// Minimal valid OpenType `STAT` v1.1 table (20 bytes) so HarfRust and `Trak::of` treat the
/// synthetic font as AAT-tracked, matching macOS's system UI font.
fn minimal_stat_table() -> Vec<u8> {
    let mut t = Vec::with_capacity(20);
    t.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    t.extend_from_slice(&1u16.to_be_bytes()); // minorVersion
    t.extend_from_slice(&8u16.to_be_bytes()); // designAxisSize
    t.extend_from_slice(&0u16.to_be_bytes()); // designAxisCount
    t.extend_from_slice(&0u32.to_be_bytes()); // designAxesOffset
    t.extend_from_slice(&0u16.to_be_bytes()); // axisValueCount
    t.extend_from_slice(&0u32.to_be_bytes()); // offsetToAxisValueOffsets
    t.extend_from_slice(&2u16.to_be_bytes()); // elidedFallbackNameID
    t
}

/// Horizontal track-0 `trak` table modeled on the macOS system font (`14 pt -> -22`, `28 pt -> +28`).
fn system_like_trak_table() -> Vec<u8> {
    let sizes: [f32; 5] = [12.0, 13.0, 14.0, 24.0, 28.0];
    let vals: [i16; 5] = [0, -12, -22, 6, 28];
    let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
    let size_table = 12 + 8 + 8;
    let values = size_table + sizes.len() * 4;
    let mut t = vec![0, 1, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0];
    t.extend_from_slice(&1u16.to_be_bytes()); // nTracks
    t.extend_from_slice(&(sizes.len() as u16).to_be_bytes()); // nSizes
    t.extend_from_slice(&(size_table as u32).to_be_bytes()); // sizeTableOffset
    t.extend_from_slice(&fixed(0.0)); // track 0.0
    t.extend_from_slice(&0u16.to_be_bytes()); // nameIndex
    t.extend_from_slice(&(values as u16).to_be_bytes()); // offset
    for s in sizes {
        t.extend_from_slice(&fixed(s));
    }
    for v in vals {
        t.extend_from_slice(&v.to_be_bytes());
    }
    t
}

/// Rebuilds an SFNT font with `extra` tables inserted or replaced.
fn inject_sfnt_tables(base: &[u8], extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + extra.len());
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if !extra.iter().any(|(t, _)| *t == tag) {
            tables.push((tag, base[off..off + len].to_vec()));
        }
    }
    for (tag, data) in extra {
        tables.push((*tag, data.clone()));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&base[0..4]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn make_trak_test_font(family: &str, codepoints: &[char]) -> Vec<u8> {
    let base = make_test_font(family, codepoints, false);
    let bytes = inject_sfnt_tables(&base, &[(*b"STAT", minimal_stat_table()), (*b"trak", system_like_trak_table())]);
    let face = FontRef::from_index(&bytes, 0).expect("valid synthetic trak font");
    assert!(face.table_data(rune_font::tags::STAT).is_some());
    assert!(
        Traks::new().has_trak(&FontBlob::from_vec(bytes.clone()), 0),
        "synthetic font must expose STAT + trak"
    );
    bytes
}

fn advance_in(layout: &crate::BrokenParagraph, range: Range<usize>) -> f32 {
    let mut adv = 0.0f32;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            for cluster in gr.run().visual_clusters() {
                let cr = cluster.text_range();
                if cr.start >= range.start && cr.end <= range.end {
                    adv += cluster.advance();
                }
            }
        }
    }
    adv
}

#[test]
fn visit_run_subranges_excludes_controls_and_splits_overrides() {
    let empty = SpanLetterSpacings::new(&[], |_| 0.0);
    let mut got = Vec::new();
    empty.visit_run_subranges(0..10, &[], |r, e| got.push((r, e)));
    assert_eq!(got, vec![(0..10, None)]);

    let zero = [4..7, 13..16, 26..29, 35..38];
    let ls = SpanLetterSpacings::new(&[(7..13, 0.35), (29..35, 0.35)], |_| -0.35);

    // Pure control run is skipped completely.
    got.clear();
    ls.visit_run_subranges(35..38, &zero, |r, e| got.push((r, e)));
    assert!(got.is_empty());

    // Merged CLOSE run (`\u{2069}\u{202f}\u{202f}`) skips leading U+2069 and preserves PAD's override.
    got.clear();
    ls.visit_run_subranges(26..35, &zero, |r, e| got.push((r, e)));
    assert_eq!(got, vec![(29..35, Some((0.35, 0.0)))]);

    // Control splitting an override yields both non-control halves and surrounding gaps.
    let split_ls = SpanLetterSpacings::new(&[(3..12, 1.5)], |_| 0.0);
    got.clear();
    split_ls.visit_run_subranges(0..20, &[5..8], |r, e| got.push((r, e)));
    assert_eq!(
        got,
        vec![(0..3, None), (3..5, Some((1.5, 1.5))), (8..12, Some((1.5, 1.5))), (12..20, None)]
    );
}

#[test]
fn zero_size_code_pad_with_negative_tracking_and_trak_fallback_stays_single_line_at_2x() {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let ascii: Vec<char> = (' '..='~').collect();
    let mut with_nnbsp = ascii.clone();
    with_nnbsp.push('\u{202f}');
    register_test_font(&mut ts, make_test_font("NoNarrow5436", &ascii, false));
    register_test_font(&mut ts, make_trak_test_font("TrakFallback5436", &with_nnbsp));

    // Exact Markdown inline-code string after `El::isolate` around `OPEN + code + CLOSE`.
    let text = "Run \u{2066}\u{202f}\u{202f}\u{2066}cargo test\u{2069}\u{202f}\u{202f}\u{2069}";
    let open_start = 7;
    let code_start = 16;
    let code_end = 26;
    let close_pad_start = 29;
    let close_end = 35;
    let spans = [
        Span::new(open_start, code_start).size(0.0),
        Span::new(code_start, code_end).mono().size(12.6),
        Span::new(code_end, close_end).size(0.0),
    ];
    let pad_styles = [
        SpanStyle::new(open_start, open_start + 6).letter_spacing(0.0),
        SpanStyle::new(close_pad_start, close_end).letter_spacing(0.0),
    ];

    for family in [Family::Named("NoNarrow5436, TrakFallback5436"), Family::Named("TrakFallback5436")] {
        for scale in [1.0_f32, 2.0_f32] {
            for tracking in [0.0_f32, -0.25_f32] {
                for features in ["", "'trak' 0"] {
                    let style = TextStyle::new(14.0, 400.0)
                        .lh(22.4)
                        .family(family)
                        .tracking(tracking)
                        .features(features);
                    for span_styles in [&[][..], &pad_styles[..]] {
                        let opts = RichLayoutOptions::new();
                        let unwrapped = ts.layout_rich_styled(text, &spans, span_styles, style, scale, None, opts);
                        assert_eq!(
                            advance_in(&unwrapped, code_end..text.len()),
                            0.0,
                            "zero-size CLOSE + PDI must have 0 advance (scale={scale}, tracking={tracking}, features={features:?})"
                        );
                        let fit_px = text_width(unwrapped.full_width()) + 1.0 / 256.0;
                        let wrapped = ts.layout_rich_styled(text, &spans, span_styles, style, scale, Some(fit_px), opts);
                        assert_eq!(
                            wrapped.len(),
                            1,
                            "line ending in zero-size CodePad must stay 1 line at measured width (scale={scale}, tracking={tracking}, features={features:?}, full={})",
                            unwrapped.full_width()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn merged_close_pad_letter_spacing_survives_exact_trak_retry_at_2x() {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let ascii: Vec<char> = (' '..='~').collect();
    let mut with_nnbsp = ascii.clone();
    with_nnbsp.push('\u{202f}');
    register_test_font(&mut ts, make_trak_test_font("TrakPrimary5436", &with_nnbsp));
    register_test_font(&mut ts, make_test_font("NoTrakFallback5436", &['\u{2605}'], false));

    // At 14 pt / 2x (`28 px`) on a 1000-upem `TrakPrimary5436`, `trak_spacing` is
    // `(-22 - 28) * 28 / 1000 / 2 = -0.70 pt`. Picking `ls = +0.70 pt` cancels `base_spacing` to
    // `0.0`, forcing Parley to merge `\u{2069}` (`0.0`) and `\u{202f}\u{202f}` (`0.0`) into one run
    // while `★` forces a `NoTrakFallback5436` mismatch and triggers the `exact` retry pass.
    let ls = 0.70_f32;
    let text = "Run \u{2605} \u{2066}\u{202f}\u{202f}\u{2066}cargo test\u{2069}\u{202f}\u{202f}\u{2069}";
    let open_pad = text.find('\u{202f}').unwrap();
    let close_pad = text.rfind("\u{202f}\u{202f}").unwrap();
    let code_start = text.find("cargo test").unwrap();
    let code_end = code_start + "cargo test".len();
    let spans = [Span::new(code_start, code_end).mono().size(12.6)];
    let span_styles = [
        SpanStyle::new(open_pad, open_pad + 6).letter_spacing(ls),
        SpanStyle::new(close_pad, close_pad + 6).letter_spacing(ls),
    ];
    let style = TextStyle::new(14.0, 400.0)
        .lh(22.4)
        .family(Family::Named("TrakPrimary5436, NoTrakFallback5436"));

    let unwrapped = ts.layout_rich_styled(text, &spans, &span_styles, style, 2.0, None, RichLayoutOptions::new());
    let open_adv = advance_in(&unwrapped, open_pad..open_pad + 6);
    let close_adv = advance_in(&unwrapped, close_pad..close_pad + 6);
    assert!(
        (close_adv - open_adv).abs() < 0.05,
        "CLOSE pad advance ({close_adv:.3}) must match OPEN pad advance ({open_adv:.3}) after exact trak retry"
    );
    let fit_px = text_width(unwrapped.full_width()) + 1.0 / 256.0;
    let wrapped = ts.layout_rich_styled(text, &spans, &span_styles, style, 2.0, Some(fit_px), RichLayoutOptions::new());
    assert_eq!(wrapped.len(), 1, "merged CLOSE pad must stay single-line at measured width");
}

#[derive(Debug, PartialEq, Eq)]
struct LayoutSig {
    lines: usize,
    width: u32,
    full_width: u32,
    height: u32,
    rtl: bool,
    line_metrics: Vec<(usize, usize, u32, u32, u32, u32, u32, u32)>,
    runs: Vec<(u64, u32, u32, usize, usize, bool)>,
    clusters: Vec<(usize, usize, u32, bool, bool)>,
    glyphs: Vec<(u32, u32, u32, u32)>,
}

fn layout_sig(layout: &crate::BrokenParagraph) -> LayoutSig {
    let mut line_metrics = Vec::new();
    let mut runs = Vec::new();
    let mut clusters = Vec::new();
    let mut glyphs = Vec::new();
    for line in layout.lines() {
        let m = line.metrics();
        let tr = line.text_range();
        line_metrics.push((
            tr.start,
            tr.end,
            m.baseline.to_bits(),
            m.advance.to_bits(),
            m.offset.to_bits(),
            m.inline_min_coord.to_bits(),
            m.block_min_coord.to_bits(),
            m.block_max_coord.to_bits(),
        ));
        for run in line.runs() {
            let f = run.font();
            let rtr = run.text_range();
            runs.push((
                f.blob.id(),
                f.index,
                run.font_size().to_bits(),
                rtr.start,
                rtr.end,
                run.is_rtl(),
            ));
            for cl in run.visual_clusters() {
                let ctr = cl.text_range();
                clusters.push((
                    ctr.start,
                    ctr.end,
                    cl.advance().to_bits(),
                    cl.is_word_boundary(),
                    cl.is_rtl(),
                ));
                for g in cl.glyphs() {
                    glyphs.push((g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()));
                }
            }
        }
    }
    LayoutSig {
        lines: layout.len(),
        width: layout.width().to_bits(),
        full_width: layout.full_width().to_bits(),
        height: layout.height().to_bits(),
        rtl: layout.is_rtl(),
        line_metrics,
        runs,
        clusters,
        glyphs,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct QuadSig {
    rect: [u32; 4],
    uv: [u32; 2],
    ink: u32,
    byte: u32,
    color: u32,
    outline: Option<([u32; 2], u32, u32, u32, u32, u32, u32)>,
    lcd: bool,
}

fn quad_sig(quads: &[crate::GlyphQuad]) -> Vec<QuadSig> {
    quads
        .iter()
        .map(|q| {
            let crate::GlyphQuad { rect, uv, ink, byte, color, outline, lcd } = *q;
            QuadSig {
                rect: rect.map(f32::to_bits),
                uv: uv.map(f32::to_bits),
                ink,
                byte,
                color,
                outline: outline.map(|o| {
                    (
                        o.pen.map(f32::to_bits),
                        o.scale.to_bits(),
                        o.zoom.to_bits(),
                        o.record,
                        o.hint,
                        o.radius.to_bits(),
                        o.coverage,
                    )
                }),
                lcd,
            }
        })
        .collect()
}

/// ASCII printable set preceded by U+001F so `' '`..=`'~'` land on `gid >= 2` (600-unit advance).
fn ascii_with_nonzero_space() -> Vec<char> {
    let mut cps = vec!['\u{001F}'];
    cps.extend(' '..='~');
    cps
}

/// Hebrew + Arabic codepoints preceded by U+00A1 so every letter lands on `gid >= 2` (600-unit advance).
fn rtl_script_codepoints() -> Vec<char> {
    let mut cps = vec!['\u{00A1}'];
    cps.extend('\u{05D0}'..='\u{05EA}');
    cps.extend('\u{0627}'..='\u{064A}');
    cps
}

#[test]
fn mixed_ltr_rtl_trak_retry_analyzes_once_and_matches_direct_shape_paragraph() {
    use crate::engine::{
        AnalysisMode, BaseDirection, BreakParams, EngineScratch, FamilyStack, Feature,
        LineBreakConfig, LineBreakStrictness, LineHeight as EngineLineHeight, SpanInput,
        VerticalAlign as EngineVerticalAlign, WordBreakMode,
    };
    use crate::fonts::locale::{FontStyle, FontWeight};
    use crate::{Alignment, Color};

    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let trak_bytes = make_trak_test_font("TrakPrimary7847", &ascii_with_nonzero_space());
    let base_trak = font_trak(&mut Traks::new(), &FontBlob::from_vec(trak_bytes.clone()), 0)
        .unwrap()
        .spacing(28.0, 14.0, true)
        / 2.0;
    register_test_font(&mut ts, trak_bytes);
    register_test_font(&mut ts, make_test_font("RtlNoTrak7847", &rtl_script_codepoints(), false));

    let text = "Hello world\nשלום עולם\nمرحبا بالعالم\nTrailing English";
    let style = TextStyle::new(14.0, 400.0)
        .lh(22.4)
        .family(Family::Named("TrakPrimary7847, RtlNoTrak7847"));

    let passes_before = ts.engine_scratch.shape_passes();
    let calls_before = ts.engine_scratch.analyzer.analyze_calls();
    let bytes_before = ts.engine_scratch.analyzer.analyzed_bytes();

    let layout = ts.layout_rich_styled(text, &[], &[], style, 2.0, Some(260.0), RichLayoutOptions::new());

    assert_eq!(ts.engine_scratch.shape_passes() - passes_before, 2);
    assert_eq!(ts.engine_scratch.analyzer.analyze_calls() - calls_before, 1);
    assert_eq!(ts.engine_scratch.analyzer.analyzed_bytes() - bytes_before, text.len());
    assert_eq!(ts.engine_scratch.analysis.analyzed_text_len(), Some(text.len()));
    assert!(
        !ts.engine_scratch.analysis.para_levels.is_empty(),
        "mixed LTR/RTL paragraphs must populate para_levels"
    );
    assert_eq!(
        ts.engine_scratch.analysis.para_byte_levels.len(),
        ts.engine_scratch.analysis.para_levels.len(),
    );
    assert!(layout.len() >= 4, "four newline-separated paragraphs must produce at least 4 lines");

    // Reconstruct the exact Pass-2 SpanInputs and run direct `EngineScratch::shape_paragraph`
    // to verify 0-ULP bit-identical lines, runs, clusters, glyphs, and emitted GlyphQuads.
    let trak_id = ts.font_state.fonts.family_id("TrakPrimary7847").unwrap();
    let rtl_id = ts.font_state.fonts.family_id("RtlNoTrak7847").unwrap();
    let default_feats = [Feature::new(*b"liga", 1), Feature::new(*b"clig", 1)];
    let mut default_span = SpanInput::plain(FamilyStack::from_slice(&[trak_id, rtl_id]), 14.0 * 2.0);
    default_span.weight = FontWeight::new(400.0);
    default_span.font_style = FontStyle::Normal;
    default_span.line_height = EngineLineHeight::Absolute(22.4 * 2.0);
    default_span.vertical_align = EngineVerticalAlign::BASELINE;
    default_span.letter_spacing = base_trak * 2.0;
    default_span.features = &default_feats;

    let mut traks = Traks::new();
    let mut non_trak_ranges: Vec<Range<usize>> = Vec::new();
    for line in layout.lines() {
        for run in line.runs() {
            assert!(FontRef::from_index(run.font().blob.as_ref(), run.font().index).is_ok());
            if !traks.has_trak(&run.font().blob, run.font().index) {
                non_trak_ranges.push(run.text_range());
            }
        }
    }
    assert!(!non_trak_ranges.is_empty(), "mixed-script test must shape fallback non-trak runs");
    non_trak_ranges.sort_by_key(|r| r.start);
    let overrides: Vec<SpanInput<'_>> = non_trak_ranges
        .into_iter()
        .map(|range| {
            let mut ov = default_span.clone();
            ov.range = range;
            ov.letter_spacing = 0.0;
            ov
        })
        .collect();

    let mut ref_scratch = EngineScratch::new();
    let ref_shaped = ref_scratch.shape_paragraph(
        text,
        &default_span,
        &overrides,
        &[],
        &[],
        BaseDirection::Auto,
        AnalysisMode::default(),
        LineBreakConfig {
            strictness: LineBreakStrictness::Strict,
            word_break: WordBreakMode::Normal,
            is_cj: false,
        },
        true,
        &ts.font_state.fonts,
    );
    let ref_params = BreakParams {
        max_width: Some(260.0),
        alignment: Alignment::Start,
        alignment_options: crate::layout::justify::alignment(false),
        ..BreakParams::default()
    };
    let ref_layout = ref_scratch.break_paragraph(ref_shaped, &ref_params);

    assert_eq!(layout_sig(&layout), layout_sig(&ref_layout));

    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let mut q_retry = Vec::new();
    let mut q_direct = Vec::new();
    ts.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, all.clone(), &mut q_retry);
    ts.glyphs_in_band(&ref_layout, [0.0, 0.0], 1.0, false, all, &mut q_direct);
    assert!(!q_retry.is_empty());
    assert_eq!(quad_sig(&q_retry), quad_sig(&q_direct));
}

#[test]
fn stacked_trak_and_mono_wide_quantization_retries_analyze_once() {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    register_test_font(&mut ts, make_trak_test_font("TrakPrimary7847", &ascii_with_nonzero_space()));
    register_test_font(
        &mut ts,
        make_test_font("WideNoTrak7847", &['\u{00A1}', '★', '中', '文'], false),
    );
    ts.apply_families("TrakPrimary7847, WideNoTrak7847", "IBM Plex Mono, WideNoTrak7847");

    let text = "Run ★ code 中文 end";
    let code_start = text.find("code").unwrap();
    let code_end = text.find(" end").unwrap();
    let spans = [Span::new(code_start, code_end).mono()];
    let style = TextStyle::new(14.0, 400.0).lh(22.4);

    let passes_before = ts.engine_scratch.shape_passes();
    let calls_before = ts.engine_scratch.analyzer.analyze_calls();
    let bytes_before = ts.engine_scratch.analyzer.analyzed_bytes();

    let layout = ts.layout_rich_styled(text, &spans, &[], style, 2.0, None, RichLayoutOptions::new());

    assert!(
        ts.engine_scratch.shape_passes() - passes_before >= 3,
        "stacked trak mismatch + East Asian Wide mono quantization must run >= 3 shape passes"
    );
    assert_eq!(ts.engine_scratch.analyzer.analyze_calls() - calls_before, 1);
    assert_eq!(ts.engine_scratch.analyzer.analyzed_bytes() - bytes_before, text.len());

    let c_adv = layout.cluster_at_byte(code_start).expect("ascii mono cluster").advance();
    let wide_adv = layout.cluster_at_byte(text.find('中').unwrap()).expect("wide cluster").advance();
    assert!(
        (wide_adv - 2.0 * c_adv).abs() < 0.05,
        "East Asian Wide glyph must quantize to 2 mono cells (wide={wide_adv:.3}, cell={c_adv:.3})"
    );
}

#[test]
fn tab_widened_mixed_script_trak_retry_with_no_wrap_ranges_isolates_probe_from_paragraph() {
    use std::num::NonZeroU8;
    use crate::{Alignment, Keep, TextInput};

    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    register_test_font(&mut ts, make_trak_test_font("TrakPrimary7847", &ascii_with_nonzero_space()));
    register_test_font(&mut ts, make_test_font("RtlNoTrak7847", &rtl_script_codepoints(), false));

    let text = "a\tb keep together שלום";
    let mono_end = text.find(" keep").unwrap();
    let nowrap_start = text.find("keep").unwrap() as u32;
    let nowrap_end = text.find(" שלום").unwrap() as u32;
    let spans = [Span::new(0, mono_end).mono()];
    let style = TextStyle::new(14.0, 400.0)
        .lh(22.4)
        .family(Family::Named("TrakPrimary7847, RtlNoTrak7847"));
    let input = TextInput {
        no_wrap_ranges: &[(nowrap_start, nowrap_end)],
        mono_tab_columns: NonZeroU8::new(4).unwrap(),
        ..TextInput::plain(text, &spans, style)
    };

    let passes_before = ts.engine_scratch.shape_passes();
    let calls_before = ts.engine_scratch.analyzer.analyze_calls();
    let bytes_before = ts.engine_scratch.analyzer.analyzed_bytes();

    let layout = ts.layout_input(&input, 2.0, Some(220.0), Alignment::Start, Keep::Cached);

    // 1 single-byte `" "` tab-width probe + 1 paragraph analysis across 2 paragraph shape passes.
    assert_eq!(ts.engine_scratch.analyzer.analyze_calls() - calls_before, 2);
    assert_eq!(ts.engine_scratch.analyzer.analyzed_bytes() - bytes_before, 1 + text.len());
    assert_eq!(ts.engine_scratch.shape_passes() - passes_before, 3);
    assert_eq!(ts.engine_scratch.analysis.analyzed_text_len(), Some(text.len()));

    let a_adv = layout.cluster_at_byte(0).expect("'a' cluster").advance();
    let tab_adv = layout.cluster_at_byte(1).expect("expanded tab cluster").advance();
    assert!(
        (tab_adv - 3.0 * a_adv).abs() < 0.1,
        "tab after 1-col 'a' at 4-col stops must advance 3 cells (tab={tab_adv:.3}, cell={a_adv:.3})"
    );
    let space_in_nowrap = text[..nowrap_end as usize].rfind(' ').unwrap();
    let space_ci = text[..space_in_nowrap].chars().count();
    assert!(
        !layout.shaped.clusters[space_ci + 1].is_soft_wrap_before(),
        "no_wrap_ranges must suppress soft wrap inside 'keep together'"
    );
}

#[test]
fn sequential_single_byte_edits_secret_isolation_and_rest_trim_counters_and_buffers() {
    use crate::{Alignment, Keep, TextInput};

    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    register_test_font(&mut ts, make_trak_test_font("TrakPrimary7847", &ascii_with_nonzero_space()));
    register_test_font(&mut ts, make_test_font("RtlNoTrak7847", &rtl_script_codepoints(), false));

    let style = TextStyle::new(14.0, 400.0)
        .lh(22.4)
        .family(Family::Named("TrakPrimary7847, RtlNoTrak7847"));

    let mut buf = String::from("Edit:\nשלום עולם\nمرحبا ");
    let mut expected_bytes = 0usize;

    for i in 0u8..8 {
        buf.push((b'a' + i) as char);
        let passes_before = ts.engine_scratch.shape_passes();
        let calls_before = ts.engine_scratch.analyzer.analyze_calls();
        let bytes_before = ts.engine_scratch.analyzer.analyzed_bytes();

        let laid = ts.layout_rich_styled(&buf, &[], &[], style, 2.0, None, RichLayoutOptions::new());
        assert_eq!(laid.len(), 3);
        assert_eq!(ts.engine_scratch.shape_passes() - passes_before, 2);
        assert_eq!(ts.engine_scratch.analyzer.analyze_calls() - calls_before, 1);
        assert_eq!(ts.engine_scratch.analyzer.analyzed_bytes() - bytes_before, buf.len());
        assert_eq!(ts.engine_scratch.analysis.analyzed_text_len(), Some(buf.len()));
        assert!(!ts.engine_scratch.analysis.para_byte_levels.is_empty());
        expected_bytes += buf.len();

        if i == 3 {
            let saved_passes = ts.engine_scratch.shape_passes();
            let saved_calls = ts.engine_scratch.analyzer.analyze_calls();
            let saved_bytes = ts.engine_scratch.analyzer.analyzed_bytes();
            let secret = "Secret payload\nשלום\nمرحبا";
            let secret_layout = ts.layout_input(
                &TextInput::plain(secret, &[], style),
                2.0,
                None,
                Alignment::Start,
                Keep::Secret,
            );
            assert_eq!(secret_layout.len(), 3);
            assert_eq!(ts.engine_scratch.shape_passes(), saved_passes);
            assert_eq!(ts.engine_scratch.analyzer.analyze_calls(), saved_calls);
            assert_eq!(ts.engine_scratch.analyzer.analyzed_bytes(), saved_bytes);
            assert_eq!(ts.engine_scratch.analysis.analyzed_text_len(), Some(buf.len()));
        }
    }

    assert_eq!(ts.engine_scratch.shape_passes(), 16);
    assert_eq!(ts.engine_scratch.analyzer.analyze_calls(), 8);
    assert_eq!(ts.engine_scratch.analyzer.analyzed_bytes(), expected_bytes);

    ts.rest();
    assert_eq!(ts.engine_scratch.analysis.analyzed_text_len(), None);
    assert_eq!(ts.engine_scratch.analysis.info.capacity(), 0);
    assert_eq!(ts.engine_scratch.analysis.fast_flags.capacity(), 0);
    assert_eq!(ts.engine_scratch.analysis.levels.capacity(), 0);
    assert_eq!(ts.engine_scratch.analysis.para_levels.capacity(), 0);
    assert_eq!(ts.engine_scratch.analysis.para_byte_levels.capacity(), 0);
    assert_eq!(ts.engine_scratch.shaper.retained_bytes(), 0);
}
#[test]
fn resolve_exact_spacings_skips_untracked_with_zero_spacing_and_span_ls_and_falls_back_when_needed() {
    let mut chars: Vec<char> = (b' '..=b'~').map(char::from).collect();
    chars.push('\u{202F}');
    let sans = make_test_font("UntrackedSans", &chars, false);
    let mono = make_test_font("UntrackedMono", &chars, false);
    let tracked_fb = make_trak_test_font("TrackedFallback", &['é']);
    let trak_only = inject_sfnt_tables(
        &make_test_font("TrakOnlySans", &chars, false),
        &[(*b"trak", system_like_trak_table())],
    );
    assert!(!Traks::new().has_trak(&FontBlob::from_vec(trak_only.clone()), 0));

    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .families("UntrackedSans", "UntrackedMono")
            .bundled_fonts(false)
            .system_fonts(false)
            .with_font(sans)
            .with_font(mono)
            .with_font(tracked_fb)
            .with_font(trak_only),
    );
    let style = TextStyle { tracking: -0.04, ..TextStyle::new(13.0, 400.0) };
    let text = "hi \u{202F}\u{202F}\u{2066}ok\u{2069}\u{202F}\u{202F}\u{200B} end";
    let code_s = text.find("ok").unwrap();
    let code_e = code_s + 2;
    let spans = [Span::new(code_s, code_e).mono()];
    let span_styles = [SpanStyle::new(3, code_s).letter_spacing(0.0)];

    // Untracked fonts with non-empty `zero_spacing` + `span_ls` skip `exact_spacings`.
    let (skips0, runs0) = (ts.family_stacks.exact_skips, ts.family_stacks.exact_runs);
    let _ = ts.layout_rich_styled(text, &spans, &span_styles, style, 2.0, None, RichLayoutOptions::new());
    assert_eq!(ts.family_stacks.exact_skips, skips0 + 1);
    assert_eq!(ts.family_stacks.exact_runs, runs0);

    // `trak` without `STAT` is not tracked and also skips.
    ts.set_families("TrakOnlySans", "UntrackedMono");
    let _ = ts.layout_rich_styled(text, &spans, &span_styles, style, 2.0, None, RichLayoutOptions::new());
    assert_eq!(ts.family_stacks.exact_skips, skips0 + 2);
    assert_eq!(ts.family_stacks.exact_runs, runs0);

    // A zero-size span with non-zero `tracking` populates `given_map` and runs `exact_spacings`.
    ts.set_families("UntrackedSans", "UntrackedMono");
    let _ = ts.layout_rich("ab", &[Span::new(0, 1).size(0.0)], style, 1.0, None);
    assert_eq!(ts.family_stacks.exact_runs, runs0 + 1);

    // `style.size <= 0.0` falls back to `exact_spacings`.
    let _ = ts.layout_rich("ab", &[Span::new(0, 1).mono()], TextStyle::new(0.0, 400.0), 1.0, None);
    assert_eq!(ts.family_stacks.exact_runs, runs0 + 2);

    // A fallback face carrying `STAT` + `trak` falls back to `exact_spacings` even with `zero_spacing` + `span_ls`.
    ts.set_families("UntrackedSans, TrackedFallback", "UntrackedMono");
    let fb_text = "hi \u{202F}\u{202F}\u{2066}ok\u{2069}\u{202F}\u{202F}\u{200B} é";
    let _ = ts.layout_rich_styled(fb_text, &spans, &span_styles, TextStyle::new(14.0, 400.0), 2.0, None, RichLayoutOptions::new());
    assert_eq!(ts.family_stacks.exact_skips, skips0 + 2);
    assert_eq!(ts.family_stacks.exact_runs, runs0 + 3);
}
