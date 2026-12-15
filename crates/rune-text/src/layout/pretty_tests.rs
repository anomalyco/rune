use std::sync::atomic::Ordering;

use crate::layout::rich::TextInput;
use crate::{Alignment, TextStyle, TextSystem};

use super::{SEGMENTER_INITS, line_breaks, line_segmenter};

#[test]
fn cached_line_segmenter_initializes_once_across_calls_and_paragraphs() {
    let first = line_segmenter();
    let second = line_segmenter();
    assert_eq!(SEGMENTER_INITS.load(Ordering::Relaxed), 1);

    let sample = "alpha beta gamma delta";
    let breaks_a: Vec<usize> = first.segment_str(sample).collect();
    let breaks_b: Vec<usize> = second.segment_str(sample).collect();
    assert_eq!(breaks_a, breaks_b);

    for text in [
        "Short prose line one.",
        "Another paragraph with several words.",
        "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย",
    ] {
        let breaks = line_breaks(text, 0..text.len(), &[]);
        assert!(breaks.iter().all(|&b| b > 0 && b < text.len() && text.is_char_boundary(b)));
    }

    let mut ts = TextSystem::default();
    let multi_paragraph = "A short prose paragraph designed to end with a lone word.\n\
                           Another prose paragraph crafted to leave a tiny tail.";
    let mut input = TextInput::plain(multi_paragraph, &[], TextStyle::new(14.0, 400.0).lh(20.0));
    input.pretty = true;
    for max_width in [160.0, 190.0, 220.0] {
        let laid = ts.layout_for_spec(&input, 1.0, Some(max_width), Alignment::Start);
        assert!(laid.len() >= 4, "expected both paragraphs to wrap at width {max_width}");
    }

    assert_eq!(
        SEGMENTER_INITS.load(Ordering::Relaxed),
        1,
        "pretty::paragraph must reuse the process-wide cached LineSegmenter",
    );
}

#[test]
fn line_breaks_respect_span_and_no_wrap_ranges() {
    let text = "prefix alpha beta gamma suffix";
    let start = "prefix ".len();
    let end = text.len() - " suffix".len();
    let all = line_breaks(text, start..end, &[]);
    let expected_beta = "prefix alpha ".len();
    let expected_gamma = "prefix alpha beta ".len();
    assert_eq!(all, vec![expected_beta, expected_gamma]);

    // A no-wrap range covering `alpha beta` suppresses the break before `beta` while keeping the
    // break right at the range's end (before `gamma`).
    let filtered = line_breaks(text, start..end, &[(start, expected_gamma)]);
    assert_eq!(filtered, vec![expected_gamma]);
}

#[cfg(any(
    feature = "segmenter-dictionaries",
    not(all(target_arch = "wasm32", target_os = "unknown")),
))]
#[test]
fn southeast_asian_line_breaks_match_engine_dictionaries() {
    #[cfg(all(
        any(target_os = "windows", target_vendor = "apple", target_os = "linux"),
        not(feature = "segmenter-dictionaries"),
    ))]
    crate::segmenter::install();

    fn engine_soft_breaks(text: &str) -> Vec<usize> {
        let mut analyzer = crate::engine::Analyzer::default();
        let mut analysis = crate::engine::Analysis::default();
        analyzer.analyze(
            text,
            crate::engine::BaseDirection::Auto,
            crate::engine::AnalysisMode::default(),
            crate::engine::LineBreakConfig::default(),
            &[],
            &mut analysis,
        );
        text.char_indices()
            .zip(analysis.info.iter())
            .filter_map(|((byte, _), info)| info.is_soft_wrap_before().then_some(byte))
            .collect()
    }

    for (script, sample) in [
        ("Thai", "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย"),
        ("Lao", "ພາສາລາວເປັນພາສາທາງການຂອງປະເທດລາວ"),
        ("Khmer", "ភាសាខ្មែរជាភាសាផ្លូវការរបស់ប្រទេសកម្ពុជា"),
        ("Burmese", "မြန်မာဘာသာစကားသည်မြန်မာနိုင်ငံ၏ရုံးသုံးဘာသာစကားဖြစ်သည်"),
    ] {
        let pretty_breaks = line_breaks(sample, 0..sample.len(), &[]);
        let engine_breaks = engine_soft_breaks(sample);
        if cfg!(feature = "segmenter-dictionaries")
            || cfg!(not(any(target_os = "windows", target_os = "linux")))
            || !engine_breaks.is_empty()
        {
            assert!(
                !pretty_breaks.is_empty(),
                "{script}: expected dictionary line-break opportunities in {sample:?}",
            );
        }
        assert_eq!(
            pretty_breaks, engine_breaks,
            "{script}: pretty line breaks must match engine line-dictionary opportunities",
        );
    }

    // Verify `no_wrap_ranges` suppresses interior SEA break opportunities as well.
    let thai = "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย";
    let all_thai = line_breaks(thai, 0..thai.len(), &[]);
    if let Some(&first_break) = all_thai.first() {
        let suppressed = line_breaks(thai, 0..thai.len(), &[(0, first_break + 3)]);
        assert!(
            !suppressed.contains(&first_break),
            "no_wrap_ranges must suppress SEA break at {first_break}: {suppressed:?}",
        );
    }
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "segmenter-dictionaries"),
))]
#[test]
fn non_complex_targets_keep_rule_based_line_segmenter() {
    let thai = "ภาษาไทยเป็นภาษาประจำชาติของประเทศไทย";
    assert!(
        line_breaks(thai, 0..thai.len(), &[]).is_empty(),
        "browser wasm32 without compiled ICU4X line dictionaries stays on the non-complex segmenter",
    );
    let latin = "one two three";
    assert_eq!(line_breaks(latin, 0..latin.len(), &[]), vec![4, 8]);
}
