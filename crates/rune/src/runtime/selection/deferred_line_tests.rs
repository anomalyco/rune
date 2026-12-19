#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::text::{ParagraphLayout, TextFlow, TextLayout, TextSystem};
use crate::{Cx, El, Env, Runtime, TextEdit, TextLine, TextStyle, Tx, col, text_input};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn embedded_text() -> TextSystem {
    TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

struct DeferredApp {
    edit: TextEdit,
    seen_caret: Cell<Option<[f32; 4]>>,
}

fn deferred_view(s: &DeferredApp, cx: &mut Cx<DeferredApp>) -> El {
    s.seen_caret.set(cx.caret("editor"));
    col().size(520.0, 260.0).child(
        text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("editor")
            .w(480.0)
            .on_edit(|s: &mut DeferredApp| &mut s.edit),
    )
}

fn init_without_bg_fill<S: 'static>(rt: &mut Runtime<S>) {
    rt.commit(&Tx::default());
    let _ = rt.core_mut().scene.frame();
    let _ = rt.core_mut().step_scroll(0.0);
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.build();
}

fn editor_layout<S: 'static>(rt: &Runtime<S>, key: &str) -> Rc<ParagraphLayout> {
    let node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named editor node");
    match node.text_layout() {
        Some(TextLayout::Paragraphs(p)) => Rc::clone(p),
        _ => panic!("expected ParagraphLayout for {key}"),
    }
}

fn drain_input<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let core = rt.core_mut();
    let idx = core
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .expect("named editor node");
    let mut pl = match core.tree.nodes[idx].take_text_layout() {
        Some(TextLayout::Paragraphs(p)) => p,
        _ => panic!("expected ParagraphLayout for {key}"),
    };
    let _ = core.text.fill_paragraphs_in_place(
        &mut pl,
        std::time::Duration::MAX,
        (0.0, f32::INFINITY),
        f32::INFINITY,
    );
    assert!(!pl.waiting(), "{key}: drain must shape all waiting paragraphs");
    core.tree.nodes[idx].set_text_layout(Some(TextLayout::Paragraphs(pl)));
}

fn line_ranges(doc: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    for raw in doc.split('\n') {
        let trimmed = raw.strip_suffix('\r').unwrap_or(raw);
        out.push((off, off + trimmed.len()));
        off += raw.len() + 1;
    }
    out
}

fn assert_rect_close(a: [f32; 4], b: [f32; 4], tol: f32, label: &str) {
    for i in 0..4 {
        assert!(
            (a[i] - b[i]).abs() <= tol,
            "{label}: rect[{i}] mismatch before={a:?} after={b:?} (tol={tol})"
        );
    }
}

fn assert_text_line_matches(before: TextLine, after: TextLine, label: &str) {
    assert_eq!(before.start, after.start, "{label}: start mismatch");
    assert_eq!(before.prev, after.prev, "{label}: prev mismatch");
    assert_eq!(before.next, after.next, "{label}: next mismatch");
    assert!(
        (before.rect[0] - after.rect[0]).abs() <= 1e-3,
        "{label}: rect.x mismatch before={before:?} after={after:?}"
    );
    assert!(
        (before.rect[1] - after.rect[1]).abs() <= 1e-3,
        "{label}: rect.y mismatch before={before:?} after={after:?}"
    );
    assert!(
        (before.rect[3] - after.rect[3]).abs() <= 1e-3,
        "{label}: rect.h mismatch before={before:?} after={after:?}"
    );
    assert!(
        before.rect[2] + 0.5 >= after.rect[2] && before.rect[2] <= after.rect[2] + 48.0,
        "{label}: rect.w outside conservative upper bound before={before:?} after={after:?}"
    );
}

fn check_deferred_doc(line_count: usize, label: &str) {
    let doc = (0..line_count)
        .map(|i| format!("line {i:04}: AVATAR To Wa 0123456789"))
        .collect::<Vec<_>>()
        .join("\n");
    let ranges = line_ranges(&doc);
    let q1 = ranges[line_count / 4].0 + 6;
    let at_mid = ranges[line_count / 2].0 + 14;
    let q3 = ranges[(line_count * 3) / 4].0 + 6;

    let mut edit = TextEdit::new(doc.clone());
    edit.focused = true;
    edit.set_caret(at_mid);

    let mut rt = Runtime::with_text(
        DeferredApp { edit, seen_caret: Cell::new(None) },
        deferred_view,
        (520.0, 260.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    init_without_bg_fill(&mut rt);

    let pl0 = editor_layout(&rt, "editor");
    assert!(pl0.waiting(), "{label}: first frame must retain deferred waiting runs");
    assert!(
        TextFlow::Paragraphs(&pl0).piece_at(at_mid).shaped,
        "{label}: prepare_byte must shape caret line on first frame"
    );
    assert!(
        !TextFlow::Paragraphs(&pl0).piece_at(q1).shaped
            && !TextFlow::Paragraphs(&pl0).piece_at(q3).shaped,
        "{label}: distant 1/4 and 3/4 runs must stay unshaped"
    );

    // One more commit without background fill lets Cx::caret read the still-deferred layout.
    rt.invalidate();
    init_without_bg_fill(&mut rt);
    let pl1 = editor_layout(&rt, "editor");
    assert!(pl1.waiting(), "{label}: layout must still be deferred when Cx::caret reads it");
    assert!(
        !TextFlow::Paragraphs(&pl1).piece_at(q1).shaped
            && !TextFlow::Paragraphs(&pl1).piece_at(q3).shaped,
        "{label}: distant runs must remain unshaped before drain"
    );

    let probes = [
        ("start", 0),
        ("line3", ranges[3].0),
        ("line4", ranges[4].0),
        ("line515", ranges[515].0),
        ("line516", ranges[516].0),
        ("q1", q1),
        ("mid", at_mid),
        ("q3", q3),
        ("eof", doc.len()),
    ];

    let vl_before = rt.input_visual_line("editor").expect("visual line before drain");
    let edge_top_before = rt.input_at_visual_edge("editor", true);
    let edge_bot_before = rt.input_at_visual_edge("editor", false);
    let caret_before = rt.input_caret("editor").expect("input_caret before drain");
    let cx_caret_before = rt.state.seen_caret.get().expect("Cx::caret before drain");
    assert_rect_close(cx_caret_before, caret_before, 1e-3, &format!("{label}: Cx::caret vs input_caret before"));

    let lines_before: Vec<(&str, TextLine)> = probes
        .iter()
        .map(|&(name, b)| (name, rt.text_line("editor", b).unwrap_or_else(|| panic!("{label}: text_line({name}) before"))))
        .collect();

    drain_input(&mut rt, "editor");
    rt.invalidate();
    init_without_bg_fill(&mut rt);
    assert!(!editor_layout(&rt, "editor").waiting(), "{label}: layout must be settled after drain");

    let vl_after = rt.input_visual_line("editor").expect("visual line after drain");
    let edge_top_after = rt.input_at_visual_edge("editor", true);
    let edge_bot_after = rt.input_at_visual_edge("editor", false);
    let caret_after = rt.input_caret("editor").expect("input_caret after drain");
    let cx_caret_after = rt.state.seen_caret.get().expect("Cx::caret after drain");

    assert_eq!(vl_before, vl_after, "{label}: input_visual_line");
    assert_eq!(edge_top_before, edge_top_after, "{label}: input_at_visual_edge(top)");
    assert_eq!(edge_bot_before, edge_bot_after, "{label}: input_at_visual_edge(bottom)");
    assert_rect_close(caret_before, caret_after, 1e-3, &format!("{label}: input_caret"));
    assert_rect_close(cx_caret_before, cx_caret_after, 1e-3, &format!("{label}: Cx::caret"));

    for ((name, before), &(_, b)) in lines_before.into_iter().zip(probes.iter()) {
        let after = rt
            .text_line("editor", b)
            .unwrap_or_else(|| panic!("{label}: text_line({name}) after"));
        assert_text_line_matches(before, after, &format!("{label}: text_line({name})"));
    }
}

#[test]
fn deferred_64k_and_256k_input_queries_match_settled_idle_on_first_frame() {
    check_deferred_doc(2_000, "64k");
    check_deferred_doc(8_000, "256k");
}

#[test]
fn deferred_input_queries_stay_exact_under_active_shift_table_crlf_and_display_transforms() {
    // Part 1: CRLF document + prepend triggering ShiftTable + mid-\r\n boundary queries.
    let doc = (0..2_000)
        .map(|i| format!("crlf {i:04}: AVATAR To Wa 0123456789"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let mut edit = TextEdit::new(doc);
    edit.focused = true;
    let mut rt = Runtime::with_text(
        DeferredApp { edit, seen_caret: Cell::new(None) },
        deferred_view,
        (520.0, 260.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    init_without_bg_fill(&mut rt);

    // Prepend two lines to shift downstream waiting runs via ShiftTable, then move caret into a shifted CRLF run.
    rt.state.edit.set_caret(0);
    rt.state.edit.insert("added\r\nlines\r\n");
    let ranges = line_ranges(&rt.state.edit.text);
    let at_cr = ranges[700].1; // points at '\r'
    let at_mid_crlf = at_cr + 1; // between '\r' and '\n'
    let at_mid = ranges[1_000].0 + 12;
    let q1 = ranges[400].0 + 5;
    let q3 = ranges[1_500].0 + 5;
    rt.state.edit.set_caret(at_mid);
    rt.invalidate();
    init_without_bg_fill(&mut rt);

    let pl = editor_layout(&rt, "editor");
    assert!(pl.waiting(), "crlf-shift: layout must remain deferred");
    assert!(
        !TextFlow::Paragraphs(&pl).piece_at(q1).shaped
            && !TextFlow::Paragraphs(&pl).piece_at(q3).shaped,
        "crlf-shift: distant shifted runs must remain unshaped"
    );

    let crlf_probes = [
        ("start", 0),
        ("q1", q1),
        ("at_cr", at_cr),
        ("at_mid_crlf", at_mid_crlf),
        ("at_mid", at_mid),
        ("q3", q3),
        ("eof", rt.state.edit.text.len()),
    ];
    let vl_before = rt.input_visual_line("editor").unwrap();
    let caret_before = rt.input_caret("editor").unwrap();
    let crlf_before: Vec<(&str, TextLine)> = crlf_probes
        .iter()
        .map(|&(n, b)| (n, rt.text_line("editor", b).unwrap()))
        .collect();
    // Verify mid-\r\n advances to the following line (line 701), not line 700.
    assert_eq!(crlf_before[3].1.start, ranges[701].0, "mid-\\r\\n must advance to following line");

    drain_input(&mut rt, "editor");
    rt.invalidate();
    init_without_bg_fill(&mut rt);

    assert_eq!(vl_before, rt.input_visual_line("editor").unwrap(), "crlf-shift: visual_line");
    assert_rect_close(caret_before, rt.input_caret("editor").unwrap(), 1e-3, "crlf-shift: caret");
    for ((n, before), &(_, b)) in crlf_before.into_iter().zip(crlf_probes.iter()) {
        assert_text_line_matches(before, rt.text_line("editor", b).unwrap(), &format!("crlf-shift: {n}"));
    }

    // Part 2: Unfocused text_input with concealed + replacement display transforms on deferred runs.
    let doc2 = (0..1_600)
        .map(|i| format!("item {i:04}: secret_prefix payload {i:04}"))
        .collect::<Vec<_>>()
        .join("\n");
    let r2 = line_ranges(&doc2);
    let mut edit2 = TextEdit::new(doc2);
    edit2.focused = false;
    edit2.set_concealed([r2[700].0..r2[700].0 + 11]);
    edit2.set_replacements([(r2[300].0..r2[300].0 + 9, "TAG")]);
    edit2.set_caret(r2[700].0 + 18);

    let mut rt2 = Runtime::with_text(
        DeferredApp { edit: edit2, seen_caret: Cell::new(None) },
        deferred_view,
        (520.0, 260.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    init_without_bg_fill(&mut rt2);
    let pl2 = editor_layout(&rt2, "editor");
    assert!(pl2.waiting(), "unfocused-xform: layout must remain deferred");
    let u_q1 = r2[200].0 + 4;
    let u_q3 = r2[1_200].0 + 4;
    let u_probes = [
        ("rep_line", r2[300].0 + 10),
        ("conceal_line", r2[700].0 + 18),
        ("q1", u_q1),
        ("q3", u_q3),
        ("eof", rt2.state.edit.text.len()),
    ];
    let vl2_before = rt2.input_visual_line("editor").unwrap();
    let caret2_before = rt2.input_caret("editor").unwrap();
    let lines2_before: Vec<(&str, TextLine)> = u_probes
        .iter()
        .map(|&(n, b)| (n, rt2.text_line("editor", b).unwrap()))
        .collect();

    drain_input(&mut rt2, "editor");
    rt2.invalidate();
    init_without_bg_fill(&mut rt2);

    assert_eq!(vl2_before, rt2.input_visual_line("editor").unwrap(), "unfocused-xform: visual_line");
    assert_rect_close(caret2_before, rt2.input_caret("editor").unwrap(), 1e-3, "unfocused-xform: caret");
    for ((n, before), &(_, b)) in lines2_before.into_iter().zip(u_probes.iter()) {
        assert_text_line_matches(before, rt2.text_line("editor", b).unwrap(), &format!("unfocused-xform: {n}"));
    }
}

fn deferred_view_lh22(s: &DeferredApp, cx: &mut Cx<DeferredApp>) -> El {
    s.seen_caret.set(cx.caret("editor"));
    col().size(520.0, 260.0).child(
        text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(22.0))
            .key("editor")
            .w(480.0)
            .on_edit(|s: &mut DeferredApp| &mut s.edit),
    )
}

#[test]
fn deferred_fractional_dpi_line_bounds_and_first_edit_caret_in_view() {
    let base_doc = (0..2_000)
        .map(|i| format!("line {i:04}: AVATAR To Wa 0123456789"))
        .collect::<Vec<_>>()
        .join("\n");
    let base_ranges = line_ranges(&base_doc);
    let at_mid = base_ranges[1_000].0 + 14;

    for scale in [1.25_f32, 1.333, 1.75, 2.0] {
        let label = format!("dpi-{scale}");
        let mut edit = TextEdit::new(base_doc.clone());
        edit.focused = true;
        edit.set_caret(at_mid);

        let mut rt = Runtime::with_text(
            DeferredApp { edit, seen_caret: Cell::new(None) },
            deferred_view_lh22,
            (520.0, 260.0),
            Env::new(true, scale),
            embedded_text(),
        );
        init_without_bg_fill(&mut rt);

        let pl0 = editor_layout(&rt, "editor");
        assert!(pl0.waiting(), "{label}: first frame must retain waiting runs");
        let q1 = base_ranges[400].0 + 6;
        let q3 = base_ranges[1_500].0 + 6;
        assert!(
            !TextFlow::Paragraphs(&pl0).piece_at(q1).shaped
                && !TextFlow::Paragraphs(&pl0).piece_at(q3).shaped,
            "{label}: distant runs must remain unshaped"
        );

        let probes = [
            ("line0", 0),
            ("line4", base_ranges[4].0),
            ("line5", base_ranges[5].0),
            ("line515", base_ranges[515].0),
            ("line516", base_ranges[516].0),
            ("q1", q1),
            ("mid", at_mid),
            ("q3", q3),
            ("eof", base_doc.len()),
        ];
        let caret_before = rt.input_caret("editor").expect("caret before drain");
        let vl_before = rt.input_visual_line("editor").expect("vl before drain");
        let lines_before: Vec<(&str, TextLine)> = probes
            .iter()
            .map(|&(name, b)| (name, rt.text_line("editor", b).unwrap()))
            .collect();

        drain_input(&mut rt, "editor");
        rt.invalidate();
        init_without_bg_fill(&mut rt);
        assert!(!editor_layout(&rt, "editor").waiting(), "{label}: drained layout must be settled");

        assert_eq!(vl_before, rt.input_visual_line("editor").unwrap(), "{label}: visual_line");
        assert_rect_close(caret_before, rt.input_caret("editor").unwrap(), 1e-3, &format!("{label}: caret"));
        for ((name, before), &(_, b)) in lines_before.into_iter().zip(probes.iter()) {
            let after = rt.text_line("editor", b).unwrap();
            assert_text_line_matches(before, after, &format!("{label}: text_line({name})"));
        }

        // First-edit "x" and "AV\nx" on a fresh deferred layout must keep caret and lines exact.
        for insert_str in ["x", "AV\nx"] {
            let elabel = format!("{label}-edit-{insert_str:?}");
            let mut e2 = TextEdit::new(base_doc.clone());
            e2.focused = true;
            e2.set_caret(at_mid);
            let mut rt2 = Runtime::with_text(
                DeferredApp { edit: e2, seen_caret: Cell::new(None) },
                deferred_view_lh22,
                (520.0, 260.0),
                Env::new(true, scale),
                embedded_text(),
            );
            init_without_bg_fill(&mut rt2);
            rt2.state.edit.insert(insert_str);
            rt2.invalidate();
            init_without_bg_fill(&mut rt2);

            let focus_after_edit = rt2.state.edit.focus;
            assert!(editor_layout(&rt2, "editor").waiting(), "{elabel}: layout must stay deferred");
            let vl_b = rt2.input_visual_line("editor").unwrap();
            let caret_b = rt2.input_caret("editor").unwrap();
            let tl_focus_b = rt2.text_line("editor", focus_after_edit).unwrap();
            let tl_q3_b = rt2.text_line("editor", q3 + insert_str.len()).unwrap();

            drain_input(&mut rt2, "editor");
            rt2.invalidate();
            init_without_bg_fill(&mut rt2);

            assert_eq!(vl_b, rt2.input_visual_line("editor").unwrap(), "{elabel}: visual_line");
            assert_rect_close(caret_b, rt2.input_caret("editor").unwrap(), 1e-3, &format!("{elabel}: caret"));
            assert_text_line_matches(tl_focus_b, rt2.text_line("editor", focus_after_edit).unwrap(), &format!("{elabel}: focus line"));
            assert_text_line_matches(tl_q3_b, rt2.text_line("editor", q3 + insert_str.len()).unwrap(), &format!("{elabel}: distant q3"));
        }
    }
}
