use std::cell::Cell;
use std::num::NonZeroU8;
use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::TextStyle;

use crate::layout::cache::{LayoutCxScratch, take_layout_cx_resets};
use crate::measure::{lend, measure_line_heights_with, measure_line_metrics_with};
use crate::{
    CaretSide, CaretStop, Direction, LineEnd, LineHeightMode, MeasuredLine, MeasuredText,
    RichLayoutOptions, TextMeasureRequest, TextMeasurer, TextSystem,
};

fn collect_streaming(
    ts: &mut TextSystem,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
) -> Vec<(Range<usize>, f32)> {
    let mut out = Vec::new();
    lend(ts, || {
        measure_line_heights_with(text, style, max_width, options, secure, |range, h| {
            out.push((range, h));
        });
    });
    out
}

fn assert_zero_ulp_parity(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    ctx: &str,
) {
    let mut ts_stream = TextSystem::default();
    let mut ts_ref = TextSystem::default();
    take_layout_cx_resets();

    let got = collect_streaming(&mut ts_stream, text, style, max_width, options, secure);
    let oracle = lend(&mut ts_ref, || measure_line_metrics_with(text, style, max_width, options));

    assert_eq!(got.len(), oracle.len(), "{ctx}: line count mismatch");
    for (i, ((gr, gh), om)) in got.iter().zip(oracle.iter()).enumerate() {
        assert_eq!(gr, &om.range, "{ctx}: range mismatch at visual line {i}");
        assert_eq!(
            gh.to_bits(),
            om.line_height.to_bits(),
            "{ctx}: line_height mismatch at visual line {i} ({gh} vs {})",
            om.line_height,
        );
    }

    assert!(!ts_stream.layouts.has_ephemeral(), "{ctx}: ephemeral slot must be cleared");
    assert_eq!(
        ts_stream.layout_cx_scratch,
        LayoutCxScratch::Normal,
        "{ctx}: layout_cx_scratch must remain Normal",
    );
    assert_eq!(
        ts_stream.layouts.recycled_bytes(),
        0,
        "{ctx}: streaming must not populate LayoutPool",
    );
    assert_eq!(
        ts_stream.cached_layout_count(),
        0,
        "{ctx}: streaming must not populate TextSystem::layouts",
    );
    for _ in 0..6 {
        ts_stream.end_commit();
    }
    assert_eq!(take_layout_cx_resets(), 0, "{ctx}: streaming must never schedule layout_cx reset");
}

#[test]
fn streaming_heights_match_oracle_across_breaks_empty_lines_and_oversized_boundaries() {
    let mono = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    let sans = TextStyle::new(14.0, 400.0);
    let ltr = RichLayoutOptions::new().direction(Direction::Ltr);
    let font_metrics = RichLayoutOptions::new()
        .direction(Direction::Ltr)
        .line_height_mode(LineHeightMode::FontMetrics);

    let cases: Vec<(&str, String, TextStyle, Option<f32>, RichLayoutOptions)> = vec![
        ("empty", String::new(), mono, None, ltr),
        ("single_lf", "\n".into(), mono, None, ltr),
        ("single_crlf", "\r\n".into(), mono, None, ltr),
        ("standalone_cr", "alpha\rbeta\r".into(), mono, None, ltr),
        ("cr_crlf_mix", "a\r\r\nb\r\nc\r\r\n".into(), mono, None, ltr),
        ("trailing_lf", "line1\nline2\n".into(), mono, None, ltr),
        ("trailing_crlf", "line1\r\nline2\r\n".into(), mono, None, ltr),
        ("exact_511_empty_lf", "\n".repeat(511), mono, None, ltr),
        ("exact_512_empty_lf", "\n".repeat(512), mono, None, ltr),
        ("exact_512_lf_lines", "a\n".repeat(512), mono, None, ltr),
        ("exact_512_crlf_lines", "a\r\n".repeat(512), mono, None, ltr),
        ("over_512_empty_lf", "\n".repeat(600), mono, None, ltr),
        ("over_512_empty_crlf", "\r\n".repeat(520), mono, None, font_metrics),
        (
            "empty_before_oversized_lf",
            format!("\n{}", "a".repeat(20_000)),
            mono,
            None,
            ltr,
        ),
        (
            "empty_before_oversized_crlf",
            format!("head\r\n\r\n{}\r\n", "b".repeat(20_000)),
            mono,
            None,
            ltr,
        ),
        (
            "exact_16k_boundary_with_trailing_lf",
            format!("{}\n", "x".repeat(16_383)),
            mono,
            None,
            ltr,
        ),
        (
            "over_16k_boundary_with_trailing_lf",
            format!("{}\n", "y".repeat(16_384)),
            mono,
            None,
            ltr,
        ),
        (
            "over_32k_single_line_unwrapped_ascii_tabs",
            format!("a\tb\t{}", "0123456789abcdef\t".repeat(2_100)),
            mono,
            None,
            ltr,
        ),
        (
            "over_32k_single_line_wrapped",
            "word ".repeat(7_000),
            sans,
            Some(220.0),
            RichLayoutOptions::new().direction(Direction::Ltr).wrap_anywhere(),
        ),
        (
            "over_32k_single_line_non_ascii_and_cr",
            format!("{}中文\r{}", "z".repeat(17_000), "k".repeat(17_000)),
            mono,
            None,
            ltr,
        ),
    ];

    for (label, doc, style, width, opts) in cases {
        assert_zero_ulp_parity(&doc, style, width, opts, false, label);
    }
    // Verify secure=true matches oracle and never leaves caches or oversized scratch behind.
    let secret_doc = format!("{}\n{}", "secret_line_0123456789\n".repeat(900), "s".repeat(20_000));
    assert_zero_ulp_parity(&secret_doc, mono, None, ltr, true, "secure_multi_and_oversized");
    assert_zero_ulp_parity(&secret_doc, mono, Some(180.0), ltr, true, "secure_wrapped");
}

#[test]
fn streaming_heights_match_oracle_for_tabs_bidi_cjk_and_font_metrics_across_chunks() {
    let mono = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    let sans = TextStyle::new(14.0, 400.0);

    // Cold TextSystem with monospace tabs across multiple 16 KiB chunks.
    let tabbed = (0..600)
        .map(|i| format!("\titem_{i}\tcol_{}\tval_{i}", "x".repeat(24)))
        .collect::<Vec<_>>()
        .join("\n");
    let tab8 = RichLayoutOptions::new()
        .direction(Direction::Ltr)
        .mono_tab_columns(NonZeroU8::new(8).unwrap());
    assert_zero_ulp_parity(&tabbed, mono, None, tab8, false, "cold_tabs_unwrapped");
    assert_zero_ulp_parity(&tabbed, mono, Some(180.0), tab8, false, "cold_tabs_wrapped");

    // Mixed LTR, RTL, bidi, and CJK spanning multiple chunks.
    let mut mixed = String::new();
    for i in 0..420 {
        match i % 4 {
            0 => mixed.push_str(&format!("english paragraph {i} with enough text to wrap nicely\n")),
            1 => mixed.push_str(&format!("مرحبا بالعالم {i} english 123 اختبار اتجاه النص\n")),
            2 => mixed.push_str(&format!("שלום עולם {i} mixed (parens) and words\n")),
            _ => mixed.push_str(&format!("日本語と中文の混在テスト行 {i} mixed ASCII\n")),
        }
    }
    for dir in [Direction::Ltr, Direction::Rtl, Direction::Auto] {
        let opts = RichLayoutOptions::new().direction(dir);
        assert_zero_ulp_parity(&mixed, sans, None, opts, false, &format!("bidi_cjk_nowrap_{dir:?}"));
        assert_zero_ulp_parity(
            &mixed,
            sans,
            Some(160.0),
            opts,
            false,
            &format!("bidi_cjk_wrap_{dir:?}"),
        );
    }

    let fm_opts = RichLayoutOptions::new()
        .direction(Direction::Ltr)
        .line_height_mode(LineHeightMode::FontMetrics);
    assert_zero_ulp_parity(&mixed, mono, Some(200.0), fm_opts, false, "font_metrics_mixed_chunks");
}

#[test]
fn streaming_heights_custom_measurer_whole_doc_and_unwind_clears_ephemeral() {
    struct CountingWholeDocMeasurer {
        calls: Cell<usize>,
        last_len: Cell<usize>,
    }

    impl TextMeasurer for CountingWholeDocMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            self.calls.set(self.calls.get() + 1);
            self.last_len.set(req.display.len());
            let mut lines = Vec::new();
            let mut top = 0.0f32;
            let bytes = req.display.as_bytes();
            let mut start = 0usize;
            loop {
                let nl = bytes[start..].iter().position(|&b| b == b'\n').map(|o| start + o);
                let end = nl.unwrap_or(bytes.len());
                let h = 17.5 + (lines.len() % 3) as f32;
                lines.push(MeasuredLine {
                    bytes: start..end,
                    end: if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                    top,
                    height: h,
                    baseline: top + 13.0,
                    advance: (end - start) as f32 * 8.0,
                    full_advance: (end - start) as f32 * 8.0,
                    clusters: Vec::new(),
                    carets: vec![CaretStop { byte: start, side: CaretSide::Downstream, x: 0.0 }],
                });
                top += h;
                match nl {
                    Some(i) => start = i + 1,
                    None => break,
                }
            }
            Some(MeasuredText { lines })
        }
    }

    let doc = (0..1_200)
        .map(|i| format!("custom_measurer_row_{i:04}_payload_text"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(doc.len() > 32_768);

    let style = TextStyle::new(13.0, 400.0).mono();
    let opts = RichLayoutOptions::new().direction(Direction::Ltr);
    let m1 = Rc::new(CountingWholeDocMeasurer { calls: Cell::new(0), last_len: Cell::new(0) });
    let m2 = Rc::new(CountingWholeDocMeasurer { calls: Cell::new(0), last_len: Cell::new(0) });
    let mut ts_stream = TextSystem::default().with_measurer(m1.clone());
    let mut ts_ref = TextSystem::default().with_measurer(m2);

    let got = collect_streaming(&mut ts_stream, &doc, style, None, opts, false);
    let oracle = lend(&mut ts_ref, || measure_line_metrics_with(&doc, style, None, opts));
    assert_eq!(m1.calls.get(), 1, "custom TextMeasurer must be called once on the whole document");
    assert_eq!(m1.last_len.get(), doc.len());
    assert_eq!(got.len(), oracle.len());
    for ((gr, gh), om) in got.iter().zip(oracle.iter()) {
        assert_eq!(gr, &om.range);
        assert_eq!(gh.to_bits(), om.line_height.to_bits());
    }

    // Panic inside callback must drop the ephemeral buffer via RAII guard.
    let mut ts_panic = TextSystem::default();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lend(&mut ts_panic, || {
            let mut seen = 0usize;
            measure_line_heights_with(&doc, style, None, opts, false, |_, _| {
                seen += 1;
                if seen == 5 {
                    panic!("simulated callback unwind");
                }
            });
        });
    }));
    assert!(caught.is_err());
    assert!(
        !ts_panic.layouts.has_ephemeral(),
        "ephemeral slot must be cleared on callback unwind",
    );
    assert_eq!(ts_panic.cached_layout_count(), 0);
    assert_eq!(ts_panic.layouts.recycled_bytes(), 0);
}