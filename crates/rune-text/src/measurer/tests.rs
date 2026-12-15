//! Unit tests for per-instance [`FontConfig`] isolation, [`TextMeasurer`], [`CustomTextLayout`],
//! [`TextFlow::Custom`], and view-time [`crate::measure`] parity.

use std::cell::Cell;
use std::num::NonZeroU8;
use std::rc::Rc;

use parley::layout::Affinity;
use rune_core::tok::{Family, TextStyle};

use crate::{
    CaretSide, CaretStop, CustomTextLayout, FontConfig, LineEnd, LineHeightMode, MeasuredLine,
    MeasuredText, PlainAlign, PlainWrap, RichLayoutOptions, TextFlow, TextLayout,
    TextMeasureRequest, TextMeasurer, TextSystem, TextWidth, VisualCluster, advance,
    content_widths, font_epoch, lend, measure, measure_lines_with, measure_with,
    system_fonts_enabled,
};

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX_MONO: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

/// Simple fixed-cell measurer: each Unicode scalar has deterministic column width (2 for CJK /
/// emoji, 0 for combining accents, tab to `tab_columns`, else 1). Groups combining marks and ZWJ
/// emoji into single [`VisualCluster`]s so hit-testing never splits mid-cluster.
struct GridMeasurer {
    cell_w: Rc<Cell<f32>>,
    line_h: f32,
    decline_bidi: bool,
}

impl GridMeasurer {
    fn new(cell_w: f32, line_h: f32) -> (Self, Rc<Cell<f32>>) {
        let w = Rc::new(Cell::new(cell_w));
        (Self { cell_w: Rc::clone(&w), line_h, decline_bidi: false }, w)
    }
}

fn clusters_of(s: &str) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let mut iter = s.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let mut end = start + ch.len_utf8();
        let mut cols = if ch == '\u{0301}' {
            0
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) || ch as u32 >= 0x1F300 {
            2
        } else {
            1
        };
        while let Some(&(_, next)) = iter.peek() {
            if next == '\u{0301}' {
                end += next.len_utf8();
                iter.next();
            } else if next == '\u{200D}' {
                end += next.len_utf8();
                iter.next();
                if let Some(&(_, joined)) = iter.peek() {
                    end += joined.len_utf8();
                    iter.next();
                    cols = 2;
                }
            } else {
                break;
            }
        }
        out.push((start, end, cols));
    }
    out
}

impl TextMeasurer for GridMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
        if self.decline_bidi && req.display.chars().any(|c| ('\u{0590}'..='\u{06FF}').contains(&c)) {
            return None;
        }
        let cw = self.cell_w.get();
        let tab = usize::from(req.tab_columns.get());
        let max_w = match req.width {
            TextWidth::MaxContent => f32::INFINITY,
            TextWidth::MinContent => 0.0,
            TextWidth::AtMost(w) => w.max(0.0),
        };
        let s = req.display;
        let mut lines = Vec::new();
        let mut top = 0.0f32;
        let baseline_off = self.line_h * 0.8;

        let mut para_start = 0usize;
        let bytes = s.as_bytes();
        loop {
            let nl = bytes[para_start..].iter().position(|&b| b == b'\n').map(|o| para_start + o);
            let para_end = nl.unwrap_or(s.len());
            let para = &s[para_start..para_end];
            let para_clusters = clusters_of(para);

            if para_clusters.is_empty() {
                lines.push(MeasuredLine {
                    bytes: para_start..para_end,
                    end: if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                    top,
                    height: self.line_h,
                    baseline: top + baseline_off,
                    advance: 0.0,
                    full_advance: 0.0,
                    clusters: Vec::new(),
                    carets: vec![CaretStop { byte: para_start, side: CaretSide::Downstream, x: 0.0 }],
                });
                top += self.line_h;
            } else {
                let mut idx = 0usize;
                while idx < para_clusters.len() {
                    let line_start_rel = para_clusters[idx].0;
                    let mut x = 0.0f32;
                    let mut col = 0usize;
                    let mut vis_clusters = Vec::new();
                    let mut carets = vec![CaretStop {
                        byte: para_start + line_start_rel,
                        side: CaretSide::Downstream,
                        x: 0.0,
                    }];
                    let mut last_rel_end = line_start_rel;
                    let mut wrapped = false;

                    while idx < para_clusters.len() {
                        let (cs, ce, c_cols) = para_clusters[idx];
                        let is_tab = &para[cs..ce] == "\t";
                        let step_cols = if is_tab { tab - (col % tab) } else { c_cols };
                        let adv = step_cols as f32 * cw;
                        let is_space = &para[cs..ce] == " ";
                        if req.wrap != PlainWrap::NoWrap
                            && !vis_clusters.is_empty()
                            && !is_space
                            && x + adv > max_w + 1e-4
                        {
                            wrapped = true;
                            break;
                        }
                        vis_clusters.push(VisualCluster {
                            bytes: (para_start + cs)..(para_start + ce),
                            x: x..(x + adv),
                        });
                        x += adv;
                        col += step_cols;
                        last_rel_end = ce;
                        idx += 1;
                    }

                    let end_kind = if wrapped {
                        LineEnd::SoftWrap
                    } else if nl.is_some() {
                        LineEnd::HardBreak
                    } else {
                        LineEnd::EndOfText
                    };

                    for (ci, vc) in vis_clusters.iter().enumerate() {
                        let is_soft_last = wrapped && ci + 1 == vis_clusters.len();
                        carets.push(CaretStop {
                            byte: vc.bytes.end,
                            side: if is_soft_last { CaretSide::Upstream } else { CaretSide::Downstream },
                            x: vc.x.end,
                        });
                    }

                    let full_advance = x;
                    let mut advance_trimmed = full_advance;
                    for vc in vis_clusters.iter().rev() {
                        if &s[vc.bytes.clone()] == " " {
                            advance_trimmed = vc.x.start;
                        } else {
                            break;
                        }
                    }

                    lines.push(MeasuredLine {
                        bytes: (para_start + line_start_rel)..(para_start + last_rel_end),
                        end: end_kind,
                        top,
                        height: self.line_h,
                        baseline: top + baseline_off,
                        advance: advance_trimmed,
                        full_advance,
                        clusters: vis_clusters,
                        carets,
                    });
                    top += self.line_h;
                }
            }

            match nl {
                Some(pos) => para_start = pos + 1,
                None => break,
            }
        }

        Some(MeasuredText { lines })
    }
}

#[test]
fn font_config_isolated_instances_do_not_leak_state_or_mutate_globals() {
    // Serialize snapshot reads with a poison-safe test lock and bracket `font_epoch()` with
    // monotonic `full_faces::count()` checks so a concurrent process-wide `add_font` between the
    // two reads can never skew the scoped epoch.
    static FONT_EPOCH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _epoch_lock = FONT_EPOCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _fonts_guard = crate::with_fonts(&[INTER], ("Inter", "ui-monospace"));
    let scoped_epoch = || loop {
        let before = crate::fonts::full_faces::count() as u64;
        let ep = font_epoch();
        let after = crate::fonts::full_faces::count() as u64;
        if before == after {
            return (ep & 0xFFFF_FFFF_0000_0000) | (ep.wrapping_sub(before) & 0xFFFF_FFFF);
        }
    };
    let global_sys_before = system_fonts_enabled();
    let global_epoch_before = scoped_epoch();

    let mut a = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .families("Inter", "ui-monospace")
            .system_fonts(false)
            .emoji_family("MockEmojiA")
            .script_fallback(*b"Hebr", "MockHebrewA")
            .language("ja"),
    );
    let mut b = TextSystem::with_config(
        FontConfig::new()
            .with_font(PLEX_MONO.to_vec())
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false)
            .emoji_family("MockEmojiB")
            .script_fallback(*b"Hebr", "MockHebrewB")
            .language("ko"),
    );

    assert!(a.is_isolated());
    assert!(b.is_isolated());
    assert!(!a.system_fonts_allowed());
    assert!(!b.system_fonts_allowed());
    assert_eq!(system_fonts_enabled(), global_sys_before);
    assert_eq!(scoped_epoch(), global_epoch_before);

    // Distinct per-instance metadata.
    assert_eq!(a.families(), ("Inter", "ui-monospace"));
    assert_eq!(b.families(), ("IBM Plex Mono", "IBM Plex Mono"));
    assert_eq!(a.emoji_family(), Some("MockEmojiA"));
    assert_eq!(b.emoji_family(), Some("MockEmojiB"));
    assert_eq!(a.script_fallback(*b"Hebr"), &["MockHebrewA"]);
    assert_eq!(b.script_fallback(*b"Hebr"), &["MockHebrewB"]);
    assert_eq!(a.language().map(|l| l.to_string()).as_deref(), Some("ja"));
    assert_eq!(b.language().map(|l| l.to_string()).as_deref(), Some("ko"));

    // Distinct font metrics between Inter (proportional) and IBM Plex Mono (monospace).
    let style = TextStyle::new(14.0, 400.0);
    let (wa_i, _) = a.measure("iiii", style, 1.0);
    let (wa_m, _) = a.measure("mmmm", style, 1.0);
    assert!(wa_m > wa_i, "Inter is proportional: mmmm ({wa_m}) > iiii ({wa_i})");

    let (wb_i, _) = b.measure("iiii", style, 1.0);
    let (wb_m, _) = b.measure("mmmm", style, 1.0);
    assert!((wb_m - wb_i).abs() < 0.05, "IBM Plex Mono is fixed-pitch: {wb_i} vs {wb_m}");

    // Mutating `a` does not touch `b` or process-wide `font_epoch()`.
    assert!(a.set_families("Inter", "Inter"));
    assert!(a.set_emoji_family(Some("OtherEmoji")));
    assert!(a.set_script_fallback(*b"Arab", "MockArabic"));
    assert_eq!(b.families(), ("IBM Plex Mono", "IBM Plex Mono"));
    assert_eq!(b.emoji_family(), Some("MockEmojiB"));
    assert!(b.script_fallback(*b"Arab").is_empty());
    assert_eq!(scoped_epoch(), global_epoch_before);

    // `system_fonts(false)` keeps `ui-monospace` and unknown installed families on Inter only.
    let (wa_sans, _) = a.measure("iiii mmmm", style, 1.0);
    let (wa_sysmono, _) = a.measure("iiii mmmm", style.family(Family::SystemMono), 1.0);
    let (wa_courier, _) = a.measure("iiii mmmm", style.family(Family::Named("Courier New")), 1.0);
    assert_eq!(wa_sans, wa_sysmono);
    assert_eq!(wa_sans, wa_courier);

    // Instance-local `add_font_bytes` adds IBM Plex Mono strictly to `a`.
    let added = a.add_font_bytes(PLEX_MONO.to_vec());
    assert!(!added.is_empty());
    assert!(a.set_families("Inter", "IBM Plex Mono"));
    let (wa_mono_i, _) = a.measure("iiii", style.mono(), 1.0);
    let (wa_mono_m, _) = a.measure("mmmm", style.mono(), 1.0);
    assert!((wa_mono_m - wa_mono_i).abs() < 0.05);
    assert_eq!(scoped_epoch(), global_epoch_before);

    // Isolated instances ignore global `choose_families` / `follow_chosen` / `follow_full_faces`.
    assert!(!a.follow_chosen());
    assert!(!a.follow_full_faces());
    assert!(!b.follow_chosen());
    assert!(!b.follow_full_faces());
}

#[test]
fn font_config_system_fonts_per_instance_isolation() {
    let mut off = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
    let on = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(true));
    assert!(!off.system_fonts_allowed());
    assert_eq!(on.system_fonts_allowed(), system_fonts_enabled());
    // Loading non-ASCII missing glyphs on `off` loads no OS fallback and still measures cleanly.
    let (w, h) = off.measure("中文 ✓ 😀", TextStyle::new(14.0, 400.0), 1.0);
    assert!(w >= 0.0 && h > 0.0);
}

#[test]
fn custom_measurer_clusters_unicode_tabs_trailing_spaces_and_soft_wrap() {
    let (gm, _) = GridMeasurer::new(10.0, 20.0);
    let req = |display, width, wrap| TextMeasureRequest {
        display,
        style: TextStyle::new(14.0, 400.0),
        width,
        wrap,
        align: PlainAlign::Start,
        line_height_mode: LineHeightMode::Relative,
        exact_lines: true,
        tab_columns: NonZeroU8::new(4).unwrap(),
        scale: 2.0,
    };

    // 1. Empty string.
    let empty = CustomTextLayout::new(gm.layout(&req("", TextWidth::MaxContent, PlainWrap::NoWrap)).unwrap(), 2.0);
    let flow = TextFlow::Custom(&empty);
    assert_eq!(flow.width(), 0.0);
    assert_eq!(flow.height(), 40.0);
    assert_eq!(flow.visual_line(0, Affinity::Downstream), (0, 1));
    assert!(flow.at_visual_edge(0, Affinity::Downstream, true));
    assert!(flow.at_visual_edge(0, Affinity::Downstream, false));
    assert_eq!(flow.hit(5.0, 5.0).index, 0);

    // 2. Trailing newline `"a\n"` -> two visual lines (line 0: `0..1` HardBreak, line 1: `2..2` EndOfText).
    let nl = CustomTextLayout::new(gm.layout(&req("a\n", TextWidth::MaxContent, PlainWrap::NoWrap)).unwrap(), 1.0);
    let flow = TextFlow::Custom(&nl);
    assert_eq!(nl.measured.lines.len(), 2);
    assert_eq!(nl.measured.lines[0].end, LineEnd::HardBreak);
    assert_eq!(flow.visual_line(0, Affinity::Downstream), (0, 2));
    assert_eq!(flow.visual_line(1, Affinity::Downstream), (0, 2));
    assert_eq!(flow.visual_line(2, Affinity::Downstream), (1, 2));
    assert_eq!(flow.move_line(1, true, None), Some((2, 10.0)));
    assert_eq!(flow.move_line(2, false, Some(10.0)), Some((1, 10.0)));

    // 3. Trailing spaces: `advance` excludes them, `full_advance` includes them.
    let sp = CustomTextLayout::new(gm.layout(&req("ab  ", TextWidth::AtMost(100.0), PlainWrap::Word)).unwrap(), 1.0);
    assert_eq!(sp.width, 20.0);
    assert_eq!(sp.full_width, 40.0);

    // 4. Tabs expand to `tab_columns` (4 columns -> `"a\tb"` = col 0..1, tab col 1..4, b col 4..5 = 50pt).
    let tab = CustomTextLayout::new(gm.layout(&req("a\tb", TextWidth::MaxContent, PlainWrap::NoWrap)).unwrap(), 1.0);
    assert_eq!(tab.full_width, 50.0);

    // 5. Double-width CJK, combining mark, and ZWJ emoji: never split mid-scalar on hit-test.
    let uni = "中e\u{0301}👩\u{200D}🚀";
    let ul = CustomTextLayout::new(gm.layout(&req(uni, TextWidth::MaxContent, PlainWrap::NoWrap)).unwrap(), 1.0);
    // "中" = 2 cols (20), "e\u{0301}" = 1 col (10), "👩\u{200D}🚀" = 2 cols (20) -> 50pt.
    assert_eq!(ul.full_width, 50.0);
    let flow = TextFlow::Custom(&ul);
    for px in 0..=50 {
        let h = flow.hit(px as f32, 10.0);
        assert!(uni.is_char_boundary(h.index), "hit at {px} split scalar: {}", h.index);
        assert!(
            matches!(h.index, 0 | 3 | 6 | 17),
            "hit at {px} split grapheme cluster: {}",
            h.index
        );
    }
    let boxes = flow.range_boxes(3, 6, false);
    assert_eq!(boxes.len(), 1);
    assert_eq!((boxes[0].0.x0, boxes[0].0.x1), (20.0, 30.0));

    // 6. Soft-wrap upstream/downstream affinity at byte 3 (`"abcde"` at width 30pt -> `"abc"` | `"de"`).
    let sw = CustomTextLayout::new(gm.layout(&req("abcde", TextWidth::AtMost(30.0), PlainWrap::Anywhere)).unwrap(), 2.0);
    let flow = TextFlow::Custom(&sw);
    assert_eq!(sw.measured.lines.len(), 2);
    assert_eq!(sw.measured.lines[0].end, LineEnd::SoftWrap);
    assert_eq!(flow.visual_line(3, Affinity::Upstream), (0, 2));
    assert_eq!(flow.visual_line(3, Affinity::Downstream), (1, 2));
    assert_eq!(flow.line_edge_with_affinity(1, Affinity::Downstream, true), (3, Affinity::Upstream));
    assert_eq!(flow.line_edge_with_affinity(4, Affinity::Downstream, false), (3, Affinity::Downstream));
    let c_up = flow.caret(3, Affinity::Upstream, 2.0);
    let c_dn = flow.caret(3, Affinity::Downstream, 2.0);
    assert_eq!((c_up.x0, c_up.y0), (60.0, 0.0));
    assert_eq!((c_dn.x0, c_dn.y0), (0.0, 40.0));
    assert_eq!(sw.first_baseline(), Some(32.0));
    assert_eq!(flow.extent(), Some((0.0, 60.0)));
    assert_eq!(flow.line_span(0, 5, 40.0), Some((0.0, 80.0)));
    assert_eq!(flow.block_lines(40.0).len(), 2);
}

#[test]
fn view_time_measure_routes_through_lent_text_system_measurer_and_invalidates() {
    let (mut gm, cell_w) = GridMeasurer::new(8.0, 16.0);
    gm.decline_bidi = true;
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .system_fonts(false)
            .measurer(Rc::new(gm)),
    );
    let mut default_ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
    assert!(ts.has_measurer());
    assert!(!default_ts.has_measurer());

    let style = TextStyle::new(14.0, 400.0);
    let (w, h, adv, cw, lines, ep1) = lend(&mut ts, || {
        let (w, h) = measure("hello", &[], style, None);
        let adv = advance("hello", style);
        let cw = content_widths("abcd", &[], style);
        let lines = measure_lines_with(
            "abcdef",
            style,
            Some(24.0),
            RichLayoutOptions::new().wrap_anywhere(),
        );
        (w, h, adv, cw, lines, font_epoch())
    });

    assert_eq!((w, h), (40.0, 16.0));
    assert_eq!(adv, 40.0);
    assert_eq!(cw, (8.0, 32.0));
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].0, 0..3);
    assert_eq!(lines[1].0, 3..6);
    assert_eq!(ts.shaped, 0, "accepted plain measurements must invoke zero Parley shaping");

    // `measure_with` on declined bidi text falls back to native Parley identically to `default_ts`.
    let bidi_custom = lend(&mut ts, || measure_with("שלום", &[], style, None, RichLayoutOptions::default()));
    let bidi_default = lend(&mut default_ts, || measure_with("שלום", &[], style, None, RichLayoutOptions::default()));
    assert_eq!(bidi_custom, bidi_default);

    // Updating provider cell width + `invalidate_measurements()` updates both `measure` and lent `font_epoch()`.
    cell_w.set(12.0);
    ts.invalidate_measurements();
    let (w2, ep2) = lend(&mut ts, || (measure("hello", &[], style, None).0, font_epoch()));
    assert_eq!(w2, 60.0);
    assert_ne!(ep1, ep2);

    // Distinct isolated instances have distinct lent `font_epoch()` values.
    let ep_default = lend(&mut default_ts, font_epoch);
    assert_ne!(ep2, ep_default);

    // `TextLayout::custom()` returns `Some` only on `Custom` variant.
    let custom_tl = TextLayout::Custom(Rc::new(CustomTextLayout::new(MeasuredText { lines: Vec::new() }, 1.0)));
    assert!(custom_tl.custom().is_some());
    assert!(custom_tl.single().is_none());
    assert!(custom_tl.columns().is_none());
}

#[test]
fn custom_range_boxes_hard_break_newline_selection_has_positive_width() {
    let (gm, _) = GridMeasurer::new(10.0, 20.0);
    let style = TextStyle::new(14.0, 400.0);
    let make_layout = |display: &str, scale: f32| {
        let req = TextMeasureRequest {
            display,
            style,
            width: TextWidth::MaxContent,
            wrap: PlainWrap::NoWrap,
            align: PlainAlign::Start,
            line_height_mode: LineHeightMode::Relative,
            exact_lines: true,
            tab_columns: NonZeroU8::new(4).unwrap(),
            scale,
        };
        CustomTextLayout::new(gm.layout(&req).unwrap(), scale)
    };

    for scale in [1.0f32, 2.0f32] {
        let layout = make_layout("a\nb", scale);
        assert_eq!(layout.measured.lines.len(), 2);
        assert_eq!(layout.measured.lines[0].end, LineEnd::HardBreak);

        // Newline-only selection 1..2 on "a\nb" emits a positive-width box on line 0.
        let nl_only = layout.range_boxes_with_lines(1, 2);
        assert_eq!(nl_only.len(), 1, "scale={scale}: expected 1 box for newline-only selection");
        let (bb, _, line_idx) = nl_only[0];
        assert_eq!(line_idx, 0);
        assert_eq!(bb.x0, f64::from(10.0 * scale));
        assert!(bb.x1 > bb.x0, "scale={scale}: expected positive width, got {bb:?}");
        assert_eq!(bb.y0, 0.0);
        assert_eq!(bb.y1, f64::from(20.0 * scale));

        // push_highlight_boxes must not drop the newline-only selection as w <= 0.0.
        let mut decos = Vec::new();
        crate::measurer::push_highlight_boxes(
            &layout,
            1..2,
            0.0..100.0,
            [0.0, 0.0],
            0.0,
            0.0,
            0.0,
            rune_core::color::Color::WHITE,
            None,
            1,
            &mut decos,
        );
        assert_eq!(decos.len(), 1);
        assert_eq!(decos[0].line_index, 0);
        assert!(decos[0].deco.rect[2] > 0.0);

        // Selection spanning the HardBreak (0..3) extends line 0 past "a" and covers "b" on line 1.
        let across = layout.range_boxes_with_lines(0, 3);
        assert_eq!(across.len(), 2);
        assert_eq!(across[0].2, 0);
        assert_eq!(across[0].0.x0, 0.0);
        assert!(across[0].0.x1 > f64::from(10.0 * scale));
        assert_eq!(across[1].2, 1);
        assert_eq!((across[1].0.x0, across[1].0.x1), (0.0, f64::from(10.0 * scale)));

        // Non-crossing selection (0..1) does not include newline advance.
        let before = layout.range_boxes_with_lines(0, 1);
        assert_eq!(before.len(), 1);
        assert_eq!((before[0].0.x0, before[0].0.x1), (0.0, f64::from(10.0 * scale)));
    }

    // Blank leading HardBreak line "\nb" selecting 0..1 emits a positive-width box at x = 0.
    let blank_nl = make_layout("\nb", 1.0);
    let blank_boxes = blank_nl.range_boxes_with_lines(0, 1);
    assert_eq!(blank_boxes.len(), 1);
    assert_eq!(blank_boxes[0].2, 0);
    assert_eq!(blank_boxes[0].0.x0, 0.0);
    assert!(blank_boxes[0].0.x1 > 0.0);
}

#[test]
fn custom_range_boxes_mixed_bidi_keeps_disjoint_visual_runs_separate() {
    for scale in [1.0f32, 2.0f32] {
        // Logical bytes 0..4 ("abXY") split visually around unlinked/unselected 4..6 ("cd"):
        // [0..1 @ 0..10, 1..2 @ 10..20, 4..5 @ 20..30, 5..6 @ 30..40, 3..4 @ 40..50, 2..3 @ 50..60].
        let layout = CustomTextLayout::new(
            MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..6,
                    end: LineEnd::EndOfText,
                    top: 0.0,
                    height: 20.0,
                    baseline: 16.0,
                    advance: 60.0,
                    full_advance: 60.0,
                    clusters: vec![
                        VisualCluster { bytes: 0..1, x: 0.0..10.0 },
                        VisualCluster { bytes: 1..2, x: 10.0..20.0 },
                        VisualCluster { bytes: 4..5, x: 20.0..30.0 },
                        VisualCluster { bytes: 5..6, x: 30.0..40.0 },
                        VisualCluster { bytes: 3..4, x: 40.0..50.0 },
                        VisualCluster { bytes: 2..3, x: 50.0..60.0 },
                    ],
                    carets: Vec::new(),
                }],
            },
            scale,
        );

        let boxes = layout.range_boxes_with_lines(0, 4);
        assert_eq!(
            boxes.len(),
            2,
            "scale={scale}: disjoint bidi selection must emit 2 boxes, got {boxes:?}"
        );
        assert_eq!((boxes[0].0.x0, boxes[0].0.x1, boxes[0].2), (0.0, f64::from(20.0 * scale), 0));
        assert_eq!(
            (boxes[1].0.x0, boxes[1].0.x1, boxes[1].2),
            (f64::from(40.0 * scale), f64::from(60.0 * scale), 0)
        );

        let mid = layout.range_boxes_with_lines(4, 6);
        assert_eq!(mid.len(), 1);
        assert_eq!(
            (mid[0].0.x0, mid[0].0.x1, mid[0].2),
            (f64::from(20.0 * scale), f64::from(40.0 * scale), 0)
        );
    }
}

#[test]
fn custom_range_boxes_rtl_hard_break_places_newline_at_logical_end_left_edge() {
    for scale in [1.0f32, 2.0f32] {
        // Right-aligned RTL line "אב\nג": logical bytes 0..2 at x=90..100, 2..4 at x=80..90,
        // HardBreak at byte 4 with logical end caret at x=80.0.
        let layout = CustomTextLayout::new(
            MeasuredText {
                lines: vec![
                    MeasuredLine {
                        bytes: 0..4,
                        end: LineEnd::HardBreak,
                        top: 0.0,
                        height: 20.0,
                        baseline: 16.0,
                        advance: 20.0,
                        full_advance: 20.0,
                        clusters: vec![
                            VisualCluster { bytes: 2..4, x: 80.0..90.0 },
                            VisualCluster { bytes: 0..2, x: 90.0..100.0 },
                        ],
                        carets: vec![
                            CaretStop { byte: 0, side: CaretSide::Downstream, x: 100.0 },
                            CaretStop { byte: 2, side: CaretSide::Downstream, x: 90.0 },
                            CaretStop { byte: 4, side: CaretSide::Downstream, x: 80.0 },
                        ],
                    },
                    MeasuredLine {
                        bytes: 5..7,
                        end: LineEnd::EndOfText,
                        top: 20.0,
                        height: 20.0,
                        baseline: 36.0,
                        advance: 10.0,
                        full_advance: 10.0,
                        clusters: vec![VisualCluster { bytes: 5..7, x: 90.0..100.0 }],
                        carets: vec![
                            CaretStop { byte: 5, side: CaretSide::Downstream, x: 100.0 },
                            CaretStop { byte: 7, side: CaretSide::Downstream, x: 90.0 },
                        ],
                    },
                ],
            },
            scale,
        );

        let end_caret = layout.caret(4, Affinity::Downstream, 1.0);
        assert_eq!(end_caret.x0, f64::from(80.0 * scale));

        // Newline-only selection 4..5 extends leftward from the RTL logical end caret at x=80.
        let nl_only = layout.range_boxes_with_lines(4, 5);
        assert_eq!(nl_only.len(), 1);
        let (bb, _, line_idx) = nl_only[0];
        assert_eq!(line_idx, 0);
        assert_eq!(bb.x1, end_caret.x0);
        assert_eq!(bb.x0, f64::from(75.0 * scale));

        // Selecting the full RTL line + HardBreak (0..5) extends left past x=80, not right past x=100.
        let full_line = layout.range_boxes_with_lines(0, 5);
        assert_eq!(full_line.len(), 1);
        assert_eq!(
            (full_line[0].0.x0, full_line[0].0.x1, full_line[0].2),
            (f64::from(75.0 * scale), f64::from(100.0 * scale), 0)
        );

        // Single-cluster RTL line with caret-directed progression also places HardBreak on the left.
        let single_rtl = CustomTextLayout::new(
            MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..2,
                    end: LineEnd::HardBreak,
                    top: 0.0,
                    height: 20.0,
                    baseline: 16.0,
                    advance: 10.0,
                    full_advance: 10.0,
                    clusters: vec![VisualCluster { bytes: 0..2, x: 90.0..100.0 }],
                    carets: vec![
                        CaretStop { byte: 0, side: CaretSide::Downstream, x: 100.0 },
                        CaretStop { byte: 2, side: CaretSide::Downstream, x: 90.0 },
                    ],
                }],
            },
            scale,
        );
        let single_nl = single_rtl.range_boxes_with_lines(2, 3);
        assert_eq!(single_nl.len(), 1);
        assert_eq!(
            (single_nl[0].0.x0, single_nl[0].0.x1, single_nl[0].2),
            (f64::from(85.0 * scale), f64::from(90.0 * scale), 0)
        );
    }
}

#[test]
fn try_layout_custom_and_measure_with_decline_fixed_rtl_direction() {
    let (gm, _) = GridMeasurer::new(10.0, 20.0);
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .system_fonts(false)
            .measurer(Rc::new(gm)),
    );
    let mut default_ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
    let style = TextStyle::new(14.0, 400.0);

    let mut input = crate::TextInput::plain("123", &[], style);
    input.dir = crate::TextDir::Fixed(crate::Flow::Rtl);
    assert!(
        ts.try_layout_custom(&input, TextWidth::MaxContent, PlainWrap::NoWrap, parley::Alignment::Start, true, 1.0)
            .is_none(),
        "fixed Direction::Rtl must fall back to Parley"
    );

    input.dir = crate::TextDir::Plaintext(Some(crate::Flow::Rtl));
    assert!(
        ts.try_layout_custom(&input, TextWidth::MaxContent, PlainWrap::NoWrap, parley::Alignment::Start, true, 1.0)
            .is_none(),
        "plaintext with RTL fallback and neutral text must fall back to Parley"
    );

    for dir in [crate::TextDir::Fixed(crate::Flow::Ltr), crate::TextDir::ByteOrder, crate::TextDir::Auto] {
        input.dir = dir;
        assert!(
            matches!(
                ts.try_layout_custom(&input, TextWidth::MaxContent, PlainWrap::NoWrap, parley::Alignment::Start, true, 1.0),
                Some(TextLayout::Custom(_))
            ),
            "{dir:?} must remain eligible for TextMeasurer"
        );
    }

    let rtl_opts = RichLayoutOptions::new().direction(crate::Direction::Rtl);
    let ltr_opts = RichLayoutOptions::new().direction(crate::Direction::Ltr);
    let rtl_m = lend(&mut ts, || measure_with("123", &[], style, None, rtl_opts));
    let rtl_default = lend(&mut default_ts, || measure_with("123", &[], style, None, rtl_opts));
    assert_eq!(rtl_m, rtl_default);
    let rtl_cw = lend(&mut ts, || crate::content_widths_with("123", &[], style, rtl_opts));
    let rtl_cw_default = lend(&mut default_ts, || crate::content_widths_with("123", &[], style, rtl_opts));
    assert_eq!(rtl_cw, rtl_cw_default);
    assert_eq!(lend(&mut ts, || measure_with("123", &[], style, None, ltr_opts)), (30.0, 20.0));
}

#[test]
fn try_layout_custom_rejects_unmasked_redacted_plaintext_and_allows_bullet_masks() {
    use std::cell::RefCell;

    struct RecordingMeasurer {
        seen: Rc<RefCell<Vec<String>>>,
    }

    impl TextMeasurer for RecordingMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            self.seen.borrow_mut().push(req.display.to_owned());
            let adv = req.display.chars().count() as f32 * 10.0;
            Some(MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..req.display.len(),
                    end: LineEnd::EndOfText,
                    top: 0.0,
                    height: 20.0,
                    baseline: 16.0,
                    advance: adv,
                    full_advance: adv,
                    clusters: Vec::new(),
                    carets: vec![
                        CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 },
                        CaretStop { byte: req.display.len(), side: CaretSide::Downstream, x: adv },
                    ],
                }],
            })
        }
    }

    let seen = Rc::new(RefCell::new(Vec::new()));
    let ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .system_fonts(false)
            .measurer(Rc::new(RecordingMeasurer { seen: Rc::clone(&seen) })),
    );
    let style = TextStyle::new(14.0, 400.0);

    // Any redacted TextInput without explicit `masked_display = true` proof must NEVER reach
    // TextMeasurer — including literal bullet/dot/ellipsis passwords like "••••".
    for leaked in ["s3cr3t", "hunter2", "a.b", "hé🙂", "••••", "••••••••••••", "••••…", ""] {
        let mut input = crate::TextInput::plain(leaked, &[], style);
        input.redacted = true;
        assert!(!input.masked_display);
        let out = ts.try_layout_custom(
            &input,
            TextWidth::MaxContent,
            PlainWrap::NoWrap,
            parley::Alignment::Start,
            true,
            1.0,
        );
        assert!(out.is_none(), "unproven redacted content {leaked:?} must bypass TextMeasurer");
    }
    assert!(
        seen.borrow().is_empty(),
        "TextMeasurer must never be called for redacted input without masked_display proof: {:?}",
        *seen.borrow()
    );

    // Explicitly masked bullet strings (masked_display = true) remain eligible for TextMeasurer.
    for masked in ["•••••••", "••••••••••••", "••••…", ""] {
        let mut input = crate::TextInput::plain(masked, &[], style);
        input.redacted = true;
        input.masked_display = true;
        let out = ts.try_layout_custom(
            &input,
            TextWidth::MaxContent,
            PlainWrap::NoWrap,
            parley::Alignment::Start,
            true,
            1.0,
        );
        assert!(
            matches!(out, Some(TextLayout::Custom(_))),
            "proven masked redacted string {masked:?} should remain eligible for TextMeasurer"
        );
    }
    assert_eq!(seen.borrow().len(), 4);
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn styled_decorations_custom_preserves_metrics_clamps_max_lines_and_clips_rows() {
    use rune_core::color::Color;
    let ts = TextSystem::default();
    let (gm, _) = GridMeasurer::new(10.0, 20.0);
    let req = TextMeasureRequest {
        display: "abcd\nefgh\nijkl",
        style: TextStyle::new(14.0, 400.0),
        width: TextWidth::MaxContent,
        wrap: PlainWrap::NoWrap,
        align: PlainAlign::Start,
        line_height_mode: LineHeightMode::Relative,
        exact_lines: true,
        tab_columns: NonZeroU8::new(4).unwrap(),
        scale: 1.0,
    };
    let custom = CustomTextLayout::new(gm.layout(&req).unwrap(), 1.0);
    let red = Color { r: 0.9, g: 0.1, b: 0.2, a: 1.0 };
    let blue = Color { r: 0.1, g: 0.3, b: 0.9, a: 1.0 };

    // Custom color, thickness, offset, and max_lines clamping across 3 lines.
    let mut out = Vec::new();
    let ul = crate::TextDecoration::underline(0..14).color(red).thickness(2.0).offset(3.0);
    ts.styled_decorations_custom(&custom, 2, &[ul], Color::WHITE, 1.0, [5.0, 10.0], f32::NEG_INFINITY..f32::INFINITY, &mut out);
    assert_eq!(out.len(), 2, "max_lines=2 must clamp line 2");
    assert!(out.iter().all(|d| d.is_line() && d.color == red && (d.rect[3] - 2.0).abs() < 1e-3));
    assert_eq!(out[0].line_index, 0);
    assert_eq!(out[1].line_index, 1);
    assert!((out[0].rect[0] - 5.0).abs() < 1e-3 && (out[0].rect[1] - 31.0).abs() < 1e-3);
    assert!((out[1].rect[1] - 51.0).abs() < 1e-3);

    // Line-1 overline lands at origin_y + line.top (not line 0), and rows band clips line 0 out.
    let mut ov = Vec::new();
    ts.styled_decorations_custom(
        &custom,
        0,
        &[crate::TextDecoration::overline(0..9).color(blue)],
        Color::WHITE,
        1.0,
        [0.0, 10.0],
        21.0..39.0,
        &mut ov,
    );
    assert_eq!(ov.len(), 1);
    assert_eq!(ov[0].line_index, 1);
    assert!(ov[0].is_line() && ov[0].color == blue);
    assert!((ov[0].rect[1] - 30.0).abs() < 1e-3, "line-1 overline y must sit at origin_y + 20, got {}", ov[0].rect[1]);

    // Empty, inverted, and zero-alpha decorations produce nothing.
    let mut skipped = Vec::new();
    ts.styled_decorations_custom(
        &custom,
        0,
        &[
            crate::TextDecoration::underline(2..2).color(red),
            crate::TextDecoration::underline(6..2).color(red),
            crate::TextDecoration::underline(0..4).color(Color::TRANSPARENT),
        ],
        Color::WHITE,
        1.0,
        [0.0, 0.0],
        f32::NEG_INFINITY..f32::INFINITY,
        &mut skipped,
    );
    assert!(skipped.is_empty());
}

#[test]
fn custom_text_layout_leases_real_vec_capacity_on_layouts_gauge_and_releases_on_drop() {
    use std::rc::Rc;

    static TEST_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.custom_text_layout");

    let build_measured = || {
        let mut lines = Vec::with_capacity(8);
        for row in 0..3usize {
            let mut clusters = Vec::with_capacity(16);
            let mut carets = Vec::with_capacity(17);
            for col in 0..4usize {
                let start = row * 5 + col;
                clusters.push(VisualCluster { bytes: start..start + 1, x: (col as f32 * 8.0)..((col + 1) as f32 * 8.0) });
                carets.push(CaretStop { byte: start, side: CaretSide::Downstream, x: col as f32 * 8.0 });
            }
            carets.push(CaretStop { byte: row * 5 + 4, side: CaretSide::Upstream, x: 32.0 });
            lines.push(MeasuredLine {
                bytes: (row * 5)..(row * 5 + 4),
                end: if row < 2 { LineEnd::HardBreak } else { LineEnd::EndOfText },
                top: row as f32 * 16.0,
                height: 16.0,
                baseline: row as f32 * 16.0 + 12.0,
                advance: 32.0,
                full_advance: 32.0,
                clusters,
                carets,
            });
        }
        let expected = std::mem::size_of::<CustomTextLayout>()
            + lines.capacity() * std::mem::size_of::<MeasuredLine>()
            + lines
                .iter()
                .map(|l| {
                    l.clusters.capacity() * std::mem::size_of::<VisualCluster>()
                        + l.carets.capacity() * std::mem::size_of::<CaretStop>()
                })
                .sum::<usize>();
        (MeasuredText { lines }, expected)
    };

    // Exact 0 -> expected -> expected (Rc::clone) -> 0 (last Rc drop) lifecycle on an isolated gauge.
    let (measured_iso, expected) = build_measured();
    assert!(expected > std::mem::size_of::<CustomTextLayout>());
    assert_eq!(TEST_GAUGE.get(), 0);
    let iso = Rc::new(CustomTextLayout::new_with_gauge(measured_iso, 2.0, &TEST_GAUGE));
    assert!(iso.heap_bytes() > 0);
    assert_eq!(
        iso.heap_bytes(),
        expected,
        "CustomTextLayout must measure exact Vec capacities of lines, clusters, and carets",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(TEST_GAUGE.get(), expected as i64);
    }
    let iso_shared = Rc::clone(&iso);
    assert_eq!(iso_shared.heap_bytes(), expected);
    if procwatch::gauges_enabled() {
        assert_eq!(TEST_GAUGE.get(), expected as i64, "Rc::clone must not double-count lease");
    }
    drop(iso_shared);
    if procwatch::gauges_enabled() {
        assert_eq!(TEST_GAUGE.get(), expected as i64, "lease stays active while one Rc remains");
    }
    drop(iso);
    if procwatch::gauges_enabled() {
        assert_eq!(TEST_GAUGE.get(), 0, "dropping final Rc must release exact lease bytes to 0");
    }

    // Verify `CustomTextLayout::new` routes to `rune.text.layouts` (`LAYOUTS_GAUGE`) and deep
    // `Clone` leases the compacted clone's real capacity cleanly.
    let (measured_live, live_expected) = build_measured();
    let custom = Rc::new(CustomTextLayout::new(measured_live, 2.0));
    assert!(custom.heap_bytes() > 0);
    assert_eq!(custom.heap_bytes(), live_expected);
    if procwatch::gauges_enabled() {
        assert!(
            crate::layout::cache::LAYOUTS_GAUGE.get() >= live_expected as i64,
            "CustomTextLayout::new must lease its heap bytes on rune.text.layouts",
        );
    }
    let deep_clone = (*custom).clone();
    assert!(deep_clone.heap_bytes() > 0 && deep_clone.heap_bytes() <= live_expected);
    drop(deep_clone);
    drop(custom);
}
