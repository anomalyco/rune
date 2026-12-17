use std::cell::Cell;
use std::num::NonZeroU8;
use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::TextStyle;

use crate::layout::cache::take_layout_cx_resets;
use crate::measure::{
    MeasuredLineMetrics, lend, measure_line_heights_with, measure_line_metrics_with,
    stream_line_metrics_with,
};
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
    assert!(!ts_stream.engine_scratch.is_oversized(), "{ctx}: engine_scratch must remain normal");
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

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn collect_stream_metrics(
    ts: &mut TextSystem,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
) -> Vec<MeasuredLineMetrics> {
    let mut out = Vec::new();
    lend(ts, || {
        stream_line_metrics_with(text, style, max_width, options, secure, |m| out.push(m));
    });
    out
}

fn assert_stream_metrics_zero_ulp(
    ts_stream: &mut TextSystem,
    ts_ref: &mut TextSystem,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    ctx: &str,
) {
    let got = collect_stream_metrics(ts_stream, text, style, max_width, options, secure);
    let oracle = lend(ts_ref, || measure_line_metrics_with(text, style, max_width, options));
    assert_eq!(got.len(), oracle.len(), "{ctx}: line count mismatch");
    for (i, (g, o)) in got.iter().zip(oracle.iter()).enumerate() {
        assert_eq!(g.range, o.range, "{ctx}: range mismatch at line {i}");
        assert_eq!(
            g.baseline.to_bits(),
            o.baseline.to_bits(),
            "{ctx}: baseline mismatch at line {i} ({} vs {})",
            g.baseline,
            o.baseline,
        );
        assert_eq!(
            g.block_min.to_bits(),
            o.block_min.to_bits(),
            "{ctx}: block_min mismatch at line {i} ({} vs {})",
            g.block_min,
            o.block_min,
        );
        assert_eq!(
            g.block_max.to_bits(),
            o.block_max.to_bits(),
            "{ctx}: block_max mismatch at line {i} ({} vs {})",
            g.block_max,
            o.block_max,
        );
        assert_eq!(
            g.line_height.to_bits(),
            o.line_height.to_bits(),
            "{ctx}: line_height mismatch at line {i} ({} vs {})",
            g.line_height,
            o.line_height,
        );
    }
    assert!(!ts_stream.layouts.has_ephemeral(), "{ctx}: ephemeral slot leaked");
    assert!(!ts_stream.engine_scratch.is_oversized(), "{ctx}: engine_scratch oversized");
    assert_eq!(ts_stream.layouts.recycled_bytes(), 0, "{ctx}: LayoutPool populated");
    assert_eq!(ts_stream.cached_layout_count(), 0, "{ctx}: layouts cache populated");
}

#[test]
fn stream_line_metrics_zero_ulp_parity_matrix() {
    let mut ts_stream = local_text_system();
    let mut ts_ref = local_text_system();

    let mono_frac = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    let mono_third = TextStyle::new(13.0, 400.0).mono().lh(16.333);
    let mono_tracked = TextStyle { tracking: 0.25, ..mono_frac };
    let sans = TextStyle::new(14.0, 400.0).lh(20.3);

    // Build a hybrid corpus covering LF, CRLF, lone CR, CR+CRLF, trailing breaks, blank lines,
    // tabs, long wrapped ASCII runs, Latin-1, emoji, CJK, and BiDi (Arabic/Hebrew).
    let mut hybrid = String::new();
    for i in 0..160 {
        match i % 9 {
            0 => hybrid.push_str(&format!("plain ascii line {i:03} with words that wrap nicely across columns\n")),
            1 => hybrid.push_str(&format!("\tindented_{i}\tcol_a\tcol_b_superlongunbrokentoken_{i:04}\r\n")),
            2 => hybrid.push('\n'),
            3 => hybrid.push_str("\r\n"),
            4 => hybrid.push_str(&format!("café naïve résumé {i} mixed with ascii words and spaces\n")),
            5 => hybrid.push_str(&format!("日本語テスト行 {i} 中文混排 and trailing ascii segment\n")),
            6 => hybrid.push_str(&format!("مرحبا بالعالم {i} english 123 שלום עולם (parens)\n")),
            7 => hybrid.push_str(&format!("rocket 🚀✨ {i} trailing spaces   \n")),
            _ => hybrid.push_str(&format!("lone_cr_{i}\rsecond_{i}\r\r\n")),
        }
    }
    // Append >512 contiguous fallback lines to cross MAX_STREAM_CHUNK_LINES inside pending_fallback.
    for i in 0..530 {
        if i % 11 == 0 {
            hybrid.push('\n');
        } else {
            hybrid.push_str(&format!("行{i} café\n"));
        }
    }
    hybrid.push_str("tail_ascii_after_fallback_chunk\n");

    let edge_docs: [(&str, &str); 10] = [
        ("empty", ""),
        ("single_lf", "\n"),
        ("single_crlf", "\r\n"),
        ("triple_lf", "\n\n\n"),
        ("trailing_lf", "alpha\nbeta\n"),
        ("trailing_crlf", "alpha\r\nbeta\r\n"),
        ("lone_cr_only", "a\rb\r"),
        ("cr_crlf_mix", "a\r\r\nb\r\nc\r\r\n"),
        ("cjk_trailing_lf", "中文\n"),
        ("cjk_double_crlf", "中文\r\n\r\nabc"),
    ];

    let cell = ts_stream.ascii_line_with(mono_frac, 1.0, false, &[]).expect("mono ascii").widest;
    let exact_10 = (0..10).fold(0.0_f32, |acc, _| acc + cell);
    let widths = [
        None,
        Some(0.0),
        Some(f32::from_bits(exact_10.to_bits() - 1)),
        Some(exact_10),
        Some(120.0),
        Some(245.5),
        Some(f32::INFINITY),
    ];

    for (label, doc) in edge_docs {
        for style in [mono_frac, mono_third, mono_tracked, sans] {
            for &w in &widths {
                let opts = RichLayoutOptions::new().direction(Direction::Ltr);
                assert_stream_metrics_zero_ulp(
                    &mut ts_stream,
                    &mut ts_ref,
                    doc,
                    style,
                    w,
                    opts,
                    false,
                    &format!("{label} w={w:?} lh={}", style.line_height),
                );
            }
        }
    }

    for wrap_anywhere in [false, true] {
        for tab_cols in [1u8, 4, 8] {
            for dir in [Direction::Ltr, Direction::Auto, Direction::Rtl] {
                for &w in &[None, Some(0.0), Some(140.0), Some(280.0)] {
                    let mut opts = RichLayoutOptions::new()
                        .direction(dir)
                        .mono_tab_columns(NonZeroU8::new(tab_cols).unwrap());
                    if wrap_anywhere {
                        opts = opts.wrap_anywhere();
                    }
                    assert_stream_metrics_zero_ulp(
                        &mut ts_stream,
                        &mut ts_ref,
                        &hybrid,
                        mono_frac,
                        w,
                        opts,
                        false,
                        &format!("hybrid wa={wrap_anywhere} tab={tab_cols} dir={dir:?} w={w:?}"),
                    );
                }
            }
        }
    }

    let fm = RichLayoutOptions::new()
        .direction(Direction::Ltr)
        .line_height_mode(LineHeightMode::FontMetrics);
    let bo = RichLayoutOptions::new().direction(Direction::Ltr).byte_order(true);
    for (tag, opts) in [("font_metrics", fm), ("byte_order", bo)] {
        assert_stream_metrics_zero_ulp(&mut ts_stream, &mut ts_ref, &hybrid, mono_frac, Some(180.0), opts, false, tag);
    }

    // Tracked tabs at the exact `f32` rounding boundary (39.5 vs 39.500004 in IBM Plex Mono 13 px,
    // tracking 0.1, 4-col tabs) must fall back to chunked shaping for 0-ULP wrap parity.
    let tracked_tab_style = TextStyle::new(13.0, 400.0).mono().tracking(0.1);
    let tracked_tab_opts = RichLayoutOptions::new()
        .direction(Direction::Ltr)
        .mono_tab_columns(NonZeroU8::new(4).unwrap());
    for (label, doc) in [("single", "\tX"), ("multiline", "a\n\tX\nb")] {
        for &w in &[Some(39.5), None] {
            assert_stream_metrics_zero_ulp(
                &mut ts_stream,
                &mut ts_ref,
                doc,
                tracked_tab_style,
                w,
                tracked_tab_opts,
                false,
                &format!("tracked_tab_{label}_w={w:?}"),
            );
        }
    }
}

#[test]
fn stream_line_metrics_25k_shape_budget_and_secure_isolation() {
    let style = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    let opts = RichLayoutOptions::new().direction(Direction::Ltr);

    let mut doc = String::with_capacity(25_000 * 64);
    for i in 0..25_000 {
        match i % 5 {
            0 => doc.push_str(&format!("\\section{{Chapter {i:05}: Streaming ASCII Wrap Analysis}}\n")),
            1 => doc.push_str(&format!("\tlet value_{i:05} = compute_metric(alpha, beta, gamma);\n")),
            2 => doc.push_str(&format!("// comment line {i:05} with enough tokens to wrap across narrow panes\r\n")),
            3 => doc.push('\n'),
            _ => doc.push_str(&format!("item_{i:05} = {{\"key\": \"val_{i}\", \"ok\": true}}\n")),
        }
    }

    let mut ts = local_text_system();
    let cold_rows = collect_stream_metrics(&mut ts, &doc, style, Some(320.0), opts, false);
    assert!(cold_rows.len() > 25_000, "25k fixture must produce wrapped visual rows");
    assert!(ts.shaped <= 2, "cold 25k stream must only shape AsciiLine probe (<= 2), got {}", ts.shaped);
    assert!(!ts.layouts.has_ephemeral());
    assert!(!ts.engine_scratch.is_oversized());
    assert_eq!(ts.layouts.recycled_bytes(), 0);
    assert_eq!(ts.cached_layout_count(), 0);

    let after_cold = ts.shaped;
    for w in [Some(320.0), Some(480.0), None] {
        let rows = collect_stream_metrics(&mut ts, &doc, style, w, opts, false);
        assert!(rows.len() >= 25_001);
        assert_eq!(ts.shaped, after_cold, "warm 25k stream at w={w:?} must perform 0 shapes");
    }
    let heights = collect_streaming(&mut ts, &doc, style, Some(320.0), opts, false);
    assert_eq!(heights.len(), cold_rows.len());
    assert_eq!(ts.shaped, after_cold, "warm measure_line_heights_with must perform 0 shapes");

    // 10 contiguous non-ASCII lines coalesce into exactly 1 fallback shaping call.
    let mut hybrid = doc.clone();
    for i in 0..10 {
        hybrid.push_str(&format!("日本語 fallback line {i}\n"));
    }
    hybrid.push_str("final_ascii_line\n");
    let _ = collect_stream_metrics(&mut ts, &hybrid, style, Some(320.0), opts, false);
    assert_eq!(ts.shaped, after_cold + 1, "10 contiguous CJK lines must coalesce into 1 fallback shape");

    // secure = true must bypass AsciiLine (leaving `ts_sec.ascii` empty) while staying 0-ULP clean.
    let secret = format!("{}{}", "secret_ascii_row_0123456789\n".repeat(600), "s".repeat(20_000));
    let mut ts_sec = local_text_system();
    let mut ts_ref = local_text_system();
    assert_stream_metrics_zero_ulp(&mut ts_sec, &mut ts_ref, &secret, style, Some(220.0), opts, true, "secure_25k");
    assert!(ts_sec.ascii.is_empty(), "secure = true must never populate TextSystem::ascii");
    assert!(ts_sec.shaped > 0, "secure = true must shape chunks via Keep::Secret");
}

#[test]
fn custom_width_wrap_enforces_finite_width_contract() {
    use crate::{PlainWrap, TextWidth};

    for wrap_anywhere in [false, true] {
        let wrap = if wrap_anywhere { PlainWrap::Anywhere } else { PlainWrap::Word };
        assert_eq!(super::custom_width_wrap(None, wrap_anywhere), (TextWidth::MaxContent, PlainWrap::NoWrap));
        assert_eq!(super::custom_width_wrap(Some(f32::INFINITY), wrap_anywhere), (TextWidth::MaxContent, PlainWrap::NoWrap));
        for min_w in [0.0, -0.0, -1.0, f32::NEG_INFINITY, f32::NAN] {
            assert_eq!(super::custom_width_wrap(Some(min_w), wrap_anywhere), (TextWidth::MinContent, wrap));
        }
        assert_eq!(super::custom_width_wrap(Some(120.0), wrap_anywhere), (TextWidth::AtMost(120.0), wrap));
    }
}
