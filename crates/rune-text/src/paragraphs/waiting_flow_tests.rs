use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

fn editor_input<'a>(content: &'a str, style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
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

fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl;
    }
    let _ = ts.fill_paragraphs_in_place(
        &mut pl,
        std::time::Duration::MAX,
        (0.0, f32::INFINITY),
        f32::INFINITY,
    );
    assert!(!pl.waiting(), "finish_fill must drain all waiting paragraphs");
    pl
}

fn assert_bb_close(a: BoundingBox, b: BoundingBox, x_tol: f32, y_tol: f32, label: &str) {
    assert!(
        (a.x0 - b.x0).abs() <= x_tol && (a.x1 - b.x1).abs() <= x_tol,
        "{label}: x mismatch waiting={a:?} drained={b:?} (tol={x_tol})"
    );
    assert!(
        (a.y0 - b.y0).abs() <= y_tol && (a.y1 - b.y1).abs() <= y_tol,
        "{label}: y mismatch waiting={a:?} drained={b:?} (tol={y_tol})"
    );
}

fn check_waiting_parity(sep: &str, style: TextStyle, x_tol: f32, label: &str) {
    let mut ts = local_text_system();
    let (mut doc, _) = build_doc(1_500, sep, |i| format!("row {i:04} AVATAR To Wa 0123456789"));
    let max_w = Some(480.0);
    let model = 42u64;
    let hash0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, hash0, None);
    let pl0 = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, style), true, 1.0, max_w, Alignment::Start, None),
        label,
    );
    assert!(pl0.waiting(), "{label}: initial layout must retain waiting runs");

    // Prepend two lines with an edit hint so the suffix shifts via ShiftTable without rewriting tail runs.
    let prefix = format!("added{sep}lines{sep}");
    doc.insert_str(0, &prefix);
    let hash1 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        2,
        hash1,
        Some((1, 2, hash0, hash1, 0, 0, prefix.len() as u32)),
    );
    let pl = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            1.0,
            max_w,
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ),
        label,
    );
    assert!(pl.waiting(), "{label}: spliced layout must stay waiting");
    assert!(pl.shift_span_count() > 0, "{label}: prepend must activate ShiftTable");
    assert!(
        pl.paragraphs.iter().any(|q| !q.is_shaped() && q.lines > 1),
        "{label}: spliced layout must still contain packed multi-line waiting runs"
    );

    let drained = finish_fill(&mut ts, Rc::clone(&pl));
    assert!(pl.waiting() && pl.shift_span_count() > 0, "{label}: waiting snapshot must remain untouched");

    // Collect line start..end ranges directly from the document.
    let mut lines = Vec::new();
    let mut off = 0usize;
    for raw in doc.split('\n') {
        let trimmed = raw.strip_suffix('\r').unwrap_or(raw);
        lines.push((off, off + trimmed.len()));
        off += raw.len() + 1;
    }

    let w = TextFlow::Paragraphs(&pl);
    let d = TextFlow::Paragraphs(&drained);

    // Find a shaped paragraph directly following a multi-line unshaped run to test stepping up into the run.
    let after_run_line = pl
        .paragraphs
        .windows(2)
        .enumerate()
        .find_map(|(i, win)| (!win[0].is_shaped() && win[0].lines > 1 && win[1].is_shaped()).then_some(i + 1))
        .map(|k| pl.paragraph_line_offset(k));

    let mut sample_lines = vec![0, 1, 5, 6, 7, 100, 512, 513, 514, 515, 516, 517, 900, 1_028, 1_490, lines.len() - 1];
    if let Some(li) = after_run_line {
        sample_lines.push(li);
        if li > 0 {
            sample_lines.push(li - 1);
        }
    }

    for li in sample_lines {
        if li >= lines.len() {
            continue;
        }
        let (ls, le) = lines[li];
        let mid = ls + (le - ls) / 2;
        let mut bytes = vec![ls, mid, le];
        if sep == "\r\n" && le + 1 < doc.len() {
            bytes.push(le + 1); // Between '\r' and '\n': must advance to next line matching split_run.
        }
        for at in bytes {
            for aff in [crate::Affinity::Downstream, crate::Affinity::Upstream] {
                assert_eq!(w.visual_line(at, aff), d.visual_line(at, aff), "{label}: visual_line at {at} ({aff:?})");
                assert_eq!(w.at_visual_edge(at, aff, true), d.at_visual_edge(at, aff, true), "{label}: edge top at {at}");
                assert_eq!(w.at_visual_edge(at, aff, false), d.at_visual_edge(at, aff, false), "{label}: edge bot at {at}");
                assert_eq!(w.line_edge_with_affinity(at, aff, false), d.line_edge_with_affinity(at, aff, false), "{label}: line_edge_aff start at {at}");
                assert_eq!(w.line_edge_with_affinity(at, aff, true), d.line_edge_with_affinity(at, aff, true), "{label}: line_edge_aff end at {at}");
                let (wy0, wy1) = w.line_bounds(at, aff);
                let (dy0, dy1) = d.line_bounds(at, aff);
                assert!((wy0 - dy0).abs() <= 1e-3 && (wy1 - dy1).abs() <= 1e-3, "{label}: line_bounds at {at}: ({wy0},{wy1}) vs ({dy0},{dy1})");
                assert_bb_close(w.caret(at, aff, 1.5), d.caret(at, aff, 1.5), x_tol, 1e-3, &format!("{label}: caret at {at}"));
            }
            assert_eq!(w.line_edge(at, false), d.line_edge(at, false), "{label}: line_edge start at {at}");
            assert_eq!(w.line_edge(at, true), d.line_edge(at, true), "{label}: line_edge end at {at}");
        }

        // Hit-testing at start, character leading/trailing interiors, and past line end.
        let (y0, y1) = d.line_bounds(ls, crate::Affinity::Downstream);
        let ym = 0.5 * (y0 + y1);
        let mid_x0 = d.caret(mid, crate::Affinity::Downstream, 0.0).x0;
        let mid_x1 = d.caret(mid + 1, crate::Affinity::Downstream, 0.0).x0;
        for hx in [-4.0, 0.0, mid_x0 + 1.0, mid_x1 - 1.0, 600.0] {
            let wh = w.hit(hx, ym);
            let dh = d.hit(hx, ym);
            if x_tol <= 0.1 || hx <= 0.0 || hx >= 500.0 {
                assert_eq!((wh.index, wh.side, wh.before), (dh.index, dh.side, dh.before), "{label}: hit({hx}, {ym}) line {li}");
            } else {
                assert_eq!(w.visual_line(wh.index, wh.side), d.visual_line(dh.index, dh.side), "{label}: hit line {li}");
            }
        }

        // Stepping up and down across run internals and run boundaries (especially stepping up into a 512-line run).
        for down in [false, true] {
            let wm = w.move_line(ls, down, Some(0.0));
            let dm = d.move_line(ls, down, Some(0.0));
            assert_eq!(wm.map(|(b, _)| b), dm.map(|(b, _)| b), "{label}: move_line(down={down}) line {li}");
            let ws = w.move_line_strict(ls, crate::Affinity::Downstream, down, Some(0.0));
            let ds = d.move_line_strict(ls, crate::Affinity::Downstream, down, Some(0.0));
            assert_eq!(ws.map(|(b, a, _)| (b, a)), ds.map(|(b, a, _)| (b, a)), "{label}: move_line_strict(down={down}) line {li}");
        }
    }

    // Edge-line hits at first and last lines.
    for first in [true, false] {
        for hx in [0.0, 600.0] {
            assert_eq!(w.edge_line_hit(hx, first), d.edge_line_hit(hx, first), "{label}: edge_line_hit({hx}, {first})");
        }
    }

    // Multi-line range boxes, inline boxes, and line_span inside a shifted waiting run + across boundary.
    let range_cases = [
        (lines[100].0 + 4, lines[103].0 + 8),
        (lines[514].0 + 2, lines[517].0 + 6),
        (lines[700].1, lines[701].0), // separator-only selection
    ];
    for (a, b) in range_cases {
        let wr = w.range_boxes_with_lines(a, b, false);
        let dr = d.range_boxes_with_lines(a, b, false);
        assert_eq!(wr.len(), dr.len(), "{label}: range_boxes count for {a}..{b}");
        for (i, ((wb, wbase, wli), (db, dbase, dli))) in wr.iter().zip(dr.iter()).enumerate() {
            assert_eq!(*wli, *dli, "{label}: range_boxes[{i}] visual line for {a}..{b}");
            assert!((*wbase - *dbase).abs() <= 1.0, "{label}: range_boxes[{i}] baseline for {a}..{b}");
            assert_bb_close(*wb, *db, x_tol, 1e-3, &format!("{label}: range_boxes[{i}] for {a}..{b}"));
        }
        let wi = w.inline_range_boxes(a, b);
        let di = d.inline_range_boxes(a, b);
        assert_eq!(wi.len(), di.len(), "{label}: inline_range_boxes count for {a}..{b}");
        for (i, (wb, db)) in wi.iter().zip(di.iter()).enumerate() {
            assert_bb_close(*wb, *db, x_tol, 1.0, &format!("{label}: inline_range_boxes[{i}] for {a}..{b}"));
        }
        let ws = w.line_span(a, b, 20.0);
        let ds = d.line_span(a, b, 20.0);
        match (ws, ds) {
            (Some((wt, wb)), Some((dt, db))) => {
                assert!((wt - dt).abs() <= 1e-3 && (wb - db).abs() <= 1e-3, "{label}: line_span {a}..{b}");
            }
            (None, None) => {}
            _ => panic!("{label}: line_span mismatch for {a}..{b}: waiting={ws:?} drained={ds:?}"),
        }
    }
}

#[test]
fn waiting_text_flow_parity_with_drained_paragraph_layout() {
    let mono = TextStyle::new(14.0, 400.0).mono().lh(20.0);
    let prop = TextStyle::new(14.0, 400.0).lh(20.0);
    check_waiting_parity("\n", mono, 0.05, "lf-mono");
    check_waiting_parity("\r\n", mono, 0.05, "crlf-mono");
    check_waiting_parity("\n", prop, 0.5, "lf-inter");
    check_waiting_parity("\r\n", prop, 0.5, "crlf-inter");
}

#[test]
fn waiting_alignment_trailing_spaces_and_prepare_byte_targeted_fill() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).mono().lh(20.0);
    let (doc, ranges) = build_doc(1_200, "\n", |i| format!("row {i:04} hi   "));
    let max_w = Some(480.0);

    for align in [Alignment::Center, Alignment::End] {
        let pl = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, style), true, 1.0, max_w, align, None),
            "aligned",
        );
        assert!(pl.waiting(), "aligned {align:?} layout must stay waiting");
        let drained = finish_fill(&mut ts, Rc::clone(&pl));
        let (w, d) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
        let (ls, le) = ranges[600];
        for at in [ls, ls + 5, le - 3, le] {
            assert_bb_close(
                w.caret(at, crate::Affinity::Downstream, 1.5),
                d.caret(at, crate::Affinity::Downstream, 1.5),
                0.05,
                1e-3,
                &format!("aligned {align:?} caret at {at}"),
            );
        }
        let wr = w.range_boxes_with_lines(ls + 2, le, false);
        let dr = d.range_boxes_with_lines(ls + 2, le, false);
        assert_eq!(wr.len(), dr.len());
        assert_bb_close(wr[0].0, dr[0].0, 0.05, 1e-3, &format!("aligned {align:?} range_box"));
    }

    // prepare_byte shapes only the targeted row inside a packed waiting run and fast-exits on shaped rows.
    let mut pl = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, style), true, 1.0, max_w, Alignment::Start, None),
        "prepare_byte",
    );
    let target = ranges[600].0 + 4;
    let distant = ranges[150].0 + 4;
    assert!(!pl.piece_at(target).shaped && !pl.piece_at(distant).shaped);
    ts.prepare_byte(&mut pl, target);
    assert!(pl.piece_at(target).shaped, "prepare_byte must shape targeted row");
    assert!(!pl.piece_at(distant).shaped, "prepare_byte must leave distant waiting run unshaped");
    assert!(pl.waiting(), "distant runs must remain deferred");
    let id_after = pl.id();
    ts.prepare_byte(&mut pl, target);
    assert_eq!(pl.id(), id_after, "prepare_byte on already-shaped row must fast-exit");
}

#[test]
fn waiting_forced_rtl_parity_with_drained_paragraph_layout() {
    let mut ts = local_text_system();
    let max_w = Some(480.0);
    for (style, x_tol, tag) in [
        (TextStyle::new(14.0, 400.0).mono().lh(20.0), 0.1, "mono"),
        (TextStyle::new(14.0, 400.0).lh(20.0), 0.5, "inter"),
    ] {
        let (doc, ranges) = build_doc(1_200, "\n", |i| match i % 5 {
            0 => format!("row {i:04} AVATAR To Wa"),
            1 => format!("abc {i:04}   "),
            2 => "---".to_owned(),
            3 => format!("({i:04})"),
            _ => format!("{i:04} - 456"),
        });
        let input = TextInput {
            by_paragraph: true,
            dir: TextDir::Fixed(Flow::Rtl),
            ..TextInput::plain(&doc, &[], style)
        };
        for align in [Alignment::Start, Alignment::Center, Alignment::End] {
            let label = format!("rtl-{tag}-{align:?}");
            let pl = expect_pl(ts.layout_text_owned(&input, true, 1.0, max_w, align, None), &label);
            assert!(pl.waiting(), "{label}: forced-RTL layout must retain waiting runs");
            let drained = finish_fill(&mut ts, Rc::clone(&pl));
            let (w, d) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));

            for li in [600, 601, 602, 603, 604] {
                let (ls, le) = ranges[li];
                let mid = ls + (le - ls) / 2;
                assert!(!pl.piece_at(ls).shaped, "{label}: line {li} must be unshaped");
                for at in [ls, mid, le] {
                    assert_eq!(w.line_edge(at, false), d.line_edge(at, false), "{label}: line_edge start {li}:{at}");
                    assert_eq!(w.line_edge(at, true), d.line_edge(at, true), "{label}: line_edge end {li}:{at}");
                    assert_eq!(
                        w.line_edge_with_affinity(at, crate::Affinity::Downstream, true),
                        d.line_edge_with_affinity(at, crate::Affinity::Downstream, true),
                        "{label}: line_edge_aff {li}:{at}"
                    );
                    assert_bb_close(
                        w.caret(at, crate::Affinity::Downstream, 1.5),
                        d.caret(at, crate::Affinity::Downstream, 1.5),
                        x_tol,
                        1e-3,
                        &format!("{label}: caret line {li} at {at}"),
                    );
                }
                let (y0, y1) = d.line_bounds(ls, crate::Affinity::Downstream);
                let ym = 0.5 * (y0 + y1);
                for hx in [-4.0, 0.0, 520.0] {
                    let wh = w.hit(hx, ym);
                    let dh = d.hit(hx, ym);
                    assert_eq!((wh.index, wh.side, wh.before), (dh.index, dh.side, dh.before), "{label}: hit({hx}) line {li}");
                }
                for down in [false, true] {
                    let wm = w.move_line(ls, down, Some(520.0));
                    let dm = d.move_line(ls, down, Some(520.0));
                    assert_eq!(wm.map(|(b, _)| b), dm.map(|(b, _)| b), "{label}: move_line(down={down}) line {li}");
                }
            }
            let (a, b) = (ranges[600].0 + 2, ranges[604].0 + 4);
            let wr = w.range_boxes_with_lines(a, b, false);
            let dr = d.range_boxes_with_lines(a, b, false);
            assert_eq!(wr.len(), dr.len(), "{label}: range_boxes count");
            for (i, ((wb, _, wli), (db, _, dli))) in wr.iter().zip(dr.iter()).enumerate() {
                assert_eq!(*wli, *dli, "{label}: range_boxes[{i}] visual line");
                assert_bb_close(*wb, *db, x_tol, 1e-3, &format!("{label}: range_boxes[{i}]"));
            }
        }
    }
}

#[test]
fn waiting_fractional_scale_vertical_parity() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(22.0);
    let (doc, ranges) = build_doc(1_200, "\n", |i| format!("row {i:04} AVATAR To Wa 012345"));
    let max_w = Some(480.0);
    for scale in [1.25_f32, 1.333, 1.75] {
        let label = format!("scale-{scale}");
        let pl = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, style), true, scale, max_w.map(|w| w * scale), Alignment::Start, None),
            &label,
        );
        assert!(pl.waiting(), "{label}: layout must stay waiting");
        let drained = finish_fill(&mut ts, Rc::clone(&pl));
        let (w, d) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
        for li in [0, 3, 4, 5, 6, 100, 515, 516, 517, 900, 1_199] {
            let (ls, le) = ranges[li];
            let mid = ls + (le - ls) / 2;
            let (wy0, wy1) = w.line_bounds(mid, crate::Affinity::Downstream);
            let (dy0, dy1) = d.line_bounds(mid, crate::Affinity::Downstream);
            assert!(
                (wy0 - dy0).abs() <= 1e-3 && (wy1 - dy1).abs() <= 1e-3,
                "{label}: line_bounds line {li}: waiting=({wy0},{wy1}) drained=({dy0},{dy1})"
            );
            assert_bb_close(
                w.caret(mid, crate::Affinity::Downstream, 1.5 * scale),
                d.caret(mid, crate::Affinity::Downstream, 1.5 * scale),
                0.5,
                1e-3,
                &format!("{label}: caret line {li}"),
            );
        }
        let (a, b) = (ranges[200].0 + 3, ranges[205].1);
        let ws = w.line_span(a, b, 22.0 * scale).unwrap();
        let ds = d.line_span(a, b, 22.0 * scale).unwrap();
        assert!((ws.0 - ds.0).abs() <= 1e-3 && (ws.1 - ds.1).abs() <= 1e-3, "{label}: line_span {ws:?} vs {ds:?}");
    }
}

/// A fixed-pitch face whose ligature merges two characters into one cell must shape matching
/// lines eagerly instead of estimating one cell per character while waiting.
#[test]
fn lines_whose_characters_merge_into_one_cell_do_not_wait_on_their_count() {
    use crate::layout::tabular::tests::{build_single_ligature_gsub, gid_of, patch_sfnt_table};
    let eq = gid_of(PLEX, '=');
    let x = gid_of(PLEX, 'X');
    let font = patch_sfnt_table(PLEX, *b"GSUB", &build_single_ligature_gsub(&[eq, eq], x));
    let style = TextStyle { family: rune_core::tok::Family::Named("IBM Plex Mono"), ..TextStyle::new(14.0, 400.0) };
    for (line, max_width) in [
        ("====", 480.0),
        ("==== ==== ==== ==== ====", 100.0),
        ("\t==== ==== ==== ====", 100.0),
    ] {
        let (doc, _) = build_doc(1_500, "\n", |_| line.into());
        let mut ts = TextSystem::new_local(&[INTER, font], ("Inter", "IBM Plex Mono"));
        let first = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, style), true, 1.0, Some(max_width), Alignment::Start, None),
            line,
        );
        let (width, height) = (first.width, first.height);
        let filled = finish_fill(&mut ts, first);
        assert_eq!((width, height), (filled.width, filled.height), "{line:?}");
    }
}

#[test]
fn selection_end_does_not_depend_on_start_across_budget_boundary() {
    let mut ts = local_text_system();
    let style = TextStyle::new(13.0, 400.0).lh(17.5);
    let scale = 1.333_f32;
    let (doc, ranges) = build_doc(300, "\n", |i| format!("{:<63}", format!("x=>x {i:03} and x->x")));
    let pl = expect_pl(
        ts.layout_text_owned(&editor_input(&doc, style), true, scale, Some(1084.0 * scale), Alignment::Start, None),
        "selection-end-budget",
    );
    let last = 200;
    assert!(!pl.piece_at(ranges[last].0).shaped, "target row must remain deferred");
    let drained = finish_fill(&mut ts, Rc::clone(&pl));
    let end = ranges[last].1 + 1;
    let edge = |flow: TextFlow<'_>, first: usize| {
        let boxes = flow.range_boxes_with_lines(ranges[first].0, end, false);
        let (bb, _, line) = boxes.last().expect("trailing selection box");
        assert_eq!(*line, last);
        bb.x1
    };
    let expected = edge(TextFlow::Paragraphs(&drained), last - 63);
    let flow = TextFlow::Paragraphs(&pl);
    for first in [last, last - 62, last - 63, 0] {
        assert_eq!(edge(flow, first), expected, "trailing edge shifted for first={first}");
    }
}
