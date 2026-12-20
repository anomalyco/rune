use super::*;

const TOKEN: &str = "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const WORDS: &str = "a plain sentence that wraps at spaces across a few short lines";

fn lines(l: &BrokenParagraph) -> Vec<std::ops::Range<usize>> {
    l.lines().map(|line| line.text_range()).collect()
}

#[test]
fn wrap_anywhere_breaks_an_unbroken_word_inside_the_width() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let (scale, max_w) = (2.0, 160.0 * 2.0);
    let clipped = ts.layout_rich(TOKEN, &[], style, scale, Some(max_w));
    assert_eq!(clipped.len(), 1, "without wrap-anywhere the token stays on one line");
    assert!(clipped.full_width() > max_w);

    let spans = [Span::new(0, 6).bold()];
    let opts = RichLayoutOptions::new().wrap_anywhere();
    let wrapped = ts.layout_rich_with(TOKEN, &spans, style, scale, Some(max_w), opts);
    assert!(wrapped.len() >= 3, "the token wraps over several lines (got {})", wrapped.len());
    for line in wrapped.lines() {
        assert!(line.metrics().advance <= max_w + 0.5, "line {:?} fits {max_w}", line.text_range());
    }
    let r = lines(&wrapped);
    assert_eq!((r[0].start, r.last().unwrap().end), (0, TOKEN.len()));
    assert!(r.windows(2).all(|w| w[0].end == w[1].start), "lines cover the token without gaps");
}

#[test]
fn wrap_anywhere_keeps_word_breaks_and_defaults_match_layout_rich() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let plain = ts.layout_rich(WORDS, &[], style, 2.0, Some(240.0));
    let anywhere = ts.layout_rich_with(WORDS, &[], style, 2.0, Some(240.0), RichLayoutOptions::new().wrap_anywhere());
    assert!(plain.len() > 1);
    assert_eq!(lines(&plain), lines(&anywhere), "words that fit break at spaces either way");

    let default = ts.layout_rich_with(WORDS, &[], style, 2.0, Some(240.0), RichLayoutOptions::default());
    assert!(Rc::ptr_eq(&plain, &default), "default options share the layout_rich cache entry");
    let aligned = ts.layout_aligned(WORDS, &[], style, 2.0, Some(240.0), Alignment::Center);
    let with = ts.layout_rich_with(WORDS, &[], style, 2.0, Some(240.0), RichLayoutOptions::new().align(Alignment::Center));
    assert!(Rc::ptr_eq(&aligned, &with), "align matches layout_aligned");
}

fn reference_mono_tab_widening(
    ts: &mut TextSystem,
    tabs: &[(usize, u32)],
    spans: &[Span],
    style: TextStyle,
    scale: f32,
) -> Vec<(std::ops::Range<usize>, f32)> {
    let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
    let default_family = if mono_style { style.family } else { Family::Mono };
    let mut widen: Vec<(std::ops::Range<usize>, f32)> = Vec::new();
    for &(at, columns) in tabs {
        if columns <= 1 {
            continue;
        }
        let (mut sz, mut wt, mut it) = (style.size, style.weight, style.italic);
        for s in spans {
            if (s.start as usize) <= at && at < s.end as usize {
                if let Some(v) = s.size { sz = v; }
                if let Some(v) = s.weight { wt = v; }
                if s.italic { it = true; }
            }
        }
        let probe = TextStyle { family: default_family, size: sz, weight: wt, italic: it, ..style };
        let l = ts.layout_rich(" ", &[], probe, scale, None);
        let col_pt = BrokenParagraph::cluster_at_byte(&l, 0).map_or(0.0, |c| c.advance() / scale);
        if col_pt <= 0.0 {
            continue;
        }
        let add = (columns - 1) as f32 * col_pt;
        match widen.last_mut() {
            Some((r, last_add)) if r.end == at && (*last_add - add).abs() < 1e-4 => r.end = at + 1,
            _ => widen.push((at..at + 1, add)),
        }
    }
    widen
}

#[test]
fn mono_tab_widening_scans_spans_linearly_and_preserves_overlap_precedence() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;

    // 1. Many disjoint mono spans on a tabbed line must not scan all spans per tab.
    let n = 600usize;
    let text = "A\t".repeat(n);
    let spans: Vec<Span> = (0..n).map(|i| Span::new(i * 2, i * 2 + 2).mono().size(12.0)).collect();
    let tabs = mono_tab_stops(&text, &spans, false, DEFAULT_MONO_TAB_COLUMNS);
    assert_eq!(tabs.len(), n);
    let _ = super::super::span_map::take_span_scan_steps();
    let got = ts.mono_tab_widening(&tabs, &spans, style, scale);
    let steps = super::super::span_map::take_span_scan_steps();
    assert_eq!(got.len(), n);
    assert!(
        steps <= (tabs.len() + spans.len()) * 6,
        "mono_tab_widening should be linear, got {steps} span steps for {} tabs and {} spans",
        tabs.len(),
        spans.len()
    );

    // 2. Overlapping and unsorted spans preserve later-wins precedence per attribute.
    let overlap_text = "a\tb\tc\td\te\t";
    let overlap_spans = vec![
        Span::new(0, overlap_text.len()).mono().size(10.0).weight(700.0),
        Span::new(6, 12).mono().size(20.0),
        Span::new(2, 10).mono().italic(),
        Span::new(0, 6).mono().weight(400.0),
    ];
    let overlap_tabs = mono_tab_stops(overlap_text, &overlap_spans, false, DEFAULT_MONO_TAB_COLUMNS);
    let expected = reference_mono_tab_widening(&mut ts, &overlap_tabs, &overlap_spans, style, scale);
    let actual = ts.mono_tab_widening(&overlap_tabs, &overlap_spans, style, scale);
    assert_eq!(actual, expected, "overlapping/unsorted spans must match brute-force tab widening");
}

#[test]
fn layout_rich_scans_spans_linearly_for_routed_and_spacing() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;

    // Alternating Latin + emoji with per-chunk spans exercises both routed mono checks and spacing scans.
    let n = 350usize;
    let chunk = "A🦀";
    let text = chunk.repeat(n);
    let stride = chunk.len();
    let spans: Vec<Span> = (0..n)
        .map(|i| {
            let s = Span::new(i * stride, (i + 1) * stride);
            if i % 2 == 0 { s.mono().size(12.0) } else { s.size(16.0) }
        })
        .collect();
    let _ = super::super::span_map::take_span_scan_steps();
    let layout = ts.layout_rich(&text, &spans, style, scale, None);
    let steps = super::super::span_map::take_span_scan_steps();
    let runs: usize = layout.lines().map(|l| l.runs().count()).sum();
    assert!(runs >= n, "expected at least {n} runs, got {runs}");
    assert!(
        steps <= (spans.len() + runs) * 16,
        "layout_rich should scan spans linearly, got {steps} steps for {} spans and {runs} runs",
        spans.len()
    );

    // Tabbed mono spans through full layout_rich (tab widening + spacing + inline fit) also stay linear.
    let tab_n = 600usize;
    let tab_text = "A\t".repeat(tab_n);
    let tab_spans: Vec<Span> = (0..tab_n).map(|i| Span::new(i * 2, i * 2 + 2).mono()).collect();
    let _ = super::super::span_map::take_span_scan_steps();
    let tab_layout = ts.layout_rich(&tab_text, &tab_spans, style, scale, None);
    let tab_steps = super::super::span_map::take_span_scan_steps();
    let tab_runs: usize = tab_layout.lines().map(|l| l.runs().count()).sum();
    assert!(
        tab_steps <= (tab_spans.len() + tab_runs) * 16,
        "tabbed layout_rich should scan spans linearly, got {tab_steps} steps for {} spans and {tab_runs} runs",
        tab_spans.len()
    );

    // Overlapping and unsorted spans lay out identically to their flattened disjoint equivalent.
    let mixed = "A🦀\tB🦀\tC";
    let raw_spans = vec![
        Span::new(0, mixed.len()).size(12.0).underline(Color::BLACK),
        Span::new(mixed.find('B').unwrap(), mixed.len()).mono().weight(700.0),
        Span::new(0, mixed.find('B').unwrap()).italic(),
    ];
    let flat_spans = flatten_spans(&raw_spans);
    let l_raw = ts.layout_rich(mixed, &raw_spans, style, scale, None);
    let l_flat = ts.layout_rich(mixed, &flat_spans, style, scale, None);
    assert!((l_raw.full_width() - l_flat.full_width()).abs() < 1e-3);
    assert!((l_raw.height() - l_flat.height()).abs() < 1e-3);
    let line_metrics = |l: &BrokenParagraph| -> Vec<(usize, f32, f32)> {
        l.lines()
            .flat_map(|line| line.runs().map(|r| (r.text_range().start, r.font_size(), r.advance())).collect::<Vec<_>>())
            .collect()
    };
    assert_eq!(line_metrics(&l_raw), line_metrics(&l_flat));
}

#[test]
fn letter_spacing_skips_bidi_and_zero_width_format_controls() {
    let mut ts = TextSystem::default();
    let base_style = TextStyle::new(13.5, 400.0).lh(20.0).family(Family::Named("Inter"));

    // All 12 Unicode bidi formatting controls plus sibling invisible zero-width format controls.
    let controls: &[(&str, char)] = &[
        ("ALM", '\u{061C}'),
        ("LRM", '\u{200E}'),
        ("RLM", '\u{200F}'),
        ("LRE", '\u{202A}'),
        ("RLE", '\u{202B}'),
        ("PDF", '\u{202C}'),
        ("LRO", '\u{202D}'),
        ("RLO", '\u{202E}'),
        ("LRI", '\u{2066}'),
        ("RLI", '\u{2067}'),
        ("FSI", '\u{2068}'),
        ("PDI", '\u{2069}'),
        ("SHY", '\u{00AD}'),
        ("ZWSP", '\u{200B}'),
        ("WJ", '\u{2060}'),
        ("FUNC", '\u{2061}'),
        ("TIMES", '\u{2062}'),
        ("SEP", '\u{2063}'),
        ("PLUS", '\u{2064}'),
        ("BOM", '\u{FEFF}'),
    ];

    for tracking in [-0.25_f32, 1.5_f32] {
        let style = TextStyle { tracking, ..base_style };
        for scale in [1.0_f32, 2.0_f32] {
            let plain = ts.layout_rich("alpha beta", &[], style, scale, None);
            let plain_w = plain.full_width();

            // Isolate pair around the line (as `El::isolate` / `ltr_units` produces).
            let isolated = "\u{2066}alpha beta\u{2069}";
            let single = ts.layout_rich(isolated, &[], style, scale, None);
            let wrapped = ts.layout_rich(isolated, &[], style, scale, Some(single.full_width()));
            assert_eq!(
                wrapped.len(),
                1,
                "isolated line must not wrap at its own measured width (tracking={tracking}, scale={scale}, full={})",
                single.full_width(),
            );
            assert!(
                (single.full_width() - plain_w).abs() < 1e-3,
                "isolate controls must not change line width (tracking={tracking}, scale={scale}): got {}, plain {plain_w}",
                single.full_width(),
            );

            // Every individual control at the end of a line must have zero advance and never
            // cause the line to wrap at its own measured width.
            for &(name, ch) in controls {
                let text = format!("alpha beta{ch}");
                let unwrapped = ts.layout_rich(&text, &[], style, scale, None);
                let at_w = ts.layout_rich(&text, &[], style, scale, Some(unwrapped.full_width()));
                assert_eq!(
                    at_w.len(),
                    1,
                    "{name} (U+{:04X}) at end of line wrapped at its own measured width (tracking={tracking}, scale={scale}, full={})",
                    ch as u32,
                    unwrapped.full_width(),
                );
                let control_byte = "alpha beta".len();
                let cl = BrokenParagraph::cluster_at_byte(&unwrapped, control_byte).expect("control cluster");
                assert_eq!(
                    cl.advance(),
                    0.0,
                    "{name} (U+{:04X}) must have 0 advance (tracking={tracking}, scale={scale})",
                    ch as u32,
                );
            }

            // Consecutive controls and controls inside spans.
            let spanned = "\u{2066}\u{200E}alpha beta\u{200F}\u{2069}";
            let spans = [Span::new(0, spanned.len()).bold().size(15.0)];
            let sp_single = ts.layout_rich(spanned, &spans, style, scale, None);
            let sp_wrapped = ts.layout_rich(spanned, &spans, style, scale, Some(sp_single.full_width()));
            assert_eq!(
                sp_wrapped.len(),
                1,
                "spanned line with consecutive controls must stay on one line (tracking={tracking}, scale={scale})",
            );
            for offset in [0, 3, 16, 19] {
                let cl = BrokenParagraph::cluster_at_byte(&sp_single, offset).expect("control cluster");
                assert_eq!(cl.advance(), 0.0, "spanned control at byte {offset} must have 0 advance");
            }
        }
    }

    // `measure` and `content_widths` agree with wrapped layout too.
    let neg = TextStyle { tracking: -0.25, ..base_style };
    let isolated = "\u{2066}alpha beta\u{2069}";
    let (mw, mh) = crate::measure(isolated, &[], neg, None);
    let (ww, wh) = crate::measure(isolated, &[], neg, Some(mw));
    assert_eq!(wh, mh, "measure at measured width must keep one line height ({ww}x{wh} vs {mw}x{mh})");
    let (_, max_c) = crate::content_widths(isolated, &[], neg);
    let cw_layout = ts.layout_rich(isolated, &[], neg, 1.0, Some(max_c));
    assert_eq!(cw_layout.len(), 1, "content_widths max-content must not wrap the line");

    // ZWJ emoji sequences must NOT be split across shaping items when tracking is non-zero.
    let zwj_style = TextStyle { tracking: -0.25, ..base_style };
    let zwj = ts.layout_rich("🏳\u{FE0F}\u{200D}🌈", &[], zwj_style, 2.0, None);
    let clusters: Vec<_> = zwj
        .lines()
        .flat_map(|l| l.runs().flat_map(|r| r.clusters().map(|c| c.text_range()).collect::<Vec<_>>()))
        .collect();
    assert_eq!(
        clusters,
        vec![0.."🏳\u{FE0F}\u{200D}🌈".len()],
        "ZWJ emoji sequence must stay a single cluster under non-zero tracking",
    );
}

#[test]
fn layout_cut_rich_preserves_pills_inline_images_and_padded_span_boxes() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0;
    let full = "so $e^x$ grows faster than any polynomial";
    let cut = "so $e^x$ grows…";
    let img_pill = PillChip {
        start: 3,
        end: 8,
        icon: None,
        icon_anim_rate: None, icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: Some(Box::new(BareIcon {
            size: 0.0,
            gap: 0.0,
            radius: 0.0,
            image: None,
            replace: Some(Replace { width: 22.0, ascent: 9.0, descent: 0.5, rise: 0.0, bleed: 0.0 }),
            label: None,
            help: None,
        })),
    };
    let pills = [img_pill];
    let padded = [SpanBoxRun {
        start: 9,
        end: 14,
        style: SpanBox::new().bg(Color::WHITE).pad_x(6.0, 6.0),
    }];
    let spec = TextInput { pills: &pills, span_boxes: &padded, ..TextInput::plain(full, &[], style) };

    let cut_plain = ts.layout_cut(&spec, cut, &[], scale, None, Alignment::Start, true);
    let cut_rich = ts.layout_cut_rich(&spec, cut, &[], &pills, &padded, &[], &[], &[], scale, None, Alignment::Start, true);
    let cut_live = ts.layout_cut_live_rich(&spec, cut, &[], &pills, &padded, &[], &[], &[], scale, None, Alignment::Start);

    // Inline image box is present in both cached and live rich cut layouts at 22pt * 2 = 44px.
    for (name, layout) in [("cached", &cut_rich), ("live", &cut_live)] {
        let mut icons = Vec::new();
        bare_icons(layout, &pills, scale, [0.0, 0.0], &mut icons);
        assert_eq!(icons.len(), 1, "{name}: inline image must survive layout_cut_rich");
        assert_eq!(icons[0].0, 0);
        assert!((icons[0].2[0] - 44.0).abs() < 0.5, "{name}: image width {:?} != 44px", icons[0].2);
        // Replaced bytes shape at HIDDEN_SIZE so they draw nothing.
        let hidden = layout
            .lines()
            .flat_map(|l| l.runs())
            .any(|r| r.text_range() == (3..8) && is_hidden_size(r.font_size()));
        assert!(hidden, "{name}: replaced bytes 3..8 must shape at HIDDEN_SIZE");
        // Padded SpanBox adds 12pt * 2 = 24px of spacer boxes.
        let span_pad_w: f32 = layout
            .lines()
            .flat_map(|l| l.items())
            .filter_map(|it| match it {
                PositionedItem::InlineBox(b) if b.id & SPAN_BOX != 0 => Some(b.width),
                _ => None,
            })
            .sum();
        assert!((span_pad_w - 24.0).abs() < 0.5, "{name}: span box padding width {span_pad_w} != 24px");
    }

    // Without pills/span_boxes, layout_cut drops them (baseline contrast).
    let mut plain_icons = Vec::new();
    bare_icons(&cut_plain, &pills, scale, [0.0, 0.0], &mut plain_icons);
    assert!(plain_icons.is_empty());
    let cut_no_pad = ts.layout_cut_rich(&spec, cut, &[], &pills, &[], &[], &[], &[], scale, None, Alignment::Start, true);
    assert!(
        (cut_rich.full_width() - cut_no_pad.full_width() - 24.0).abs() < 1.0,
        "span box padding must add 24px: rich={} no_pad={}",
        cut_rich.full_width(),
        cut_no_pad.full_width()
    );
}

#[test]
fn byte_order_ltr_ignores_bidi_override_and_reorders_nothing() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    // U+202E RIGHT-TO-LEFT OVERRIDE reverses "def" under normal UAX #9 bidi.
    let spoof = "abc\u{202E}def";

    let normal = ts.layout_rich_with(
        spoof,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().direction(Direction::Ltr),
    );
    let byte_ord = ts.layout_rich_with(
        spoof,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().direction(Direction::Ltr).byte_order(true),
    );

    assert!(!byte_ord.is_rtl());
    for line in byte_ord.lines() {
        for run in line.runs() {
            assert!(!run.is_rtl(), "byte-order mode must keep every run LTR");
        }
    }

    // Collect visual cluster byte starts left-to-right for both layouts.
    let visual_bytes = |l: &crate::BrokenParagraph| -> Vec<usize> {
        let mut out = Vec::new();
        for line in l.lines() {
            for item in line.items() {
                if let crate::PositionedItem::GlyphRun(gr) = item {
                    for c in gr.run().visual_clusters() {
                        let r = c.text_range();
                        if !r.is_empty() {
                            out.push(r.start);
                        }
                    }
                }
            }
        }
        out
    };

    let norm_order = visual_bytes(&normal);
    let byte_order_seq = visual_bytes(&byte_ord);

    // Under normal UAX #9 bidi, U+202E reverses "def" so 'f' precedes 'd'.
    let d_pos = spoof.find('d').unwrap();
    let f_pos = spoof.find('f').unwrap();
    let norm_d = norm_order.iter().position(|&b| b == d_pos).unwrap();
    let norm_f = norm_order.iter().position(|&b| b == f_pos).unwrap();
    assert!(norm_f < norm_d, "sanity: normal bidi must reverse under U+202E: {norm_order:?}");

    // Under byte-order mode, visual order is strictly monotonic in UTF-8 byte order.
    assert!(
        byte_order_seq.windows(2).all(|w| w[0] < w[1]),
        "byte-order clusters must be strictly ascending in byte order: {byte_order_seq:?}"
    );
    let bo_d = byte_order_seq.iter().position(|&b| b == d_pos).unwrap();
    let bo_f = byte_order_seq.iter().position(|&b| b == f_pos).unwrap();
    assert!(bo_d < bo_f, "byte-order must draw 'd' before 'f' despite U+202E: {byte_order_seq:?}");

    // Caret x positions are monotonically non-decreasing across every char boundary.
    let mut prev_x = -1.0f32;
    for (i, _) in spoof.char_indices().chain(std::iter::once((spoof.len(), '\0'))) {
        let c = crate::Cursor::from_byte_index(&byte_ord, i, crate::Affinity::Downstream);
        let x = crate::cursor_geometry(&c, &byte_ord, 1.0).x0;
        assert!(x >= prev_x - 1e-3, "caret x regressed at byte {i}: {x} < {prev_x}");
        prev_x = x;
    }

    // Hit-testing midpoints of 'a', 'd', 'e', 'f' returns exact logical bytes in order.
    for ch in ['a', 'b', 'c', 'd', 'e', 'f'] {
        let b = spoof.find(ch).unwrap();
        let x0 = crate::cursor_geometry(&crate::Cursor::from_byte_index(&byte_ord, b, crate::Affinity::Downstream), &byte_ord, 1.0).x0;
        let x1 = crate::cursor_geometry(&crate::Cursor::from_byte_index(&byte_ord, b + 1, crate::Affinity::Downstream), &byte_ord, 1.0).x0;
        assert!(x1 > x0, "char '{ch}' must have positive LTR advance: {x0}..{x1}");
        let hit = crate::cursor_from_point(&byte_ord, x0 + (x1 - x0) * 0.25, 4.0);
        assert_eq!(hit.index(), b, "clicking left quarter of '{ch}' must hit byte {b}");
    }
}

#[test]
fn byte_order_ltr_keeps_mixed_latin_hebrew_and_arabic_in_logical_order() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    for sample in ["abc שלום def", "abc مرحبا 123", "שלום"] {
        let normal = ts.layout_rich_with(
            sample,
            &[],
            style,
            1.0,
            None,
            RichLayoutOptions::new().direction(Direction::Auto),
        );
        let byte_ord = ts.layout_rich_with(
            sample,
            &[],
            style,
            1.0,
            None,
            RichLayoutOptions::new().direction(Direction::Rtl).byte_order(true),
        );

        assert!(!byte_ord.is_rtl(), "byte_order must force LTR even when direction(Rtl) was set on {sample:?}");
        for line in byte_ord.lines() {
            for run in line.runs() {
                assert!(!run.is_rtl(), "every run must be LTR in byte_order mode for {sample:?}");
            }
        }
        // Cache separation: normal and byte_ord must not collide.
        assert!(!std::rc::Rc::ptr_eq(&normal, &byte_ord), "cache must separate normal and byte_order layouts");

        // Visual cluster byte offsets strictly increase left-to-right.
        let mut starts = Vec::new();
        for line in byte_ord.lines() {
            for item in line.items() {
                if let crate::PositionedItem::GlyphRun(gr) = item {
                    for c in gr.run().visual_clusters() {
                        if !c.text_range().is_empty() {
                            starts.push(c.text_range().start);
                        }
                    }
                }
            }
        }
        assert!(
            starts.windows(2).all(|w| w[0] < w[1]),
            "byte-order clusters must strictly increase for {sample:?}: {starts:?}"
        );
    }
}

#[test]
fn byte_order_ltr_multi_paragraph_layout_preserves_logical_order() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let content = "line1 \u{202E}abc\nשלום world\nمرحبا 42";
    let spec = TextInput {
        by_paragraph: true,
        dir: TextDir::ByteOrder,
        ..TextInput::plain(content, &[], style)
    };
    let laid = ts.layout_text(&spec, true, 1.0, Some(400.0), Alignment::Start, None);
    let flow = laid.view();
    assert_eq!(flow.flow(), Flow::Ltr);
    let mut prev_x = -1.0f32;
    let line2_start = content.find("שלום").unwrap();
    let line2_end = content.find("\nمرحبا").unwrap();
    for (rel, _) in content[line2_start..line2_end].char_indices() {
        let byte = line2_start + rel;
        let x = flow.caret(byte, crate::Affinity::Downstream, 1.0).x0;
        assert!(x >= prev_x - 1e-3, "line 2 caret x must not regress at byte {byte}: {x} < {prev_x}");
        prev_x = x;
    }
}
#[test]
fn mono_tab_stops_respects_configured_column_widths() {
    let nz = |n: u8| std::num::NonZeroU8::new(n).unwrap();
    // Column 0, mid-stop, exact stop boundary, consecutive tabs, and newline reset.
    assert_eq!(mono_tab_stops("\tx", &[], true, nz(1)), vec![(0, 1)]);
    assert_eq!(mono_tab_stops("\tx", &[], true, nz(2)), vec![(0, 2)]);
    assert_eq!(mono_tab_stops("\tx", &[], true, nz(4)), vec![(0, 4)]);
    assert_eq!(mono_tab_stops("\tx", &[], true, nz(8)), vec![(0, 8)]);

    assert_eq!(mono_tab_stops("a\tx", &[], true, nz(2)), vec![(1, 1)]);
    assert_eq!(mono_tab_stops("ab\tx", &[], true, nz(2)), vec![(2, 2)]);
    assert_eq!(mono_tab_stops("\t\tx", &[], true, nz(2)), vec![(0, 2), (1, 2)]);
    assert_eq!(mono_tab_stops("a\t\tx", &[], true, nz(3)), vec![(1, 2), (2, 3)]);
    assert_eq!(mono_tab_stops("a\tb\ncd\t\te", &[], true, nz(8)), vec![(1, 7), (6, 6), (7, 8)]);

    // Proportional text ignores tabs outside inline `Span::mono` runs.
    assert!(mono_tab_stops("\ta\tb", &[], false, nz(2)).is_empty());
    let mixed = "hi a\tb\tc end";
    let spans = [Span::new(3, 8).mono()];
    assert_eq!(mono_tab_stops(mixed, &spans, false, nz(2)), vec![(4, 1), (6, 1)]);
    assert_eq!(mono_tab_stops(mixed, &spans, false, nz(4)), vec![(4, 3), (6, 3)]);
}

#[test]
fn rich_layout_options_mono_tab_columns_shapes_measures_hit_tests_and_keys_apart() {
    let nz = |n: u8| std::num::NonZeroU8::new(n).unwrap();
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
    let scale = 2.0;

    let space_layout = ts.layout_rich(" ", &[], style, scale, None);
    let space_adv = BrokenParagraph::cluster_at_byte(&space_layout, 0)
        .expect("space cluster")
        .advance();
    assert!(space_adv > 0.0, "space advance must be positive");

    // Default `RichLayoutOptions` matches `DEFAULT_MONO_TAB_COLUMNS` (4) and shares the cached Rc.
    let l_default = ts.layout_rich("\tx", &[], style, scale, None);
    let l_opt_default = ts.layout_rich_with("\tx", &[], style, scale, None, RichLayoutOptions::new());
    let l_opt_4 = ts.layout_rich_with(
        "\tx",
        &[],
        style,
        scale,
        None,
        RichLayoutOptions::new().mono_tab_columns(DEFAULT_MONO_TAB_COLUMNS),
    );
    assert!(std::rc::Rc::ptr_eq(&l_default, &l_opt_default));
    assert!(std::rc::Rc::ptr_eq(&l_default, &l_opt_4));

    // `mix_mono_tab_columns` leaves default keys bit-identical and distinguishes non-default widths.
    let base_key = crate::shape_key("\tx", &[], style, scale, false, &[]);
    assert_eq!(crate::mix_mono_tab_columns(base_key, DEFAULT_MONO_TAB_COLUMNS), base_key);
    assert_ne!(crate::mix_mono_tab_columns(base_key, nz(2)), base_key);
    assert_ne!(crate::mix_mono_tab_columns(base_key, nz(2)), crate::mix_mono_tab_columns(base_key, nz(8)));

    // Tab advances and widths match `columns` spaces for 1, 2, 4, and 8 while keeping `\t` as byte 0..1.
    for cols in [1u8, 2, 4, 8] {
        let opts = RichLayoutOptions::new().mono_tab_columns(nz(cols));
        let laid = ts.layout_rich_with("\tx", &[], style, scale, None, opts);
        if cols != 4 {
            assert!(!std::rc::Rc::ptr_eq(&laid, &l_default), "cols={cols} must not collide with default 4");
        }
        let tab_cluster = BrokenParagraph::cluster_at_byte(&laid, 0).expect("tab cluster");
        assert_eq!(tab_cluster.text_range(), 0..1, "tab must remain a single authored byte cluster");
        let want_tab_adv = space_adv * f32::from(cols);
        assert!(
            (tab_cluster.advance() - want_tab_adv).abs() < 0.5,
            "cols={cols}: tab advance {} != expected {want_tab_adv}",
            tab_cluster.advance()
        );
        let x_cluster = BrokenParagraph::cluster_at_byte(&laid, 1).expect("x cluster");
        assert_eq!(x_cluster.text_range(), 1..2, "'x' must remain at byte 1..2");

        let spaces = format!("{}x", " ".repeat(usize::from(cols)));
        let ref_laid = ts.layout_rich(&spaces, &[], style, scale, None);
        assert!(
            (laid.full_width() - ref_laid.full_width()).abs() < 0.5,
            "cols={cols}: full_width {} != spaced {}",
            laid.full_width(),
            ref_laid.full_width()
        );

        // Hit-testing inside the leading quarter and trailing quarter of the widened tab maps to byte 0 / 1.
        let mid_y = laid.get(0).expect("line 0").metrics().line_height * 0.5;
        let hit_lead = crate::cursor_from_point(&laid, want_tab_adv * 0.15, mid_y);
        let hit_trail = crate::cursor_from_point(&laid, want_tab_adv * 0.85, mid_y);
        assert_eq!(hit_lead.index(), 0, "cols={cols}: leading click in tab must map to byte 0");
        assert_eq!(hit_trail.index(), 1, "cols={cols}: trailing click in tab must map to byte 1");

        // `measure_with` and `content_widths_with` agree with the expanded space equivalent.
        let (mw, _) = crate::lend(&mut ts, || crate::measure_with("\tx", &[], style, None, opts));
        let (sw, _) = crate::lend(&mut ts, || crate::measure(&spaces, &[], style, None));
        assert!((mw - sw).abs() < 0.5, "cols={cols}: measure_with {mw} != spaced {sw}");

        let (_, max_c) = crate::lend(&mut ts, || crate::content_widths_with("a\tx", &[], style, opts));
        let fill = usize::from(cols) - (1 % usize::from(cols));
        let mid_spaces = format!("a{}x", " ".repeat(fill));
        let (_, ref_max_c) = crate::lend(&mut ts, || crate::content_widths(&mid_spaces, &[], style));
        assert!((max_c - ref_max_c).abs() < 0.5, "cols={cols}: content_widths_with {max_c} != spaced {ref_max_c}");
    }

    // Inline `Span::mono` inside proportional text also obeys `mono_tab_columns`.
    let sans = TextStyle::new(14.0, 400.0);
    let inline = "x \ty";
    let mono_span = [Span::new(2, 4).mono()];
    let w2 = ts.layout_rich_with(inline, &mono_span, sans, 1.0, None, RichLayoutOptions::new().mono_tab_columns(nz(2))).full_width();
    let w8 = ts.layout_rich_with(inline, &mono_span, sans, 1.0, None, RichLayoutOptions::new().mono_tab_columns(nz(8))).full_width();
    assert!(w8 > w2 + 10.0, "inline mono span must widen from tab=2 ({w2}) to tab=8 ({w8})");
}

#[test]
fn multi_paragraph_layout_honors_and_invalidates_mono_tab_columns() {
    let nz = |n: u8| std::num::NonZeroU8::new(n).unwrap();
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
    let content = "\tfirst\n\tsecond";

    let spec2 = TextInput {
        by_paragraph: true,
        mono_tab_columns: nz(2),
        ..TextInput::plain(content, &[], style)
    };
    let spec8 = TextInput {
        by_paragraph: true,
        mono_tab_columns: nz(8),
        ..TextInput::plain(content, &[], style)
    };
    let laid2 = ts.layout_text(&spec2, true, 1.0, Some(600.0), Alignment::Start, None);
    let laid8 = ts.layout_text(&spec8, true, 1.0, Some(600.0), Alignment::Start, Some(&laid2));

    let x2 = laid2.view().caret(1, crate::Affinity::Downstream, 1.0).x0;
    let x8 = laid8.view().caret(1, crate::Affinity::Downstream, 1.0).x0;
    assert!(x8 > x2 * 3.5, "tab=8 caret x ({x8}) must be ~4x tab=2 caret x ({x2}) even when reusing prev layout");

    let line2_byte = content.find("second").unwrap();
    let x2_b = laid2.view().caret(line2_byte, crate::Affinity::Downstream, 1.0).x0;
    let x8_b = laid8.view().caret(line2_byte, crate::Affinity::Downstream, 1.0).x0;
    assert!((x2 - x2_b).abs() < 0.25 && (x8 - x8_b).abs() < 0.25);
}

#[derive(Debug, PartialEq)]
struct LineSnap {
    metrics_debug: String,
    advance: u32,
    height: u32,
    baseline: u32,
    block_min: u32,
    block_max: u32,
    runs: Vec<(std::ops::Range<usize>, u32, u32, u32, u32, Vec<(u32, u32, u32, u32)>)>,
}

fn snapshot_layout(l: &BrokenParagraph) -> Vec<LineSnap> {
    l.lines()
        .map(|line| {
            let m = line.metrics();
            let runs = line
                .items()
                .filter_map(|item| match item {
                    crate::PositionedItem::GlyphRun(gr) => {
                        let glyphs = gr
                            .glyphs()
                            .map(|g| (g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()))
                            .collect();
                        Some((
                            gr.run().text_range(),
                            gr.run().font_size().to_bits(),
                            gr.offset().to_bits(),
                            gr.baseline().to_bits(),
                            gr.advance().to_bits(),
                            glyphs,
                        ))
                    }
                    crate::PositionedItem::InlineBox(_) => None,
                })
                .collect();
            LineSnap {
                metrics_debug: format!("{m:?}"),
                advance: m.advance.to_bits(),
                height: m.line_height.to_bits(),
                baseline: m.baseline.to_bits(),
                block_min: m.block_min_coord.to_bits(),
                block_max: m.block_max_coord.to_bits(),
                runs,
            }
        })
        .collect()
}

#[test]
fn layout_grid_spec_no_wrap_fast_path_matches_general_parley_path() {
    let mut ts = TextSystem::default();
    let samples = [
        "",
        "   ",
        "fn main() { let x = 42 * #1 + 0; }",
        "trailing spaces   ",
        "\tindented\tcode\tline",
        "hard\nbreak",
        "crlf\r\nbreak",
        "مرحبا بالعالم 123",
        "שלום עולם",
        "fn foo() // שלום 42",
        "ab\u{202E}cd\u{202C}ef",
        "e\u{0301} a\u{0300}\u{0323} o\u{0308}",
        "می\u{200C}خواهم",
        "🚀 👨‍👩‍👧‍👦 👍🏽 🇺🇸 ❤️ 1️⃣",
        "-> => != >= fi fl ffi ffl",
        "日本語テキスト 中文测试 ภาษาไทยทดสอบ",
    ];
    let styles = [
        TextStyle::new(14.0, 400.0).lh(18.0),
        TextStyle::new(13.0, 400.0).lh(17.0).mono(),
        TextStyle { family: Family::Named("RuneMissingPerfFont, monospace"), ..TextStyle::new(14.0, 400.0).lh(18.0) },
    ];
    let dirs = [TextDir::Fixed(Flow::Ltr), TextDir::Fixed(Flow::Rtl), TextDir::Auto, TextDir::ByteOrder];
    let color = Color { r: 0.9, g: 0.2, b: 0.3, a: 1.0 };

    for &scale in &[1.0f32, 1.25, 1.5, 2.0] {
        for &style in &styles {
            for &sample in &samples {
                let mut spans = Vec::new();
                if let Some((mid, _)) = sample.char_indices().nth(2) {
                    // Color-only span (exercises skipped span_axes / span_spacing fast path).
                    spans.push(Span::new(0, mid).color(color));
                    if let Some((end, _)) = sample.char_indices().nth(5) {
                        spans.push(Span::new(mid, end).bold().italic());
                    }
                }
                for &dir in &dirs {
                    let input = TextInput { dir, ..TextInput::plain(sample, &spans, style) };
                    let expected = ts.layout_for_spec(&input, scale, None, Alignment::Start);
                    let cached_before = ts.cached_layout_count();
                    let actual = ts.layout_grid_spec(&input, scale, None, Alignment::Start);
                    assert_eq!(ts.cached_layout_count(), cached_before, "layout_grid_spec must not insert into shared cache");
                    assert!(ts.layout_id(&actual).is_none(), "layout_grid_spec must not stamp layout_ids");
                    assert_eq!(
                        actual.full_width().to_bits(),
                        expected.full_width().to_bits(),
                        "full_width mismatch: sample={sample:?} scale={scale} dir={dir:?}",
                    );
                    assert_eq!(
                        actual.width().to_bits(),
                        expected.width().to_bits(),
                        "width mismatch: sample={sample:?} scale={scale} dir={dir:?}",
                    );
                    assert_eq!(
                        snapshot_layout(&actual),
                        snapshot_layout(&expected),
                        "layout mismatch: sample={sample:?} scale={scale} dir={dir:?}",
                    );
                }
            }
        }
    }
}

#[test]
fn load_installed_caches_named_family_lists_across_rows() {
    let mut ts = TextSystem::default();
    let style = TextStyle { family: Family::Named("RuneMissingPerfFontA, RuneMissingPerfFontB"), ..TextStyle::new(14.0, 400.0) };
    let base_parses = ts.font_state.installed_list_parses;
    for k in 0..8 {
        let line = format!("row {k} with repeated named family list");
        let input = TextInput::plain(&line, &[], style);
        let layout = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
        assert_eq!(layout.len(), 1);
    }
    assert_eq!(ts.font_state.installed_list_parses - base_parses, 1, "repeated Family::Named list must be parsed once");
}

#[test]
fn layout_grid_spec_clears_stale_layout_id_on_reused_address() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let mut freed_addrs = rune_core::HashSet::default();
    // Shape and release cached layouts via `drop_shaped()`, mirroring the Linux fallback-load
    // path that clears `TextSystem::layouts` while leaving stale stamps in `layout_ids`.
    for round in 0..8 {
        for i in 0..32 {
            let text = format!("stamped cached layout round {round} item {i}");
            let input = TextInput::plain(&text, &[], style);
            let l = ts.layout_for_spec(&input, 1.0, None, Alignment::Start);
            assert!(ts.layout_id(&l).is_some());
            freed_addrs.insert((&*l as *const BrokenParagraph) as usize);
        }
        ts.drop_shaped();
    }
    // Also exercise freed owned layouts (`layout_live_spec`) whose addresses remain stamped.
    for i in 0..32 {
        let text = format!("stamped live layout {i}");
        let input = TextInput::plain(&text, &[], style);
        let l = ts.layout_live_spec(&input, 1.0, None, Alignment::Start);
        assert!(ts.layout_id(&l).is_some());
        freed_addrs.insert((&*l as *const BrokenParagraph) as usize);
    }

    let mut reused = 0usize;
    let mut kept = Vec::with_capacity(256);
    for i in 0..256 {
        let text = format!("grid row {i}");
        let input = TextInput::plain(&text, &[], style);
        let actual = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
        let addr = (&*actual as *const BrokenParagraph) as usize;
        assert!(
            ts.layout_id(&actual).is_none(),
            "layout_grid_spec must not inherit a stale layout_id on reused address {addr:#x}",
        );
        if freed_addrs.contains(&addr) {
            reused += 1;
        }
        kept.push(actual);
    }
    assert!(reused > 0, "expected allocator to reuse at least one freed BrokenParagraph slot");
    drop(kept);
}

#[test]
fn layout_rich_l0_front_cache_is_aba_safe_and_invalidates_cleanly() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(18.0);

    // Warm L0 with a heap-allocated short string, drop it, and reuse a different string of equal
    // length (which often reuses the exact heap address): exact-content comparison must miss.
    let s1 = String::from("alpha beta gamma");
    let l1 = ts.layout_rich(&s1, &[], style, 1.0, None);
    let l1_hit = ts.layout_rich(&s1, &[], style, 1.0, None);
    assert!(Rc::ptr_eq(&l1, &l1_hit), "repeated short plain layout must hit L0 -> L1");
    drop(s1);

    let s2 = String::from("omega theta zeta");
    let l2 = ts.layout_rich(&s2, &[], style, 1.0, None);
    assert!(!Rc::ptr_eq(&l1, &l2), "different content at potentially reused address must never alias");

    // Different width/scale/style must also miss L0 cleanly.
    let l2_narrow = ts.layout_rich(&s2, &[], style, 1.0, Some(40.0));
    assert!(!Rc::ptr_eq(&l2, &l2_narrow));
    let l2_2x = ts.layout_rich(&s2, &[], style, 2.0, None);
    assert!(!Rc::ptr_eq(&l2, &l2_2x));

    // drop_shaped invalidates L0 and produces a fresh layout.
    ts.drop_shaped();
    let l2_after = ts.layout_rich(&s2, &[], style, 2.0, None);
    assert!(!Rc::ptr_eq(&l2_2x, &l2_after));
}

#[test]
fn mono_tab_stops_ignores_non_char_boundary_ranges() {
    let nz = |n: u8| std::num::NonZeroU8::new(n).unwrap();
    let text = "é\tx"; // 'é' is bytes 0..2, '\t' is byte 2, 'x' is byte 3.
    let full = vec![(2, 3)];

    // Invalid non-mono override ending inside 'é' must not split off 1..4 and drop the tab.
    let bad_sans = [SpanStyle::new(0, 1).family(SpanFamily::Sans)];
    assert_eq!(mono_tab_stops_with_styles(text, &[], &bad_sans, true, nz(4)), full);

    // Invalid mono span starting inside 'é' is ignored and must not poison valid 2..4.
    let spans = [Span::new(1, 3).mono(), Span::new(2, 4).mono()];
    assert_eq!(mono_tab_stops(text, &spans, false, nz(4)), vec![(2, 4)]);
    assert!(mono_tab_stops(text, &[Span::new(1, 4).mono()], false, nz(4)).is_empty());

    // Invalid ranges alongside a valid non-mono override (SpanMap path) are also ignored.
    let mixed = [
        SpanStyle::new(3, 4).family(SpanFamily::Sans),
        SpanStyle::new(1, 3).family(SpanFamily::Sans),
        SpanStyle::new(1, 2).family(SpanFamily::Mono),
    ];
    assert_eq!(mono_tab_stops_with_styles(text, &[], &mixed, true, nz(4)), full);
}

#[test]
fn content_widths_ascii_and_padded_code_match_full_layout_zero_ulp() {
    const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let oracle = |ts: &mut TextSystem, s: &str, spans: &[Span], ss: &[SpanStyle], st: TextStyle, o: RichLayoutOptions| {
        (ts.layout_rich_styled(s, spans, ss, st, 1.0, Some(0.0), o).width(), ts.layout_rich_styled(s, spans, ss, st, 1.0, None, o).width())
    };
    let bits = |w: (f32, f32)| (w.0.to_bits(), w.1.to_bits());
    let (mut fast, mut cold) = (TextSystem::default(), TextSystem::default());
    let base = TextStyle::new(14.0, 400.0);
    let tnum = TextStyle { features: "'tnum' 1", ..base };
    let styles = [base, tnum, base.tracking(1.25), base.tracking(-0.35), base.tracking(-20.0), TextStyle { family: Family::Mono, ..TextStyle::new(13.0, 400.0) }];
    let samples = [
        "", "Key", "   ", "abc   ", "   abc   ", "a   b   c", "AVATAR To Wa 0123456789",
        "Component 12.3", "64 KiB", "Verified", "Verified invariant for row 42 in section 7",
        "Prefix Verified invariant for row 99 in section 3", "office waffle",
        "a-1", "-1", " -1", "foo-bar", "a-$1", "a/b/c", "fn(x)", "(x)", "a?b", "a?\"", "a\tb\tc",
    ];
    let opts_list = [
        RichLayoutOptions::new(), RichLayoutOptions::new().wrap_anywhere(),
        RichLayoutOptions::new().direction(Direction::Ltr), RichLayoutOptions::new().direction(Direction::Rtl),
        RichLayoutOptions::new().byte_order(true), RichLayoutOptions::new().align(Alignment::Center),
    ];
    for st in styles {
        for o in opts_list {
            for &s in &samples {
                let want = bits(oracle(&mut cold, s, &[], &[], st, o));
                if let Some(got) = fast.try_content_widths_plain_ascii(s, st, o, None) { assert_eq!(bits(got), want, "fast {s:?} {st:?} {o:?}"); }
                assert_eq!(bits(fast.content_widths_styled(s, &[], &[], st, o)), want, "styled {s:?} {st:?} {o:?}");
            }
        }
    }
    assert!(fast.try_content_widths_plain_ascii("Component 12.3", base, RichLayoutOptions::new(), None).is_some());
    let (multi_sp, multi_ss, multi_s) = ([Span::new(0, 6).bold(), Span::new(7, 13).italic()], [SpanStyle::new(0, 6).letter_spacing(1.5)], "Prefix middle suffix   ");
    let (mut batch_ts, want_m) = (TextSystem::default(), bits(oracle(&mut cold, multi_s, &multi_sp, &multi_ss, base, RichLayoutOptions::new())));
    crate::lend(&mut batch_ts, || crate::with_content_widths(|b| {
        assert_eq!(bits(b.content_widths(multi_s, &multi_sp, &multi_ss, base, RichLayoutOptions::new())), want_m);
        for r in 1..=12 {
            let cell = format!("Verified invariant for row {r} in section 3");
            assert_eq!(bits(b.content_widths(&cell, &[], &[], tnum, RichLayoutOptions::new())), bits(oracle(&mut cold, &cell, &[], &[], tnum, RichLayoutOptions::new())), "batch {cell:?}");
        }
    }));
    let (open, close) = ("\u{202f}\u{202f}\u{2066}", "\u{2069}\u{202f}\u{202f}");
    let check_code = |ts: &mut TextSystem, rf: &mut TextSystem, st: TextStyle, o: RichLayoutOptions, pad_sz: Option<f32>, pad_ls: Option<f32>, feats: &[([u8; 4], u16)], inner: &str, expect_hit: bool| {
        let full = format!("{open}{inner}{close}");
        let (e, tot) = (open.len() + inner.len(), full.len());
        let (mut l, mut tr, mut cd) = (Span::new(0, open.len()), Span::new(e, tot), Span::new(open.len(), e).mono());
        (l.size, tr.size, cd.weight, cd.size) = (pad_sz, pad_sz, Some(400.0), Some(12.5));
        let spans = [l, tr, cd];
        let mut ss = Vec::new();
        if let Some(ls) = pad_ls { ss.push(SpanStyle::new(0, 6).letter_spacing(ls)); }
        if !feats.is_empty() { ss.push(SpanStyle::new(open.len(), e).features(feats.iter().copied())); }
        if let Some(ls) = pad_ls { ss.push(SpanStyle::new(tot - 6, tot).letter_spacing(ls)); }
        let want = bits(oracle(rf, &full, &spans, &ss, st, o));
        let p = crate::layout::rich::PaddedCodeParams { style: st, pad_size: pad_sz, pad_letter_spacing: pad_ls, code_weight: Some(400.0), code_size: Some(12.5), code_features: feats, options: o };
        let got = ts.content_widths_padded_ascii_code(&full, p);
        if expect_hit { assert_eq!(bits(got.expect("expected padded-code fast-path hit")), want, "code {inner:?}"); } else { assert!(got.is_none(), "expected miss for {inner:?}"); }
        let got_b = crate::lend(ts, || crate::with_content_widths(|b| {
            b.content_widths_padded_ascii_code(&full, st, pad_sz, pad_ls, Some(400.0), Some(12.5), feats, o)
                .unwrap_or_else(|| b.content_widths(&full, &spans, &ss, st, o))
        }));
        assert_eq!(bits(got_b), want, "code batch {inner:?}");
    };
    // Brand-new cold `TextSystem`: must hit on the very first call for both `Auto` and `Ltr` (`BidiLevel(2)` + 187 B warmup) without poisoning the cache.
    let mut ref_mix = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    for o in [RichLayoutOptions::new(), RichLayoutOptions::new().direction(Direction::Ltr)] {
        let mut cold_mix = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
        check_code(&mut cold_mix, &mut ref_mix, tnum, o, None, Some(0.5), &[], "key_0_0", true);
        let s0 = cold_mix.shaped;
        check_code(&mut cold_mix, &mut ref_mix, tnum, o, None, Some(0.5), &[], "key_40_11", true);
        assert_eq!(cold_mix.shaped, s0, "second padded-code call must hit cache under {o:?}");
    }
    let mut mix = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    for (pad_sz, pad_ls, feats) in [(None, Some(0.5), &[][..]), (Some(8.0), None, &[][..]), (Some(0.0), None, &[][..]), (None, Some(0.25), &[(*b"zero", 1)][..])] {
        for inner in ["key_0_0", "key_40_11", "inline_code_0", "123", "a", "a_b.c/d"] { check_code(&mut mix, &mut ref_mix, tnum, RichLayoutOptions::new(), pad_sz, pad_ls, feats, inner, true); }
        for inner in ["a-b", "a b"] { check_code(&mut mix, &mut ref_mix, tnum, RichLayoutOptions::new(), pad_sz, pad_ls, feats, inner, false); }
    }
    // `Family::Mono` body with `pad_size == code_size` and differing `code_features` must not capture `CLOSE`'s table.
    let (mut mono_ts, mut ref_mono) = (TextSystem::new_local(&[INTER], ("Inter", "Inter")), TextSystem::new_local(&[INTER], ("Inter", "Inter")));
    let mono_body = TextStyle { family: Family::Mono, ..base };
    for feats in [&[][..], &[(*b"kern", 0)][..], &[(*b"liga", 0), (*b"kern", 0)][..]] {
        for inner in ["AVATAR", "ToWa", "key_0_0"] { check_code(&mut mono_ts, &mut ref_mono, mono_body, RichLayoutOptions::new(), Some(12.5), None, feats, inner, true); }
    }
    let (sc, huge) = (crate::measure::cache::scope_of(&mono_ts), vec![(*b"zero", 1u16); 2048]);
    let put = |sz: f32, fs: &[([u8; 4], u16)]| crate::measure::cache::padded_code_insert(sc, crate::measure::cache::PaddedCodeKeyRef::new(TextStyle::new(sz, 400.0), None, None, None, None, fs, RichLayoutOptions::new()).to_owned(), None);
    put(14.0, &huge);
    for i in 0..40u32 { put(10.0 + i as f32 * 0.25, &huge[..300]); }
    assert!(crate::measure::cache::cache_gauge_bytes_for_test() <= 128 << 10);
}
