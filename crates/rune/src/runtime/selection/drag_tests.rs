//! Headless `Runtime` tests for text selection drag-and-drop: click-without-drag collapse,
//! intra-field move/copy with atomic undo and live drop-caret rendering, cross-field move/copy,
//! drop-inside-own-selection no-op, Escape cancellation, read-only & secure field guards, OS
//! drag-out payload & move completion, and external `drag_text` / `drop_text` insertion.

use super::*;
use crate::edit::Mark;
use crate::{
    CaretKind, Cursor, Cx, DragOutcome, El, Env, Key, KeyEvent, KeyPlatform, Mods, PaintCommand,
    PhysicalInput, Runtime, TextEdit, TextStyle, col, text_input,
};

struct DragForm {
    a: TextEdit,
    b: TextEdit,
    ro: TextEdit,
    secret: TextEdit,
    secret_revealed: TextEdit,
    rich: TextEdit,
    custom_drop: TextEdit,
    no_drag: TextEdit,
    a_changes: usize,
    a_sels: usize,
    b_changes: usize,
    ro_changes: usize,
    custom_drops: Vec<String>,
}

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn view(s: &DragForm, _: &mut Cx<DragForm>) -> El {
    let st = style();
    col()
        .w_full()
        .h_full()
        .padding(8.0)
        .gap(6.0)
        .child(
            text_input(&s.a, st)
                .single_line()
                .key("a")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.a)
                .on_input_change(|s: &mut DragForm, _| s.a_changes += 1)
                .on_input_selection(|s: &mut DragForm, _| s.a_sels += 1),
        )
        .child(
            text_input(&s.b, st)
                .single_line()
                .key("b")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.b)
                .on_input_change(|s: &mut DragForm, _| s.b_changes += 1),
        )
        .child(
            text_input(&s.ro, st)
                .single_line()
                .read_only(true)
                .key("ro")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.ro)
                .on_input_change(|s: &mut DragForm, _| s.ro_changes += 1),
        )
        .child(
            text_input(&s.secret, st)
                .single_line()
                .secure()
                .key("secret")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.secret),
        )
        .child(
            text_input(&s.secret_revealed, st)
                .single_line()
                .secure()
                .revealed(true)
                .key("secret-rev")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.secret_revealed),
        )
        .child(
            text_input(&s.rich, st)
                .key("rich")
                .size(280.0, 48.0)
                .on_edit(|s: &mut DragForm| &mut s.rich),
        )
        .child(
            text_input(&s.custom_drop, st)
                .single_line()
                .key("custom-drop")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.custom_drop)
                .on_drop_text(|s: &mut DragForm, txt, _| s.custom_drops.push(txt.to_owned())),
        )
        .child(
            text_input(&s.no_drag, st)
                .single_line()
                .drag_selection(false)
                .key("no-drag")
                .size(280.0, 24.0)
                .on_edit(|s: &mut DragForm| &mut s.no_drag),
        )
}

fn form_runtime() -> Runtime<DragForm> {
    let mut rich = TextEdit::new("hi ").rich();
    rich.set_caret(3);
    rich.insert_pill("u:1", "@ada");
    rich.insert(" bold");
    rich.set_selection(8, 12);
    rich.toggle_mark(Mark::Bold);
    rich.clear_history();
    rich.set_caret(0);

    let state = DragForm {
        a: TextEdit::new("hello world"),
        b: TextEdit::new("target box"),
        ro: TextEdit::new("readonly text"),
        secret: TextEdit::new("hunter2 secret"),
        secret_revealed: TextEdit::new("hunter2 secret"),
        rich,
        custom_drop: TextEdit::new("keep me"),
        no_drag: TextEdit::new("hello world"),
        a_changes: 0,
        a_sels: 0,
        b_changes: 0,
        ro_changes: 0,
        custom_drops: Vec::new(),
    };
    let mut rt = Runtime::new(state, view, (320.0, 320.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    rt
}

fn rect_of(rt: &Runtime<DragForm>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap()
        .rect
}

/// Window point `(x, y)` inside the glyph cluster at UTF-8 `byte` (`frac` in `0.0..1.0`).
fn point_at<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize, frac: f32) -> (f32, f32) {
    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap();
    let n = &rt.tree.nodes[i];
    let spec = n.text().unwrap();
    let inp = n.input.as_deref().unwrap();
    let disp = inp.edit.display_index(byte);
    let flow = n.text_layout().unwrap().view();
    let piece = flow.piece_at(disp);
    let (l, local_byte) = (piece.layout, piece.shaped(disp));
    let s = rt.env.scale;
    let vc = l.lines().flat_map(|ln| ln.visual_clusters()).find(|vc| vc.cluster.text_range().contains(&local_byte)).unwrap();
    let (x0, adv) = (vc.x0, vc.x1 - vc.x0);
    let cur = crate::text::Cursor::from_byte_index(l, local_byte, Affinity::Downstream);
    let bb = crate::text::cursor_geometry(&cur, l, 1.0);
    let rect = rt.drawn_box(i);
    let [ox, oy] = links::origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
    (
        ox + (x0 + adv * frac) / s,
        oy + (piece.y + (bb.y0 + bb.y1) * 0.5) / s,
    )
}

fn byte_edge<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> (f32, f32) {
    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap();
    let n = &rt.tree.nodes[i];
    let spec = n.text().unwrap();
    let inp = n.input.as_deref().unwrap();
    let disp = inp.edit.display_index(byte);
    let flow = n.text_layout().unwrap().view();
    let s = rt.env.scale;
    let rect = rt.drawn_box(i);
    let [ox, oy] = links::origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
    let bb = flow.caret(disp, crate::text::Affinity::Downstream, 1.5 * s);
    (ox + bb.x0 / s + 0.25, oy + ((bb.y0 + bb.y1) * 0.5) / s)
}

fn focus_and_select(rt: &mut Runtime<DragForm>, pick: impl FnOnce(&mut DragForm)) {
    rt.update(|s, _| {
        s.a.focused = false;
        s.b.focused = false;
        s.ro.focused = false;
        s.secret.focused = false;
        s.secret_revealed.focused = false;
        s.rich.focused = false;
        s.custom_drop.focused = false;
        s.no_drag.focused = false;
        pick(s);
    });
    rt.frame(1.0);
}

#[test]
#[cfg(target_pointer_width = "64")]
fn el_and_node_size_budgets_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<Node>(), 136);
}

#[test]
fn plain_click_inside_selection_collapses_caret_on_release() {
    let mut rt = form_runtime();
    focus_and_select(&mut rt, |s| {
        s.a.focused = true;
        s.a.set_selection(6, 11); // "world"
    });
    rt.state.a_changes = 0;
    rt.state.a_sels = 0;

    let pt = point_at(&rt, "a", 8, 0.25); // 'r' inside "world"
    // Hovering over draggable selection shows arrow cursor.
    rt.pointer_move(pt.0, pt.1);
    assert_eq!(rt.cursor(), Cursor::Default);

    // Press inside selection keeps selection intact until release (or drag).
    rt.pointer_down(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));
    assert!(rt.core().text_drag_drop_caret().is_none());

    // Tiny movement under DRAG_THRESHOLD + release still collapses caret cleanly.
    rt.pointer_move(pt.0 + 1.5, pt.1);
    rt.pointer_up(pt.0 + 1.5, pt.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.a.text, "hello world");
    assert_eq!(rt.state.a.anchor, rt.state.a.focus);
    assert!(rt.state.a.focus >= 7 && rt.state.a.focus <= 9);
    assert_eq!(rt.state.a_changes, 0);
    assert_eq!(rt.state.a_sels, 1);
}

#[test]
fn drag_move_within_field_shows_live_drop_caret_moves_text_and_undoes_atomically() {
    let mut rt = form_runtime();
    focus_and_select(&mut rt, |s| {
        s.a.focused = true;
        s.a.set_selection(6, 11); // "world"
    });
    rt.state.a_changes = 0;
    rt.state.a_sels = 0;

    let src = point_at(&rt, "a", 8, 0.5);
    let dst = byte_edge(&rt, "a", 0);

    rt.pointer_down(src.0, src.1);
    rt.pointer_move(dst.0, dst.1);
    let snap = rt.frame_snapshot(1.0 / 60.0);

    // Mid-drag: text and selection untouched, live drop-caret tracked and painted.
    assert_eq!(rt.state.a.text, "hello world");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));
    let (dc_path, dc_byte) = rt.core().text_drag_drop_caret().expect("live drop caret");
    assert!(dc_path.ends_with("a"));
    assert_eq!(dc_byte, 0);
    let a_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("a")).unwrap();
    assert!(
        snap.snapshot.commands.iter().any(|c| matches!(
            c,
            PaintCommand::Caret { element_index: Some(idx), kind: CaretKind::Primary, .. } if *idx == a_idx
        )),
        "drop caret must render in FrameSnapshot during active drag",
    );

    // Release drops "world" at byte 0, selects dropped range, clears drop-caret.
    rt.pointer_up(dst.0, dst.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(rt.state.a.text, "worldhello ");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (0, 5));
    assert_eq!(rt.state.a.selected(), "world");
    assert_eq!(rt.state.a.history_len(), (1, 0));
    assert_eq!(rt.state.a_changes, 1);
    assert_eq!(rt.state.a_sels, 1);

    // Single atomic undo restores original text and selection.
    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.a.text, "hello world");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));

    // Drag forward: move "hello" (0..5) to the end of the field.
    focus_and_select(&mut rt, |s| {
        s.a.focused = true;
        s.a.set_selection(0, 5);
    });
    let src_fwd = point_at(&rt, "a", 2, 0.5);
    let dst_end = byte_edge(&rt, "a", 11);
    rt.pointer_down(src_fwd.0, src_fwd.1);
    rt.pointer_move(dst_end.0, dst_end.1);
    rt.pointer_up(dst_end.0, dst_end.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.a.text, " worldhello");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));
}

#[test]
fn alt_on_macos_and_ctrl_on_windows_linux_copy_without_deleting_source() {
    for (platform, mods) in [
        (KeyPlatform::Mac, Mods { alt: true, ..Mods::default() }),
        (KeyPlatform::Windows, Mods { ctrl: true, ..Mods::default() }),
        (KeyPlatform::Linux, Mods { ctrl: true, ..Mods::default() }),
    ] {
        let mut rt = form_runtime();
        rt.set_key_platform(platform);
        focus_and_select(&mut rt, |s| {
            s.a.focused = true;
            s.a.set_selection(6, 11); // "world"
        });
        let src = point_at(&rt, "a", 8, 0.5);
        let dst = byte_edge(&rt, "a", 0);

        rt.physical_input(PhysicalInput::Modifiers(mods));
        rt.pointer_down(src.0, src.1);
        rt.pointer_move(dst.0, dst.1);
        assert_eq!(rt.cursor(), Cursor::Copy, "copy cursor on {platform:?}");
        rt.pointer_up(dst.0, dst.1);
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.a.text, "worldhello world", "copy on {platform:?}");
        assert_eq!((rt.state.a.anchor, rt.state.a.focus), (0, 5));
        assert_eq!(rt.state.a.history_len(), (1, 0));

        rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.a.text, "hello world");
        assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));
    }
}

#[test]
fn drop_inside_own_selection_and_escape_are_clean_noops() {
    let mut rt = form_runtime();
    focus_and_select(&mut rt, |s| {
        s.a.focused = true;
        s.a.set_selection(6, 11); // "world"
    });
    rt.state.a_changes = 0;

    let src = point_at(&rt, "a", 7, 0.5);
    let outside = byte_edge(&rt, "a", 0);
    let back_inside = point_at(&rt, "a", 9, 0.5);

    // Drag past threshold to start drag, then return inside own selection and release.
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(outside.0, outside.1);
    assert!(rt.core().text_drag_drop_caret().is_some());
    rt.pointer_move(back_inside.0, back_inside.1);
    assert!(rt.core().text_drag_drop_caret().is_none(), "no drop caret inside own selection");
    rt.pointer_up(back_inside.0, back_inside.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.a.text, "hello world");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));
    assert_eq!(rt.state.a.history_len(), (0, 0));
    assert_eq!(rt.state.a_changes, 0);

    // Escape cancels an active drag cleanly.
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(outside.0, outside.1);
    assert!(rt.core().text_drag_drop_caret().is_some());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.pointer_up(outside.0, outside.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(rt.state.a.text, "hello world");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 11));
}

#[test]
fn cross_field_drag_moves_or_copies_and_focuses_target() {
    let mut rt = form_runtime();
    rt.set_key_platform(KeyPlatform::Mac);
    focus_and_select(&mut rt, |s| {
        s.a.focused = true;
        s.a.set_selection(6, 11); // "world"
    });

    let src = point_at(&rt, "a", 8, 0.5);
    let dst_b = byte_edge(&rt, "b", 0);

    // Move "world" from field "a" into unfocused field "b" at byte 0.
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(dst_b.0, dst_b.1);
    let (dc_path, dc_byte) = rt.core().text_drag_drop_caret().expect("cross-field drop caret");
    assert!(dc_path.ends_with("b"));
    assert_eq!(dc_byte, 0);
    rt.pointer_up(dst_b.0, dst_b.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.a.text, "hello ");
    assert_eq!(rt.state.b.text, "worldtarget box");
    assert!(rt.state.b.focused);
    assert_eq!((rt.state.b.anchor, rt.state.b.focus), (0, 5));

    // Alt-drag copies from "b" back to "a" without deleting from "b".
    let src_b = point_at(&rt, "b", 2, 0.5);
    let dst_a = byte_edge(&rt, "a", 6);
    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_down(src_b.0, src_b.1);
    rt.pointer_move(dst_a.0, dst_a.1);
    rt.pointer_up(dst_a.0, dst_a.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.b.text, "worldtarget box");
    assert_eq!(rt.state.a.text, "hello world");
    assert!(rt.state.a.focused);
}

#[test]
fn read_only_allows_copy_and_drag_out_only_and_secure_disables_drag_completely() {
    let mut rt = form_runtime();

    // 1. Read-only: dragging inside itself never mutates read-only text.
    focus_and_select(&mut rt, |s| {
        s.ro.focused = true;
        s.ro.set_selection(0, 8); // "readonly"
    });
    let ro_src = point_at(&rt, "ro", 3, 0.5);
    let ro_end = byte_edge(&rt, "ro", 13);
    rt.pointer_down(ro_src.0, ro_src.1);
    rt.pointer_move(ro_end.0, ro_end.1);
    assert!(rt.core().text_drag_drop_caret().is_none(), "read-only field must not show drop caret");
    rt.pointer_up(ro_end.0, ro_end.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ro.text, "readonly text");
    assert_eq!(rt.state.ro_changes, 0);

    // 2. Read-only: dragging into editable field "b" copies without mutating read-only source.
    let dst_b = byte_edge(&rt, "b", 0);
    rt.pointer_down(ro_src.0, ro_src.1);
    rt.pointer_move(dst_b.0, dst_b.1);
    assert_eq!(rt.cursor(), Cursor::Copy);
    rt.pointer_up(dst_b.0, dst_b.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ro.text, "readonly text");
    assert_eq!(rt.state.b.text, "readonlytarget box");

    // 3. Read-only: dragging outside window starts copy-only OS drag-out.
    focus_and_select(&mut rt, |s| {
        s.ro.focused = true;
        s.ro.set_selection(0, 8);
    });
    rt.pointer_down(ro_src.0, ro_src.1);
    rt.pointer_move(-10.0, ro_src.1);
    let start = rt.take_drag_out().expect("read-only field allows OS drag-out");
    assert_eq!(start.item.plain_text(), Some("readonly"));
    assert!(!start.item.allows_move(), "read-only drag-out must be copy-only");
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Moved));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ro.text, "readonly text", "read-only source must never delete even on Moved");

    // 4. Secure (masked & revealed): never starts drag or OS drag-out.
    for key in ["secret", "secret-rev"] {
        focus_and_select(&mut rt, |s| {
            if key == "secret" {
                s.secret.focused = true;
                s.secret.set_selection(0, 7);
            } else {
                s.secret_revealed.focused = true;
                s.secret_revealed.set_selection(0, 7);
            }
        });
        let r = rect_of(&rt, key);
        let p0 = (r[0] + 10.0, r[1] + r[3] * 0.5);
        rt.pointer_down(p0.0, p0.1);
        rt.pointer_move(-20.0, p0.1);
        assert!(rt.take_drag_out().is_none(), "secure field {key} must never start OS drag-out");
        assert!(rt.core().text_drag_drop_caret().is_none());
        rt.pointer_up(-20.0, p0.1);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.secret.text, "hunter2 secret");
    assert_eq!(rt.state.secret_revealed.text, "hunter2 secret");
}

#[test]
fn drag_out_emits_os_text_and_html_payload_and_respects_moved_vs_copied() {
    let mut rt = form_runtime();

    // 1. Plain editable field drag-out -> Moved deletes source atomically.
    focus_and_select(&mut rt, |s| {
        s.a.focused = true;
        s.a.set_selection(6, 11); // "world"
    });
    let src = point_at(&rt, "a", 8, 0.5);
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(360.0, src.1);
    let start = rt.take_drag_out().expect("OS text drag-out started");
    assert_eq!(start.item.plain_text(), Some("world"));
    assert!(start.item.allows_move());
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Moved));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.a.text, "hello ");
    assert_eq!(rt.state.a.history_len(), (1, 0));

    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.a.text, "hello world");

    // 2. Rich field drag-out offers plain text + text/html; Copied keeps source intact.
    focus_and_select(&mut rt, |s| {
        s.rich.focused = true;
        s.rich.set_selection(3, 12); // "@ada bold"
    });
    let r_src = point_at(&rt, "rich", 9, 0.5);
    rt.pointer_down(r_src.0, r_src.1);
    rt.pointer_move(-15.0, r_src.1);
    let rich_start = rt.take_drag_out().expect("rich OS drag-out started");
    assert_eq!(rich_start.item.plain_text(), Some("@ada bold"));
    let html = std::str::from_utf8(rich_start.item.data_for("text/html").expect("text/html offered")).unwrap();
    assert!(html.contains("data-pill=\"u:1\"") && html.contains("<strong>bold</strong>"), "html={html}");
    rt.drag_end_sink().borrow_mut().push((rich_start.path, DragOutcome::Copied));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rich.text, "hi @ada bold");
}

#[test]
fn external_text_drop_inserts_at_hovered_caret_and_respects_on_drop_text_and_opt_out() {
    let mut rt = form_runtime();

    // 1. External drag_text over editable field tracks live drop-caret and inserts on drop.
    let drop_pt = byte_edge(&rt, "a", 6);
    rt.drag_text(Some(drop_pt));
    rt.frame(1.0 / 60.0);
    let (dc_path, dc_byte) = rt.core().text_drag_drop_caret().expect("external drop caret");
    assert!(dc_path.ends_with("a"));
    assert_eq!(dc_byte, 6);
    assert!(rt.drop_feedback().and_then(|f| f.operation()).is_some());

    rt.drop_text("big ", Some(drop_pt));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(rt.state.a.text, "hello big world");
    assert_eq!((rt.state.a.anchor, rt.state.a.focus), (6, 10));

    // 2. External drop on read-only field does not mutate it.
    let ro_pt = byte_edge(&rt, "ro", 0);
    rt.drag_text(Some(ro_pt));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_none());
    rt.drop_text("nope", Some(ro_pt));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ro.text, "readonly text");

    // 3. Explicit on_drop_text on a text_input keeps app control.
    let custom_pt = byte_edge(&rt, "custom-drop", 0);
    rt.drop_text("handled", Some(custom_pt));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.custom_drops, vec!["handled"]);
    assert_eq!(rt.state.custom_drop.text, "keep me");

    // 4. drag_selection(false) preserves classic drag-to-reselect behavior.
    focus_and_select(&mut rt, |s| {
        s.no_drag.focused = true;
        s.no_drag.set_selection(6, 11);
    });
    let nd_src = point_at(&rt, "no-drag", 8, 0.5);
    let nd_dst = byte_edge(&rt, "no-drag", 0);
    rt.pointer_down(nd_src.0, nd_src.1);
    rt.pointer_move(nd_dst.0, nd_dst.1);
    rt.pointer_up(nd_dst.0, nd_dst.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.no_drag.text, "hello world");
    assert_eq!(rt.state.no_drag.focus, 0);
}

#[test]
fn cross_field_move_cancels_when_target_max_len_would_truncate_payload() {
    struct CappedForm {
        src: TextEdit,
        partial: TextEdit,
        full: TextEdit,
        src_changes: usize,
        partial_changes: usize,
        full_changes: usize,
    }

    fn capped_view(s: &CappedForm, _: &mut Cx<CappedForm>) -> El {
        let st = style();
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(6.0)
            .child(
                text_input(&s.src, st)
                    .single_line()
                    .key("src")
                    .size(280.0, 24.0)
                    .on_edit(|s: &mut CappedForm| &mut s.src)
                    .on_input_change(|s: &mut CappedForm, _| s.src_changes += 1),
            )
            .child(
                text_input(&s.partial, st)
                    .single_line()
                    .max_len(12)
                    .key("partial")
                    .size(280.0, 24.0)
                    .on_edit(|s: &mut CappedForm| &mut s.partial)
                    .on_input_change(|s: &mut CappedForm, _| s.partial_changes += 1),
            )
            .child(
                text_input(&s.full, st)
                    .single_line()
                    .max_len(4)
                    .key("full")
                    .size(280.0, 24.0)
                    .on_edit(|s: &mut CappedForm| &mut s.full)
                    .on_input_change(|s: &mut CappedForm, _| s.full_changes += 1),
            )
    }

    let state = CappedForm {
        src: TextEdit::new("hello world"),
        partial: TextEdit::new("target box"),
        full: TextEdit::new("full"),
        src_changes: 0,
        partial_changes: 0,
        full_changes: 0,
    };
    let mut rt = Runtime::new(state, capped_view, (320.0, 140.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);

    // Select "world" (5 chars) in source.
    rt.update(|s, _| {
        s.src.focused = true;
        s.src.set_selection(6, 11);
    });
    rt.frame(1.0);

    // 1. Move into "partial" (10 chars, max_len 12 -> only 2 chars free): must cancel without
    //    mutating target or silently deleting source text.
    let src_pt = point_at(&rt, "src", 8, 0.5);
    let partial_dst = byte_edge(&rt, "partial", 0);
    rt.pointer_down(src_pt.0, src_pt.1);
    rt.pointer_move(partial_dst.0, partial_dst.1);
    rt.pointer_up(partial_dst.0, partial_dst.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.src.text, "hello world");
    assert_eq!((rt.state.src.anchor, rt.state.src.focus), (6, 11));
    assert!(rt.state.src.focused);
    assert_eq!(rt.state.src.history_len(), (0, 0));
    assert_eq!(rt.state.src_changes, 0);
    assert_eq!(rt.state.partial.text, "target box");
    assert_eq!(rt.state.partial.history_len(), (0, 0));
    assert_eq!(rt.state.partial_changes, 0);

    // 2. Move into "full" (4 chars, max_len 4 -> 0 chars free): also cancels cleanly.
    let full_dst = byte_edge(&rt, "full", 0);
    rt.pointer_down(src_pt.0, src_pt.1);
    rt.pointer_move(full_dst.0, full_dst.1);
    rt.pointer_up(full_dst.0, full_dst.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.src.text, "hello world");
    assert!(rt.state.src.focused);
    assert_eq!(rt.state.full.text, "full");
    assert_eq!(rt.state.full_changes, 0);

    // 3. Copy drag (Alt on macOS) into "partial" keeps source intact and fits the prefix.
    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_down(src_pt.0, src_pt.1);
    rt.pointer_move(partial_dst.0, partial_dst.1);
    rt.pointer_up(partial_dst.0, partial_dst.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.src.text, "hello world");
    assert_eq!(rt.state.partial.text, "wotarget box");
    assert_eq!(rt.state.src_changes, 0);
    assert_eq!(rt.state.partial_changes, 1);

    // 4. Move whose full payload fits exact remaining budget (2 chars into 10/12) succeeds.
    rt.update(|s, _| {
        s.partial = TextEdit::new("target box");
        s.src.focused = true;
        s.partial.focused = false;
        s.src.set_selection(6, 8); // "wo"
    });
    rt.frame(1.0);
    let src_wo = point_at(&rt, "src", 7, 0.5);
    let partial_dst2 = byte_edge(&rt, "partial", 0);
    rt.pointer_down(src_wo.0, src_wo.1);
    rt.pointer_move(partial_dst2.0, partial_dst2.1);
    rt.pointer_up(partial_dst2.0, partial_dst2.1);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.src.text, "hello rld");
    assert_eq!(rt.state.partial.text, "wotarget box");
    assert!(rt.state.partial.focused);
}

#[test]
fn accepts_text_drop_false_rejects_drops_and_pairs_with_drag_selection_false_to_clear_targets() {
    struct DropOptOut {
        src: TextEdit,
        field: TextEdit,
        drag_sel: bool,
        accept_drop: bool,
        show_src: bool,
    }

    fn opt_out_view(s: &DropOptOut, _: &mut Cx<DropOptOut>) -> El {
        let st = style();
        let mut root = col().w_full().h_full().padding(8.0).gap(6.0);
        if s.show_src {
            root = root.child(
                text_input(&s.src, st)
                    .single_line()
                    .key("src")
                    .size(280.0, 24.0)
                    .on_edit(|s: &mut DropOptOut| &mut s.src),
            );
        }
        root.child(
            text_input(&s.field, st)
                .single_line()
                .key("field")
                .size(280.0, 24.0)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|s: &mut DropOptOut| &mut s.field),
        )
    }

    let mut rt = Runtime::new(
        DropOptOut {
            src: TextEdit::new("hello world"),
            field: TextEdit::new("target"),
            drag_sel: true,
            accept_drop: true,
            show_src: false,
        },
        opt_out_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);

    // Default editable text_input enables both drag-out and text-drop targets.
    assert!(rt.core().has_drag_out());
    assert!(rt.core().has_drop_targets());

    // accepts_text_drop(false) alone clears has_drop_targets() and rejects external text drops.
    rt.update(|s, _| s.accept_drop = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_drag_out());
    assert!(!rt.core().has_drop_targets());
    let dst_pt = byte_edge(&rt, "field", 0);
    rt.drop_text("blocked", Some(dst_pt));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text, "target");

    // Pairing drag_selection(false) + accepts_text_drop(false) leaves neither drag-out nor drop targets.
    rt.update(|s, _| s.drag_sel = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_drag_out());
    assert!(!rt.core().has_drop_targets());

    // drag_selection(false) alone still keeps has_drop_targets() true and accepts text drops.
    rt.update(|s, _| s.accept_drop = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_drag_out());
    assert!(rt.core().has_drop_targets());
    rt.drop_text("ok ", Some(dst_pt));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text, "ok target");

    // Cross-field text selection drag into an accepts_text_drop(false) field is also rejected.
    rt.update(|s, _| {
        s.show_src = true;
        s.accept_drop = false;
        s.field.focused = false;
        s.src.focused = true;
        s.src.set_selection(6, 11);
    });
    rt.frame(1.0);
    let src_pt = point_at(&rt, "src", 8, 0.5);
    let field_pt = byte_edge(&rt, "field", 0);
    rt.pointer_down(src_pt.0, src_pt.1);
    rt.pointer_move(field_pt.0, field_pt.1);
    rt.pointer_up(field_pt.0, field_pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.src.text, "hello world");
    assert_eq!(rt.state.field.text, "ok target");
}

#[test]
fn text_drag_and_drop_switch_disables_builtin_drag_and_propagates_from_app_and_window_options() {
    use std::sync::Arc;
    use crate::app::shared_runtime::SharedWindowDefaults;
    use crate::app::shared_runtime::window_parts::shared_window_parts;
    use crate::{App, AppSpec, DragItem, SharedWindowSpec, WindowOptions, el};

    fn unit_view(_: &(), _: &mut Cx<()>) -> El { el() }

    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<WindowOptions>() <= 64);

    let default_opts = WindowOptions::default();
    assert!(default_opts.extra.is_none());
    assert_eq!(default_opts.text_drag_and_drop_override(), None);

    let mut opts = WindowOptions::default().text_drag_and_drop(false);
    assert_eq!(opts.text_drag_and_drop_override(), Some(false));
    let (mut mac, mut win, mut linux, mut edges, mut tr) = Default::default();
    opts.apply_pending_extra(&mut mac, &mut win, &mut linux, &mut edges, &mut tr);
    assert_eq!(opts.text_drag_and_drop_override(), Some(false));

    let make_spec = || AppSpec::new("DnD", (120.0, 80.0), || (), unit_view);
    assert!(App::new(make_spec()).into_parts(None).3.text_drag_and_drop);

    let app_off = App::new(make_spec()).text_drag_and_drop(false);
    assert!(!SharedWindowDefaults::from_app(&app_off).text_drag_and_drop);
    assert!(!app_off.into_parts(None).3.text_drag_and_drop);

    // WindowOptions overrides App in either builder order without altering SharedWindowDefaults.
    let app_off_win_on = App::new(make_spec())
        .text_drag_and_drop(false)
        .window_options(WindowOptions::default().text_drag_and_drop(true));
    let shared_defaults = SharedWindowDefaults::from_app(&app_off_win_on);
    assert!(!shared_defaults.text_drag_and_drop);
    assert!(app_off_win_on.into_parts(None).3.text_drag_and_drop);

    let win_first = App::new(make_spec())
        .window_options(WindowOptions::default().text_drag_and_drop(false))
        .text_drag_and_drop(true);
    assert!(!win_first.into_parts(None).3.text_drag_and_drop);

    // Shared secondary windows inherit App::text_drag_and_drop unless overridden.
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let inherited = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    let (inherited_core, _) = shared_window_parts(
        &inherited, &shared_defaults, None, (100.0, 80.0), Env::default(), Arc::clone(&wake), None, false,
    );
    assert!(!inherited_core.text_drag_and_drop());

    let overridden = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view)
        .options(WindowOptions::default().text_drag_and_drop(true));
    let (overridden_core, _) = shared_window_parts(
        &overridden, &shared_defaults, None, (100.0, 80.0), Env::default(), wake, None, false,
    );
    assert!(overridden_core.text_drag_and_drop());

    // Runtime-level switch suppresses built-in text DnD while preserving explicit handlers.
    struct S {
        field: TextEdit,
        explicit_files: bool,
        explicit_text: bool,
        explicit_drag: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full().child(
            text_input(&s.field, style())
                .single_line()
                .key("field")
                .size(200.0, 24.0)
                .on_edit(|a: &mut S| &mut a.field),
        );
        if s.explicit_files {
            root = root.child(el().size(40.0, 40.0).on_drop_files(|_: &mut S, _, _| {}));
        }
        if s.explicit_text {
            root = root.child(el().size(40.0, 40.0).on_drop_text(|_: &mut S, _, _| {}));
        }
        if s.explicit_drag {
            root = root.child(
                el().size(40.0, 40.0).drag_out(|_: &S| Some(DragItem::new().text("x"))),
            );
        }
        root
    }
    let mut rt = Runtime::new(
        S { field: TextEdit::new("hello"), explicit_files: false, explicit_text: false, explicit_drag: false },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);
    assert!(rt.text_drag_and_drop());
    assert_eq!(rt.core().drop_target_kinds(), (false, true));
    assert!(rt.core().has_drag_out());

    rt.set_text_drag_and_drop(false);
    assert!(!rt.text_drag_and_drop());
    assert_eq!(rt.core().drop_target_kinds(), (false, false));
    assert!(!rt.core().has_drop_targets());
    assert!(!rt.core().has_drag_out());
    let dst = byte_edge(&rt, "field", 0);
    rt.drop_text("blocked", Some(dst));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text, "hello");

    rt.update(|s, _| {
        s.field.focused = true;
        s.field.set_selection(0, 3);
    });
    rt.frame(1.0 / 60.0);
    let src_pt = point_at(&rt, "field", 1, 0.5);
    let end_pt = byte_edge(&rt, "field", 5);
    rt.pointer_down(src_pt.0, src_pt.1);
    rt.pointer_move(end_pt.0, end_pt.1);
    assert!(rt.core().text_drag_drop_caret().is_none());
    rt.pointer_up(end_pt.0, end_pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text, "hello");

    rt.update(|s, _| { s.explicit_files = true; s.explicit_drag = true; });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().drop_target_kinds(), (true, false));
    assert!(rt.core().has_drop_targets());
    assert!(rt.core().has_drag_out());

    rt.update(|s, _| s.explicit_text = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().drop_target_kinds(), (true, true));
}