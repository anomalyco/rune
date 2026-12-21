#![forbid(unsafe_code)]

use std::rc::Rc;

use rune_core::color::Color;

use super::{
    BREAK_INTERVAL_MARGIN, INTERVAL_SETS, INTERVAL_WAYS, IntervalTable, compute_break_interval,
};
use crate::{
    Alignment, BrokenParagraph, Family, HangingIndent, LineLayout, PositionedItem,
    RichLayoutOptions, Span, SpanStyle, TextInput, TextStyle, TextSystem,
};

/// Every line's byte range and metrics (including `trailing_whitespace` / `hanging_advance`),
/// plus every glyph run and inline box with its exact bit-level position.
fn geometry(layout: &BrokenParagraph) -> Vec<Vec<u32>> {
    let mut out = vec![vec![
        layout.full_width().to_bits(),
        layout.width().to_bits(),
        layout.height().to_bits(),
        layout.len() as u32,
    ]];
    for line in layout.lines() {
        let m = line.metrics();
        let r = line.text_range();
        out.push(vec![
            r.start as u32,
            r.end as u32,
            line.break_reason() as u32,
            m.offset.to_bits(),
            m.indent.to_bits(),
            m.baseline.to_bits(),
            m.advance.to_bits(),
            m.trailing_whitespace.to_bits(),
            m.inline_min_coord.to_bits(),
        ]);
        for item in line.items() {
            match item {
                PositionedItem::GlyphRun(run) => {
                    let mut g = vec![
                        run.run().font().index,
                        run.run().font_size().to_bits(),
                        run.baseline().to_bits(),
                        run.offset().to_bits(),
                    ];
                    g.extend(
                        run.positioned_glyphs()
                            .flat_map(|p| [p.id, p.x.to_bits(), p.y.to_bits()]),
                    );
                    out.push(g);
                }
                PositionedItem::InlineBox(b) => {
                    out.push(vec![b.id as u32, b.x.to_bits(), b.y.to_bits()]);
                }
            }
        }
    }
    out
}

fn assert_cold_parity(
    warm: &BrokenParagraph,
    cold: &mut TextSystem,
    spec: &TextInput<'_>,
    scale: f32,
    width: Option<f32>,
    align: Alignment,
    label: &str,
) {
    cold.layouts.clear();
    cold.shape_index.clear();
    let fresh = cold.layout_for_spec(spec, scale, width, align);
    let a = geometry(warm);
    let b = geometry(&fresh);
    if a != b {
        let diff = a.iter().zip(&b).position(|(x, y)| x != y);
        panic!(
            "{label} at {width:?}: diverged at row {diff:?} (warm {} rows vs fresh {} rows): {:?} vs {:?}",
            a.len(),
            b.len(),
            diff.map(|i| &a[i]),
            diff.map(|i| &b[i]),
        );
    }
}

#[test]
fn interval_table_deduplicates_evicts_round_robin_and_rejects_invalid() {
    let mut table = IntervalTable::new();
    assert!(table.heap_bytes() >= INTERVAL_SETS * INTERVAL_WAYS * 16 + INTERVAL_SETS);

    // Key 0 and malformed bounds are ignored.
    table.insert(0, 10.0, 20.0);
    table.insert(1, 20.0, 10.0);
    table.insert(2, f32::NAN, 20.0);
    table.insert(3, 10.0, f32::INFINITY);
    for k in 0..=3u64 {
        assert!(!table.contains(k, 15.0));
    }

    // Build 5 distinct keys that map to set 0 (`key ^ (key >> 16)` low 9 bits == 0).
    let keys: Vec<u64> = (1..=5u64).map(|i| i << 25).collect();
    for (i, &k) in keys[..INTERVAL_WAYS].iter().enumerate() {
        assert_eq!(IntervalTable::set_index(k), 0);
        let base = 100.0 + (i as f32) * 10.0;
        table.insert(k, base, base + 5.0);
    }
    // Duplicate key updates in place without evicting any sibling in the 4-way set.
    for _ in 0..8 {
        table.insert(keys[0], 101.0, 104.0);
    }
    assert_eq!(table.get(keys[0]), Some((101.0, 104.0)));
    for &k in &keys[1..INTERVAL_WAYS] {
        assert!(table.get(k).is_some(), "duplicate insert evicted sibling key {k}");
    }
    // Boundary membership and invalid probe widths.
    assert!(!table.contains(keys[0], 101.0_f32.next_down()));
    assert!(table.contains(keys[0], 101.0));
    assert!(table.contains(keys[0], 104.0));
    assert!(!table.contains(keys[0], 104.0_f32.next_up()));
    assert!(!table.contains(keys[0], 0.0));
    assert!(!table.contains(keys[0], -10.0));
    assert!(!table.contains(keys[0], f32::NAN));
    assert!(!table.contains(keys[0], f32::INFINITY));

    // A 5th distinct key evicts way 0 (`keys[0]`) and leaves the other 3 intact.
    table.insert(keys[4], 200.0, 210.0);
    assert!(table.get(keys[0]).is_none());
    assert_eq!(table.get(keys[4]), Some((200.0, 210.0)));
    for &k in &keys[1..INTERVAL_WAYS] {
        assert!(table.get(k).is_some());
    }
}

fn find_interval_width(
    text: &str,
    style: TextStyle,
    start: f32,
    min_span: f32,
) -> (f32, f32, f32) {
    let mut probe = TextSystem::default();
    for step in 0..40u32 {
        let w = start + (step as f32) * 3.0;
        let bp = probe.layout_rich(text, &[], style, 1.0, Some(w));
        if bp.len() >= 2
            && let Some((lo, hi)) = compute_break_interval(&bp, text, false)
            && hi - lo > min_span
        {
            return (w, lo, hi);
        }
    }
    panic!("no multi-line interval found for {text:?} starting at {start}");
}

#[test]
fn cold_and_rebroken_boundaries_reuse_exact_rc_and_layout_id_inside_interval() {
    let mut ts = TextSystem::default();
    let mut cold = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let text = "Greedy multi-line break-width intervals reuse identical wrapped paragraphs without re-breaking across small resizes.";
    let spec = TextInput::plain(text, &[], style);

    // Cold shape records an interval immediately on frame 1.
    let (w0, _, _) = find_interval_width(text, style, 220.0, 1.0);
    let base = ts.layout_rich(text, &[], style, 1.0, Some(w0));
    assert!(base.len() >= 2);
    let base_id = ts.layout_id(&base).expect("layout_id stamped");
    let (lo, hi) = compute_break_interval(&base, text, false).expect("valid interval");
    assert!(lo <= w0 && w0 <= hi);
    assert!(hi - lo > 1.0, "expected non-trivial interval width: [{lo}, {hi}]");
    assert!(ts.fits_cached_width(&base, lo));
    assert!(ts.fits_cached_width(&base, hi));
    assert!(!ts.fits_cached_width(&base, lo - 0.02));
    assert!(!ts.fits_cached_width(&base, hi + 0.02));
    assert!(!ts.fits_cached_width(&base, 0.0));
    assert!(!ts.fits_cached_width(&base, -1.0));
    assert!(!ts.fits_cached_width(&base, f32::NAN));
    assert!(!ts.fits_cached_width(&base, f32::INFINITY));

    // A cloned BrokenParagraph drops `cache_key` and never reports a cached-width hit.
    let cloned = (*base).clone();
    assert!(!ts.fits_cached_width(&cloned, w0));

    let (shaped0, rebroken0) = (ts.shaped, ts.rebroken);
    let cached0 = ts.cached_layout_count();
    let mid = (lo + hi) * 0.5;
    for w in [lo, mid, hi, (lo + mid) * 0.5] {
        ts.end_commit();
        let got = ts.layout_rich(text, &[], style, 1.0, Some(w));
        assert!(Rc::ptr_eq(&got, &base), "width {w} in [{lo}, {hi}] must reuse exact Rc");
        assert_eq!(ts.layout_id(&got), Some(base_id), "width {w} must preserve LayoutId");
        assert_eq!((ts.shaped, ts.rebroken), (shaped0, rebroken0));
        assert_eq!(ts.cached_layout_count(), cached0);
        assert_cold_parity(&got, &mut cold, &spec, 1.0, Some(w), Alignment::Start, "inside");
    }

    // Crossing just below `lo` rebreaks (never reshapes), matches cold parity, and records a new interval.
    ts.end_commit();
    let outside_lo = (lo - 0.02).max(1.0);
    let after_lo = ts.layout_rich(text, &[], style, 1.0, Some(outside_lo));
    assert!(!Rc::ptr_eq(&after_lo, &base));
    assert_eq!(ts.shaped, shaped0);
    assert_eq!(ts.rebroken, rebroken0 + 1);
    assert_cold_parity(&after_lo, &mut cold, &spec, 1.0, Some(outside_lo), Alignment::Start, "outside_lo");

    // Crossing just above `hi` also misses and rebreaks cleanly.
    let mut ts2 = TextSystem::default();
    let base2 = ts2.layout_rich(text, &[], style, 1.0, Some(w0));
    let (_, hi2) = compute_break_interval(&base2, text, false).expect("valid interval");
    let r2 = ts2.rebroken;
    let outside_hi = hi2 + 0.02;
    let after_hi = ts2.layout_rich(text, &[], style, 1.0, Some(outside_hi));
    assert!(!Rc::ptr_eq(&after_hi, &base2));
    assert_eq!(ts2.rebroken, r2 + 1);
    assert_cold_parity(&after_hi, &mut cold, &spec, 1.0, Some(outside_hi), Alignment::Start, "outside_hi");
}

#[test]
fn unsupported_layouts_and_modes_fail_closed() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let para = "This paragraph is comfortably long enough to wrap onto several distinct lines at narrow widths.";

    // Alignment::Center / End / Justify must never reuse or record intervals.
    for align in [Alignment::Center, Alignment::End, Alignment::Justify] {
        let mut ts = TextSystem::default();
        let a = ts.layout_aligned(para, &[], style, 1.0, Some(200.0), align);
        assert!(a.len() >= 2);
        assert!(compute_break_interval(&a, para, false).is_none(), "{align:?} rejected");
        assert!(!ts.fits_cached_width(&a, 200.0));
        let r0 = ts.rebroken;
        let b = ts.layout_aligned(para, &[], style, 1.0, Some(201.0), align);
        assert!(!Rc::ptr_eq(&a, &b));
        assert_eq!(ts.rebroken, r0 + 1);
    }

    // RTL and embedded bidi paragraphs fail closed.
    let rtl = "مرحبا بالعالم هذا نص عربي طويل يلتف عبر عدة أسطر عند العرض الضيق مع كلمات إضافية كثيرة";
    {
        let mut ts = TextSystem::default();
        let l = ts.layout_rich(rtl, &[], style, 1.0, Some(160.0));
        assert!(compute_break_interval(&l, rtl, false).is_none());
        assert!(!ts.fits_cached_width(&l, 160.0));
    }
    let mixed_bidi = "English lead text followed by مرحبا بالعالم embedded right to left run and trailing words.";
    {
        let mut ts = TextSystem::default();
        let l = ts.layout_rich(mixed_bidi, &[], style, 1.0, Some(180.0));
        assert!(l.len() >= 2);
        assert!(compute_break_interval(&l, mixed_bidi, false).is_none());
    }

    // `pretty = true` rejected for multi-line intervals.
    {
        let mut ts = TextSystem::default();
        let mut spec = TextInput::plain(para, &[], style);
        spec.pretty = true;
        let l = ts.layout_for_spec(&spec, 1.0, Some(200.0), Alignment::Start);
        assert!(l.len() >= 2);
        assert!(!ts.fits_cached_width(&l, 200.0));
    }

    // `text_indent`, `hanging_indent`, `line_layouts`, `no_wrap_ranges`, and hard `\n` / `\r` / U+2028.
    {
        let mut ts = TextSystem::default();
        let mut s_ind = TextInput::plain(para, &[], style);
        s_ind.text_indent = 16.0;
        let l = ts.layout_for_spec(&s_ind, 1.0, Some(200.0), Alignment::Start);
        assert!(compute_break_interval(&l, para, false).is_none());
        assert!(!ts.fits_cached_width(&l, 200.0));

        let mut s_hang = TextInput::plain(para, &[], style);
        s_hang.hanging_indent = HangingIndent::Points(12.0);
        let l = ts.layout_for_spec(&s_hang, 1.0, Some(200.0), Alignment::Start);
        assert!(compute_break_interval(&l, para, false).is_none());
        assert!(!ts.fits_cached_width(&l, 200.0));

        let lls = [LineLayout { first_line_x: 10.0, wrap_x: 0.0, nowrap: false }];
        let mut s_ll = TextInput::plain(para, &[], style);
        s_ll.line_layouts = &lls;
        let l = ts.layout_for_spec(&s_ll, 1.0, Some(200.0), Alignment::Start);
        assert!(compute_break_interval(&l, para, false).is_none());
        assert!(!ts.fits_cached_width(&l, 200.0));

        let nw = [(0u32, 14u32)];
        let mut s_nw = TextInput::plain(para, &[], style);
        s_nw.no_wrap_ranges = &nw;
        let l = ts.layout_for_spec(&s_nw, 1.0, Some(200.0), Alignment::Start);
        assert!(compute_break_interval(&l, para, false).is_none());
        assert!(!ts.fits_cached_width(&l, 200.0));

        for br in ["alpha beta\ngamma delta", "alpha beta\rgamma delta", "alpha beta\u{2028}gamma delta"] {
            let l = ts.layout_rich(br, &[], style, 1.0, Some(300.0));
            assert!(compute_break_interval(&l, br, false).is_none(), "hard break {br:?} rejected");
        }
    }

    // `max_width = None` and `Some(0.0)` and single-line layouts return `None`.
    {
        let mut ts = TextSystem::default();
        let none_l = ts.layout_rich(para, &[], style, 1.0, None);
        assert!(compute_break_interval(&none_l, para, false).is_none());
        let zero_l = ts.layout_rich(para, &[], style, 1.0, Some(0.0));
        assert!(compute_break_interval(&zero_l, para, false).is_none());
        assert!(!ts.fits_cached_width(&zero_l, 0.0));
        let single_l = ts.layout_rich("short line", &[], style, 1.0, Some(500.0));
        assert_eq!(single_l.len(), 1);
        assert!(compute_break_interval(&single_l, "short line", false).is_none());
    }

    // Negative-advance glyph (extreme negative `letter_spacing`) fails closed.
    {
        let mut ts = TextSystem::default();
        let styles = [SpanStyle::new(0, 2).letter_spacing(-24.0)];
        let l = ts.layout_rich_styled(
            para,
            &[],
            &styles,
            style,
            1.0,
            Some(200.0),
            RichLayoutOptions::new(),
        );
        assert!(l.len() >= 2);
        assert!(compute_break_interval(&l, para, false).is_none());
    }

    // Tampered `max_width` and `line_extras` fail closed.
    {
        let (w0, _, _) = find_interval_width(para, style, 200.0, 0.1);
        let mut ts = TextSystem::default();
        let base = ts.layout_rich(para, &[], style, 1.0, Some(w0));
        assert!(compute_break_interval(&base, para, false).is_some());
        for bad_w in [None, Some(0.0), Some(-5.0), Some(f32::NAN), Some(f32::INFINITY)] {
            let mut copy = (*base).clone();
            copy.max_width = bad_w;
            assert!(compute_break_interval(&copy, para, false).is_none());
        }
        if !base.line_extras.is_empty() {
            let mut copy = (*base).clone();
            copy.line_extras[0].inline_max_coord = 999.0;
            assert!(compute_break_interval(&copy, para, false).is_none());
            copy.line_extras[0].inline_max_coord = w0;
            copy.line_extras[0].offset = 1.0;
            assert!(compute_break_interval(&copy, para, false).is_none());
            copy.line_extras[0].offset = 0.0;
            copy.line_extras[0].justify_per_gap = 0.5;
            assert!(compute_break_interval(&copy, para, false).is_none());
        }
    }
}

#[test]
fn last_line_trailing_whitespace_preserves_exact_hanging_advance() {
    let mut ts = TextSystem::default();
    let mut cold = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let text = "alpha beta gamma delta epsilon zeta eta theta iota          ";
    let spec = TextInput::plain(text, &[], style);
    let mut saw_hanging = false;
    for wi in (100..=260).rev().chain(101..=260) {
        let w = wi as f32;
        let got = ts.layout_rich(text, &[], style, 1.0, Some(w));
        assert_cold_parity(&got, &mut cold, &spec, 1.0, Some(w), Alignment::Start, "trail");
        if got.len() >= 2 {
            let last = got.get(got.len() - 1).unwrap().metrics();
            if last.trailing_whitespace > 0.0 && last.advance > w {
                saw_hanging = true;
                assert!(
                    compute_break_interval(&got, text, false).is_none(),
                    "overflowing trailing spaces on last line at w={w} must fail closed",
                );
            }
        }
    }
    assert!(saw_hanging, "sweep must exercise overflowing trailing whitespace on the last line");
}

#[test]
fn one_pt_sweep_matches_cold_text_system_across_rich_paragraphs() {
    let body = TextStyle::new(14.0, 400.0).lh(20.0);
    let mono = TextStyle::new(13.0, 400.0).lh(19.0).family(Family::Mono);
    let link_color = Color::srgba_u8(0x3b, 0x82, 0xf6, 0xff);
    let code_bg = Color::srgba_u8(0x22, 0x26, 0x2e, 0xff);

    struct RichCase {
        name: &'static str,
        text: String,
        spans: Vec<Span>,
        style: TextStyle,
        scale: f32,
        wrap_anywhere: bool,
        lo_w: i32,
        hi_w: i32,
    }

    let rich = "The quick brown fox finds difficult waffle flights and calls \u{200B}\u{202F}compute_break_interval\u{202F}\u{200B} inside a link_target while bold and italic runs flow past inline code.";
    let at = |s: &str, needle: &str| {
        let i = s.find(needle).unwrap();
        (i, i + needle.len())
    };
    let (code_s, code_e) = at(rich, "\u{200B}\u{202F}compute_break_interval\u{202F}\u{200B}");
    let (link_s, link_e) = at(rich, "link_target");
    let (bold_s, bold_e) = at(rich, "bold");
    let (ital_s, ital_e) = at(rich, "italic");
    let mut rich_spans = vec![
        Span::new(code_s, code_e).mono().size(12.5).bg(code_bg, 3.0),
        Span::new(link_s, link_e).color(link_color).underline(link_color),
        Span::new(bold_s, bold_e).bold(),
        Span::new(ital_s, ital_e).italic(),
    ];
    rich_spans.sort_by_key(|s| s.start);

    // Split an `fi` ligature across two color spans.
    let lig = "Official office figure workflow confirms affine profile efficiency across wrapping lines and narrow columns.";
    let fi = lig.find("figure").unwrap();
    let lig_spans = vec![
        Span::new(fi, fi + 1).color(Color::WHITE),
        Span::new(fi + 1, fi + 6).color(Color::BLACK),
    ];

    let mut cases = vec![
        RichCase {
            name: "plain_prose",
            text: "Plain proportional prose wraps naturally across many widths and should skip almost every rebreak on a one-point resize drag.".into(),
            spans: Vec::new(),
            style: body,
            scale: 1.0,
            wrap_anywhere: false,
            lo_w: 180,
            hi_w: 260,
        },
        RichCase {
            name: "rich_markdown_code_links",
            text: rich.into(),
            spans: rich_spans,
            style: body,
            scale: 2.0,
            wrap_anywhere: false,
            lo_w: 390,
            hi_w: 470,
        },
        RichCase {
            name: "split_ligature",
            text: lig.into(),
            spans: lig_spans,
            style: body,
            scale: 1.0,
            wrap_anywhere: false,
            lo_w: 170,
            hi_w: 240,
        },
        RichCase {
            name: "wrap_anywhere_url",
            text: "Lead words before https://example.com/a/very/long/unbreakable/identifier/segment/end and trailing words.".into(),
            spans: Vec::new(),
            style: body,
            scale: 1.0,
            wrap_anywhere: true,
            lo_w: 120,
            hi_w: 190,
        },
        RichCase {
            name: "overflowing_single_word",
            text: "Short supercalifragilisticexpialidociousunbreakabletoken tail words after overflow.".into(),
            spans: Vec::new(),
            style: body,
            scale: 1.0,
            wrap_anywhere: false,
            lo_w: 100,
            hi_w: 170,
        },
        RichCase {
            name: "mono_with_tabs_and_trailing_ws",
            text: "alpha\tbeta\tgamma delta epsilon zeta eta theta iota kappa   ".into(),
            spans: Vec::new(),
            style: mono,
            scale: 1.0,
            wrap_anywhere: false,
            lo_w: 150,
            hi_w: 220,
        },
        RichCase {
            name: "cjk_mixed_inline",
            text: "Mixed 中文字符和日本語のテキスト alongside Latin words and \u{200B}zero-width\u{200B} breaks for resize parity.".into(),
            spans: Vec::new(),
            style: body,
            scale: 1.0,
            wrap_anywhere: false,
            lo_w: 160,
            hi_w: 210,
        },
    ];

    // Add 45 varied synthetic paragraphs so the sweep exercises >50 distinct fixtures.
    let vocab = [
        "alpha", "beta", "figure", "official", "stream", "layout", "buffer", "cache", "window",
        "resize", "interval", "token", "render", "glyph", "paragraph", "column", "width", "margin",
        "inline", "wrap", "node", "frame", "delta", "delta_x", "x", "a", "superlongwordsegment",
    ];
    for i in 0..45usize {
        let mut s = String::new();
        let words = 14 + (i % 10);
        for j in 0..words {
            if j > 0 {
                if (i + j) % 11 == 0 {
                    s.push('\u{00A0}');
                } else {
                    s.push(' ');
                }
            }
            if (i + j) % 9 == 0 {
                s.push_str("\u{200B}\u{202F}");
                s.push_str(vocab[(i * 7 + j * 3) % vocab.len()]);
                s.push_str("\u{202F}\u{200B}");
            } else {
                s.push_str(vocab[(i * 5 + j * 13) % vocab.len()]);
            }
        }
        if i % 7 == 0 {
            s.push_str("   ");
        }
        cases.push(RichCase {
            name: "synthetic",
            text: s,
            spans: Vec::new(),
            style: if i % 6 == 0 { mono } else { body },
            scale: if i % 5 == 0 { 1.5 } else { 1.0 },
            wrap_anywhere: i % 8 == 0,
            lo_w: 155,
            hi_w: 175,
        });
    }

    let mut cold = TextSystem::default();
    let mut total_steps = 0usize;
    let mut total_rebreaks = 0usize;
    for (idx, c) in cases.iter().enumerate() {
        let mut ts = TextSystem::default();
        let mut spec = TextInput::plain(&c.text, &c.spans, c.style);
        spec.wrap_anywhere = c.wrap_anywhere;
        let label = format!("case[{idx}:{}]", c.name);
        let r0 = ts.rebroken;
        for w in (c.lo_w..=c.hi_w).rev().chain((c.lo_w + 1)..=c.hi_w) {
            ts.end_commit();
            let got = ts.layout_for_spec(&spec, c.scale, Some(w as f32), Alignment::Start);
            assert_cold_parity(&got, &mut cold, &spec, c.scale, Some(w as f32), Alignment::Start, &label);
            total_steps += 1;
        }
        assert_eq!(ts.shaped, 1, "{label}: must shape only once across sweep");
        total_rebreaks += (ts.rebroken - r0) as usize;
    }
    assert!(
        total_rebreaks * 2 < total_steps,
        "expected interval cache to skip >50% of 1 pt sweep rebreaks (rebreaks={total_rebreaks}, steps={total_steps})",
    );
}

#[test]
fn hints_clear_rest_and_font_epoch_invalidation_drain_to_zero() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let text = "Long paragraph whose interval table is allocated lazily on the first multi-line wrap and drained on rest.";

    // Single-line layout must NOT allocate the interval table.
    let _single = ts.layout_rich("short", &[], style, 1.0, Some(400.0));
    assert!(!ts.layouts.has_hints(), "single-line layout must leave LayoutHints unallocated");

    // Multi-line layout allocates the interval table lazily and reports non-zero lease bytes.
    let (w0, _, _) = find_interval_width(text, style, 180.0, 0.1);
    let base = ts.layout_rich(text, &[], style, 1.0, Some(w0));
    assert!(base.len() >= 2);
    assert!(ts.layouts.has_hints());
    let lease_bytes = ts.layouts.hints.as_ref().expect("hints").lease.bytes();
    assert!(lease_bytes >= INTERVAL_SETS * INTERVAL_WAYS * 16);
    assert!(ts.fits_cached_width(&base, w0));
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.layouts.gauge_bytes(),
            ts.layouts.total_bytes() as usize + ts.layouts.map_bytes(),
            "LayoutHints intervals must charge CACHES_GAUGE, not LAYOUTS_GAUGE",
        );
        assert!(super::super::CACHES_GAUGE.get() >= lease_bytes as i64);
    }

    // `clear_hints()` drops `LayoutHints` (and therefore the interval table) back to 0 B.
    ts.layouts.clear_hints();
    assert!(!ts.layouts.has_hints());
    assert!(!ts.fits_cached_width(&base, w0));

    // Re-populate via rebreak, then verify `rest()` drains `LayoutHints` back to 0 B.
    let (w1, _, _) = find_interval_width(text, style, w0 + 40.0, 0.1);
    let rebroken = ts.layout_rich(text, &[], style, 1.0, Some(w1));
    assert!(rebroken.len() >= 2);
    assert!(ts.layouts.has_hints());
    assert!(ts.fits_cached_width(&rebroken, w1));
    ts.end_commit();
    ts.rest();
    assert!(!ts.layouts.has_hints(), "rest() must drain LayoutHints to 0 B");
    assert!(!ts.fits_cached_width(&rebroken, w1));
    drop(base);
    drop(rebroken);
    ts.end_commit();
    ts.rest();

    // `drop_shaped()` / `Cache::clear()` (font-epoch bump) invalidates all recorded intervals.
    let fresh = ts.layout_rich(text, &[], style, 1.0, Some(w0));
    assert!(ts.fits_cached_width(&fresh, w0));
    ts.drop_shaped();
    assert!(!ts.layouts.has_hints());
    assert!(!ts.fits_cached_width(&fresh, w0));

    // Direct `Cache::clear()` also drops hints.
    let fresh2 = ts.layout_rich(text, &[], style, 1.0, Some(w0));
    assert!(ts.fits_cached_width(&fresh2, w0));
    ts.layouts.clear();
    assert!(!ts.layouts.has_hints());
    assert!(!ts.fits_cached_width(&fresh2, w0));

    // Confirm margin constant stays aligned with `SINGLE_LINE_MARGIN`.
    assert_eq!(BREAK_INTERVAL_MARGIN, 1.0 / 64.0);
}

#[test]
fn all_ltr_bidi_isolate_spans_admit_interval_and_match_cold() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let text = "Use \u{2066}compute_break_interval\u{2069} with \u{2066}LayoutHints\u{2069} to avoid re-breaking \u{2066}inline_code\u{2069} prose across repeated single-point width changes during live pane resizing.";
    let (w0, lo, hi) = find_interval_width(text, style, 220.0, 0.25);
    let first = ts.layout_rich(text, &[], style, 1.0, Some(w0));
    assert!(!first.shaped.isolate_events.is_empty(), "expected isolate events from U+2066/U+2069");
    assert!(ts.fits_cached_width(&first, w0), "all-LTR isolate paragraph must record an interval");
    assert!(lo <= w0 && w0 <= hi);
    let mut cold = TextSystem::default();
    for w in [lo, w0, hi] {
        let got = ts.layout_rich(text, &[], style, 1.0, Some(w));
        assert!(std::rc::Rc::ptr_eq(&got, &first), "expected interval reuse at w={w}");
        let exp = cold.layout_rich(text, &[], style, 1.0, Some(w));
        assert_eq!(got.len(), exp.len(), "w={w}");
        assert_eq!(got.width().to_bits(), exp.width().to_bits(), "w={w}");
    }
}
