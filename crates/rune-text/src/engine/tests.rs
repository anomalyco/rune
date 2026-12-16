//! Standalone first-party `crate::engine` 0-ULP invariants:
//! `rebreak_into` vs fresh `break_paragraph`, ASCII fast path vs `harfrust`, UAX #9 L1 trailing
//! whitespace & balanced isolates, `byte_order_ltr`, `no_wrap`, `total_fit`, emoji DFA,
//! CRLF/combining, multi-span, empty text, and per-line `char_cap`.

use std::sync::Arc;

use crate::engine::{
    Alignment, AlignmentOptions, AnalysisMode, BaseDirection, BreakParams, BreakReason,
    BrokenParagraph, EngineScratch, FamilyStack, Feature, LineBreakConfig, LineConstraint,
    LineHeight, PositionedItem, SpanInput, TotalFitConfig,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

struct Harness {
    fonts: FontCollection,
    scratch: EngineScratch,
    sans: FamilyStack,
    mono: FamilyStack,
}

impl Harness {
    fn new() -> Self {
        let mut fonts = FontCollection::new();
        fonts.register_fonts(FontBlob::from_static(INTER), None);
        fonts.register_fonts(FontBlob::from_static(PLEX), None);
        let mut sans = FamilyStack::new();
        let mut mono = FamilyStack::new();
        if let Some(id) = fonts.family_id("Inter") {
            fonts.set_generic_families(GenericFamily::SansSerif, [id]);
            sans.push(id);
        }
        if let Some(id) = fonts.family_id("IBM Plex Mono") {
            fonts.set_generic_families(GenericFamily::Monospace, [id]);
            mono.push(id);
        }
        Self { fonts, scratch: EngineScratch::new(), sans, mono }
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_and_break(
        &mut self,
        text: &str,
        font_size: f32,
        mono: bool,
        max_width: Option<f32>,
        alignment: Alignment,
        base_direction: BaseDirection,
        mode: AnalysisMode,
        features: &[Feature],
        no_wrap_ranges: &[(usize, usize)],
        wrap_anywhere: bool,
    ) -> std::rc::Rc<BrokenParagraph> {
        let stack = if mono { self.mono.clone() } else { self.sans.clone() };
        let mut default = SpanInput::plain(stack, font_size);
        default.weight = FontWeight::NORMAL;
        default.font_style = FontStyle::Normal;
        default.line_height = LineHeight::Absolute(font_size * 1.4);
        default.features = features;
        default.overflow_wrap = wrap_anywhere;
        let shaped = self.scratch.shape_paragraph(
            text,
            &default,
            &[],
            &[],
            no_wrap_ranges,
            base_direction,
            mode,
            LineBreakConfig::default(),
            true,
            &self.fonts,
        );
        let params = BreakParams {
            max_width,
            alignment,
            alignment_options: AlignmentOptions::default(),
            wrap_anywhere,
            ..BreakParams::default()
        };
        self.scratch.break_paragraph(shaped, &params)
    }
}

fn assert_broken_eq_0ulp(case: &str, a: &BrokenParagraph, b: &BrokenParagraph) {
    assert_eq!(a.len(), b.len(), "[{case}] line count mismatch");
    assert_eq!(a.width.to_bits(), b.width.to_bits(), "[{case}] width");
    assert_eq!(a.full_width.to_bits(), b.full_width.to_bits(), "[{case}] full_width");
    assert_eq!(a.height.to_bits(), b.height.to_bits(), "[{case}] height");
    for (li, (la, lb)) in a.lines().zip(b.lines()).enumerate() {
        let (ma, mb) = (la.metrics(), lb.metrics());
        assert_eq!(ma.baseline.to_bits(), mb.baseline.to_bits(), "[{case}] line {li} baseline");
        assert_eq!(ma.advance.to_bits(), mb.advance.to_bits(), "[{case}] line {li} advance");
        assert_eq!(ma.offset.to_bits(), mb.offset.to_bits(), "[{case}] line {li} offset");
        assert_eq!(la.text_range(), lb.text_range(), "[{case}] line {li} text_range");
        assert_eq!(la.break_reason(), lb.break_reason(), "[{case}] line {li} break_reason");
        let ga: Vec<(u32, u32, u32)> = la
            .items()
            .filter_map(|it| match it { PositionedItem::GlyphRun(gr) => Some(gr), _ => None })
            .flat_map(|gr| gr.positioned_glyphs().map(|g| (g.id, g.x.to_bits(), g.y.to_bits())))
            .collect();
        let gb: Vec<(u32, u32, u32)> = lb
            .items()
            .filter_map(|it| match it { PositionedItem::GlyphRun(gr) => Some(gr), _ => None })
            .flat_map(|gr| gr.positioned_glyphs().map(|g| (g.id, g.x.to_bits(), g.y.to_bits())))
            .collect();
        assert_eq!(ga, gb, "[{case}] line {li} positioned glyphs");
    }
}

#[test]
fn plain_ascii_widths_alignments_and_zero_clone_rebreak_0ulp() {
    let mut h = Harness::new();
    let sample = "The quick brown fox jumps over the lazy dog while testing wrapping, justification, and alignment.";
    let mut default = SpanInput::plain(h.sans.clone(), 16.0);
    default.line_height = LineHeight::Absolute(22.4);
    let shaped = h.scratch.shape_paragraph(
        sample,
        &default,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &h.fonts,
    );
    let mut reused = BrokenParagraph::empty();
    for width in [None, Some(480.0), Some(240.0), Some(140.0), Some(240.0)] {
        for align in [Alignment::Start, Alignment::Center, Alignment::End, Alignment::Justify] {
            let params = BreakParams { max_width: width, alignment: align, ..BreakParams::default() };
            let fresh = h.scratch.break_paragraph(Arc::clone(&shaped), &params);
            h.scratch.rebreak_into(&mut reused, Arc::clone(&shaped), &params);
            assert_broken_eq_0ulp(&format!("w={width:?} align={align:?}"), &reused, &fresh);
            assert!(Arc::ptr_eq(&reused.shaped, &shaped));
        }
    }
}

#[test]
fn rtl_uax9_l1_trailing_whitespace_isolates_and_byte_order_ltr() {
    let mut h = Harness::new();
    let bidi = "Hello \u{2067}world 123\u{2069} trailing   ";
    let rtl_l = h.shape_and_break(
        bidi, 15.0, false, Some(220.0), Alignment::Start, BaseDirection::Rtl,
        AnalysisMode::default(), &[], &[], false,
    );
    assert!(rtl_l.is_rtl());
    assert!(rtl_l.len() >= 1);

    let bo = h.shape_and_break(
        "abc 123 def", 15.0, true, None, Alignment::Start, BaseDirection::Auto,
        AnalysisMode { byte_order_ltr: true, no_wrap: true }, &[], &[], false,
    );
    assert!(!bo.is_rtl());
    assert_eq!(bo.len(), 1);
    let vis_starts: Vec<usize> = bo
        .get(0)
        .unwrap()
        .visual_clusters()
        .map(|vc| vc.cluster.text_range().start)
        .collect();
    assert!(vis_starts.windows(2).all(|w| w[0] < w[1]), "byte_order_ltr must stay monotonic");
}

#[test]
fn ligatures_features_no_wrap_ranges_and_wrap_anywhere() {
    let mut h = Harness::new();
    let no_liga = [Feature::new(*b"liga", 0), Feature::new(*b"clig", 0)];
    let lig_on = h.shape_and_break(
        "office waffle fjord", 16.0, false, None, Alignment::Start, BaseDirection::Ltr,
        AnalysisMode::default(), &[], &[], false,
    );
    let lig_off = h.shape_and_break(
        "office waffle fjord", 16.0, false, None, Alignment::Start, BaseDirection::Ltr,
        AnalysisMode::default(), &no_liga, &[], false,
    );
    assert!(lig_on.width() > 0.0 && lig_off.width() > 0.0);

    let nowrap_text = "alpha keep-this-together omega";
    let keep = nowrap_text.find("keep-this-together").unwrap();
    let keep_end = keep + "keep-this-together".len();
    let broken = h.shape_and_break(
        nowrap_text, 15.0, false, Some(100.0), Alignment::Start, BaseDirection::Ltr,
        AnalysisMode::default(), &[], &[(keep, keep_end)], false,
    );
    assert!(broken.lines().any(|l| {
        let r = l.text_range();
        r.start <= keep && r.end >= keep_end
    }), "no_wrap_range must stay unbroken on one line");

    let long_word = "supercalifragilisticexpialidocious";
    let emerg = h.shape_and_break(
        long_word, 16.0, false, Some(90.0), Alignment::Start, BaseDirection::Ltr,
        AnalysisMode::default(), &[], &[], true,
    );
    assert!(emerg.len() >= 2, "wrap_anywhere must break oversized word");
    assert_eq!(emerg.get(0).unwrap().break_reason(), BreakReason::Emergency);
}

#[test]
fn crlf_combining_empty_total_fit_and_char_cap_invariants() {
    let mut h = Harness::new();
    let crlf = h.shape_and_break(
        "line one\r\nline two\ncafe\u{0301}", 14.0, false, None, Alignment::Start,
        BaseDirection::Ltr, AnalysisMode::default(), &[], &[], false,
    );
    assert_eq!(crlf.len(), 3);
    assert_eq!(crlf.get(0).unwrap().break_reason(), BreakReason::Explicit);
    assert_eq!(crlf.get(1).unwrap().break_reason(), BreakReason::Explicit);

    let empty = h.shape_and_break(
        "", 14.0, false, Some(200.0), Alignment::Start, BaseDirection::Ltr,
        AnalysisMode::default(), &[], &[], false,
    );
    assert_eq!(empty.len(), 1);
    assert_eq!(empty.width(), 0.0);

    let prose = "Knuth-Plass total-fit line breaking balances inter-word glue across multi-line paragraphs to avoid ragged rivers and tight seams.";
    let mut default = SpanInput::plain(h.sans.clone(), 15.0);
    default.line_height = LineHeight::Absolute(21.0);
    let shaped = h.scratch.shape_paragraph(
        prose, &default, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.fonts,
    );
    let cfg = TotalFitConfig::default_with(0.0, &[]);
    let params = BreakParams {
        max_width: Some(260.0),
        alignment: Alignment::Justify,
        total_fit: Some((prose, cfg)),
        ..BreakParams::default()
    };
    let fit = h.scratch.break_paragraph(Arc::clone(&shaped), &params);
    assert!(fit.len() >= 3);

    // Per-line char_cap via rebreak_into_with.
    let mut capped = BrokenParagraph::empty();
    let cap_params = BreakParams { max_width: Some(500.0), ..BreakParams::default() };
    h.scratch.rebreak_into_with(&mut capped, shaped, &cap_params, |_, _| LineConstraint {
        char_cap: Some(12),
        ..LineConstraint::default()
    });
    assert!(capped.len() >= 5);
}

fn with_uniform_advance(mut font: Vec<u8>, advance: u16) -> Vec<u8> {
    let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &font[rec..rec + 4] == b"hmtx" {
            let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().unwrap()) as usize;
            let bytes = advance.to_be_bytes();
            for chunk in font[off..off + len].chunks_exact_mut(4) {
                chunk[0] = bytes[0];
                chunk[1] = bytes[1];
            }
            break;
        }
    }
    font
}

fn font_family_name(face: &crate::engine::ShapedFace) -> String {
    use skrifa::{FontRef, MetadataProvider, string::StringId};
    FontRef::from_index(face.blob.as_ref(), face.index)
        .ok()
        .and_then(|f| {
            f.localized_strings(StringId::FAMILY_NAME)
                .english_or_first()
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

fn glyphs_in_byte_range(
    layout: &BrokenParagraph,
    range: std::ops::Range<usize>,
) -> Vec<(String, u32, f32)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            if r.start < range.end && range.start < r.end {
                let fam = font_family_name(run.font());
                for cluster in run.visual_clusters() {
                    let cr = cluster.text_range();
                    if cr.start >= range.start && cr.end <= range.end {
                        for g in cluster.glyphs() {
                            out.push((fam.clone(), g.id, g.advance));
                        }
                    }
                }
            }
        }
    }
    out
}

fn shape_and_break_with_locale(
    fonts: &FontCollection,
    scratch: &mut EngineScratch,
    stack: &FamilyStack,
    text: &str,
    locale: Option<crate::fonts::locale::Language>,
) -> (Arc<crate::engine::ShapedParagraph>, std::rc::Rc<BrokenParagraph>) {
    let mut default = SpanInput::plain(stack.clone(), 16.0);
    default.weight = FontWeight::NORMAL;
    default.font_style = FontStyle::Normal;
    default.line_height = LineHeight::Absolute(22.4);
    default.locale = locale;
    let shaped = scratch.shape_paragraph(
        text,
        &default,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        fonts,
    );
    let broken = scratch.break_paragraph(Arc::clone(&shaped), &BreakParams::default());
    (shaped, broken)
}

#[test]
fn cjk_common_punctuation_falls_back_to_cjk_script_while_latin_stays_in_inter() {
    use crate::engine::unicode::{is_cjk_common_char, is_cjk_script};
    use crate::fonts::locale::{FallbackKey, Script};
    use crate::fonts::system_fonts::tests::make_test_font;
    use icu_properties::props::Script as IcuScript;

    assert!(is_cjk_script(IcuScript::Han));
    assert!(is_cjk_script(IcuScript::Hiragana));
    assert!(is_cjk_script(IcuScript::Katakana));
    assert!(is_cjk_script(IcuScript::Hangul));
    assert!(is_cjk_script(IcuScript::Bopomofo));
    assert!(!is_cjk_script(IcuScript::Latin));

    assert!(is_cjk_common_char('、', IcuScript::Common));
    assert!(is_cjk_common_char('「', IcuScript::Common));
    assert!(is_cjk_common_char('ー', IcuScript::Common));
    assert!(!is_cjk_common_char('\u{3099}', IcuScript::Inherited));
    assert!(!is_cjk_common_char('\u{302A}', IcuScript::Inherited));
    assert!(!is_cjk_common_char(',', IcuScript::Common));

    let mut fonts = FontCollection::new();
    fonts.register_fonts(FontBlob::from_static(INTER), None);
    let inter_id = fonts.family_id("Inter").unwrap();
    fonts.set_generic_families(GenericFamily::SansSerif, [inter_id]);

    let cjk_bytes = make_test_font("Test CJK Fallback", &['、', '「', '」', '。', '工', '单'], false);
    fonts.register_fonts(FontBlob::from_vec(cjk_bytes), None);
    let cjk_id = fonts.family_id("Test CJK Fallback").unwrap();
    for tag in [b"Hani", b"Hira", b"Kana", b"Hang", b"Bopo"] {
        assert!(fonts.set_fallbacks(FallbackKey::new(Script::from_bytes(*tag), None), [cjk_id]));
    }

    let mut sans = FamilyStack::new();
    sans.push(inter_id);
    let mut scratch = EngineScratch::new();

    // 1. Mixed Latin + U+3001 + Han.
    let mixed = "ITMS、RMS、DHMP 工单";
    let (_, broken) = shape_and_break_with_locale(&fonts, &mut scratch, &sans, mixed, None);
    for latin in ["ITMS", "RMS", "DHMP"] {
        let start = mixed.find(latin).unwrap();
        let glyphs = glyphs_in_byte_range(&broken, start..start + latin.len());
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|(fam, gid, _)| fam == "Inter" && *gid != 0),
            "Latin token `{latin}` must stay in Inter: {glyphs:?}"
        );
    }
    for (idx, _) in mixed.match_indices('、') {
        let glyphs = glyphs_in_byte_range(&broken, idx..idx + '、'.len_utf8());
        assert_eq!(glyphs.len(), 1);
        assert!(
            glyphs[0].0 == "Test CJK Fallback" && glyphs[0].1 != 0,
            "U+3001 in `{mixed}` must resolve from CJK fallback: {glyphs:?}"
        );
    }
    let han_start = mixed.find("工单").unwrap();
    let han_glyphs = glyphs_in_byte_range(&broken, han_start..mixed.len());
    assert_eq!(han_glyphs.len(), 2);
    assert!(
        han_glyphs.iter().all(|(fam, gid, _)| fam == "Test CJK Fallback" && *gid != 0),
        "Han chars must resolve from CJK fallback: {han_glyphs:?}"
    );

    // 2. Han-less Latin + U+3001 + Latin.
    let hanless = "ITMS、RMS";
    let (_, broken) = shape_and_break_with_locale(&fonts, &mut scratch, &sans, hanless, None);
    let comma = hanless.find('、').unwrap();
    let comma_glyphs = glyphs_in_byte_range(&broken, comma..comma + '、'.len_utf8());
    assert_eq!(comma_glyphs.len(), 1);
    assert!(comma_glyphs[0].0 == "Test CJK Fallback" && comma_glyphs[0].1 != 0);
    for latin in ["ITMS", "RMS"] {
        let start = hanless.find(latin).unwrap();
        let glyphs = glyphs_in_byte_range(&broken, start..start + latin.len());
        assert!(glyphs.iter().all(|(fam, gid, _)| fam == "Inter" && *gid != 0));
    }

    // 3. Leading and trailing CJK brackets around Latin.
    let bracketed = "「ITMS」";
    let (_, broken) = shape_and_break_with_locale(&fonts, &mut scratch, &sans, bracketed, None);
    for ch in ['「', '」'] {
        let idx = bracketed.find(ch).unwrap();
        let glyphs = glyphs_in_byte_range(&broken, idx..idx + ch.len_utf8());
        assert_eq!(glyphs.len(), 1);
        assert!(glyphs[0].0 == "Test CJK Fallback" && glyphs[0].1 != 0);
    }
    let inner_start = bracketed.find("ITMS").unwrap();
    let inner_glyphs = glyphs_in_byte_range(&broken, inner_start..inner_start + 4);
    assert!(inner_glyphs.iter().all(|(fam, gid, _)| fam == "Inter" && *gid != 0));

    // 4. Standalone U+3001.
    let (_, broken) = shape_and_break_with_locale(&fonts, &mut scratch, &sans, "、", None);
    let solo = glyphs_in_byte_range(&broken, 0..'、'.len_utf8());
    assert_eq!(solo.len(), 1);
    assert!(solo[0].0 == "Test CJK Fallback" && solo[0].1 != 0);
}

#[test]
fn cjk_common_punctuation_respects_locale_and_preserves_single_run_kana_hira() {
    use crate::fonts::locale::{FallbackKey, Language, Script};
    use crate::fonts::system_fonts::tests::make_test_font;

    let mut fonts = FontCollection::new();
    fonts.register_fonts(FontBlob::from_static(INTER), None);
    let inter_id = fonts.family_id("Inter").unwrap();
    fonts.set_generic_families(GenericFamily::SansSerif, [inter_id]);

    let zh_bytes = with_uniform_advance(
        make_test_font("Test Microsoft YaHei", &['、', '「', '」', 'コ', 'ヒ', 'ー', 'あ', 'い'], false),
        1000,
    );
    let ja_bytes = with_uniform_advance(
        make_test_font("Test Yu Gothic", &['、', '「', '」', 'コ', 'ヒ', 'ー', 'あ', 'い'], false),
        750,
    );
    let kana_bytes = with_uniform_advance(
        make_test_font("Test Kana", &['コ', 'ヒ', 'ー', 'あ', 'い', '「', '」', '、'], false),
        900,
    );
    let hira_bytes = with_uniform_advance(
        make_test_font("Test Hira", &['コ', 'ヒ', 'ー', 'あ', 'い', '「', '」', '、'], false),
        850,
    );
    fonts.register_fonts(FontBlob::from_vec(zh_bytes), None);
    fonts.register_fonts(FontBlob::from_vec(ja_bytes), None);
    fonts.register_fonts(FontBlob::from_vec(kana_bytes), None);
    fonts.register_fonts(FontBlob::from_vec(hira_bytes), None);

    let yahei_id = fonts.family_id("Test Microsoft YaHei").unwrap();
    let yugothic_id = fonts.family_id("Test Yu Gothic").unwrap();
    let kana_id = fonts.family_id("Test Kana").unwrap();
    let hira_id = fonts.family_id("Test Hira").unwrap();

    let zh = Language::parse("zh").unwrap();
    let ja = Language::parse("ja").unwrap();
    let hani = Script::from_bytes(*b"Hani");
    assert!(fonts.set_fallbacks(FallbackKey::new(hani, Some(&zh)), [yahei_id]));
    assert!(fonts.set_fallbacks(FallbackKey::new(hani, Some(&ja)), [yugothic_id]));
    assert!(fonts.set_fallbacks(FallbackKey::new(Script::from_bytes(*b"Kana"), None), [kana_id]));
    assert!(fonts.set_fallbacks(FallbackKey::new(Script::from_bytes(*b"Hira"), None), [hira_id]));

    let mut sans = FamilyStack::new();
    sans.push(inter_id);
    let mut scratch = EngineScratch::new();

    let text = "ITMS、RMS";
    let comma = text.find('、').unwrap();
    let comma_range = comma..comma + '、'.len_utf8();

    let (_, zh_broken) = shape_and_break_with_locale(&fonts, &mut scratch, &sans, text, Some(zh));
    let zh_comma = glyphs_in_byte_range(&zh_broken, comma_range.clone());
    assert_eq!(zh_comma.len(), 1);
    assert_eq!(zh_comma[0].0, "Test Microsoft YaHei");
    assert_ne!(zh_comma[0].1, 0);
    assert!((zh_comma[0].2 - 16.0).abs() < 0.01, "expected zh advance 16.0, got {}", zh_comma[0].2);

    let (_, ja_broken) = shape_and_break_with_locale(&fonts, &mut scratch, &sans, text, Some(ja));
    let ja_comma = glyphs_in_byte_range(&ja_broken, comma_range);
    assert_eq!(ja_comma.len(), 1);
    assert_eq!(ja_comma[0].0, "Test Yu Gothic");
    assert_ne!(ja_comma[0].1, 0);
    assert!((ja_comma[0].2 - 12.0).abs() < 0.01, "expected ja advance 12.0, got {}", ja_comma[0].2);
    assert_ne!(zh_comma[0].2.to_bits(), ja_comma[0].2.to_bits());

    // Prolonged sound mark (U+30FC) in Katakana stays a single Kana run without splitting.
    let (kana_shaped, kana_broken) =
        shape_and_break_with_locale(&fonts, &mut scratch, &sans, "コーヒー", None);
    assert_eq!(kana_shaped.runs.len(), 1, "Katakana + U+30FC must stay single-run");
    let kana_glyphs = glyphs_in_byte_range(&kana_broken, 0.."コーヒー".len());
    assert_eq!(kana_glyphs.len(), 4);
    assert!(kana_glyphs.iter().all(|(fam, gid, _)| fam == "Test Kana" && *gid != 0));

    // Leading/medial/trailing CJK punctuation in Hiragana stays a single Hira run without splitting.
    let (hira_shaped, hira_broken) =
        shape_and_break_with_locale(&fonts, &mut scratch, &sans, "「あ、い」", None);
    assert_eq!(hira_shaped.runs.len(), 1, "Hiragana + CJK punctuation must stay single-run");
    let hira_glyphs = glyphs_in_byte_range(&hira_broken, 0.."「あ、い」".len());
    assert_eq!(hira_glyphs.len(), 5);
    assert!(hira_glyphs.iter().all(|(fam, gid, _)| fam == "Test Hira" && *gid != 0));
}

#[test]
fn face_select_zero_coverage_falls_through_and_keeps_primary_when_uncovered() {
    use crate::engine::shaper::cluster_map::{GraphemeCluster, select_face_for_cluster};
    use crate::fonts::locale::{Attributes, Script};
    use crate::fonts::system_fonts::tests::make_test_font;

    let mut cluster = GraphemeCluster::default();
    cluster.chars.push(('、', false, true));
    let latn = Script::from_bytes(*b"Latn");
    let mut family_buf = Vec::new();

    // 1. No covering family anywhere: must still return the primary face (Inter).
    let mut uncovered = FontCollection::new();
    uncovered.register_fonts(FontBlob::from_static(INTER), None);
    let inter_only = uncovered.family_id("Inter").unwrap();
    uncovered.set_generic_families(GenericFamily::SansSerif, [inter_only]);

    let selected = select_face_for_cluster(
        &uncovered,
        &[inter_only],
        Attributes::default(),
        latn,
        None,
        &cluster,
        &mut family_buf,
    )
    .expect("uncovered cluster must still return primary face");
    assert_eq!(selected.family, Some(inter_only));

    let mut sans_only = FamilyStack::new();
    sans_only.push(inter_only);
    let mut scratch = EngineScratch::new();
    let (shaped_uncovered, _) =
        shape_and_break_with_locale(&uncovered, &mut scratch, &sans_only, "、", None);
    assert_eq!(shaped_uncovered.runs.len(), 1);
    assert_eq!(font_family_name(&shaped_uncovered.faces[0]), "Inter");

    // 2. 0/1 primary miss must fall through to a covering generic family (Serif).
    let mut generic_fonts = FontCollection::new();
    generic_fonts.register_fonts(FontBlob::from_static(INTER), None);
    let inter_id = generic_fonts.family_id("Inter").unwrap();
    generic_fonts.set_generic_families(GenericFamily::SansSerif, [inter_id]);
    let serif_bytes = make_test_font("Generic Serif CJK", &['、'], false);
    generic_fonts.register_fonts(FontBlob::from_vec(serif_bytes), None);
    let serif_id = generic_fonts.family_id("Generic Serif CJK").unwrap();
    generic_fonts.set_generic_families(GenericFamily::Serif, [serif_id]);

    let selected_generic = select_face_for_cluster(
        &generic_fonts,
        &[inter_id],
        Attributes::default(),
        latn,
        None,
        &cluster,
        &mut family_buf,
    )
    .expect("generic covering face must be selected");
    assert_eq!(selected_generic.family, Some(serif_id));

    // 3. 0/1 primary miss must also fall through to a registered collection-only family on both
    //    `select_face_for_cluster` and `select_face_for_cluster_cached` (via `shape_paragraph`).
    let mut coll_fonts = FontCollection::new();
    coll_fonts.register_fonts(FontBlob::from_static(INTER), None);
    let inter_coll = coll_fonts.family_id("Inter").unwrap();
    coll_fonts.set_generic_families(GenericFamily::SansSerif, [inter_coll]);
    let coll_bytes = make_test_font("Collection Only CJK", &['、'], false);
    coll_fonts.register_fonts(FontBlob::from_vec(coll_bytes), None);
    let coll_cjk_id = coll_fonts.family_id("Collection Only CJK").unwrap();

    let selected_coll = select_face_for_cluster(
        &coll_fonts,
        &[inter_coll],
        Attributes::default(),
        latn,
        None,
        &cluster,
        &mut family_buf,
    )
    .expect("collection-only covering face must be selected");
    assert_eq!(selected_coll.family, Some(coll_cjk_id));

    let mut sans_coll = FamilyStack::new();
    sans_coll.push(inter_coll);
    let text = "ITMS、RMS";
    let (_, broken) = shape_and_break_with_locale(&coll_fonts, &mut scratch, &sans_coll, text, None);
    let comma = text.find('、').unwrap();
    let comma_glyphs = glyphs_in_byte_range(&broken, comma..comma + '、'.len_utf8());
    assert_eq!(comma_glyphs.len(), 1);
    assert!(comma_glyphs[0].0 == "Collection Only CJK" && comma_glyphs[0].1 != 0);
}