//! Deterministic 0-ULP parity, disjoint-run, repeat-narrow eviction-floor, and pair-cache tests
//! for proportional `AsciiShapeTable`-verified deferred wrapping (`Part of #7351`).

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::rc::Rc;
use std::time::Duration;

use crate::engine::ascii_table::take_pair_delta_lookups;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input(content: &str, style: TextStyle, wrap_anywhere: bool) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        wrap_anywhere,
        ..TextInput::plain(content, &[], style)
    }
}

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        let moved = ts.fill_paragraphs_in_place(&mut out, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(moved.is_some(), "fill_paragraphs_in_place must process waiting layout");
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn build_doc(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn assert_bb_0ulp_x(a: BoundingBox, b: BoundingBox, exact_y: bool, label: &str) {
    assert_eq!(a.x0.to_bits(), b.x0.to_bits(), "{label}: x0 mismatch waiting={a:?} drained={b:?}");
    assert_eq!(a.x1.to_bits(), b.x1.to_bits(), "{label}: x1 mismatch waiting={a:?} drained={b:?}");
    if exact_y {
        assert_eq!(a.y0.to_bits(), b.y0.to_bits(), "{label}: y0 mismatch waiting={a:?} drained={b:?}");
        assert_eq!(a.y1.to_bits(), b.y1.to_bits(), "{label}: y1 mismatch waiting={a:?} drained={b:?}");
    } else {
        assert!(
            (a.y0 - b.y0).abs() <= 1e-2 && (a.y1 - b.y1).abs() <= 1e-2,
            "{label}: y mismatch waiting={a:?} drained={b:?}"
        );
    }
}

fn a11y_coverage_and_soft_wrap_check(pl: &ParagraphLayout, doc: &str, label: &str) -> (usize, usize) {
    let mut covered = 0usize;
    let mut prev_end = 0usize;
    let mut handled_runs = 0usize;
    let bytes = doc.as_bytes();
    for piece in TextFlow::Paragraphs(pl).pieces() {
        if !piece.shaped {
            let mut local_end = piece.start;
            let handled = pl.for_each_waiting_a11y_line(&piece, |s, e, _, sw, _, _, _, _| {
                assert_eq!(s, local_end, "{label}: a11y gap inside wrapped waiting piece");
                let br = if sw {
                    assert!(e < bytes.len() && bytes[e] != b'\n' && bytes[e] != b'\r', "{label}: soft wrap at break");
                    0
                } else if bytes.get(e..e + 2) == Some(b"\r\n") {
                    2
                } else {
                    usize::from(bytes.get(e) == Some(&b'\n'))
                };
                covered += (e - s) + br;
                local_end = e + br;
                true
            });
            assert_eq!(
                handled,
                pl.paragraphs[piece.index].is_fixed_wrap(),
                "{label}: a11y handler flag must match is_fixed_wrap()"
            );
            if handled {
                handled_runs += 1;
            } else {
                let mut at = piece.start;
                for raw in doc[piece.start..piece.end].split('\n') {
                    let words = if at + raw.len() < piece.end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
                    let (ls, le) = (at, at + words.len());
                    let br = if bytes.get(le..le + 2) == Some(b"\r\n") {
                        2
                    } else {
                        usize::from(bytes.get(le) == Some(&b'\n'))
                    };
                    assert_eq!(ls, local_end, "{label}: a11y gap inside single-line waiting piece");
                    covered += (le - ls) + br;
                    local_end = le + br;
                    at += raw.len() + 1;
                }
            }
            prev_end = local_end;
        } else {
            let br = if bytes.get(piece.end..piece.end + 2) == Some(b"\r\n") {
                2
            } else {
                usize::from(bytes.get(piece.end) == Some(&b'\n'))
            };
            assert_eq!(piece.start, prev_end, "{label}: gap before shaped piece");
            covered += (piece.end - piece.start) + br;
            prev_end = piece.end + br;
        }
    }
    (covered, handled_runs)
}

fn make_clean_prop_doc(count: usize, sep: &str) -> (String, Vec<(usize, usize)>) {
    build_doc(count, sep, |i| match i % 6 {
        // Strictly letters, digits, spaces, commas, periods (`can_shape == true` under Inter-Regular).
        0 => format!("AV To Wa row {i:03}, Amber lantern orchard quiet harbor, copper meadow signal drift."),
        1 => format!("VA Ta Yo line {i:03} with trailing spaces after wrap   and final spaces    "),
        2 => format!("AVAVAVAVToToToToWaWaWaWaTaTaTaTa{i:03}AVAVAVAVToToToToWaWaWaWa"),
        3 => format!("   leading spaces {i:03} Wo Ye AV quiet coastal breeze along pebble willow"),
        4 => format!("short {i:03} ok"),
        _ => format!("tiny {i:03}"),
    })
}

#[test]
fn prop_wrapped_waiting_matches_drained_oracle_0ulp_across_matrix() {
    let scales = [1.0_f32, 1.25, 1.333, 1.5, 2.0];
    let wrap_modes = [false, true];
    let seps = ["\n", "\r\n"];
    let aligns = [Alignment::Start, Alignment::Center, Alignment::End];
    let trackings = [0.0_f32, 0.35];

    for &scale in &scales {
        for &wrap_anywhere in &wrap_modes {
            for &sep in &seps {
                for &align in &aligns {
                    for &tracking in &trackings {
                        if tracking != 0.0 && (align != Alignment::Start || sep != "\n") {
                            continue;
                        }
                        let sep_name = if sep == "\n" { "lf" } else { "crlf" };
                        let label = format!("s={scale} wa={wrap_anywhere} {sep_name} {align:?} tr={tracking}");
                        let (doc, ranges) = make_clean_prop_doc(84, sep);
                        let style = TextStyle::new(14.0, 400.0).lh(20.0).tracking(tracking);
                        let max_w = Some(165.0 * scale);
                        let spec = editor_input(&doc, style, wrap_anywhere);

                        let mut ts = local_text_system();
                        let pl = unwrap_pl(ts.layout_text(&spec, true, scale, max_w, align, None));
                        assert!(pl.waiting(), "{label}: clean proportional doc must stay waiting");
                        assert!(
                            pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap()),
                            "{label}: wrapped proportional lines must pack into is_fixed_wrap() runs"
                        );
                        assert!(
                            pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && !p.is_fixed_wrap()),
                            "{label}: short lines must stay in disjoint non-fixed-wrap runs"
                        );
                        let exact_y = (20.0 * scale).fract() == 0.0;

                        let mut filled_check = Rc::clone(&pl);
                        let mut ts_fill = local_text_system();
                        let moved = ts_fill
                            .fill_paragraphs_in_place(&mut filled_check, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
                            .expect("fill");
                        assert!(!moved, "{label}: filling proportional waiting wrap must not shift height");
                        assert!(!filled_check.waiting());

                        let drained = drain_clone(&pl);
                        assert_eq!(pl.total_visual_lines(), drained.total_visual_lines(), "{label}: visual lines");
                        assert_eq!(pl.width.to_bits(), drained.width.to_bits(), "{label}: width 0-ULP");
                        assert_eq!(pl.full_width.to_bits(), drained.full_width.to_bits(), "{label}: full_width 0-ULP");
                        assert_eq!(pl.height.to_bits(), drained.height.to_bits(), "{label}: height 0-ULP");

                        let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
                        let mut saw_soft_wrap = false;
                        for &(ls, le) in &ranges[30..36] {
                            let piece = wf.piece_at(ls);
                            assert!(!piece.shaped, "{label}: sample row {ls}..{le} must be waiting");
                            for at in ls..=le {
                                let is_soft = df.visual_line(at, Affinity::Upstream) != df.visual_line(at, Affinity::Downstream);
                                saw_soft_wrap |= is_soft;
                                if !is_soft && at != ls && at != le && (at - ls) % 11 != 0 {
                                    continue;
                                }
                                for side in [Affinity::Upstream, Affinity::Downstream] {
                                    assert_eq!(wf.visual_line(at, side), df.visual_line(at, side), "{label} at={at} {side:?}");
                                    assert_bb_0ulp_x(
                                        wf.caret(at, side, 1.5),
                                        df.caret(at, side, 1.5),
                                        exact_y,
                                        &format!("{label} at={at} {side:?} caret"),
                                    );
                                    assert_eq!(
                                        wf.line_edge_with_affinity(at, side, false),
                                        df.line_edge_with_affinity(at, side, false),
                                        "{label} at={at} {side:?} edge start"
                                    );
                                    assert_eq!(
                                        wf.line_edge_with_affinity(at, side, true),
                                        df.line_edge_with_affinity(at, side, true),
                                        "{label} at={at} {side:?} edge end"
                                    );
                                }
                            }
                            let mid = ls + (le - ls) / 2;
                            let wr = wf.range_boxes_with_lines(ls, mid, false);
                            let dr = df.range_boxes_with_lines(ls, mid, false);
                            assert_eq!(wr.len(), dr.len(), "{label}: range_boxes len");
                            for (k, (wb, db)) in wr.iter().zip(&dr).enumerate() {
                                assert_eq!(wb.2, db.2, "{label}: range_box line {k}");
                                assert_bb_0ulp_x(wb.0, db.0, exact_y, &format!("{label}: range_box {k}"));
                            }
                            let wi = wf.inline_range_boxes(ls, mid);
                            let di = df.inline_range_boxes(ls, mid);
                            assert_eq!(wi.len(), di.len(), "{label}: inline_range_boxes len");
                            for (k, (wb, db)) in wi.iter().zip(&di).enumerate() {
                                assert_eq!((wb.x0.to_bits(), wb.x1.to_bits()), (db.x0.to_bits(), db.x1.to_bits()), "{label}: inline_range_box {k} x");
                            }
                            let cb = df.caret(mid, Affinity::Downstream, 0.0);
                            let y_mid = (cb.y0 + cb.y1) * 0.5;
                            for x in [-4.0, 0.0, cb.x0 + 1.0, 400.0 * scale] {
                                let wh = wf.hit(x, y_mid);
                                let dh = df.hit(x, y_mid);
                                assert_eq!((wh.index, wh.side), (dh.index, dh.side), "{label} hit({x},{y_mid})");
                            }
                        }
                        assert!(saw_soft_wrap, "{label}: fixture must hit soft-wrap boundaries");
                        let (covered, handled_runs) = a11y_coverage_and_soft_wrap_check(&pl, &doc, &label);
                        assert_eq!(covered, doc.len(), "{label}: a11y coverage");
                        assert!(handled_runs >= 1, "{label}: expected handled wrapped a11y run");
                    }
                }
            }
        }
    }

    // Fail-closed gates: bounded wrapping `!can_shape` rows with certified exact wrap breaks defer
    // (while `can_defer_printable` still rejects them), whereas `\t`, `> 2,048 B`, negative
    // tracking, and `Justify` stay eager.
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let over_cap = "AV ".repeat((lazy::PROP_WRAP_MAX_BYTES / 3) + 8);
    assert!(over_cap.len() > lazy::PROP_WRAP_MAX_BYTES);
    let (gate_doc, gate_ranges) = build_doc(70, "\n", |i| match i % 5 {
        0 => format!("dirty arrow {i:02} a->b amber lantern orchard quiet harbor"),
        1 => format!("dirty fat {i:02} 12=>34 amber lantern orchard quiet harbor"),
        2 => format!("dirty colon {i:02}:30 amber lantern orchard quiet harbor"),
        3 => format!("tabbed\t{i:02} amber lantern orchard quiet harbor"),
        _ => over_cap.clone(),
    });
    let mut ts_gate = local_text_system();
    let gate_ascii = ts_gate.ascii_line_with(style, 1.0, false, &[]).expect("gate ascii");
    let gate_fw = lazy::FixedWrapCfg::from_ascii(&gate_ascii, style.family, 1.0, Some(180.0), NonZeroU8::new(4).unwrap(), false).expect("gate fw");
    let pl_gate = unwrap_pl(ts_gate.layout_text(&editor_input(&gate_doc, style, false), true, 1.0, Some(180.0), Alignment::Start, None));
    assert!(pl_gate.waiting(), "bounded wrapping !can_shape rows must defer on edit");
    let gate_flow = TextFlow::Paragraphs(&pl_gate);
    for (i, &(s, e)) in gate_ranges.iter().enumerate() {
        let row_bytes = gate_doc[s..e].as_bytes();
        assert!(!gate_fw.can_defer_printable(&gate_ascii, row_bytes), "exact gate must still reject row {i}");
        if i % 5 >= 3 {
            assert!(gate_flow.piece_at(s).shaped, "tab/over-cap row {i} must stay eager");
        } else if i >= EAGER_START && i + EAGER_END < gate_ranges.len() {
            assert!(!gate_flow.piece_at(s).shaped, "interior wrapping !can_shape row {i} must defer");
        }
    }
    let drained_gate = drain_clone(&pl_gate);
    assert_eq!(drained_gate.paragraphs.len(), gate_ranges.len());
    assert_eq!(pl_gate.total_visual_lines(), drained_gate.total_visual_lines(), "certified wrap lines must match drained");
    assert_eq!(pl_gate.height.to_bits(), drained_gate.height.to_bits(), "certified wrap height must match drained");

    let (clean_doc, _) = make_clean_prop_doc(70, "\n");
    let neg_style = TextStyle::new(14.0, 400.0).lh(20.0).tracking(-3.5);
    let neg_ascii = ts_gate.ascii_line_with(neg_style, 1.0, false, &[]).expect("neg ascii");
    assert!(neg_ascii.shape_plan.is_none(), "non-positive tracked pair advance must disable shape_plan");
    let pl_neg = unwrap_pl(ts_gate.layout_text(&editor_input(&clean_doc, neg_style, false), true, 1.0, Some(120.0), Alignment::Start, None));
    assert!(pl_neg.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "negative tracking must not defer wrapped runs");

    let pl_just = unwrap_pl(ts_gate.layout_text(&editor_input(&clean_doc, style, false), true, 1.0, Some(165.0), Alignment::Justify, None));
    assert!(pl_just.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "Justify must not defer wrapped runs");

    // Regression: 6 leading spaces at 14 px Inter with tracking 0.35 must accumulate selection
    // endpoints in f64 before casting to f32 (25.72499847 vs f32's 25.72500038).
    let lead6_style = TextStyle::new(14.0, 400.0).lh(20.0).tracking(0.35);
    let (lead6_doc, lead6_ranges) = build_doc(70, "\n", |i| {
        format!("      lead6 row {i:02} AV To Wa amber lantern orchard quiet harbor")
    });
    let pl_l6 = unwrap_pl(ts_gate.layout_text(&editor_input(&lead6_doc, lead6_style, false), true, 1.0, Some(165.0), Alignment::Start, None));
    let dr_l6 = drain_clone(&pl_l6);
    let (wf6, df6) = (TextFlow::Paragraphs(&pl_l6), TextFlow::Paragraphs(&dr_l6));
    let (s6, e6) = lead6_ranges[35];
    assert!(!wf6.piece_at(s6).shaped, "6-leading-space wrapped row must stay deferred");
    for (a, b) in [(s6, s6 + 6), (s6 + 6, s6 + 14), (s6, s6 + 14), (s6, e6)] {
        let wr = wf6.range_boxes_with_lines(a, b, false);
        let dr = df6.range_boxes_with_lines(a, b, false);
        assert_eq!(wr.len(), dr.len(), "lead6 {a}..{b} len");
        for (wb, db) in wr.iter().zip(&dr) {
            assert_bb_0ulp_x(wb.0, db.0, true, &format!("lead6 {a}..{b}"));
        }
    }
}

#[test]
fn repeat_narrow_760_389_rebuilds_zero_offscreen_layouts_and_preserves_short_run_skips() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, ranges) = build_doc(1_200, "\n", |i| {
        if i < 300 || (500..700).contains(&i) || i >= 1_000 {
            format!("row {i:04} ok")
        } else if i < 500 {
            format!("clean {i:04} amber lantern orchard quiet harbor copper meadow signal drift pebble willow")
        } else if i < 900 {
            format!("dirty {i:04} a->b amber lantern orchard quiet harbor copper meadow signal drift willow")
        } else {
            format!("tag {i:04} a->b")
        }
    });
    assert!(doc.len() >= lazy::PAIR_TABLE_MIN_BYTES);
    let spec = editor_input(&doc, style, false);
    let mut ts = local_text_system();

    let mut pl0 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl0.waiting());
    assert_eq!(pl0.keyed.as_ref().expect("keyed").recent_narrow_width.get(), None);
    // Shape rows 0..950 while leaving the tail waiting so ownership transfers across widths.
    let _ = ts.fill_paragraphs_in_place(&mut pl0, Duration::MAX, (0.0, 19_000.0), 0.0);
    assert!(pl0.waiting());

    let pl1 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(389.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))));
    assert_eq!(pl1.keyed.as_ref().expect("keyed").recent_narrow_width.get(), Some(389.0));
    let mut pl2 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(pl1))));
    assert_eq!(pl2.keyed.as_ref().expect("keyed").recent_narrow_width.get(), Some(389.0));

    let keep_rows = (0.0, 200.0);
    let mut steps = 0usize;
    while ParagraphLayout::has_evictable_offscreen(&pl2, keep_rows, &[]) {
        let _ = ts.evict_offscreen_paragraphs_in_place(&mut pl2, &doc, keep_rows, &[], Duration::from_secs(5));
        steps += 1;
        assert!(steps <= 64, "bounded eviction must converge to EVICT_DONE");
    }
    assert!(!ParagraphLayout::has_evictable_offscreen(&pl2, keep_rows, &[]));
    {
        let wf = TextFlow::Paragraphs(&pl2);
        assert!(!wf.piece_at(ranges[400].0).shaped, "wide clean can_shape row must be evicted");
        assert!(!wf.piece_at(ranges[920].0).shaped, "narrow-fitting !can_shape row must be evicted");
        for i in 700..900 {
            assert!(wf.piece_at(ranges[i].0).shaped, "wide !can_shape row {i} must be spared under floor");
        }
    }

    // Repeat narrow 760 -> 389 must rebuild zero offscreen layouts.
    let shaped_before = ts.shaped;
    let pl3 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(389.0), Alignment::Start, Some(TextLayout::Paragraphs(pl2))));
    assert_eq!(ts.shaped, shaped_before, "repeat narrow 760 -> 389 must shape 0 paragraphs");
    assert!(pl3.waiting());
    assert!(!TextFlow::Paragraphs(&pl3).piece_at(ranges[400].0).shaped, "wide clean stays deferred wrapped");
    assert!(TextFlow::Paragraphs(&pl3).piece_at(ranges[750].0).shaped, "spared !can_shape stays shaped");
    for p in &*pl3.paragraphs {
        if !p.is_shaped() && p.is_run() && !p.is_fixed_wrap() {
            assert!(AsciiLine::fits_one_line(p.widths[0], Some(360.0)), "short run must stay unpoisoned");
        }
    }

    // Further narrow 389 -> 360 serves the wrapped run (300..500) from the per-row wrap interval cache with 0 rescans; all short runs skip.
    let _ = layout::take_rebreak_run_rescans();
    let pl3b = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(360.0), Alignment::Start, Some(TextLayout::Paragraphs(pl3))));
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "wrapped run 300..500 must rebreak from wrap interval cache with 0 rescans at 360px");
    assert_eq!(pl3b.keyed.as_ref().expect("keyed").recent_narrow_width.get(), Some(360.0));
    let drained_360 = drain_clone(&pl3b);
    assert_eq!(pl3b.height.to_bits(), drained_360.height.to_bits());
    assert_eq!(pl3b.total_visual_lines(), drained_360.total_visual_lines());

    // Unbounded eviction (`Duration::MAX`) on the same `keep_rows` clears floor and evicts spared rows.
    let mut pl4 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(pl3b))));
    while ParagraphLayout::has_evictable_offscreen(&pl4, keep_rows, &[]) {
        let _ = ts.evict_offscreen_paragraphs_in_place(&mut pl4, &doc, keep_rows, &[], Duration::from_secs(5));
    }
    assert!(TextFlow::Paragraphs(&pl4).piece_at(ranges[750].0).shaped);
    assert!(ts.evict_offscreen_paragraphs_in_place(&mut pl4, &doc, keep_rows, &[], Duration::MAX));
    assert_eq!(pl4.keyed.as_ref().expect("keyed").recent_narrow_width.get(), None);
    assert!(!TextFlow::Paragraphs(&pl4).piece_at(ranges[750].0).shaped, "Duration::MAX must evict spared row");
    assert!(!ParagraphLayout::has_evictable_offscreen(&pl4, keep_rows, &[]));

    // Unbounded eviction (`Duration::MAX`) clears `recent_narrow_width` even while shared.
    let pl4_narrow = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(389.0), Alignment::Start, Some(TextLayout::Paragraphs(pl4))));
    let mut pl4_shared = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(pl4_narrow))));
    assert_eq!(pl4_shared.keyed.as_ref().expect("keyed").recent_narrow_width.get(), Some(389.0));
    let held_snap = Rc::clone(&pl4_shared);
    assert!(!ts.evict_offscreen_paragraphs_in_place(&mut pl4_shared, &doc, keep_rows, &[], Duration::MAX));
    assert_eq!(pl4_shared.keyed.as_ref().expect("keyed").recent_narrow_width.get(), None);
    drop(held_snap);

    // Content edit resets `recent_narrow_width` to `None`.
    let pl5 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(389.0), Alignment::Start, Some(TextLayout::Paragraphs(pl4_shared))));
    assert_eq!(pl5.keyed.as_ref().expect("keyed").recent_narrow_width.get(), Some(389.0));
    let mut edited = doc.clone();
    edited.insert(0, 'X');
    let pl6 = unwrap_pl(ts.layout_text_owned(&editor_input(&edited, style, false), true, 1.0, Some(389.0), Alignment::Start, Some(TextLayout::Paragraphs(pl5))));
    assert_eq!(pl6.keyed.as_ref().expect("keyed").recent_narrow_width.get(), None);

    // Hard cap (`64 KiB` / `1,024` paras) holds across `Duration::ZERO` chunked bounded eviction.
    let (cap_doc, cap_ranges) = build_doc(1_600, "\n", |i| {
        if i < 1_400 {
            format!("dirty {i:04} a->b amber lantern orchard quiet harbor copper meadow signal drift willow")
        } else {
            format!("row {i:04} ok")
        }
    });
    let cap_spec = editor_input(&cap_doc, style, false);
    let mut ts_cap = local_text_system();
    let mut c0 = unwrap_pl(ts_cap.layout_text_owned(&cap_spec, true, 1.0, Some(760.0), Alignment::Start, None));
    let _ = ts_cap.fill_paragraphs_in_place(&mut c0, Duration::MAX, (0.0, 29_000.0), 0.0);
    let c1 = unwrap_pl(ts_cap.layout_text_owned(&cap_spec, true, 1.0, Some(389.0), Alignment::Start, Some(TextLayout::Paragraphs(c0))));
    let mut c2 = unwrap_pl(ts_cap.layout_text_owned(&cap_spec, true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(c1))));
    let mut zero_steps = 0usize;
    while ParagraphLayout::has_evictable_offscreen(&c2, keep_rows, &[]) {
        let _ = ts_cap.evict_offscreen_paragraphs_in_place(&mut c2, &cap_doc, keep_rows, &[], Duration::ZERO);
        zero_steps += 1;
        assert!(zero_steps <= 256, "zero-budget cap eviction must settle within 256 steps");
    }
    let (mut spared_paras, mut spared_bytes, mut evicted_dirty) = (0usize, 0usize, 0usize);
    let cf = TextFlow::Paragraphs(&c2);
    for &(s, e) in &cap_ranges[12..1_400] {
        let p = cf.piece_at(s);
        if p.shaped {
            spared_paras += 1;
            spared_bytes += e - s;
        } else {
            evicted_dirty += 1;
        }
    }
    assert!(spared_paras > 0 && evicted_dirty > 0, "expected partial sparing at 64 KiB cap");
    assert!(spared_paras <= keying::RESIZE_PROTECT_MAX_PARAS);
    assert!(spared_bytes <= keying::RESIZE_PROTECT_MAX_BYTES);
    assert!(!ParagraphLayout::has_evictable_offscreen(&c2, keep_rows, &[]));
}

#[test]
fn pair_cache_table_used_in_proportional_wrap_loop_with_zero_csr_lookups() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut ts = local_text_system();

    // 1. `exact_char_advance` matches shaped clusters bit-for-bit across all 95 tails & kern pairs.
    for scale in [1.0_f32, 1.333, 2.0] {
        let ascii = ts.ascii_line_with(style, scale, false, &[]).expect("inter ascii");
        assert!(ascii.shape_plan.is_some(), "Inter must build verified shape_plan at scale={scale}");
        for b in 0x20u8..0x7f {
            let buf = [b];
            let s = std::str::from_utf8(&buf).expect("ascii");
            let l = ts.layout_input(&TextInput { dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(s, &[], style) }, scale, None, Alignment::Start, Keep::Owned);
            let cl = l.lines().next().unwrap().runs().next().unwrap().clusters().next().unwrap();
            assert_eq!(cl.advance().to_bits(), ascii.exact_char_advance(b, None).to_bits(), "tail {b:#x} s={scale}");
        }
        for pair in ["AV", "VA", "To", "Wa", "Ta", "Yo", "Wo", "LT"] {
            let l = ts.layout_input(&TextInput { dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(pair, &[], style) }, scale, None, Alignment::Start, Keep::Owned);
            let pb = pair.as_bytes();
            let cl = l.lines().next().unwrap().runs().next().unwrap().clusters().next().unwrap();
            assert_eq!(cl.advance().to_bits(), ascii.exact_char_advance(pb[0], Some(pb[1])).to_bits(), "pair {pair} s={scale}");
        }
    }

    // 2. Rejected lines (even with `eligible_known = true`) must never materialize the pair table.
    let ascii = ts.ascii_line_with(style, 1.333, false, &[]).expect("inter");
    let fw = lazy::FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, Some(180.0 * 1.333), NonZeroU8::new(4).unwrap(), false).expect("prop fw");
    let reject_cache = lazy::AsciiPairCache::default();
    reject_cache.add_scan_bytes(lazy::PAIR_TABLE_MIN_BYTES);
    let over = "AV ".repeat((lazy::PROP_WRAP_MAX_BYTES / 3) + 4);
    let _ = lazy::take_pair_table_builds();
    for bad in ["AV To a->b", "AV\tTo", "AV café", over.as_str()] {
        assert!(fw.measure_line_with_pairs(&ascii, bad, true, Some(&reject_cache)).is_none(), "must reject {bad:?}");
    }
    assert_eq!(lazy::take_pair_table_builds(), 0, "rejected lines must not allocate pair table");

    // 3. Cold cache (< 32 KiB) bypasses table; warm cache builds once with 0 CSR lookups.
    let (doc, doc_ranges) = build_doc(650, "\n", |i| {
        if i % 10 == 5 {
            format!("dirty {i:03} a->b amber lantern orchard quiet harbor copper meadow signal")
        } else {
            format!("AV To Wa {i:03} amber lantern orchard quiet harbor copper meadow signal drift")
        }
    });
    assert!(doc.len() >= lazy::PAIR_TABLE_MIN_BYTES);
    let lines: Vec<&str> = doc.lines().collect();
    let cold_cache = lazy::AsciiPairCache::default();
    cold_cache.add_scan_bytes(lazy::PAIR_TABLE_MIN_BYTES - 1);
    let _ = lazy::take_pair_table_builds();
    let _ = fw.measure_line_with_pairs(&ascii, lines[0], false, Some(&cold_cache));
    assert_eq!(lazy::take_pair_table_builds(), 0, "< 32 KiB must bypass pair table");

    let ref_metrics: Vec<_> = lines.iter().map(|s| fw.measure_line(&ascii, s, false)).collect();
    let warm_cache = lazy::AsciiPairCache::default();
    warm_cache.add_scan_bytes(lazy::PAIR_TABLE_MIN_BYTES);
    let _ = (lazy::take_pair_table_builds(), take_pair_delta_lookups());
    for (s, want) in lines.iter().zip(&ref_metrics) {
        let got = fw.measure_line_with_pairs(&ascii, s, true, Some(&warm_cache));
        assert_eq!(got.is_some(), want.is_some());
        if let (Some(g), Some(w)) = (got, *want) {
            assert_eq!(g.lines, w.lines);
            assert_eq!(g.height.to_bits(), w.height.to_bits());
            assert_eq!(g.widths[0].to_bits(), w.widths[0].to_bits());
            assert_eq!(g.widths[1].to_bits(), w.widths[1].to_bits());
        }
    }
    assert_eq!(lazy::take_pair_table_builds(), 1, "warm proportional wrap must build pair table once");
    assert_eq!(take_pair_delta_lookups(), 0, "warm proportional wrap must issue 0 CSR pair_delta lookups");

    // 4. Cached `LineScan` `PRINTABLE` must never bypass `can_shape` in `key_paragraphs`.
    let spec = editor_input(&doc, style, false);
    let mut scan = None;
    let mut found_wide = Vec::new();
    let wide_runs = Runs { ascii: &ascii, max_width: Some(4_000.0), edit: true, eager: (EAGER_START, EAGER_END), fixed_wrap: None, pairs: None, wrap_stage: None, wrap_lookup: None };
    key_paragraphs(&spec, &[], 0x7351, true, 0, doc.len(), Flow::Ltr, None, Some(wide_runs), &mut scan, &mut found_wide);
    assert!(scan.is_some(), "wide pass must populate LineScan");

    let mut found_ref = Vec::new();
    let mut scan_ref = None;
    let narrow_ref = Runs { ascii: &ascii, max_width: Some(180.0 * 1.333), edit: false, eager: (0, 0), fixed_wrap: Some(fw), pairs: None, wrap_stage: None, wrap_lookup: None };
    key_paragraphs(&spec, &[], 0x7351, true, 0, doc.len(), Flow::Ltr, None, Some(narrow_ref), &mut scan_ref, &mut found_ref);
    assert!(scan_ref.is_none(), "edit=false without cache must not allocate LineScan");

    let pass_cache = lazy::AsciiPairCache::default();
    let mut found_tab = Vec::new();
    let narrow_tab = Runs { ascii: &ascii, max_width: Some(180.0 * 1.333), edit: false, eager: (0, 0), fixed_wrap: Some(fw), pairs: Some(&pass_cache), wrap_stage: None, wrap_lookup: None };
    let _ = (lazy::take_pair_table_builds(), take_pair_delta_lookups());
    key_paragraphs(&spec, &[], 0x7351, true, 0, doc.len(), Flow::Ltr, None, Some(narrow_tab), &mut scan, &mut found_tab);
    assert!(scan.is_some(), "edit=false must preserve consumed LineScan cache");
    assert_eq!(lazy::take_pair_table_builds(), 1, "key_paragraphs narrow pass must build table once");
    assert_eq!(take_pair_delta_lookups(), 0, "key_paragraphs narrow pass must issue 0 CSR lookups");
    assert_eq!(found_tab.len(), found_ref.len());
    for (g, r) in found_tab.iter().zip(&found_ref) {
        assert_eq!((g.0, g.1, g.5.map(|x| (x.lines, x.fixed_wrap))), (r.0, r.1, r.5.map(|x| (x.lines, x.fixed_wrap))), "LineScan PRINTABLE must match uncached keying");
    }
    let dirty_ranges: Vec<(usize, usize)> = doc_ranges.iter().copied().zip(lines.iter().copied())
        .filter(|&(_, l)| l.contains("a->b"))
        .map(|(r, _)| r)
        .collect();
    assert_eq!(dirty_ranges.len(), 65);
    let eager_off: Vec<(usize, usize)> = found_tab.iter().filter(|f| f.5.is_none()).map(|f| (f.0, f.1)).collect();
    assert_eq!(eager_off, dirty_ranges, "LineScan PRINTABLE must not bypass can_shape for any a->b row");
    let wrapped_runs = found_tab.iter().filter(|f| f.5.is_some_and(|r| r.fixed_wrap && r.lines > 1)).count();
    assert!(wrapped_runs >= 60, "clean wrapping blocks must pack into fixed_wrap runs");
    for require_exact_width in [false, true] {
        let (mut f_ref, mut f_tab, mut s_ref) = (Vec::new(), Vec::new(), None);
        let r_ref = Runs { ascii: &ascii, max_width: Some(180.0 * 1.333), edit: false, eager: (0, 0), fixed_wrap: Some(fw), pairs: None, wrap_stage: None, wrap_lookup: None };
        keying::key_paragraphs_with_bounded(&spec, &[], 0x7351, true, 0, doc.len(), Flow::Ltr, None, Some(r_ref), true, require_exact_width, &mut s_ref, &mut f_ref);
        let r_tab = Runs { ascii: &ascii, max_width: Some(180.0 * 1.333), edit: false, eager: (0, 0), fixed_wrap: Some(fw), pairs: Some(&pass_cache), wrap_stage: None, wrap_lookup: None };
        keying::key_paragraphs_with_bounded(&spec, &[], 0x7351, true, 0, doc.len(), Flow::Ltr, None, Some(r_tab), true, require_exact_width, &mut scan, &mut f_tab);
        assert!(scan.is_some(), "edit=false must preserve consumed LineScan cache");
        assert_eq!(f_tab.len(), f_ref.len());
        for (g, r) in f_tab.iter().zip(&f_ref) {
            assert_eq!((g.0, g.1, g.5.map(|x| (x.lines, x.fixed_wrap))), (r.0, r.1, r.5.map(|x| (x.lines, x.fixed_wrap))), "exact={require_exact_width}: LineScan PRINTABLE must match uncached keying");
        }
        let eager_ranges: Vec<(usize, usize)> = f_tab.iter().filter(|f| f.5.is_none()).map(|f| (f.0, f.1)).collect();
        let expected_uncertified: Vec<(usize, usize)> = doc_ranges.iter().copied().zip(lines.iter().copied())
            .filter(|&(_, l)| {
                let certified = if require_exact_width {
                    fw.measure_bounded_line_exact_width(&ascii, l, None).is_some()
                } else {
                    fw.measure_bounded_line(&ascii, l, None).is_some()
                };
                l.contains("a->b") && !certified
            })
            .map(|(r, _)| r)
            .collect();
        if !require_exact_width {
            assert!(!expected_uncertified.is_empty() && expected_uncertified.len() < 65, "fixture must contain both certified and uncertified a->b rows (got {})", expected_uncertified.len());
        }
        assert_eq!(eager_ranges, expected_uncertified, "exact={require_exact_width}: each uncertified a->b row (and only those rows) must stay eager");
        assert!(f_tab.iter().any(|f| f.5.is_some_and(|r| r.fixed_wrap && r.lines > 1)), "wrapping rows must pack into fixed_wrap runs");
    }
    let (mut gbuf, mut msums) = (Vec::new(), lazy::MonoCellSums::default());
    for &line in lines.iter().filter(|l| l.contains("a->b")) {
        assert!(!fw.can_defer_printable(&ascii, line.as_bytes()), "exact gate must still reject {line:?}");
        for require_exact_width in [false, true] {
            assert!(fw.measure_for_keying(&ascii, line, true, false, require_exact_width, Some(&pass_cache), None, &mut gbuf, &mut msums).is_none());
            let want_some = if require_exact_width {
                fw.measure_bounded_line_exact_width(&ascii, line, None).is_some()
            } else {
                fw.measure_bounded_line(&ascii, line, None).is_some()
            };
            let got = fw.measure_for_keying(&ascii, line, true, true, require_exact_width, Some(&pass_cache), None, &mut gbuf, &mut msums);
            assert_eq!(got.is_some(), want_some, "exact={require_exact_width}: measure_for_keying mismatch for {line:?}");
            if let Some((_, _, exact)) = got {
                assert!(!exact, "LineScan PRINTABLE must never mark a->b as exact/cacheable");
            }
        }
    }
}

fn evict_all_outside(ts: &mut TextSystem, pl: &mut Rc<ParagraphLayout>, doc: &str, keep_rows: (f32, f32)) {
    let mut steps = 0usize;
    while ParagraphLayout::has_evictable_offscreen(pl, keep_rows, &[]) {
        let _ = ts.evict_offscreen_paragraphs_in_place(pl, doc, keep_rows, &[], Duration::MAX);
        steps += 1;
        assert!(steps <= 64, "unbounded eviction must converge");
    }
}

fn assert_cold_parity(got: &ParagraphLayout, cold: &ParagraphLayout, exact_y: bool, probes: &[usize], label: &str) {
    assert_eq!(got.total_visual_lines(), cold.total_visual_lines(), "{label}: visual lines");
    assert_eq!(got.width.to_bits(), cold.width.to_bits(), "{label}: width 0-ULP");
    assert_eq!(got.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width 0-ULP");
    if exact_y {
        assert_eq!(got.height.to_bits(), cold.height.to_bits(), "{label}: height 0-ULP");
    } else {
        assert!((got.height - cold.height).abs() <= 1e-2, "{label}: height got={} cold={}", got.height, cold.height);
    }
    let (gf, cf) = (TextFlow::Paragraphs(got), TextFlow::Paragraphs(cold));
    for &at in probes {
        assert_eq!(gf.visual_line(at, Affinity::Downstream), cf.visual_line(at, Affinity::Downstream), "{label}: vline at={at}");
        assert_bb_0ulp_x(gf.caret(at, Affinity::Downstream, 1.5), cf.caret(at, Affinity::Downstream, 1.5), exact_y, &format!("{label}: caret at={at}"));
    }
}

#[test]
fn unchanged_full_prefix_reuse_matrix_and_negative_controls() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let med = |i: usize| format!("clean {i:03} amber lantern orchard quiet harbor copper meadow signal drift pebble willow");
    let wide = |i: usize| format!("{} amber lantern orchard quiet harbor copper meadow signal drift", med(i));
    let mut cold_ts = local_text_system();
    let mut model_id = 7_351u64;

    for scale in [1.0_f32, 1.25, 1.333, 2.0] {
        let exact_y = (20.0 * scale).fract() == 0.0;
        let mut ts = local_text_system();
        for sep in ["\n", "\r\n"] {
            let sep_name = if sep == "\n" { "lf" } else { "crlf" };
            for trailing_nl in [false, true] {
                for (kind, single, expect_fw) in [
                    ("single_plain", true, false),
                    ("single_wrap", true, true),
                    ("multi_plain", false, false),
                    ("multi_wrap", false, true),
                ] {
                    let count = if single { 72 } else { 96 };
                    let (mut doc, ranges) = build_doc(count, sep, |i| match (single, expect_fw) {
                        (true, false) => med(i),
                        (true, true) => wide(i),
                        (false, false) => if i < 32 { wide(i) } else { med(i) },
                        (false, true) => if i < 32 { med(i) } else { wide(i) },
                    });
                    if trailing_nl {
                        doc.push_str(sep);
                    }
                    let (mid_s, mid_e) = ranges[count / 2];
                    let (last_s, last_e) = ranges[count - 1];
                    let probes: Vec<usize> = if exact_y {
                        vec![0, mid_s, mid_e, last_s, last_e, doc.len()]
                    } else {
                        vec![0, mid_s, mid_e]
                    };
                    for with_hint in [false, true] {
                        keying::clear_edit_hints();
                        ts.paragraphs.clear();
                        ts.last_paragraphs = None;
                        let label = format!("s={scale} {sep_name} tnl={trailing_nl} {kind} hint={with_hint}");
                        let mut spec = editor_input(&doc, style, false);
                        if with_hint {
                            model_id += 1;
                            let h = keying::fx_hash_bytes(doc.as_bytes());
                            let sk = 0x7351_0000_0000_0000u64 ^ h ^ u64::from(scale.to_bits());
                            ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model_id, 1, h, None);
                            ParagraphLayout::certify_edit_hint_shape(doc.as_ptr().addr(), doc.len(), h, sk);
                            spec.shape_key = Some(sk);
                        }
                        let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(760.0 * scale), Alignment::Start, None));
                        let keep = if single { (1_000_000.0, 1_000_200.0) } else { (0.0, 40.0 * scale) };
                        evict_all_outside(&mut ts, &mut pl, &doc, keep);
                        assert!(pl.waiting(), "{label}: must remain waiting after eviction");
                        assert!(pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_fixed_wrap() == expect_fw), "{label}: expected fixed_wrap={expect_fw} run");
                        if exact_y {
                            let tail = &pl.paragraphs[pl.paragraphs.len() - 1 - usize::from(trailing_nl)];
                            assert!(!tail.is_shaped() && tail.is_fixed_wrap() == expect_fw, "{label}: tail waiting class mismatch");
                            if single && !trailing_nl {
                                assert_eq!(pl.paragraphs.len(), 1, "{label}: expected single all-waiting record");
                            } else if !single {
                                assert!(pl.paragraphs.len() > 1, "{label}: expected multi-record evicted layout");
                            }
                        }
                        let k = pl.keyed.as_ref().expect("keyed");
                        let mut last_diff = None;
                        let b = keying::reuse_bounds(&pl, &doc, keying::lookup_edit_hint(&doc), pl.lazy.as_deref().map(|l| &l.content), true, spec.shape_key, &[], true, k.style_key, None, k.start_flow, &mut last_diff)
                            .expect("full-prefix reuse bounds");
                        assert_eq!((b.head_len, b.tail_start, b.byte_delta), (pl.paragraphs.len(), pl.paragraphs.len(), 0), "{label}: full-prefix bounds");
                        for w in [389.0_f32, 760.0, 389.0] {
                            ts.paragraphs.clear();
                            let before = ts.shaped;
                            pl = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(w * scale), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
                            assert_eq!(ts.shaped - before, 0, "{label} w={w}: unchanged rebreak must shape 0 paragraphs");
                            cold_ts.paragraphs.clear();
                            cold_ts.last_paragraphs = None;
                            let cold = unwrap_pl(cold_ts.layout_text(&editor_input(&doc, style, false), true, scale, Some(w * scale), Alignment::Start, None));
                            assert_cold_parity(&pl, &cold, exact_y, &probes, &format!("{label} w={w}"));
                        }
                    }
                }
            }
        }
    }

    // Same-width cache-cleared relayout (`head_len == ps.len()`): no panic, no extra EOF blank, 0 shapes.
    keying::clear_edit_hints();
    let mut ts = local_text_system();
    for trailing_nl in [false, true] {
        let (mut doc, ranges) = build_doc(72, "\n", &med);
        if trailing_nl { doc.push('\n'); }
        let spec = editor_input(&doc, style, false);
        let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
        evict_all_outside(&mut ts, &mut pl, &doc, (1_000_000.0, 1_000_200.0));
        ts.paragraphs.clear();
        ts.last_paragraphs = None;
        let before = ts.shaped;
        let same = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(760.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl)))));
        assert_eq!(ts.shaped - before, 0, "same-width tnl={trailing_nl}: must shape 0 paragraphs");
        assert_eq!(same.paragraphs.len(), pl.paragraphs.len(), "same-width tnl={trailing_nl}: no extra EOF blank");
        assert_eq!(same.paragraph(same.paragraphs.len() - 1).expect("last").end_byte(), doc.len());
        assert_cold_parity(&same, &pl, true, &[0, ranges[36].0, ranges[71].1, doc.len()], "same-width");
    }

    // Negative controls: same-length 1-byte edit at first & final byte of final waiting run,
    // plus layout-affecting Span addition and attribute change on the final paragraph.
    let (doc, ranges) = build_doc(96, "\n", |i| if i < 32 { wide(i) } else { med(i) });
    let mut pl = unwrap_pl(ts.layout_text_owned(&editor_input(&doc, style, false), true, 1.0, Some(760.0), Alignment::Start, None));
    evict_all_outside(&mut ts, &mut pl, &doc, (0.0, 40.0));
    let last_rec = pl.paragraph(pl.paragraphs.len() - 1).expect("tail run");
    assert!(!last_rec.is_shaped(), "tail record must be waiting");
    let (k, lazy_src) = (pl.keyed.as_ref().expect("keyed"), pl.lazy.as_deref().map(|l| &l.content));
    for edit_at in [last_rec.start_byte(), last_rec.end_byte() - 1] {
        let mut edited = doc.clone();
        edited.replace_range(edit_at..edit_at + 1, "Z");
        let mut last_diff = None;
        let b = keying::reuse_bounds(&pl, &edited, None, lazy_src, true, None, &[], true, k.style_key, None, k.start_flow, &mut last_diff);
        assert!(b.is_none_or(|b| b.head_len < pl.paragraphs.len()), "1-byte edit at {edit_at} must not reuse full prefix");
        let got = unwrap_pl(ts.layout_text(&editor_input(&edited, style, false), true, 1.0, Some(389.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl)))));
        cold_ts.paragraphs.clear();
        cold_ts.last_paragraphs = None;
        let cold = unwrap_pl(cold_ts.layout_text(&editor_input(&edited, style, false), true, 1.0, Some(389.0), Alignment::Start, None));
        assert_cold_parity(&drain_clone(&got), &drain_clone(&cold), true, &[0, edit_at, edited.len()], "eof-1byte-edit");
    }
    let (ls, le) = ranges[95];
    let bold_spans = [Span::new(ls, le).bold()];
    let mut last_diff = None;
    let bs = keying::reuse_bounds(&pl, &doc, None, lazy_src, true, None, &bold_spans, true, k.style_key, None, k.start_flow, &mut last_diff);
    assert!(bs.is_none_or(|b| b.head_len < pl.paragraphs.len()), "layout span addition must clear spans_eq");
    let before = ts.shaped;
    let bold_spec = TextInput { spans: &bold_spans, ..editor_input(&doc, style, false) };
    let pl_bold = unwrap_pl(ts.layout_text(&bold_spec, true, 1.0, Some(389.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl)))));
    assert!(ts.shaped > before && TextFlow::Paragraphs(&pl_bold).piece_at(ls).shaped, "span addition must reshape final paragraph");
    let italic_spans = [Span::new(ls, le).italic()];
    let before_it = ts.shaped;
    let it_spec = TextInput { spans: &italic_spans, ..editor_input(&doc, style, false) };
    let pl_it = unwrap_pl(ts.layout_text(&it_spec, true, 1.0, Some(389.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl_bold))));
    assert!(ts.shaped > before_it, "layout span attr change must clear spans_eq and reshape");
    cold_ts.paragraphs.clear();
    cold_ts.last_paragraphs = None;
    let cold_it = unwrap_pl(cold_ts.layout_text(&it_spec, true, 1.0, Some(389.0), Alignment::Start, None));
    assert_cold_parity(&drain_clone(&pl_it), &drain_clone(&cold_it), true, &[0, ls, le, doc.len()], "eof-span-italic");
    keying::clear_edit_hints();
}

#[test]
fn inplace_same_length_mutation_does_not_spoof_diff_cached() {
    keying::clear_edit_hints();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let orig = "alpha line one\nbravo line two\ncharlie line three\ndelta line four";
    let both = "Xlpha line one\nbravo line two\ncharlie line three\ndelta line fouX";
    let cases = [
        ("first", "Xlpha line one\nbravo line two\ncharlie line three\ndelta line four", 0usize, 0usize, 1usize),
        ("last", "alpha line one\nbravo line two\ncharlie line three\ndelta line fouX", 3usize, 3usize, orig.len() - 1),
    ];
    for (label, replacement, want_head, dirty_idx, probe) in cases {
        for next_w in [260.0_f32, 300.0] {
            let mut ts = local_text_system();
            let mut cold_ts = local_text_system();
            let mut doc = String::with_capacity(orig.len() * 2);
            doc.push_str(orig);
            let ptr = doc.as_ptr();
            let pl0 = unwrap_pl(ts.layout_text(&editor_input(&doc, style, false), true, 1.0, Some(400.0), Alignment::Start, None));
            assert!(!pl0.waiting() && pl0.lazy.is_none(), "{label}: short doc must be settled");
            // Unchanged reflow populates `ts.last_diff` for `(old_rc_ptr, len, doc_ptr, len)`.
            let pl1 = unwrap_pl(ts.layout_text(&editor_input(&doc, style, false), true, 1.0, Some(300.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl0)))));
            assert!(!pl1.waiting() && pl1.lazy.is_none());
            let k0 = pl0.keyed.as_ref().expect("keyed");
            let k1 = pl1.keyed.as_ref().expect("keyed");
            assert_eq!(k1.content.as_deref().expect("content").as_ptr(), k0.content.as_deref().expect("content").as_ptr());

            let mut last_diff = None;
            let b0 = keying::reuse_bounds(&pl1, &doc, None, None, true, None, &[], true, k1.style_key, None, k1.start_flow, &mut last_diff).expect("unchanged");
            assert_eq!((b0.head_len, b0.tail_start, b0.byte_delta), (4, 4, 0));

            doc.clear();
            doc.push_str(replacement);
            assert_eq!(doc.as_ptr(), ptr, "{label}: String buffer must be reused in place");
            assert_eq!(doc.len(), orig.len(), "{label}: replacement must keep byte length");

            let b1 = keying::reuse_bounds(&pl1, &doc, None, None, true, None, &[], true, k1.style_key, None, k1.start_flow, &mut last_diff).expect("edited bounds");
            assert_eq!(b1.head_len, want_head, "{label} w={next_w}: in-place edit must not spoof diff_cached");

            let pl2 = unwrap_pl(ts.layout_text(&editor_input(&doc, style, false), true, 1.0, Some(next_w), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl1)))));
            assert_ne!(pl2.paragraphs[dirty_idx].key, pl1.paragraphs[dirty_idx].key, "{label} w={next_w}: dirty paragraph must re-key");
            assert_eq!(pl2.paragraphs[3 - dirty_idx].key, pl1.paragraphs[3 - dirty_idx].key, "{label} w={next_w}: untouched paragraph keeps key");
            let cold = unwrap_pl(cold_ts.layout_text(&editor_input(&doc, style, false), true, 1.0, Some(next_w), Alignment::Start, None));
            assert_cold_parity(&pl2, &cold, true, &[0, probe, 15, orig.len() - 1, orig.len()], &format!("inplace-{label}-w{next_w}"));

            if label == "last" && next_w == 260.0 {
                doc.clear();
                doc.push_str(both);
                assert_eq!(doc.as_ptr(), ptr);
                let b2 = keying::reuse_bounds(&pl1, &doc, None, None, true, None, &[], true, k1.style_key, None, k1.start_flow, &mut last_diff).expect("second edit");
                assert_eq!(b2.head_len, 0, "second in-place edit at byte 0 must invalidate cached partial prefix");
            }
        }
    }
    keying::clear_edit_hints();
}

#[test]
fn direction_switch_plaintext_and_fixed_invalidates_reuse() {
    keying::clear_edit_hints();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = "hello world\nשלום עולם";
    let make_spec = |dir: TextDir| TextInput { dir, ..editor_input(doc, style, false) };
    let mut ts = local_text_system();
    let pl_plain = unwrap_pl(ts.layout_text(&make_spec(TextDir::Plaintext(Some(Flow::Ltr))), true, 1.0, Some(400.0), Alignment::Start, None));
    assert_eq!((pl_plain.paragraphs[0].flow(), pl_plain.paragraphs[1].flow()), (Flow::Ltr, Flow::Rtl));
    let k = pl_plain.keyed.as_ref().expect("keyed");
    let mut last_diff = None;
    assert!(
        keying::reuse_bounds(&pl_plain, doc, None, None, true, None, &[], true, k.style_key, Some(Flow::Ltr), k.start_flow, &mut last_diff).is_none(),
        "switching forced direction from None to Some(Ltr) must reject reuse_bounds"
    );
    for w in [400.0_f32, 300.0] {
        let pl_ltr = unwrap_pl(ts.layout_text(&make_spec(TextDir::Fixed(Flow::Ltr)), true, 1.0, Some(w), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl_plain)))));
        assert_eq!((pl_ltr.paragraphs[0].flow(), pl_ltr.paragraphs[1].flow()), (Flow::Ltr, Flow::Ltr), "w={w}: plaintext->Fixed(Ltr) must not retain RTL final paragraph");
        assert_ne!(pl_ltr.keyed.as_ref().expect("keyed").style_key, k.style_key, "w={w}: forced dir must enter style_key");
        let mut cold_ts = local_text_system();
        let cold = unwrap_pl(cold_ts.layout_text(&make_spec(TextDir::Fixed(Flow::Ltr)), true, 1.0, Some(w), Alignment::Start, None));
        assert_cold_parity(&pl_ltr, &cold, true, &[0, doc.len()], &format!("plain-to-ltr-w{w}"));
    }
    let pl_ltr = unwrap_pl(ts.layout_text(&make_spec(TextDir::Fixed(Flow::Ltr)), true, 1.0, Some(300.0), Alignment::Start, None));
    let pl_back = unwrap_pl(ts.layout_text(&make_spec(TextDir::Plaintext(Some(Flow::Ltr))), true, 1.0, Some(260.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl_ltr))));
    assert_eq!(pl_back.paragraphs[1].flow(), Flow::Rtl, "Fixed(Ltr)->plaintext must restore RTL final paragraph");

    let rtl_doc = "שלום עולם\nhello world";
    let pl_rp = unwrap_pl(ts.layout_text(&TextInput { dir: TextDir::Plaintext(Some(Flow::Rtl)), ..editor_input(rtl_doc, style, false) }, true, 1.0, Some(400.0), Alignment::Start, None));
    assert_eq!((pl_rp.paragraphs[0].flow(), pl_rp.paragraphs[1].flow()), (Flow::Rtl, Flow::Ltr));
    let pl_rf = unwrap_pl(ts.layout_text(&TextInput { dir: TextDir::Fixed(Flow::Rtl), ..editor_input(rtl_doc, style, false) }, true, 1.0, Some(300.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl_rp))));
    assert_eq!((pl_rf.paragraphs[0].flow(), pl_rf.paragraphs[1].flow()), (Flow::Rtl, Flow::Rtl), "plaintext(Rtl)->Fixed(Rtl) must not retain LTR final paragraph");
    keying::clear_edit_hints();
}
