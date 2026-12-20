//! 0-ULP parity, line-break, word-break, and fail-closed tests for UI punctuation admitted into
//! [`super::AsciiShapeTable`], `Analyzer`, and `try_layout_plain_ascii`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use rune_font::{
    Direction, FontRef, ShapePlan, ShaperData, ShaperInstance, Tag, UnicodeBuffer,
    Variation as FontVariation, tags,
};
use rune_unicode::{
    LineBreakOptions, LineBreakStrictness as RuStrictness, LineBreakWordOption as RuWordOption,
    grapheme_boundaries, line_break_boundaries, lookup, word_break_boundaries,
};

use crate::engine::break_table::chromium_break_override;
use crate::engine::{
    Analysis, AnalysisMode, Analyzer, BaseDirection, BreakParams, BrokenParagraph, EngineScratch,
    FamilyStack, LineBreakConfig, LineBreakStrictness, ShapedParagraph, SpanInput, Variation,
    WordBreakMode,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{FontWeight, GenericFamily};
use crate::layout::shape::prepare::TextScanFlags;
use crate::layout::shape::take_plain_ascii_fast_hits;
use crate::{Span, TextStyle, TextSystem};

use super::{AsciiShapeTable, PUNCT_CHARS, UI_PUNCT_COUNT, decode_punct_at, decode_ui_punct_at, scan_plain_ascii, scan_plain_ascii_or_ui_punct};

const INTER_VAR: &[u8] =
    include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");
const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");

fn make_collection(bytes: &'static [u8]) -> (FontCollection, FamilyId) {
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(bytes), None);
    let inter = col.family_id("Inter").expect("Inter registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    (col, inter)
}

#[allow(clippy::too_many_arguments)]
fn shape_with(
    engine: &mut EngineScratch,
    col: &FontCollection,
    family: FamilyId,
    text: &str,
    size: f32,
    weight: f32,
    variations: &[Variation],
    base_dir: BaseDirection,
    mode: AnalysisMode,
) -> Arc<ShapedParagraph> {
    let mut span = SpanInput::plain(FamilyStack::from_slice(&[family]), size);
    span.weight = FontWeight::new(weight);
    span.variations = variations;
    engine.shape_paragraph(
        text,
        &span,
        &[],
        &[],
        &[],
        base_dir,
        mode,
        LineBreakConfig::default(),
        true,
        col,
    )
}

pub(super) fn assert_shaped_0ulp(expected: &ShapedParagraph, actual: &ShapedParagraph, label: &str) {
    assert_eq!(
        expected.base_level, actual.base_level,
        "{label}: base_level"
    );
    assert_eq!(
        expected.l1_resettable_clusters(),
        actual.l1_resettable_clusters(),
        "{label}: l1"
    );
    assert_eq!(
        expected.isolate_events, actual.isolate_events,
        "{label}: isolates"
    );
    assert_eq!(expected.runs.len(), actual.runs.len(), "{label}: run count");
    for (i, (er, ar)) in expected.runs.iter().zip(actual.runs.iter()).enumerate() {
        assert_eq!(er.byte_start, ar.byte_start, "{label}: run {i} byte_start");
        assert_eq!(er.byte_end, ar.byte_end, "{label}: run {i} byte_end");
        assert_eq!(
            er.cluster_start, ar.cluster_start,
            "{label}: run {i} cluster_start"
        );
        assert_eq!(
            er.cluster_end, ar.cluster_end,
            "{label}: run {i} cluster_end"
        );
        assert_eq!(
            er.glyph_start, ar.glyph_start,
            "{label}: run {i} glyph_start"
        );
        assert_eq!(er.glyph_end, ar.glyph_end, "{label}: run {i} glyph_end");
        assert_eq!(
            er.advance.to_bits(),
            ar.advance.to_bits(),
            "{label}: run {i} advance"
        );
        assert_eq!(er.flags, ar.flags, "{label}: run {i} flags");
        assert_eq!(er.bidi_level, ar.bidi_level, "{label}: run {i} bidi_level");
    }
    assert_eq!(
        expected.clusters.len(),
        actual.clusters.len(),
        "{label}: cluster count"
    );
    for (i, (ec, ac)) in expected
        .clusters
        .iter()
        .zip(actual.clusters.iter())
        .enumerate()
    {
        assert_eq!(
            ec.byte_start, ac.byte_start,
            "{label}: cluster {i} byte_start"
        );
        assert_eq!(ec.byte_len, ac.byte_len, "{label}: cluster {i} byte_len");
        assert_eq!(
            ec.advance.to_bits(),
            ac.advance.to_bits(),
            "{label}: cluster {i} advance"
        );
        assert_eq!(
            ec.glyph_data, ac.glyph_data,
            "{label}: cluster {i} glyph_data"
        );
        assert_eq!(
            ec.is_inline_glyph(),
            ac.is_inline_glyph(),
            "{label}: cluster {i} inline"
        );
        assert_eq!(
            ec.glyph_len(),
            ac.glyph_len(),
            "{label}: cluster {i} glyph_len"
        );
        assert_eq!(
            ec.whitespace(),
            ac.whitespace(),
            "{label}: cluster {i} whitespace"
        );
        assert_eq!(
            ec.is_soft_wrap_before(),
            ac.is_soft_wrap_before(),
            "{label}: cluster {i} soft_wrap"
        );
        assert_eq!(
            ec.is_word_boundary(),
            ac.is_word_boundary(),
            "{label}: cluster {i} word_boundary"
        );
        assert_eq!(
            ec.is_grapheme_start(),
            ac.is_grapheme_start(),
            "{label}: cluster {i} grapheme_start"
        );
        assert_eq!(
            ec.is_ligature_cont(),
            ac.is_ligature_cont(),
            "{label}: cluster {i} ligature_cont"
        );
    }
    assert_eq!(
        expected.glyphs.len(),
        actual.glyphs.len(),
        "{label}: glyph count"
    );
    for (i, (eg, ag)) in expected.glyphs.iter().zip(actual.glyphs.iter()).enumerate() {
        assert_eq!(eg.id, ag.id, "{label}: glyph {i} id");
        assert_eq!(eg.x.to_bits(), ag.x.to_bits(), "{label}: glyph {i} x");
        assert_eq!(eg.y.to_bits(), ag.y.to_bits(), "{label}: glyph {i} y");
        assert_eq!(
            eg.advance.to_bits(),
            ag.advance.to_bits(),
            "{label}: glyph {i} advance"
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LayoutSig {
    lines: usize,
    width: u32,
    full_width: u32,
    height: u32,
    rtl: bool,
    line_ranges: Vec<(usize, usize, u32, u32)>,
    clusters: Vec<(usize, usize, u32, bool, bool)>,
    glyphs: Vec<(u32, u32, u32, u32)>,
}

pub(super) fn layout_sig(layout: &BrokenParagraph) -> LayoutSig {
    let mut line_ranges = Vec::new();
    let mut clusters = Vec::new();
    let mut glyphs = Vec::new();
    for line in layout.lines() {
        let m = line.metrics();
        let tr = line.text_range();
        line_ranges.push((tr.start, tr.end, m.baseline.to_bits(), m.advance.to_bits()));
        for run in line.runs() {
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
        line_ranges,
        clusters,
        glyphs,
    }
}

fn check_font_shaping(
    label: &str,
    bytes: &'static [u8],
    size: f32,
    weight: f32,
    vars: &[Variation],
) {
    let (col, inter) = make_collection(bytes);
    let mut fast = EngineScratch::new();
    let mut reference = EngineScratch::new();
    reference.shaper.ascii_fast_path = false;
    for _ in 0..4 {
        let _ = shape_with(
            &mut fast,
            &col,
            inter,
            "warmup plain ascii run",
            size,
            weight,
            vars,
            BaseDirection::Ltr,
            AnalysisMode::default(),
        );
    }

    let admitted = [
        "Ran 1 command · Read 2 files",
        "·  localhost",
        "alpha · beta • gamma — delta",
        "Ran 1 command (ok) · Read 2 files",
        "Loading…",
        "don’t",
        "“hello” and ‘single’",
        "alpha – beta",
        "foo × bar",
        "T·V",
        "F…",
        "5…9",
        "line one · a\nline two — b",
        "line one · a\r\nline two — b",
    ];
    for s in admitted {
        assert!(
            scan_plain_ascii(s.as_bytes()).is_none(),
            "{label}: {s:?} must not be plain ASCII"
        );
        assert!(
            scan_plain_ascii_or_ui_punct(s.as_bytes()).is_some(),
            "{label}: {s:?} must scan as ASCII+UI-punct"
        );
        for (base_dir, mode) in [
            (BaseDirection::Ltr, AnalysisMode::default()),
            (BaseDirection::Auto, AnalysisMode::default()),
            (
                BaseDirection::Ltr,
                AnalysisMode {
                    byte_order_ltr: false,
                    no_wrap: true,
                },
            ),
            (
                BaseDirection::Ltr,
                AnalysisMode {
                    byte_order_ltr: true,
                    no_wrap: false,
                },
            ),
        ] {
            let hits_before = fast.shaper.ascii_hits;
            let got = shape_with(
                &mut fast, &col, inter, s, size, weight, vars, base_dir, mode,
            );
            let exp = shape_with(
                &mut reference,
                &col,
                inter,
                s,
                size,
                weight,
                vars,
                base_dir,
                mode,
            );
            assert_eq!(
                fast.shaper.ascii_hits,
                hits_before + 1,
                "{label}: {s:?} ({base_dir:?}, {mode:?}) must hit ascii fast path"
            );
            assert_shaped_0ulp(&exp, &got, &format!("{label} {s:?} {base_dir:?}"));
            if !mode.no_wrap {
                for max_width in [None, Some(80.0_f32), Some(140.0_f32)] {
                    let params = BreakParams {
                        max_width,
                        ..BreakParams::default()
                    };
                    let bg = fast.break_paragraph(Arc::clone(&got), &params);
                    let be = reference.break_paragraph(Arc::clone(&exp), &params);
                    assert_eq!(
                        layout_sig(&be),
                        layout_sig(&bg),
                        "{label}: {s:?} break max_width={max_width:?}"
                    );
                }
            }
        }
    }

    // Inter's contextual `calt` rules (uppercase/digit `.case` forms, arrow ligatures, smileys)
    // must fail closed on the whole run while staying 0-ULP identical.
    let ctx_fallback = [
        "A — B",
        "1 • 2",
        "2025 – 2026",
        "1920×1080",
        "a—>b",
        "a<–b",
        ":—)",
    ];
    for s in ctx_fallback {
        let hits_before = fast.shaper.ascii_hits;
        let got = shape_with(
            &mut fast,
            &col,
            inter,
            s,
            size,
            weight,
            vars,
            BaseDirection::Ltr,
            AnalysisMode::default(),
        );
        let exp = shape_with(
            &mut reference,
            &col,
            inter,
            s,
            size,
            weight,
            vars,
            BaseDirection::Ltr,
            AnalysisMode::default(),
        );
        assert_eq!(
            fast.shaper.ascii_hits, hits_before,
            "{label}: {s:?} must fail closed"
        );
        assert_shaped_0ulp(&exp, &got, &format!("{label} ctx_fallback {s:?}"));
    }

    // Strings containing unsupported/emoji scalars must never scan as ASCII+UI-punct and must
    // match full shaping 0-ULP (their leading ASCII-only sub-run may still hit separately).
    for s in ["hi 🚀", "Ran 1 · done 🎉"] {
        assert!(
            scan_plain_ascii_or_ui_punct(s.as_bytes()).is_none(),
            "{label}: {s:?}"
        );
        let got = shape_with(
            &mut fast,
            &col,
            inter,
            s,
            size,
            weight,
            vars,
            BaseDirection::Ltr,
            AnalysisMode::default(),
        );
        let exp = shape_with(
            &mut reference,
            &col,
            inter,
            s,
            size,
            weight,
            vars,
            BaseDirection::Ltr,
            AnalysisMode::default(),
        );
        assert_shaped_0ulp(&exp, &got, &format!("{label} emoji {s:?}"));
    }

    // RTL base direction stays 0-ULP identical (and skips the LTR fast path).
    let rtl_s = "Ran 1 command · Read 2 files";
    let rtl_got = shape_with(
        &mut fast,
        &col,
        inter,
        rtl_s,
        size,
        weight,
        vars,
        BaseDirection::Rtl,
        AnalysisMode::default(),
    );
    let rtl_exp = shape_with(
        &mut reference,
        &col,
        inter,
        rtl_s,
        size,
        weight,
        vars,
        BaseDirection::Rtl,
        AnalysisMode::default(),
    );
    assert_shaped_0ulp(&rtl_exp, &rtl_got, &format!("{label} rtl"));
}

#[test]
fn ui_punct_fast_path_matches_full_shaping_0ulp_inter_var_and_regular() {
    let vars = [Variation::new(*b"opsz", 13.0)];
    check_font_shaping("InterVariable(13,440)", INTER_VAR, 13.0, 440.0, &vars);
    check_font_shaping(
        "InterVariable(18,700)",
        INTER_VAR,
        18.0,
        700.0,
        &[Variation::new(*b"opsz", 18.0)],
    );
    check_font_shaping("InterRegular(14,400)", INTER_REG, 14.0, 400.0, &[]);

    // Confirm all 10 UI punctuation slots survive audit on InterVariable at (13.0, 440.0).
    let font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let data = ShaperData::new(&font);
    let inst = ShaperInstance::from_variations(
        &font,
        [
            FontVariation {
                tag: Tag::new(*b"opsz"),
                value: 13.0,
            },
            FontVariation {
                tag: Tag::new(*b"wght"),
                value: 440.0,
            },
        ],
    );
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("plan");
    let (table, _) = AsciiShapeTable::build(
        INTER_VAR,
        0,
        &shaper,
        &plan,
        None,
        &[],
        UnicodeBuffer::new(),
    );
    let table = table.expect("InterVariable table");
    assert_eq!(
        table.punct_eligible_mask(),
        (1_u16 << PUNCT_CHARS.len()) - 1
    );
    assert!(table.heap_bytes() > std::mem::size_of::<AsciiShapeTable>());
}

#[test]
fn ui_punct_scan_flags_and_analyzer_match_unicode_rules() {
    let f_dot = TextScanFlags::scan("Ran 1 command · Read 2 files");
    assert!(!f_dot.is_ascii);
    assert!(f_dot.is_ascii_or_ui_punct);
    assert_eq!(f_dot.ui_punct_mask, 1_u16 << 0);

    let f_emoji = TextScanFlags::scan("hi 🚀");
    assert!(!f_emoji.is_ascii);
    assert!(!f_emoji.is_ascii_or_ui_punct);

    for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
        let mut buf = [0_u8; 4];
        let s = ch.encode_utf8(&mut buf);
        assert_eq!(decode_punct_at(s.as_bytes(), 0), Some((slot, s.len())));
        assert_eq!(decode_ui_punct_at(s.as_bytes(), 0), (slot < UI_PUNCT_COUNT).then_some((slot, s.len())));
    }

    let mut analyzer = Analyzer::new();
    let mut out = Analysis::default();
    let samples = [
        "Ran 1 command · Read 2 files",
        "·  localhost",
        "alpha · beta • gamma — delta",
        "a·b 1·2 don’t 1’2 “hi” ‘x’",
        "a—b a–b a…b … … 10×20",
        "foo… bar—baz",
    ];
    for s in samples {
        for strictness in [
            LineBreakStrictness::Strict,
            LineBreakStrictness::Normal,
            LineBreakStrictness::Loose,
        ] {
            let cfg = LineBreakConfig {
                strictness,
                word_break: WordBreakMode::Normal,
                is_cj: false,
            };
            analyzer.analyze(
                s,
                BaseDirection::Ltr,
                AnalysisMode::default(),
                cfg,
                &[],
                &mut out,
            );
            assert!(!out.is_plain_ascii);
            assert!(out.is_plain_ascii_or_ui_punct);
            let opts = LineBreakOptions {
                strictness: match strictness {
                    LineBreakStrictness::Strict => RuStrictness::Strict,
                    LineBreakStrictness::Normal => RuStrictness::Normal,
                    LineBreakStrictness::Loose => RuStrictness::Loose,
                    LineBreakStrictness::Anywhere => RuStrictness::Anywhere,
                },
                word_option: RuWordOption::Normal,
                ja_zh: false,
            };
            let gbs: Vec<usize> = grapheme_boundaries(s).collect();
            let wbs: Vec<usize> = word_break_boundaries(s).collect();
            let lbs: Vec<usize> = line_break_boundaries(s, opts).collect();
            let mut pp = None;
            let mut prev = None;
            for (ci, (bp, ch)) in s.char_indices().enumerate() {
                let info = out.char_info()[ci];
                let props = lookup(ch);
                assert_eq!(info.script, props.script(), "{s:?} bp={bp} script");
                assert_eq!(
                    info.is_grapheme_start(),
                    gbs.binary_search(&bp).is_ok(),
                    "{s:?} bp={bp} g"
                );
                assert_eq!(
                    info.is_word_boundary(),
                    wbs.binary_search(&bp).is_ok(),
                    "{s:?} bp={bp} w"
                );
                let exp_sw = if bp == 0 {
                    false
                } else {
                    chromium_break_override(pp, prev.unwrap(), ch)
                        .unwrap_or_else(|| lbs.binary_search(&bp).is_ok())
                };
                assert_eq!(
                    info.is_soft_wrap_before(),
                    exp_sw,
                    "{s:?} bp={bp} {strictness:?} sw"
                );
                pp = prev;
                prev = Some(ch);
            }
        }
        // `no_wrap_ranges` must suppress soft breaks by UTF-8 byte range, not char index.
        analyzer.analyze(
            s,
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            &[(0, s.len())],
            &mut out,
        );
        assert!(
            out.char_info().iter().all(|c| !c.is_soft_wrap_before()),
            "{s:?} no_wrap"
        );
    }
}

#[test]
fn try_layout_plain_ascii_admits_ui_punct_and_matches_full_pipeline() {
    for (label, bytes, style) in [
        ("InterVariable", INTER_VAR, TextStyle::new(13.0, 440.0)),
        ("InterRegular", INTER_REG, TextStyle::new(14.0, 400.0)),
    ] {
        for s in [
            "Ran 1 command · Read 2 files",
            "·  localhost",
            "alpha · beta • gamma — delta",
            "Loading…",
            "don’t · “hello”",
        ] {
            for max_width in [None, Some(100.0_f32)] {
                let mut ts_fast = TextSystem::new_local(&[bytes], ("Inter", "Inter"));
                let mut ts_full = TextSystem::new_local(&[bytes], ("Inter", "Inter"));
                take_plain_ascii_fast_hits();
                let l_fast = ts_fast.layout_rich(s, &[], style, 1.0, max_width);
                assert_eq!(
                    take_plain_ascii_fast_hits(),
                    1,
                    "{label}: {s:?} must hit try_layout_plain_ascii"
                );
                let l_full =
                    ts_full.layout_rich(s, &[Span::new(0, s.len())], style, 1.0, max_width);
                assert_eq!(take_plain_ascii_fast_hits(), 0);
                assert_eq!(
                    layout_sig(&l_fast),
                    layout_sig(&l_full),
                    "{label}: {s:?} max_width={max_width:?}"
                );
            }
        }
        // Emoji must bypass try_layout_plain_ascii.
        let mut ts = TextSystem::new_local(&[bytes], ("Inter", "Inter"));
        take_plain_ascii_fast_hits();
        let _ = ts.layout_rich("hi 🚀", &[], style, 1.0, None);
        assert_eq!(
            take_plain_ascii_fast_hits(),
            0,
            "{label}: emoji must bypass fast path"
        );
        // Mono + non-ASCII must bypass try_layout_plain_ascii (mono cell quantization parity).
        let _ = ts.layout_rich("a · b", &[], style.mono(), 1.0, None);
        assert_eq!(
            take_plain_ascii_fast_hits(),
            0,
            "{label}: mono UI punct must bypass fast path"
        );
    }
}

#[test]
fn deferred_punct_matches_eager_build() {
    let font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let data = ShaperData::new(&font);
    let inst = ShaperInstance::from_variations(
        &font,
        [
            FontVariation { tag: Tag::new(*b"opsz"), value: 13.0 },
            FontVariation { tag: Tag::new(*b"wght"), value: 440.0 },
        ],
    );
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("plan");
    let (eager, buf) = AsciiShapeTable::build(INTER_VAR, 0, &shaper, &plan, None, &[], UnicodeBuffer::new());
    let eager = eager.expect("eager table");
    let (deferred, mut buf) =
        AsciiShapeTable::build_deferred(INTER_VAR, 0, &shaper, &plan, None, &[], false, None, buf);
    let (deferred, seed) = deferred.expect("deferred table");
    let seed = seed.expect("deferred seed");
    assert!(!deferred.is_punct_initialized(), "deferred table must skip punct audit until requested");
    assert_eq!(deferred.punct_eligible_mask(), 0);
    assert!(seed.heap_bytes() >= std::mem::size_of_val(&*seed));

    deferred.ensure_punct(&font, 0, &shaper, &plan, None, &[], &seed, None, &mut buf);
    assert!(deferred.is_punct_initialized());
    assert_eq!(deferred.punct_eligible_mask(), eager.punct_eligible_mask());
    assert_eq!(deferred.heap_bytes(), eager.heap_bytes());
    let sample = "Ran 1 command · Read 2 files — done…";
    let mask = crate::engine::ascii_table::scan_run_ascii(sample.as_bytes(), false, true)
        .expect("ui punct mask");
    assert_eq!(
        deferred.can_shape_or_punct(sample.as_bytes(), mask, false, true, true),
        eager.can_shape_or_punct(sample.as_bytes(), mask, false, true, true),
    );
    for slot in 0..PUNCT_CHARS.len() {
        assert_eq!(deferred.punct_glyph_id(slot), eager.punct_glyph_id(slot));
        assert_eq!(deferred.punct_base_x_advance(slot), eager.punct_base_x_advance(slot));
    }
}

#[test]
fn cached_face_audit_matches_uncached_across_weights_and_features() {
    use rune_font::Feature;
    use super::FaceAuditCache;

    let font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let data = ShaperData::new(&font);
    let weights = [400.0_f32, 440.0, 500.0, 600.0, 700.0];
    let feature_sets: [&[Feature]; 5] = [
        &[],
        &[
            Feature::new(Tag::new(*b"liga"), 0),
            Feature::new(Tag::new(*b"clig"), 0),
            Feature::new(Tag::new(*b"dlig"), 0),
            Feature::new(Tag::new(*b"hlig"), 0),
        ],
        &[Feature::new(Tag::new(*b"tnum"), 1)],
        &[
            Feature::new(Tag::new(*b"liga"), 0),
            Feature::new(Tag::new(*b"clig"), 0),
            Feature::new(Tag::new(*b"dlig"), 0),
            Feature::new(Tag::new(*b"hlig"), 0),
            Feature::new(Tag::new(*b"tnum"), 1),
        ],
        &[Feature::new(Tag::new(*b"cv05"), 1)],
    ];

    let mut cache = FaceAuditCache::new();
    let mut buf = UnicodeBuffer::new();
    assert_eq!(cache.heap_bytes(), 0);
    for &wght in &weights {
        let inst = ShaperInstance::from_variations(
            &font,
            [
                FontVariation { tag: Tag::new(*b"opsz"), value: 13.0 },
                FontVariation { tag: Tag::new(*b"wght"), value: wght },
            ],
        );
        let shaper = data.shaper(&font).instance(Some(&inst)).build();
        for (fi, &feats) in feature_sets.iter().enumerate() {
            let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, feats)
                .expect("plan");
            let (uncached, b1) = AsciiShapeTable::build_deferred(
                INTER_VAR, 0, &shaper, &plan, None, feats, false, None, buf,
            );
            let (cached, b2) = AsciiShapeTable::build_deferred(
                INTER_VAR, 0, &shaper, &plan, None, feats, false, Some((1, &mut cache)), b1,
            );
            buf = b2;
            let (u, _) = uncached.expect("uncached table");
            let (c, _) = cached.expect("cached table");
            assert_eq!(c.eligible_mask, u.eligible_mask, "wght={wght} feats={}", feats.len());
            assert_eq!(c.non_ascii_context_unsafe_mask, u.non_ascii_context_unsafe_mask);
            assert_eq!(c.edge_context_unsafe_mask, u.edge_context_unsafe_mask);
            assert_eq!(c.fallback_first_mask, u.fallback_first_mask);
            assert_eq!(c.fallback_second_mask, u.fallback_second_mask);
            assert_eq!(c.pair_first_mask, u.pair_first_mask);
            assert_eq!(c.pair_second_mask, u.pair_second_mask);
            assert_eq!(c.fallback_next_mask, u.fallback_next_mask);
            assert_eq!(c.segment_guard(), u.segment_guard());
            assert_eq!(c.segment_pad, u.segment_pad);
            assert_eq!(c.glyph_id, u.glyph_id, "glyph_id mismatch wght={wght}");
            assert_eq!(c.base_x_advance, u.base_x_advance, "base_x_advance mismatch wght={wght}");
            assert_eq!(c.heap_bytes(), u.heap_bytes());
            for s1 in 0..super::ASCII_COUNT {
                assert_eq!(c.kern_row(s1), u.kern_row(s1), "kern_row mismatch wght={wght} s1={s1}");
            }
            if wght == 400.0 {
                match fi {
                    0 => assert_eq!(cache.probe_hits, 0, "initial empty features must miss probe cache"),
                    1 => assert_eq!(cache.probe_hits, 1, "liga/clig/dlig/hlig=0 must share probe entry with []"),
                    2 => assert_eq!(cache.probe_hits, 1, "tnum=1 must miss and not collide with []"),
                    3 => assert_eq!(cache.probe_hits, 2, "liga..hlig=0 + tnum=1 must share probe entry with tnum=1"),
                    4 => assert_eq!(cache.probe_hits, 2, "cv05=1 must not collide with [] or tnum=1"),
                    _ => {}
                }
            }
        }
    }
    assert!(cache.gsub_hits >= 15, "expected GSUB cache hits across weights, got {}", cache.gsub_hits);
    assert!(cache.gpos_hits >= 15, "expected GPOS cache hits across weights/features, got {}", cache.gpos_hits);
    assert!(cache.probe_hits >= 15, "expected probe cache hits across weights/features, got {}", cache.probe_hits);
    assert!(cache.heap_bytes() > 0);
    assert!(cache.take_dirty());
    cache.clear();
    assert_eq!(cache.heap_bytes(), 0);
    assert!(cache.take_dirty());
    assert!(!cache.take_dirty());
}

#[test]
fn cached_ensure_punct_matches_uncached_across_weights_and_features() {
    use rune_font::Feature;
    use super::FaceAuditCache;

    let font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let data = ShaperData::new(&font);
    let coords_list = [
        (13.0_f32, 400.0_f32), (13.0, 440.0), (13.0, 500.0), (13.0, 600.0), (13.0, 700.0),
        (14.0, 400.0), (18.0, 700.0),
    ];
    let feature_sets: [&[Feature]; 5] = [
        &[],
        &[
            Feature::new(Tag::new(*b"liga"), 0),
            Feature::new(Tag::new(*b"clig"), 0),
            Feature::new(Tag::new(*b"dlig"), 0),
            Feature::new(Tag::new(*b"hlig"), 0),
        ],
        &[Feature::new(Tag::new(*b"tnum"), 1)],
        &[
            Feature::new(Tag::new(*b"liga"), 0),
            Feature::new(Tag::new(*b"clig"), 0),
            Feature::new(Tag::new(*b"dlig"), 0),
            Feature::new(Tag::new(*b"hlig"), 0),
            Feature::new(Tag::new(*b"tnum"), 1),
        ],
        &[Feature::new(Tag::new(*b"cv05"), 1)],
    ];

    let mut cache = FaceAuditCache::new();
    let mut buf = UnicodeBuffer::new();
    let mut adv_400 = None;
    let mut adv_700 = None;
    assert_eq!(cache.heap_bytes(), 0);
    for &(opsz, wght) in &coords_list {
        let inst = ShaperInstance::from_variations(
            &font,
            [
                FontVariation { tag: Tag::new(*b"opsz"), value: opsz },
                FontVariation { tag: Tag::new(*b"wght"), value: wght },
            ],
        );
        let shaper = data.shaper(&font).instance(Some(&inst)).build();
        for (fi, &feats) in feature_sets.iter().enumerate() {
            let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, feats)
                .expect("plan");
            let (u_built, b1) = AsciiShapeTable::build_deferred(
                INTER_VAR, 0, &shaper, &plan, None, feats, false, None, buf,
            );
            let (c_built, b2) = AsciiShapeTable::build_deferred(
                INTER_VAR, 0, &shaper, &plan, None, feats, false, None, b1,
            );
            buf = b2;
            let (u, u_seed) = u_built.expect("uncached table");
            let (c, c_seed) = c_built.expect("cached table");
            u.ensure_punct(&font, 0, &shaper, &plan, None, feats, &u_seed.expect("u seed"), None, &mut buf);
            c.ensure_punct(&font, 0, &shaper, &plan, None, feats, &c_seed.expect("c seed"), Some((1, &mut cache)), &mut buf);
            assert_eq!(c.punct_table(), u.punct_table(), "punct table mismatch opsz={opsz} wght={wght} fi={fi}");
            assert_eq!(c.heap_bytes(), u.heap_bytes(), "heap_bytes mismatch opsz={opsz} wght={wght} fi={fi}");
            if opsz == 13.0 && fi == 0 {
                assert!(u.punct_table().is_some(), "expected punct table at opsz={opsz} wght={wght}");
                let advs: [i32; PUNCT_CHARS.len()] = std::array::from_fn(|p| c.punct_base_x_advance(p));
                if wght == 400.0 {
                    adv_400 = Some(advs);
                } else if wght == 700.0 {
                    adv_700 = Some(advs);
                }
            }
            if opsz == 13.0 && wght == 400.0 {
                match fi {
                    0 => assert_eq!(cache.punct_probe_hits(), 0, "initial empty features must miss punct probe cache"),
                    1 => assert_eq!(cache.punct_probe_hits(), 1, "liga..hlig=0 must share punct probe entry with []"),
                    2 => assert_eq!(cache.punct_probe_hits(), 1, "tnum=1 must miss punct probe cache"),
                    3 => assert_eq!(cache.punct_probe_hits(), 2, "liga..hlig=0 + tnum=1 must share punct probe entry with tnum=1"),
                    4 => assert_eq!(cache.punct_probe_hits(), 2, "cv05=1 must not collide with [] or tnum=1"),
                    _ => {}
                }
            }
        }
    }
    assert!(adv_400.is_some() && adv_700.is_some());
    assert_ne!(adv_400, adv_700, "cached punct replay must apply HVAR advance deltas across weights");

    // Eager `include_punct = true` build shares the same punct cache entries and matches `build`.
    let inst = ShaperInstance::from_variations(&font, [
        FontVariation { tag: Tag::new(*b"opsz"), value: 13.0 },
        FontVariation { tag: Tag::new(*b"wght"), value: 500.0 },
    ]);
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("plan");
    let (eager_ref, b1) = AsciiShapeTable::build(INTER_VAR, 0, &shaper, &plan, None, &[], buf);
    let probe_before = cache.punct_probe_hits();
    let gsub_before = cache.punct_gsub_hits();
    let gpos_before = cache.punct_gpos_hits();
    let (eager_cached, b2) = AsciiShapeTable::build_deferred(
        INTER_VAR, 0, &shaper, &plan, None, &[], true, Some((1, &mut cache)), b1,
    );
    buf = b2;
    let eager_ref = eager_ref.expect("eager ref");
    let (eager_cached, eager_seed) = eager_cached.expect("eager cached");
    assert!(eager_seed.is_none());
    assert_eq!(eager_cached.punct_table(), eager_ref.punct_table());
    assert_eq!(cache.punct_probe_hits(), probe_before + 1);
    assert_eq!(cache.punct_gsub_hits(), gsub_before + 1);
    assert_eq!(cache.punct_gpos_hits(), gpos_before + 1);

    // Static face under a distinct blob id stays isolated and hits on repeat.
    let reg = FontRef::from_index(INTER_REG, 0).expect("InterRegular");
    let reg_data = ShaperData::new(&reg);
    let reg_shaper = reg_data.shaper(&reg).build();
    let reg_plan = ShapePlan::for_shaper(&reg_shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("reg plan");
    let (reg_ref, b1) = AsciiShapeTable::build(INTER_REG, 0, &reg_shaper, &reg_plan, None, &[], buf);
    let (reg_def1, b2) = AsciiShapeTable::build_deferred(INTER_REG, 0, &reg_shaper, &reg_plan, None, &[], false, None, b1);
    let (reg_def2, b3) = AsciiShapeTable::build_deferred(INTER_REG, 0, &reg_shaper, &reg_plan, None, &[], false, None, b2);
    buf = b3;
    let reg_ref = reg_ref.expect("reg ref");
    let (reg_def1, reg_seed1) = reg_def1.expect("reg deferred 1");
    let (reg_def2, reg_seed2) = reg_def2.expect("reg deferred 2");
    let reg_probe_before = cache.punct_probe_hits();
    reg_def1.ensure_punct(&reg, 0, &reg_shaper, &reg_plan, None, &[], &reg_seed1.expect("reg seed 1"), Some((2, &mut cache)), &mut buf);
    assert_eq!(cache.punct_probe_hits(), reg_probe_before, "distinct blob id must not collide");
    reg_def2.ensure_punct(&reg, 0, &reg_shaper, &reg_plan, None, &[], &reg_seed2.expect("reg seed 2"), Some((2, &mut cache)), &mut buf);
    assert_eq!(cache.punct_probe_hits(), reg_probe_before + 1, "repeat static face must hit punct probe cache");
    assert_eq!(reg_def1.punct_table(), reg_ref.punct_table());
    assert_eq!(reg_def2.punct_table(), reg_ref.punct_table());

    assert!(cache.punct_probe_hits() >= 15, "expected punct probe hits, got {}", cache.punct_probe_hits());
    assert!(cache.punct_gsub_hits() >= 15, "expected punct GSUB hits, got {}", cache.punct_gsub_hits());
    assert!(cache.punct_gpos_hits() >= 15, "expected punct GPOS hits, got {}", cache.punct_gpos_hits());
    assert!(cache.heap_bytes() > 0);
    assert!(cache.take_dirty());
    cache.clear();
    assert_eq!(cache.heap_bytes(), 0);
    assert!(cache.take_dirty());
    assert!(!cache.take_dirty());
}

#[test]
fn punct_gpos_cache_respects_context_rule_cap_for_negative_results() {
    use rune_font::GlyphId;
    use rune_font::audit::{Gpos, LookupFlag};
    use super::{FaceAuditCache, TOTAL_SLOTS, context::MAX_CONTEXT_RULES, punct};

    let ctx_lookup = |flag: u16, gids: &[Option<u16>]| {
        let mut sub: Vec<u8> = [3_u16, gids.len() as u16, 1].into_iter().flat_map(u16::to_be_bytes).collect();
        let (mut cov_off, mut covs) = ((10 + gids.len() * 2) as u16, Vec::new());
        for &g in gids {
            if let Some(gid) = g {
                sub.extend_from_slice(&cov_off.to_be_bytes());
                for v in [1_u16, 1, gid] { covs.extend_from_slice(&v.to_be_bytes()); }
                cov_off += 6;
            } else { sub.extend_from_slice(&0xFFFF_u16.to_be_bytes()); }
        }
        sub.extend_from_slice(&0_u32.to_be_bytes());
        sub.extend_from_slice(&covs);
        let mut lk: Vec<u8> = [7_u16, flag, 1, 8].into_iter().flat_map(u16::to_be_bytes).collect();
        lk.extend_from_slice(&sub);
        lk
    };
    let lookups = [
        ctx_lookup(0, &[Some(1), Some(2), Some(1)]),
        ctx_lookup(LookupFlag::IGNORE_BASE_GLYPHS.bits(), &[Some(2), Some(3)]),
        ctx_lookup(0, &[Some(2), None]),
    ];
    let mut gpos_bytes: Vec<u8> =
        [1_u16, 0, 10, 10, 12, 0, lookups.len() as u16].into_iter().flat_map(u16::to_be_bytes).collect();
    let mut off = (2 + lookups.len() * 2) as u16;
    for lk in &lookups { gpos_bytes.extend_from_slice(&off.to_be_bytes()); off += lk.len() as u16; }
    for lk in &lookups { gpos_bytes.extend_from_slice(lk); }
    let gpos = Gpos::parse(&gpos_bytes).expect("synthetic GPOS");
    let mut all_gids = [GlyphId::NOTDEF; TOTAL_SLOTS + punct::PUNCT_COUNT];
    (all_gids[0], all_gids[TOTAL_SLOTS], all_gids[TOTAL_SLOTS + 1]) = (GlyphId::new(1), GlyphId::new(2), GlyphId::new(3));
    let elig_a = 1_u128 << b' ';

    for &(active, empty_exp) in &[(&[0_u16, 1][..], Some(0_u16)), (&[0_u16, 2][..], None)] {
        let mut cache = FaceAuditCache::new();
        let u0 = punct::audit_gpos_for_test(&gpos, active, &all_gids, elig_a, 0b11, 0, None);
        assert_eq!(u0.map(|r| r.0), empty_exp, "active={active:?} prefill=0");
        let u_full = punct::audit_gpos_for_test(&gpos, active, &all_gids, elig_a, 0b11, MAX_CONTEXT_RULES, None);
        assert_eq!(u_full.expect("full uncached").0, 0b10, "p1 must survive once p0 is dropped at cap");
        for prefill in [MAX_CONTEXT_RULES, MAX_CONTEXT_RULES, 0, MAX_CONTEXT_RULES] {
            let expected = if prefill == 0 { u0 } else { u_full };
            let got = punct::audit_gpos_for_test(&gpos, active, &all_gids, elig_a, 0b11, prefill, Some((9, &mut cache)));
            assert_eq!(got, expected, "active={active:?} prefill={prefill}");
            assert_eq!(cache.punct_gpos_hits(), 0, "rule-bearing negative GPOS must not be cached");
            assert!(cache.heap_bytes() == 0 && !cache.take_dirty());
        }
    }
    let mut cache = FaceAuditCache::new();
    let cold = punct::audit_gpos_for_test(&gpos, &[1], &all_gids, elig_a, 0b11, MAX_CONTEXT_RULES, Some((9, &mut cache)));
    assert_eq!(cold.expect("rule-free negative").0, 0);
    assert!(cache.heap_bytes() > 0 && cache.take_dirty());
    assert!(punct::audit_gpos_for_test(&gpos, &[1], &all_gids, elig_a, 0b11, MAX_CONTEXT_RULES, Some((9, &mut cache))).is_none());
    assert_eq!(cache.punct_gpos_hits(), 1);
}
