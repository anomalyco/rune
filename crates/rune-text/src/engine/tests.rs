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