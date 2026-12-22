//! Runtime integration for `TextEdit::amend_text` inside `El::on_input_change`: typing, paste,
//! IME composition/commit, undo/redo, and `on_input_selection` coordination.

use crate::{
    Caret, Cx, El, Env, Ime, Key, KeyEvent, KeyPlatform, Mods, MultiCaretClick, PhysicalInput,
    Runtime, TextEdit, TextStyle, col, text_input,
};

fn cmd(c: char, shift: bool) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, shift, ..Mods::default() } }
}

fn turkish_upper(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == 'i' {
            out.push('İ');
        } else {
            out.extend(c.to_uppercase());
        }
    }
    out
}

struct UpperForm {
    code: TextEdit,
    selection_events: Vec<(usize, usize)>,
}

fn upper_view(s: &UpperForm, _: &mut Cx<UpperForm>) -> El {
    text_input(&s.code, TextStyle::new(14.0, 400.0))
        .single_line()
        .key("code")
        .size(200.0, 40.0)
        .on_edit(|s: &mut UpperForm| &mut s.code)
        .on_input_change(|s: &mut UpperForm, _| {
            let shaped = turkish_upper(&s.code.text);
            s.code.amend_text(shaped);
        })
        .on_input_selection(|s: &mut UpperForm, _| {
            s.selection_events.push((s.code.anchor, s.code.focus));
        })
}

fn upper_runtime(initial: &str) -> Runtime<UpperForm> {
    let mut code = TextEdit::new(initial);
    code.focused = true;
    let mut rt = Runtime::new(
        UpperForm { code, selection_events: Vec::new() },
        upper_view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

#[test]
fn typing_paste_ime_and_undo_redo_work_through_on_input_change_amend() {
    let mut rt = upper_runtime("");
    for ch in ["a", "i", "c"] {
        rt.key(KeyEvent { key: Key::Text(ch.into()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİC", 4));
    assert_eq!(rt.state.code.history_len(), (1, 0), "typing run stays one undo step");
    // on_input_selection sees the post-amend byte offset after 'İ' (3, then 4).
    assert_eq!(rt.state.selection_events, vec![(1, 1), (3, 3), (4, 4)]);

    // Undo via Ctrl/Cmd+Z reverts straight to "" with no lowercase intermediates, and does not
    // drop the redo stack when on_input_change runs on the undone text.
    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("", 0));
    assert_eq!(rt.state.code.history_len(), (0, 1));

    // Redo via Ctrl/Cmd+Shift+Z restores "AİC" and caret at 4.
    rt.key(cmd('z', true));
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİC", 4));
    assert_eq!(rt.state.code.history_len(), (1, 0));

    // Paste shapes in place as one undo step.
    rt.paste("de");
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİCDE", 6));
    assert_eq!(rt.state.code.history_len(), (2, 0));

    // IME preedit stays active without triggering shaping until commit; commit shapes cleanly.
    rt.ime(Ime::Preedit("fg".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.state.code.preedit().map(|(p, _)| p), Some("fg"));
    rt.ime(Ime::Commit("fg".into()));
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİCDEFG", 8));
    assert_eq!(rt.state.code.history_len(), (3, 0));

    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!(rt.state.code.text, "AİCDE");
}

struct NumericForm {
    num: TextEdit,
    selection_events: Vec<(usize, usize)>,
}

fn numeric_view(s: &NumericForm, _: &mut Cx<NumericForm>) -> El {
    text_input(&s.num, TextStyle::new(14.0, 400.0))
        .single_line()
        .key("num")
        .size(200.0, 40.0)
        .on_edit(|s: &mut NumericForm| &mut s.num)
        .on_input_change(|s: &mut NumericForm, _| {
            let digits: String = s.num.text.chars().filter(|c| c.is_ascii_digit()).collect();
            s.num.amend_text(digits);
        })
        .on_input_selection(|s: &mut NumericForm, _| {
            s.selection_events.push((s.num.anchor, s.num.focus));
        })
}

#[test]
fn digits_filter_in_on_input_change_rejects_letters_without_phantom_undo_or_selection_churn() {
    let mut num = TextEdit::new("12");
    num.focused = true;
    num.set_caret(1);
    let mut rt = Runtime::new(
        NumericForm { num, selection_events: Vec::new() },
        numeric_view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Typing a letter in the middle is rejected cleanly: text, caret, undo history, and
    // on_input_selection all behave as if the invalid key never moved anything.
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.num.text.as_str(), rt.state.num.focus), ("12", 1));
    assert_eq!(rt.state.num.history_len(), (0, 0));
    assert!(
        rt.state.selection_events.is_empty(),
        "reverted caret must not emit a spurious selection-change event"
    );

    // Valid digits inserted in the middle stay at the right caret and coalesce into one step.
    for d in ["9", "z", "8"] {
        rt.key(KeyEvent { key: Key::Text(d.into()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!((rt.state.num.text.as_str(), rt.state.num.focus), ("1982", 3));
    assert_eq!(rt.state.num.history_len(), (1, 0));
    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!((rt.state.num.text.as_str(), rt.state.num.focus), ("12", 1));
}

const DRAG_DT: f64 = 1.0 / 120.0;

fn drag_view(e: &TextEdit, _: &mut Cx<TextEdit>) -> El {
    col().size(360.0, 120.0).child(
        text_input(e, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("field")
            .size(360.0, 120.0)
            .trailing_space_on_double_click(false)
            .multi_caret_click(MultiCaretClick::Primary)
            .on_edit(|e: &mut TextEdit| e),
    )
}

fn drag_runtime(initial: &str, scale: f32) -> Runtime<TextEdit> {
    let mut e = TextEdit::new(initial);
    e.focused = true;
    let mut rt = Runtime::new(e, drag_view, (360.0, 120.0), Env::new(true, scale));
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);
    rt
}

fn point_in_cluster(rt: &Runtime<TextEdit>, key: &str, byte: usize, frac: f32) -> (f32, f32) {
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
    let piece = n.text_layout().unwrap().view().piece_at(byte);
    let (l, shaped_byte) = (piece.layout, piece.shaped(byte));
    let s = rt.env.scale;
    let vc = l
        .lines()
        .flat_map(|ln| ln.visual_clusters())
        .find(|vc| vc.cluster.text_range().contains(&shaped_byte))
        .unwrap();
    let (x0, adv) = (vc.x0, vc.x1 - vc.x0);
    let cur = crate::text::Cursor::from_byte_index(l, shaped_byte, crate::text::Affinity::Downstream);
    let bb = crate::text::cursor_geometry(&cur, l, 1.0);
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
    let ins = rt.node_inset(n);
    (r[0] + ins[0] + (x0 + adv * frac) / s, r[1] + ins[1] + (piece.y + (bb.y0 + bb.y1) * 0.5) / s)
}

#[test]
fn drag_selection_after_amend_text_tracks_remapped_anchor_and_queued_release() {
    let mut rt = drag_runtime("a\none two three four\nlast", 2.0);
    let p7 = point_in_cluster(&rt, "field", 7, 0.1);
    rt.pointer_move(p7.0, p7.1);
    rt.pointer_down(p7.0, p7.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (7, 7));

    let p11 = point_in_cluster(&rt, "field", 11, 0.1);
    rt.pointer_move(p11.0, p11.1);
    rt.frame(DRAG_DT);
    assert_eq!(rt.state.selected(), "wo t");

    rt.update(|e, tx| {
        tx.instant();
        e.amend_text("abcdefg\none two three four\nlast");
    });
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (13, 17));

    // Move and release queued in the same frame after amend_text keep the remapped anchor (13).
    let p22 = point_in_cluster(&rt, "field", 22, 0.1);
    rt.pointer_move(p22.0, p22.1);
    rt.pointer_up(p22.0, p22.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (13, 22));
    assert_eq!(rt.state.selected(), "wo three ");

    // Functional `clone()` + `amend_text` prefix deletion preserves and shifts the drag anchor.
    let mut rt = drag_runtime("abcdefg\none two three four\nlast", 1.0);
    let p13 = point_in_cluster(&rt, "field", 13, 0.1);
    rt.pointer_move(p13.0, p13.1);
    rt.pointer_down(p13.0, p13.1);
    rt.frame(DRAG_DT);
    let p17 = point_in_cluster(&rt, "field", 17, 0.1);
    rt.pointer_move(p17.0, p17.1);
    rt.frame(DRAG_DT);
    rt.update(|e, tx| {
        tx.instant();
        let mut next = e.clone();
        next.amend_text("a\none two three four\nlast");
        *e = next;
    });
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (7, 11));
    let p16 = point_in_cluster(&rt, "field", 16, 0.1);
    rt.pointer_move(p16.0, p16.1);
    rt.pointer_up(p16.0, p16.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (7, 16));
    assert_eq!(rt.state.selected(), "wo three ");
}

#[test]
fn double_click_word_drag_and_additive_drag_survive_amend_text_and_reversal() {
    // Double-click word drag keeps the full remapped word range when extending and reversing.
    let mut rt = drag_runtime("a\none two three four\nlast", 1.0);
    let p_two = point_in_cluster(&rt, "field", 7, 0.1);
    rt.pointer_move(p_two.0, p_two.1);
    rt.pointer_down(p_two.0, p_two.1);
    rt.pointer_up(p_two.0, p_two.1);
    rt.frame(DRAG_DT);
    rt.pointer_down(p_two.0, p_two.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (6, 9));

    rt.update(|e, tx| {
        tx.instant();
        e.amend_text("abcdefg\none two three four\nlast");
    });
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (12, 15));

    let p_four = point_in_cluster(&rt, "field", 23, 0.1);
    rt.pointer_move(p_four.0, p_four.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (12, 26));

    let p_one = point_in_cluster(&rt, "field", 9, 0.1);
    rt.pointer_move(p_one.0, p_one.1);
    rt.pointer_up(p_one.0, p_one.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (15, 8));
    assert_eq!(rt.state.selected(), "one two");

    // Additive drag across an existing caret, followed by prefix deletion and reversal, restores
    // the earlier caret at its remapped offset.
    let mut rt = drag_runtime("abcdefg\none two three four", 1.0);
    let p12 = point_in_cluster(&rt, "field", 12, 0.1);
    rt.pointer_move(p12.0, p12.1);
    rt.pointer_down(p12.0, p12.1);
    rt.pointer_up(p12.0, p12.1);
    rt.frame(1.0);
    assert_eq!(rt.state.carets(), vec![Caret::caret(12)]);

    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let p22 = point_in_cluster(&rt, "field", 22, 0.1);
    rt.physical_input(PhysicalInput::Modifiers(ctrl));
    rt.pointer_move(p22.0, p22.1);
    rt.pointer_down(p22.0, p22.1);
    rt.frame(DRAG_DT);
    assert_eq!(rt.state.carets(), vec![Caret::caret(22), Caret::caret(12)]);

    let p8 = point_in_cluster(&rt, "field", 8, 0.1);
    rt.pointer_move(p8.0, p8.1);
    rt.frame(DRAG_DT);
    assert_eq!(rt.state.carets(), vec![Caret::selection(22, 8)]);

    rt.update(|e, tx| {
        tx.instant();
        e.amend_text("a\none two three four");
    });
    rt.frame(DRAG_DT);
    assert_eq!(rt.state.carets(), vec![Caret::selection(16, 2)]);

    let p10 = point_in_cluster(&rt, "field", 10, 0.1);
    rt.pointer_move(p10.0, p10.1);
    rt.frame(DRAG_DT);
    assert_eq!(rt.state.carets(), vec![Caret::selection(16, 10), Caret::caret(6)]);

    rt.pointer_up(p10.0, p10.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(DRAG_DT);
}

#[test]
fn same_turn_uncommitted_amend_text_remaps_drag_and_non_amend_cancels_drag() {
    // When amend_text runs without an intervening frame, the queued drag hits the committed
    // pre-amend snapshot and maps its target offset across the amend diff.
    let mut rt = drag_runtime("a one two", 1.0);
    let p_one = point_in_cluster(&rt, "field", 2, 0.1);
    let p_two_old = point_in_cluster(&rt, "field", 6, 0.1);
    rt.pointer_move(p_one.0, p_one.1);
    rt.pointer_down(p_one.0, p_one.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (2, 2));

    rt.update(|e, tx| {
        tx.instant();
        e.amend_text("abcdefg one two");
    });
    assert_eq!((rt.state.anchor, rt.state.focus), (8, 8));
    rt.pointer_move(p_two_old.0, p_two_old.1);
    rt.pointer_up(p_two_old.0, p_two_old.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (8, 12));
    assert_eq!(rt.state.selected(), "one ");

    // Same-text replace_text_recorded invalidates the drag so queued drag steps are dropped.
    let mut rt = drag_runtime("a one two", 1.0);
    let p_one = point_in_cluster(&rt, "field", 2, 0.1);
    let p_two = point_in_cluster(&rt, "field", 6, 0.1);
    rt.pointer_move(p_one.0, p_one.1);
    rt.pointer_down(p_one.0, p_one.1);
    rt.frame(DRAG_DT);
    rt.update(|e, tx| {
        tx.instant();
        e.replace_text_recorded("a one two");
    });
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (9, 9));
    rt.pointer_move(p_two.0, p_two.1);
    rt.pointer_up(p_two.0, p_two.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (9, 9));

    // Direct out-of-band text mutation cancels the drag even before a no-op amend_text.
    let mut rt = drag_runtime("a one two", 1.0);
    let p_one = point_in_cluster(&rt, "field", 2, 0.1);
    let p_two = point_in_cluster(&rt, "field", 6, 0.1);
    rt.pointer_move(p_one.0, p_one.1);
    rt.pointer_down(p_one.0, p_one.1);
    rt.frame(DRAG_DT);
    rt.update(|e, tx| {
        tx.instant();
        e.text = "b one two".into();
        e.amend_text("b one two");
    });
    rt.frame(DRAG_DT);
    rt.pointer_move(p_two.0, p_two.1);
    rt.pointer_up(p_two.0, p_two.1);
    rt.frame(DRAG_DT);
    assert_eq!((rt.state.anchor, rt.state.focus), (2, 2));
}
