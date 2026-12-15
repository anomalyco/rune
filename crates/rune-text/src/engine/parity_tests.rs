//! Comprehensive 0-ULP differential parity test suite comparing Rune's first-party `engine`
//! bit-for-bit against `parley::Layout<Ink>`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use parley::{
    Alignment as PAlign, AlignmentOptions as PAlignOpts, BaseDirection as PDir,
    BreakReason as PBreakReason, FontContext, FontFamily, FontWeight as PWeight,
    Layout as PLayout, LayoutContext, LineHeight as PLineHeight, OverflowWrap as POverflow,
    PositionedLayoutItem, StyleProperty,
};

use crate::Ink;
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{FontWeight, GenericFamily};

use super::analyze::{Analysis, Analyzer, LineBreakConfig};
use super::bidi::BidiResolver;
use super::break_table::chromium_break_override;
use super::breaker::{BreakParams, BrokenParagraph, TotalFitConfig};
use super::spans::SpanInput;
use super::unicode::{EmojiDFA, EmojiPresentationStyle, UnicodeData};
use super::{
    Alignment, AlignmentOptions, AnalysisMode, BaseDirection, BreakReason, EngineScratch,
    FamilyStack, Feature, LineHeight,
};

const INTER_REG: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../assets/Inter-SemiBold.ttf");
const IBM_MONO: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");

struct ParityHarness {
    collection: FontCollection,
    parley_fcx: FontContext,
    parley_lcx: LayoutContext<Ink>,
    scratch: EngineScratch,
    inter_id: FamilyId,
    mono_id: FamilyId,
}

impl ParityHarness {
    fn new() -> Self {
        let mut collection = FontCollection::new();
        let mut parley_fcx = FontContext {
            collection: parley::fontique::Collection::new(parley::fontique::CollectionOptions {
                shared: false,
                system_fonts: false,
            }),
            source_cache: parley::fontique::SourceCache::default(),
        };
        for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
            let blob = FontBlob::from_static(bytes);
            collection.register_fonts(blob.clone(), None);
            parley_fcx.collection.register_fonts(blob.to_fontique(), None);
        }
        let inter_id = collection.family_id("Inter").expect("Inter registered");
        let mono_id = collection.family_id("IBM Plex Mono").expect("IBM Plex Mono registered");
        collection.set_generic_families(GenericFamily::SansSerif, [inter_id]);
        collection.set_generic_families(GenericFamily::Monospace, [mono_id]);
        if let Some(pid) = parley_fcx.collection.family_id("Inter") {
            parley_fcx.collection.set_generic_families(parley::fontique::GenericFamily::SansSerif, [pid].into_iter());
        }
        if let Some(pid) = parley_fcx.collection.family_id("IBM Plex Mono") {
            parley_fcx.collection.set_generic_families(parley::fontique::GenericFamily::Monospace, [pid].into_iter());
        }
        Self {
            collection,
            parley_fcx,
            parley_lcx: LayoutContext::new(),
            scratch: EngineScratch::new(),
            inter_id,
            mono_id,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_parley(
        &mut self,
        text: &str,
        family_name: &str,
        font_size: f32,
        weight: f32,
        line_height: PLineHeight,
        letter_spacing: f32,
        word_spacing: f32,
        base_dir: PDir,
        byte_order_ltr: bool,
        wrap_anywhere: bool,
        features: &[Feature],
        max_width: Option<f32>,
        align: PAlign,
        align_opts: PAlignOpts,
        y_frac: f64,
        quantize: bool,
    ) -> PLayout<Ink> {
        let mut layout = parley_engine::with_byte_order_ltr(byte_order_ltr, || {
            let mut builder = self.parley_lcx.ranged_builder(&mut self.parley_fcx, text, 1.0, quantize);
            builder.push_default(StyleProperty::FontFamily(FontFamily::named(family_name)));
            builder.push_default(StyleProperty::FontSize(font_size));
            builder.push_default(StyleProperty::FontWeight(PWeight::new(weight)));
            builder.push_default(StyleProperty::LineHeight(line_height));
            builder.push_default(StyleProperty::LetterSpacing(letter_spacing));
            builder.push_default(StyleProperty::WordSpacing(word_spacing));
            if wrap_anywhere {
                builder.push_default(StyleProperty::OverflowWrap(POverflow::Anywhere));
            }
            if !features.is_empty() {
                let pfeats: Vec<parley::FontFeature> = features
                    .iter()
                    .map(|f| parley::FontFeature::new(parley::setting::Tag::new(&f.tag), f.value))
                    .collect();
                builder.push_default(StyleProperty::FontFeatures(parley::FontFeatures::List(pfeats.into())));
            }
            builder.set_base_direction(base_dir);
            builder.set_line_break_override(Some(parley_engine::break_overrides::CHROMIUM_LINE_BREAK_OVERRIDE));
            builder.build(text)
        });
        if y_frac == 0.0 {
            layout.break_all_lines(max_width);
        } else {
            let mut breaker = layout.break_lines();
            breaker.state_mut().set_line_y(y_frac);
            breaker.break_remaining(max_width.unwrap_or(f32::MAX));
        }
        layout.align(align, align_opts);
        layout
    }

    #[allow(clippy::too_many_arguments)]
    fn build_engine(
        &mut self,
        text: &str,
        family: FamilyId,
        font_size: f32,
        weight: f32,
        line_height: LineHeight,
        letter_spacing: f32,
        word_spacing: f32,
        base_dir: BaseDirection,
        mode: AnalysisMode,
        no_wrap_ranges: &[(usize, usize)],
        wrap_anywhere: bool,
        features: &[Feature],
        max_width: Option<f32>,
        alignment: Alignment,
        alignment_options: AlignmentOptions,
        y_frac: f64,
        quantize: bool,
    ) -> std::rc::Rc<BrokenParagraph> {
        let mut span = SpanInput::plain(FamilyStack::from_slice(&[family]), font_size);
        span.weight = FontWeight::new(weight);
        span.line_height = line_height;
        span.letter_spacing = letter_spacing;
        span.word_spacing = word_spacing;
        span.overflow_wrap = wrap_anywhere;
        span.features = features;
        let shaped = self.scratch.shape_paragraph(
            text,
            &span,
            &[],
            &[],
            no_wrap_ranges,
            base_dir,
            mode,
            LineBreakConfig::default(),
            quantize,
            &self.collection,
        );
        let params = BreakParams {
            max_width,
            alignment,
            alignment_options,
            y_frac,
            wrap_anywhere,
            ..BreakParams::default()
        };
        self.scratch.break_paragraph(shaped, &params)
    }
}

fn assert_f32_0ulp(label: &str, actual: f32, expected: f32) {
    assert_eq!(
        actual.to_bits(),
        expected.to_bits(),
        "{label}: expected {expected} ({:#010x}), got {actual} ({:#010x})",
        expected.to_bits(),
        actual.to_bits(),
    );
}

fn map_break_reason(r: PBreakReason) -> BreakReason {
    match r {
        PBreakReason::None => BreakReason::None,
        PBreakReason::Regular => BreakReason::Regular,
        PBreakReason::Explicit => BreakReason::Explicit,
        PBreakReason::Emergency => BreakReason::Emergency,
    }
}

fn assert_layout_parity_0ulp(case: &str, broken: &BrokenParagraph, parley: &PLayout<Ink>) {
    assert_eq!(
        broken.line_count(),
        parley.len(),
        "[{case}] line count mismatch: engine={} vs parley={}",
        broken.line_count(),
        parley.len(),
    );
    assert_f32_0ulp(&format!("[{case}] layout width"), broken.width, parley.width());
    assert_f32_0ulp(&format!("[{case}] layout full_width"), broken.full_width, parley.full_width());
    assert_f32_0ulp(&format!("[{case}] layout height"), broken.height, parley.height());

    for (li, (el, pl)) in broken.lines().zip(parley.lines()).enumerate() {
        let pm = pl.metrics();
        assert_eq!(el.break_reason(), map_break_reason(pl.break_reason()), "[{case}] line {li} break_reason");
        assert_f32_0ulp(&format!("[{case}] line {li} top"), el.top(), pm.block_min_coord);
        assert_f32_0ulp(&format!("[{case}] line {li} baseline"), el.baseline(), pm.baseline);
        assert_f32_0ulp(&format!("[{case}] line {li} bottom"), el.bottom(), pm.block_max_coord);
        assert_f32_0ulp(&format!("[{case}] line {li} advance"), el.advance(), pm.advance);
        assert_f32_0ulp(&format!("[{case}] line {li} offset"), el.offset(), pm.offset);
        assert_f32_0ulp(&format!("[{case}] line {li} hanging"), el.hanging_advance(), pm.hanging_advance);
        assert_eq!(el.text_range(), pl.text_range(), "[{case}] line {li} text_range");

        let e_glyphs: Vec<(u32, u32, u32, u32)> = el
            .glyph_runs()
            .flat_map(|r| r.positioned_glyphs())
            .map(|g| (g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()))
            .collect();
        let p_glyphs: Vec<(u32, u32, u32, u32)> = pl
            .items()
            .filter_map(|it| match it {
                PositionedLayoutItem::GlyphRun(gr) => Some(gr),
                PositionedLayoutItem::InlineBox(_) => None,
            })
            .flat_map(|gr| {
                gr.positioned_glyphs()
                    .map(|g| (g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(e_glyphs.len(), p_glyphs.len(), "[{case}] line {li} glyph count");
        for (gi, (eg, pg)) in e_glyphs.iter().zip(p_glyphs.iter()).enumerate() {
            assert_eq!(eg.0, pg.0, "[{case}] line {li} glyph {gi} id");
            assert_f32_0ulp(&format!("[{case}] line {li} glyph {gi} x"), f32::from_bits(eg.1), f32::from_bits(pg.1));
            assert_f32_0ulp(&format!("[{case}] line {li} glyph {gi} y"), f32::from_bits(eg.2), f32::from_bits(pg.2));
            assert_f32_0ulp(&format!("[{case}] line {li} glyph {gi} adv"), f32::from_bits(eg.3), f32::from_bits(pg.3));
        }
    }
}

#[test]
fn parity_plain_ascii_widths_and_alignments() {
    let mut h = ParityHarness::new();
    let text = "The quick brown fox jumps over the lazy dog. AVATAR To Wa 1234567890!";
    for width in [None, Some(260.0), Some(140.0), Some(80.0)] {
        for (ea, pa) in [
            (Alignment::Start, PAlign::Start),
            (Alignment::Center, PAlign::Center),
            (Alignment::End, PAlign::End),
            (Alignment::Justify, PAlign::Justify),
        ] {
            let p = h.build_parley(
                text, "Inter", 14.0, 400.0, PLineHeight::FontSizeRelative(1.4),
                0.0, 0.0, PDir::Auto, false, false, &[], width, pa, PAlignOpts::default(), 0.0, true,
            );
            let e = h.build_engine(
                text, h.inter_id, 14.0, 400.0, LineHeight::FontSizeRelative(1.4),
                0.0, 0.0, BaseDirection::Auto, AnalysisMode::default(), &[], false, &[],
                width, ea, AlignmentOptions::default(), 0.0, true,
            );
            assert_layout_parity_0ulp(&format!("ascii w={width:?} align={ea:?}"), &e, &p);
        }
    }
    let mono_text = "fn main() { println!(\"hello 0123456789\"); }";
    let p_mono = h.build_parley(
        mono_text, "IBM Plex Mono", 13.0, 400.0, PLineHeight::MetricsRelative(1.2),
        0.0, 0.0, PDir::Ltr, false, false, &[], Some(180.0), PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    let e_mono = h.build_engine(
        mono_text, h.mono_id, 13.0, 400.0, LineHeight::MetricsRelative(1.2),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        Some(180.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_layout_parity_0ulp("ibm-plex-mono", &e_mono, &p_mono);
}

#[test]
fn parity_mixed_scripts_and_rtl_uax9_l1_and_byte_order() {
    let mut h = ParityHarness::new();
    // Mixed Latin + Greek + Cyrillic (covered by Inter-Regular!)
    let mixed = "Hello Αλφα Привет world 123!";
    let p_mix = h.build_parley(
        mixed, "Inter", 15.0, 400.0, PLineHeight::Absolute(22.0),
        0.0, 0.0, PDir::Auto, false, false, &[], Some(130.0), PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    let e_mix = h.build_engine(
        mixed, h.inter_id, 15.0, 400.0, LineHeight::Absolute(22.0),
        0.0, 0.0, BaseDirection::Auto, AnalysisMode::default(), &[], false, &[],
        Some(130.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_layout_parity_0ulp("mixed-scripts", &e_mix, &p_mix);

    // UAX #9 L1 paragraph-end trailing whitespace + isolates + PDI parity
    let rtl_cases = [
        ("rtl-arabic-trailing-ws", "مرحبا بالعالم   ", BaseDirection::Auto, PDir::Auto),
        ("rtl-hebrew-mixed", "שלום world 123 ", BaseDirection::Auto, PDir::Auto),
        ("rtl-isolate-end", "hello \u{2067}مرحبا\u{2069}  ", BaseDirection::Auto, PDir::Auto),
        ("rtl-forced-dir", "123 / 456  ", BaseDirection::Rtl, PDir::Rtl),
    ];
    let data = UnicodeData::new();
    let mut bidi = BidiResolver::default();
    for (name, sample, edir, pdir) in rtl_cases {
        // Verify UAX #9 L1 resets trailing whitespace & PDI to paragraph base_level.
        bidi.resolve(sample.chars().map(|c| (c, data.bidi_class(c), data.bracket(c))), edir, false);
        let base = bidi.base_level();
        assert_eq!(bidi.levels.last().copied(), Some(base), "[{name}] L1 trailing level must equal base");

        let p = h.build_parley(
            sample, "Inter", 14.0, 400.0, PLineHeight::Absolute(20.0),
            0.0, 0.0, pdir, false, false, &[], Some(200.0), PAlign::Start, PAlignOpts::default(), 0.0, true,
        );
        let e = h.build_engine(
            sample, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
            0.0, 0.0, edir, AnalysisMode::default(), &[], false, &[],
            Some(200.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
        );
        assert_layout_parity_0ulp(name, &e, &p);
    }

    // TextDir::ByteOrder (explicit byte_order_ltr = true bypasses UAX #9)
    let bo_sample = "abc \u{202E}שלום\u{202C} xyz";
    let p_bo = h.build_parley(
        bo_sample, "Inter", 14.0, 400.0, PLineHeight::Absolute(20.0),
        0.0, 0.0, PDir::Auto, true, false, &[], None, PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    let e_bo = h.build_engine(
        bo_sample, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Auto, AnalysisMode { byte_order_ltr: true, no_wrap: false }, &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert!(!e_bo.is_rtl());
    assert!(e_bo.shaped.runs.iter().all(|r| r.bidi_level.to_u8() == 0));
    assert_layout_parity_0ulp("byte-order-ltr", &e_bo, &p_bo);
}

#[test]
fn parity_ligatures_soft_hyphens_and_emoji_dfa() {
    let mut h = ParityHarness::new();
    // Multi-grapheme ligatures ("ffi", "fi", "fl") + Arabic "لا"
    let lig_text = "office waffle affine fi fl ffi";
    let p_lig = h.build_parley(
        lig_text, "Inter", 16.0, 400.0, PLineHeight::Absolute(24.0),
        0.0, 0.0, PDir::Ltr, false, false, &[], None, PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    let e_lig = h.build_engine(
        lig_text, h.inter_id, 16.0, 400.0, LineHeight::Absolute(24.0),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_layout_parity_0ulp("ligatures-ltr", &e_lig, &p_lig);

    // If any ligature formed (cluster with LIGATURE_CONT), verify cluster 0 owns glyphs and 0..g share 1/g advance.
    let clusters = &e_lig.shaped.clusters;
    for i in 0..clusters.len() {
        if clusters[i].is_ligature_cont() {
            assert_eq!(clusters[i].glyph_len(), 0, "LIGATURE_CONT must own 0 glyphs");
            assert_eq!(clusters[i].advance.to_bits(), clusters[i - 1].advance.to_bits());
        }
    }

    // Soft hyphen ("a\u{00AD}b") & letter-spacing skipping zero-width format controls
    let shy = "a\u{00AD}b";
    let p_shy = h.build_parley(
        shy, "Inter", 14.0, 400.0, PLineHeight::Absolute(20.0),
        0.0, 0.0, PDir::Ltr, false, false, &[], None, PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    let e_shy = h.build_engine(
        shy, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_layout_parity_0ulp("soft-hyphen", &e_shy, &p_shy);
    // Verify letter_spacing skips U+00AD and U+200B zero-width format controls
    let e_shy_ls = h.build_engine(
        "a\u{00AD}\u{200B}b", h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        2.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    let e_ab_ls = h.build_engine(
        "ab", h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        2.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_f32_0ulp("letter_spacing skips zero-width format controls", e_shy_ls.width, e_ab_ls.width);

    // UTS #51 Emoji sequence DFA: ZWJ family, flag, keycap, VS15 text vs VS16 emoji
    let data = UnicodeData::new();
    let eval_emoji = |seq: &str| -> EmojiPresentationStyle {
        let mut dfa = EmojiDFA::new();
        let mut lead_pres = false;
        for (i, ch) in seq.chars().enumerate() {
            if i == 0 { lead_pres = data.is_emoji_presentation(ch); }
            dfa.step(data.emoji_category(ch));
        }
        dfa.presentation_style(lead_pres)
    };
    assert_eq!(eval_emoji("👨\u{200D}👩\u{200D}👧\u{200D}👦"), EmojiPresentationStyle::Emoji);
    assert_eq!(eval_emoji("🇺🇸"), EmojiPresentationStyle::Emoji);
    assert_eq!(eval_emoji("1\u{FE0F}\u{20E3}"), EmojiPresentationStyle::Emoji);
    assert_eq!(eval_emoji("✌\u{FE0E}"), EmojiPresentationStyle::Text);
    assert_eq!(eval_emoji("✌\u{FE0F}"), EmojiPresentationStyle::Emoji);
}

#[test]
fn parity_chromium_breaks_no_wrap_and_wrap_anywhere() {
    // Chromium ASCII override unit checks
    assert_eq!(chromium_break_override(None, ' ', ')'), Some(true));
    assert_eq!(chromium_break_override(None, ' ', '}'), Some(true));
    assert_eq!(chromium_break_override(None, ' ', ','), Some(true));
    assert_eq!(chromium_break_override(Some('a'), '-', '1'), Some(true));
    assert_eq!(chromium_break_override(Some(' '), '-', '1'), Some(false));
    assert_eq!(chromium_break_override(None, '-', '1'), Some(false));

    let mut h = ParityHarness::new();
    for (name, sample, width, wrap_any) in [
        ("chromium-paren", "foo (bar) baz )qux", 55.0, false),
        ("chromium-hyphen-alnum", "AAAA-1111 BBBB-2222", 60.0, false),
        ("chromium-minus-num", "Subtract -12345 from X", 70.0, false),
        ("wrap-anywhere", "supercalifragilisticexpialidocious", 75.0, true),
    ] {
        let p = h.build_parley(
            sample, "Inter", 14.0, 400.0, PLineHeight::Absolute(20.0),
            0.0, 0.0, PDir::Ltr, false, wrap_any, &[], Some(width), PAlign::Start, PAlignOpts::default(), 0.0, true,
        );
        let e = h.build_engine(
            sample, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
            0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], wrap_any, &[],
            Some(width), Alignment::Start, AlignmentOptions::default(), 0.0, true,
        );
        assert_layout_parity_0ulp(name, &e, &p);
    }

    // no_wrap_ranges suppresses soft-wrap opportunities strictly inside the protected span
    let text = "alpha beta gamma delta";
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::default();
    analyzer.analyze(text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[(6, 16)], &mut analysis);
    // Byte 11 ('g' in "gamma") is strictly inside 6..16 ("beta gamma"), so soft wrap is suppressed.
    assert!(!analysis.char_info()[11].is_soft_wrap_before());
    assert!(analysis.char_info()[6].is_soft_wrap_before());
    assert!(analysis.char_info()[17].is_soft_wrap_before());
}

#[test]
fn parity_zero_clone_rebreak_y_frac_ascii_fast_path_and_total_fit() {
    let mut h = ParityHarness::new();
    let para = "The quick brown fox jumps over the lazy dog repeatedly across many words to exercise zero-clone rebreaking, fractional vertical quantization, and total-fit justification cleanly.";

    // 1. Zero-clone width re-breaking: Arc::clone(&shaped) shares exact run/cluster/glyph pointers!
    let span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    let shaped = h.scratch.shape_paragraph(
        para, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let runs_ptr = shaped.runs.as_ptr();
    let clusters_ptr = shaped.clusters.as_ptr();
    let glyphs_ptr = shaped.glyphs.as_ptr();

    let mut broken_layouts = Vec::new();
    for w in [420.0, 300.0, 200.0, 140.0] {
        let b = h.scratch.break_paragraph(
            Arc::clone(&shaped),
            &BreakParams { max_width: Some(w), ..BreakParams::default() },
        );
        assert!(Arc::ptr_eq(&b.shaped, &shaped));
        assert_eq!(b.shaped.runs.as_ptr(), runs_ptr);
        assert_eq!(b.shaped.clusters.as_ptr(), clusters_ptr);
        assert_eq!(b.shaped.glyphs.as_ptr(), glyphs_ptr);
        broken_layouts.push(b);
    }
    assert!(broken_layouts[3].line_count() > broken_layouts[0].line_count());

    // 2. O(log G) cluster_at_byte & O(log L) line_at_y / line_at_byte
    let b200 = &broken_layouts[2];
    for (byte_pos, _) in para.char_indices() {
        let c = b200.cluster_at_byte(byte_pos).expect("cluster");
        assert!(c.byte_range().contains(&byte_pos));
    }
    for l in b200.lines() {
        let found = b200.line_at_y((l.top() + l.bottom()) * 0.5).expect("line");
        assert_eq!(found.index(), l.index());
    }

    // 3. Fractional vertical quantization (y_frac = 0.37) 0-ULP parity with Parley
    let p_yfrac = h.build_parley(
        para, "Inter", 14.0, 400.0, PLineHeight::FontSizeRelative(1.37),
        0.0, 0.0, PDir::Ltr, false, false, &[], Some(220.0), PAlign::Start, PAlignOpts::default(), 0.37, true,
    );
    let e_yfrac = h.build_engine(
        para, h.inter_id, 14.0, 400.0, LineHeight::FontSizeRelative(1.37),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        Some(220.0), Alignment::Start, AlignmentOptions::default(), 0.37, true,
    );
    assert_layout_parity_0ulp("y_frac=0.37", &e_yfrac, &p_yfrac);

    // 4. AsciiShapeTable fast path 0-ULP equivalence with harfrust slow path
    h.scratch.shaper.ascii_fast_path = true;
    let fast_shaped = h.scratch.shape_paragraph(
        para, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let fast_hits = h.scratch.shaper.ascii_hits;
    h.scratch.shaper.ascii_fast_path = false;
    let slow_shaped = h.scratch.shape_paragraph(
        para, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    assert!(fast_hits > 0, "AsciiShapeTable fast path should trigger on long plain-ASCII run");
    assert_eq!(fast_shaped.clusters.len(), slow_shaped.clusters.len());
    for (i, (fc, sc)) in fast_shaped.clusters.iter().zip(slow_shaped.clusters.iter()).enumerate() {
        assert_eq!(fc.glyph_data, sc.glyph_data, "ascii fast path cluster {i} glyph_data mismatch");
        assert_f32_0ulp(&format!("ascii fast path cluster {i} advance"), fc.advance, sc.advance);
    }

    // 5. Total-fit justification (rune-justify) over Stage-1 ShapedParagraph
    let base_narrowing = -0.125 * 14.0;
    let mut tf_span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    tf_span.word_spacing = base_narrowing;
    let tf_shaped = h.scratch.shape_paragraph(
        para, &tf_span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let tf_broken = h.scratch.break_paragraph(
        tf_shaped,
        &BreakParams {
            max_width: Some(260.0),
            alignment: Alignment::Justify,
            total_fit: Some((para, TotalFitConfig::default_with(base_narrowing, &[]))),
            ..BreakParams::default()
        },
    );
    assert!(tf_broken.line_count() >= 3);
    // Every non-last line should have positive justification spacing distributing words cleanly.
    for li in 0..(tf_broken.line_count() - 1) {
        let l = tf_broken.line(li).unwrap();
        let ex = l.extra().expect("justified line has LineExtra");
        assert!(ex.justify_per_gap.is_finite() && ex.justify_per_gap >= 0.0);
    }

    // 6. Microbench sanity (cold shape vs zero-clone re-break)
    h.scratch.shaper.ascii_fast_path = true;
    let t0 = rune_core::time::now();
    for _ in 0..200 {
        let _ = h.scratch.break_paragraph(
            Arc::clone(&shaped),
            &BreakParams { max_width: Some(240.0), ..BreakParams::default() },
        );
    }
    let rebreak_us = t0.elapsed().as_micros();
    eprintln!(
        "m3a-2 microbench: 200 zero-clone rebreaks = {rebreak_us}us ({:.1}us/break), shaped={}B, broken={}B",
        rebreak_us as f64 / 200.0,
        shaped.heap_bytes(),
        broken_layouts[2].heap_bytes(),
    );
    assert!(rebreak_us < 2_000_000, "200 zero-clone rebreaks took {rebreak_us}us");
}

#[test]
fn parity_crlf_combining_full_override_multispan_and_spacing() {
    let mut h = ParityHarness::new();

    // 1. CRLF ("a\r\nb") must ALWAYS produce 1 explicit break (2 lines) on BOTH HarfRust and ASCII fast path.
    for fast in [false, true] {
        h.scratch.shaper.ascii_fast_path = fast;
        let e_crlf = h.build_engine(
            "a\r\nb", h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
            0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
            None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
        );
        assert_eq!(e_crlf.line_count(), 2, "CRLF must emit 2 lines (fast={fast})");
        assert_eq!(e_crlf.line(0).unwrap().break_reason(), BreakReason::Explicit);
        assert_eq!(e_crlf.line(0).unwrap().text_range(), 0..3);
        assert_eq!(e_crlf.line(1).unwrap().text_range(), 3..4);
    }
    h.scratch.shaper.ascii_fast_path = true;

    // 2. Base + combining mark ("e\u{0301}e\u{0301}") must stay merged per UAX #29 grapheme and never split under wrap_anywhere.
    let comb = "e\u{0301}e\u{0301}";
    let e_comb = h.build_engine(
        comb, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], true, &[],
        Some(1.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_eq!(e_comb.shaped.clusters.len(), 2, "each base+combining mark must be 1 cluster");
    assert_eq!(e_comb.line_count(), 2, "emergency wrap breaks between graphemes, never inside one");
    assert_eq!(e_comb.line(0).unwrap().text_range(), 0..3);
    assert_eq!(e_comb.line(1).unwrap().text_range(), 3..6);

    // 3. Full-range ASCII font-size override renders at overridden 24px (not default 14px).
    let sample = "Override size 24";
    let base_span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    let mut ov_span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 24.0);
    ov_span.range = 0..sample.len();
    ov_span.span_id = 77;
    let shaped_ov = h.scratch.shape_paragraph(
        sample, &base_span, &[ov_span], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let broken_ov = h.scratch.break_paragraph(shaped_ov, &BreakParams::default());
    let p_24 = h.build_parley(
        sample, "Inter", 24.0, 400.0, PLineHeight::MetricsRelative(1.0),
        0.0, 0.0, PDir::Ltr, false, false, &[], None, PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    assert_f32_0ulp("full-range override width matches 24px", broken_ov.width, p_24.width());
    assert_eq!(broken_ov.line(0).unwrap().glyph_runs().next().unwrap().span_id(), 77);

    // 4. Multi-style single shaped run preserves distinct caller span_ids (10, 20) & baseline_shift!
    let ms_text = "HelloWorld";
    let mut s0 = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 16.0);
    s0.span_id = 10;
    let mut s1 = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 16.0);
    s1.range = 5..10;
    s1.span_id = 20;
    s1.vertical_align.shift = super::BaselineShift::Super;
    let shaped_ms = h.scratch.shape_paragraph(
        ms_text, &s0, &[s1], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let broken_ms = h.scratch.break_paragraph(shaped_ms, &BreakParams::default());
    let runs: Vec<_> = broken_ms.line(0).unwrap().glyph_runs().collect();
    assert_eq!(runs.len(), 2, "multi-style shaped run splits into 2 GlyphRunViews");
    assert_eq!(runs[0].span_id(), 10);
    assert_eq!(runs[1].span_id(), 20);
    assert!(runs[1].baseline() < runs[0].baseline(), "Super span must shift baseline upward");

    // 5. Non-inline multi-glyph cluster with letter_spacing: glyph advances sum to measured width bit-for-bit!
    let e_spaced = h.build_engine(
        "a\u{0301}b", h.inter_id, 16.0, 400.0, LineHeight::Absolute(22.0),
        3.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    let glyph_adv_sum: f32 = e_spaced.line(0).unwrap().glyph_runs()
        .flat_map(|r| r.positioned_glyphs())
        .map(|g| g.advance)
        .sum();
    assert_f32_0ulp("non-inline multi-glyph letter_spacing sum matches line advance", glyph_adv_sum, e_spaced.width);
}

#[test]
fn parity_empty_text_total_fit_trailing_ws_bidi_l1_and_rebreak_reuse() {
    let mut h = ParityHarness::new();

    // 1. Empty text "" has 0 clusters, 0 glyphs, 0..0 byte range, and matches Parley strut height 0-ULP!
    let p_empty = h.build_parley(
        "", "Inter", 14.0, 400.0, PLineHeight::MetricsRelative(1.0),
        0.0, 0.0, PDir::Ltr, false, false, &[], None, PAlign::Start, PAlignOpts::default(), 0.0, true,
    );
    let e_empty = h.build_engine(
        "", h.inter_id, 14.0, 400.0, LineHeight::MetricsRelative(1.0),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        None, Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert!(e_empty.shaped.clusters.is_empty());
    assert!(e_empty.shaped.glyphs.is_empty());
    assert!(e_empty.cluster_at_byte(0).is_none());
    assert_eq!(e_empty.line_count(), 1);
    assert_eq!(e_empty.line(0).unwrap().text_range(), 0..0);
    assert_f32_0ulp("empty text height matches Parley strut", e_empty.height, p_empty.height());

    // 2. Trailing spaces ("word " and "hello   ") in rune-justify total-fit must not panic or push ungapped words!
    for sample in ["word ", "hello   ", "one two three   "] {
        let base_narrowing = -0.125 * 14.0;
        let mut span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
        span.word_spacing = base_narrowing;
        let shaped = h.scratch.shape_paragraph(
            sample, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
            LineBreakConfig::default(), true, &h.collection,
        );
        let broken = h.scratch.break_paragraph(
            shaped,
            &BreakParams {
                max_width: Some(180.0),
                alignment: Alignment::Justify,
                total_fit: Some((sample, TotalFitConfig::default_with(base_narrowing, &[]))),
                ..BreakParams::default()
            },
        );
        assert!(broken.line_count() >= 1);
        assert!(broken.width.is_finite());
    }

    // 3. Per-paragraph BaseDirection::Auto ("Hello\nمرحبا") resolves para 0 LTR (0) and para 1 RTL (1)!
    let multi = "Hello world\nمرحبا بالعالم";
    let e_multi = h.build_engine(
        multi, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Auto, AnalysisMode::default(), &[], false, &[],
        Some(200.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert_eq!(e_multi.shaped.paragraph_level_at_byte(0).to_u8(), 0);
    assert_eq!(e_multi.shaped.paragraph_level_at_byte(12).to_u8(), 1);
    assert_eq!(e_multi.line(0).unwrap().offset(), 0.0, "LTR para 0 aligns left");
    assert!(e_multi.line(1).unwrap().offset() > 0.0, "RTL para 1 aligns right");

    // 4. Wrapped RTL line trailing whitespace UAX #9 L1 before L2: trailing space after LTR run inside RTL paragraph resets to level 1 (visual left)!
    let rtl_wrap = "مرحبا abc def ghi";
    let e_rtl_wrap = h.build_engine(
        rtl_wrap, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Rtl, AnalysisMode::default(), &[], false, &[],
        Some(80.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert!(e_rtl_wrap.line_count() >= 2);
    let first_line_runs: Vec<_> = e_rtl_wrap.line(0).unwrap().glyph_runs().collect();
    assert!(
        first_line_runs.first().unwrap().clusters().any(|c| c.is_space_or_nbsp()),
        "UAX #9 L1 must place trailing space of wrapped RTL line at visual left",
    );

    // 5. Differential no_wrap_ranges layout comparison: protected range stays unbroken on one line.
    let nw_text = "alpha beta gamma delta";
    let e_wrap = h.build_engine(
        nw_text, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[], false, &[],
        Some(80.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    let e_nowrap = h.build_engine(
        nw_text, h.inter_id, 14.0, 400.0, LineHeight::Absolute(20.0),
        0.0, 0.0, BaseDirection::Ltr, AnalysisMode::default(), &[(6, 16)], false, &[],
        Some(80.0), Alignment::Start, AlignmentOptions::default(), 0.0, true,
    );
    assert!(e_nowrap.lines().any(|l| { let r = l.text_range(); r.start <= 6 && r.end >= 16 }));
    assert!(e_wrap.lines().all(|l| { let r = l.text_range(); !(r.start <= 6 && r.end >= 16) }));

    // 6. Line x_origin + inline box justification + BrokenParagraph::rebreak_into zero-alloc reuse!
    let ib_text = "one two three";
    let span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    let ib = super::InlineBox::new(1, 8, 12.0, 12.0);
    let shaped_ib = h.scratch.shape_paragraph(
        ib_text, &span, &[], &[ib], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let bp_ib = h.scratch.break_paragraph(
        Arc::clone(&shaped_ib),
        &BreakParams {
            max_width: Some(160.0),
            alignment: Alignment::Justify,
            alignment_options: AlignmentOptions { align_when_overflowing: false, last_line_alignment: Some(Alignment::Justify) },
            line_boxes: &[(0, 0, 15.0, 160.0)],
            ..BreakParams::default()
        },
    );
    let ib_item = bp_ib.line(0).unwrap().items().find_map(|it| match it {
        super::views::PositionedItem::InlineBox(b) => Some(b),
        _ => None,
    }).expect("inline box present");
    assert!(ib_item.x > 15.0, "inline box x must include line x_origin and justification shift");

    // rebreak_into reuses Vec capacities with 0 reallocations!
    let mut reusable = std::rc::Rc::try_unwrap(bp_ib).expect("unique Rc");
    let lines_cap = reusable.lines.capacity();
    let items_cap = reusable.items.capacity();
    h.scratch.rebreak_into(
        &mut reusable,
        Arc::clone(&shaped_ib),
        &BreakParams { max_width: Some(200.0), ..BreakParams::default() },
    );
    assert_eq!(reusable.lines.capacity(), lines_cap);
    assert_eq!(reusable.items.capacity(), items_cap);
    assert!(reusable.line_extras.windows(2).all(|w| w[0].line_index < w[1].line_index));

    // 7. Emoji DFA rejects trailing ZWJ & rejected transitions!
    let data = UnicodeData::new();
    let eval = |seq: &str| {
        let mut dfa = EmojiDFA::new();
        let mut lead = false;
        for (i, ch) in seq.chars().enumerate() {
            if i == 0 { lead = data.is_emoji_presentation(ch); }
            dfa.step(data.emoji_category(ch));
        }
        dfa.presentation_style(lead)
    };
    assert_eq!(eval("✌\u{200D}"), EmojiPresentationStyle::Text, "trailing ZWJ is incomplete");
    assert_eq!(eval("a\u{FE0F}"), EmojiPresentationStyle::Text, "rejected transition must not turn non-emoji into emoji");
}

#[test]
fn balanced_isolates_and_char_cap_cross_run_and_l1_views_parity() {
    let mut h = ParityHarness::new();

    // 1. Matched LRI..PDI before trailing whitespace on a wrapped RTL line must still apply L1
    // (placing the trailing space at visual left and reporting its L1-resolved direction on views).
    let text = "مرحبا \u{2066}abc\u{2069} def ghi";
    let span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    let shaped = h.scratch.shape_paragraph(
        text, &span, &[], &[], &[], BaseDirection::Rtl, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let broken = h.scratch.break_paragraph(
        shaped,
        &BreakParams { max_width: Some(85.0), ..BreakParams::default() },
    );
    assert!(broken.line_count() >= 2);
    let line0 = broken.line(0).unwrap();
    let first_run = line0.runs().next().expect("line0 first run");
    assert!(
        first_run.clusters().any(|c| c.is_space_or_nbsp()),
        "matched LRI..PDI must not suppress L1 on trailing whitespace",
    );
    assert!(
        first_run.is_rtl(),
        "L1-reset trailing space must expose resolved RTL direction on RunView",
    );
    let vc0 = line0.visual_clusters().next().expect("line0 first visual cluster");
    assert!(vc0.cluster.is_space_or_nbsp() && vc0.cluster.is_rtl());

    // 2. char_cap crossing a multi-run boundary without hitting cap must not skip the next run.
    let two_runs = "abcd1234";
    let base = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    let mut second = SpanInput::plain(FamilyStack::from_slice(&[h.mono_id]), 14.0);
    second.range = 4..8;
    let shaped2 = h.scratch.shape_paragraph(
        two_runs, &base, &[second], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &h.collection,
    );
    let mut capped = BrokenParagraph::default();
    h.scratch.rebreak_into_with(
        &mut capped,
        shaped2,
        &BreakParams::default(),
        |_, _| super::LineConstraint { break_max: f32::MAX, char_cap: Some(6), ..Default::default() },
    );
    assert_eq!(capped.line_count(), 2, "6-char cap splits 8 chars into 6 + 2");
    assert_eq!(capped.line(0).unwrap().text_range(), 0..6, "line 0 must include run 1 chars 4..6");
    assert_eq!(capped.line(1).unwrap().text_range(), 6..8, "line 1 must include remaining chars 6..8");
}

/// Minimal self-contained SFNT with `GSUB` `liga` (`ab`->10, `abc`->11, `אב`->12, `אבג`->13) at 1000 UPEM.
fn build_ligature_sfnt() -> Vec<u8> {
    let b16 = |v: &mut Vec<u8>, s: &[u16]| for &x in s { v.extend_from_slice(&x.to_be_bytes()); };
    let b32 = |v: &mut Vec<u8>, s: &[u32]| for &x in s { v.extend_from_slice(&x.to_be_bytes()); };
    const ADVS: [u16; 14] = [500, 600, 600, 600, 600, 600, 600, 600, 600, 400, 1400, 2100, 1400, 2100];
    let mut os2 = vec![0u8; 96];
    for (o, v) in [(0, 4u16), (4, 400), (6, 5), (62, 0x00C0), (68, 800), (70, (-200i16) as u16), (74, 800), (76, 200)] {
        os2[o..o + 2].copy_from_slice(&v.to_be_bytes());
    }
    let mut cmap = Vec::new();
    b16(&mut cmap, &[0, 1, 3, 10]);
    b32(&mut cmap, &[12]);
    b16(&mut cmap, &[12, 0]);
    b32(&mut cmap, &[52, 0, 3, 0x20, 0x20, 9, 0x61, 0x64, 1, 0x05D0, 0x05D3, 5]);
    let mut gsub = Vec::new();
    b16(&mut gsub, &[1, 0, 10, 42, 56, 3]);
    for t in [b"DFLT", b"hebr", b"latn"] { gsub.extend_from_slice(t); b16(&mut gsub, &[20]); }
    b16(&mut gsub, &[4, 0, 0, 0xFFFF, 1, 0, 1]);
    gsub.extend_from_slice(b"liga");
    b16(&mut gsub, &[8, 0, 1, 0, 1, 4, 4, 0, 1, 8, 1, 10, 2, 18, 38, 1, 2, 1, 5, 2, 6, 14, 11, 3, 2, 3, 10, 2, 2, 2, 6, 14, 13, 3, 6, 7, 12, 2, 6]);
    let (mut head, mut hhea, mut hmtx, mut maxp) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    b32(&mut head, &[0x0001_0000, 0x0001_0000, 0, 0x5F0F_3CF5]);
    b16(&mut head, &[3, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, (-200i16) as u16, 2100, 800, 0, 8, 2, 0, 0]);
    b32(&mut hhea, &[0x0001_0000]);
    b16(&mut hhea, &[800, (-200i16) as u16, 0, 2100, 0, 0, 2100, 1, 0, 0, 0, 0, 0, 0, 0, ADVS.len() as u16]);
    for adv in ADVS { b16(&mut hmtx, &[adv, 0]); }
    b32(&mut maxp, &[0x0000_5000]);
    b16(&mut maxp, &[ADVS.len() as u16]);
    let (mut name, mut strs) = (Vec::new(), Vec::new());
    let recs = [(1u16, "SynthLig"), (2, "Regular"), (4, "SynthLig"), (6, "SynthLig")];
    b16(&mut name, &[0, recs.len() as u16, 6 + 12 * recs.len() as u16]);
    for (id, s) in recs { let at = strs.len() as u16; for u in s.encode_utf16() { b16(&mut strs, &[u]); } b16(&mut name, &[3, 1, 0x0409, id, strs.len() as u16 - at, at]); }
    name.extend_from_slice(&strs);
    let mut post = vec![0u8; 32];
    post[..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    let mut tables = vec![(*b"GSUB", gsub), (*b"OS/2", os2), (*b"cmap", cmap), (*b"head", head), (*b"hhea", hhea), (*b"hmtx", hmtx), (*b"maxp", maxp), (*b"name", name), (*b"post", post)];
    tables.sort_by_key(|(t, _)| *t);
    let (mut out, mut off) = (vec![0u8, 1, 0, 0], 12 + tables.len() * 16);
    b16(&mut out, &[tables.len() as u16, 128, 3, tables.len() as u16 * 16 - 128]);
    for (tag, data) in &tables { out.extend_from_slice(tag); b32(&mut out, &[0, off as u32, data.len() as u32]); off += (data.len() + 3) & !3; }
    for (_, data) in tables { out.extend_from_slice(&data); out.resize((out.len() + 3) & !3, 0); }
    out
}

#[test]
fn multi_span_ltr_and_rtl_ligature_placement() {
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_vec(build_ligature_sfnt()), None);
    let fam = col.family_id("SynthLig").expect("SynthLig registered");
    let mut scratch = EngineScratch::new();
    let base = SpanInput::plain(FamilyStack::from_slice(&[fam]), 10.0);
    let run_case = |sc: &mut EngineScratch, text: &str, split: Option<usize>, dir: BaseDirection| {
        let overrides = split.map_or_else(Vec::new, |sb| { let mut sp = base.clone(); sp.span_id = 1; sp.range = sb..text.len(); vec![sp] });
        let shaped = sc.shape_paragraph(text, &base, &overrides, &[], &[], dir, AnalysisMode::default(), LineBreakConfig::default(), false, &col);
        let bp = sc.break_paragraph(Arc::clone(&shaped), &BreakParams::default());
        let l0 = bp.line(0).unwrap();
        let advs: Vec<f32> = l0.glyph_runs().map(|r| r.advance()).collect();
        let pos: Vec<(u32, u32, u32)> = l0.glyph_runs().flat_map(|r| r.positioned_glyphs()).map(|g| (g.id, g.x.to_bits(), g.advance.to_bits())).collect();
        (shaped, advs, pos)
    };
    let exp = |xs: &[(u32, f32, f32)]| xs.iter().map(|&(i, x, a)| (i, x.to_bits(), a.to_bits())).collect::<Vec<_>>();

    // LTR 2-glyph (`ab` -> gid 10) and 3-glyph (`abc` -> gid 11) split across styles.
    let (s2, _, u2) = run_case(&mut scratch, "dabd", None, BaseDirection::Ltr);
    assert!(s2.clusters[2].is_ligature_cont());
    assert_eq!(u2, exp(&[(4, 0.0, 6.0), (10, 6.0, 14.0), (4, 20.0, 6.0)]));
    let (_, a2, p2) = run_case(&mut scratch, "dabd", Some(2), BaseDirection::Ltr);
    assert_eq!((a2, p2), (vec![13.0, 13.0], u2));

    let (s3, _, u3) = run_case(&mut scratch, "dabcd", None, BaseDirection::Ltr);
    assert!(s3.clusters[2].is_ligature_cont() && s3.clusters[3].is_ligature_cont());
    assert_eq!(u3, exp(&[(4, 0.0, 6.0), (11, 6.0, 21.0), (4, 27.0, 6.0)]));
    for (sb, ea) in [(2, vec![13.0, 20.0]), (3, vec![20.0, 13.0])] {
        let (_, a, p) = run_case(&mut scratch, "dabcd", Some(sb), BaseDirection::Ltr);
        assert_eq!((a, p), (ea, u3.clone()));
    }

    // RTL 2-glyph (`אב` -> gid 12) and 3-glyph (`אבג` -> gid 13) split across styles.
    let rtl2 = "\u{05D3}\u{05D0}\u{05D1}\u{05D3}";
    let (sr2, _, ur2) = run_case(&mut scratch, rtl2, None, BaseDirection::Rtl);
    assert!(sr2.clusters[2].is_ligature_cont());
    assert_eq!(ur2, exp(&[(8, 0.0, 6.0), (12, 6.0, 14.0), (8, 20.0, 6.0)]));
    let (_, ar2, pr2) = run_case(&mut scratch, rtl2, Some(4), BaseDirection::Rtl);
    assert_eq!((ar2, pr2), (vec![13.0, 13.0], ur2));

    let rtl3 = "\u{05D3}\u{05D0}\u{05D1}\u{05D2}\u{05D3}";
    let (sr3, _, ur3) = run_case(&mut scratch, rtl3, None, BaseDirection::Rtl);
    assert!(sr3.clusters[2].is_ligature_cont() && sr3.clusters[3].is_ligature_cont());
    assert_eq!(ur3, exp(&[(8, 0.0, 6.0), (13, 6.0, 21.0), (8, 27.0, 6.0)]));
    for (sb, ea) in [(4, vec![20.0, 13.0]), (6, vec![13.0, 20.0])] {
        let (_, a, p) = run_case(&mut scratch, rtl3, Some(sb), BaseDirection::Rtl);
        assert_eq!((a, p), (ea, ur3.clone()));
    }
}

#[test]
fn stage2_l1_nbsp_nnbsp_figure_space_x9_and_positioned_glyphs_parity() {
    use super::BidiLevel;
    use super::shaped::L1Class;
    let mut h = ParityHarness::new();
    let span = SpanInput::plain(FamilyStack::from_slice(&[h.inter_id]), 14.0);
    let break_at = |h: &mut ParityHarness, text: &str, cap: u32| {
        let shaped = h.scratch.shape_paragraph(text, &span, &[], &[], &[], BaseDirection::Rtl, AnalysisMode::default(), LineBreakConfig::default(), true, &h.collection);
        let mut bp = BrokenParagraph::default();
        h.scratch.rebreak_into_with(&mut bp, Arc::clone(&shaped), &BreakParams::default(), |_, _| super::LineConstraint { break_max: f32::MAX, char_cap: Some(cap), ..Default::default() });
        (shaped, bp)
    };

    // U+00A0 (NBSP, CS) and U+202F (NNBSP, CS) stay LTR; U+2007 (FIGURE SPACE, WS) resets to RTL.
    for (ch, cls, rtl) in [('\u{00A0}', L1Class::Other, false), ('\u{202F}', L1Class::Other, false), ('\u{2007}', L1Class::Resettable, true)] {
        let text = format!("مرحبا abc{ch}def");
        let b = text.find(ch).unwrap();
        let (sh, bp) = break_at(&mut h, &text, 10);
        let ci = (0..sh.clusters.len()).find(|&i| sh.cluster_byte_range(i).start == b).unwrap();
        assert_eq!(sh.l1_class(ci), cls);
        let l0 = bp.line(0).unwrap();
        assert_eq!(l0.text_range().end, b + ch.len_utf8());
        assert_eq!(l0.visual_clusters().find(|v| v.cluster.byte_range().start == b).unwrap().cluster.is_rtl(), rtl);
    }

    // Trailing `" \u{200B}"` resets both; standalone `"abc\u{00AD}"` leaves SHY at LTR level 2.
    let t_zw = "مرحبا abc \u{200B}def";
    let zb = t_zw.find('\u{200B}').unwrap();
    let (sh_zw, bp_zw) = break_at(&mut h, t_zw, 11);
    let zci = (0..sh_zw.clusters.len()).find(|&i| sh_zw.cluster_byte_range(i).start == zb).unwrap();
    assert_eq!(sh_zw.l1_class(zci), L1Class::X9Transparent);
    let l0_zw = bp_zw.line(0).unwrap();
    assert!(l0_zw.visual_clusters().find(|v| v.cluster.byte_range().start == zb - 1).unwrap().cluster.is_rtl());
    assert!(l0_zw.visual_clusters().find(|v| v.cluster.byte_range().start == zb).unwrap().cluster.is_rtl());

    let t_shy = "مرحبا abc\u{00AD}def";
    let sb = t_shy.find('\u{00AD}').unwrap();
    let (sh_shy, bp_shy) = break_at(&mut h, t_shy, 10);
    let sci = (0..sh_shy.clusters.len()).find(|&i| sh_shy.cluster_byte_range(i).start == sb).unwrap();
    assert_eq!(sh_shy.l1_class(sci), L1Class::X9Transparent);
    assert!(!bp_shy.line(0).unwrap().visual_clusters().find(|v| v.cluster.byte_range().start == sb).unwrap().cluster.is_rtl());

    // Post-L1 positioned_glyphs() follows the L1-resolved RTL direction of `" \u{2007}"`.
    let (_, bp_pos) = break_at(&mut h, "مرحبا abc \u{2007}def", 11);
    let gr0 = bp_pos.line(0).unwrap().glyph_runs().next().expect("L1-reset trailing slice");
    assert_eq!((gr0.bidi_level(), gr0.is_rtl()), (BidiLevel::new(1), true));
    let vc_ids: Vec<u32> = gr0.visual_clusters().flat_map(|c| c.glyphs().map(|g| g.id)).collect();
    let pos: Vec<_> = gr0.positioned_glyphs().collect();
    assert_eq!(pos.iter().map(|g| g.id).collect::<Vec<_>>(), vc_ids);
    assert!(pos.len() == 2 && pos[0].id != pos[1].id && pos[0].x < pos[1].x);
}
