use super::*;
use crate::{Cx, El, Env, Runtime, TextEdit, TextGeometryLine, TextStyle, col, el, text_input};

fn display_cell_left<S: 'static>(rt: &Runtime<S>, key: &str, display_byte: usize) -> f32 {
    let c = rt.core();
    let i = c.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap();
    let n = &c.tree.nodes[i];
    let (spec, flow, s) = (n.text_spec().unwrap(), n.text_layout().unwrap().view(), c.env.scale);
    let [mut ox, _] = links::origin(c.tree.tables.node_inset(n), spec, flow, c.drawn_box(i), s, 1.0);
    if n.input.as_deref().is_some_and(|inp| inp.single_line) {
        ox -= c.edit.single_line_scroll(&n.path);
    }
    let x0 = ox + flow.caret(display_byte, crate::text::Affinity::Downstream, 0.0).x0 / s;
    let x1 = ox + flow.caret(display_byte + 1, crate::text::Affinity::Downstream, 0.0).x0 / s;
    x0 + (x1 - x0) * 0.25
}

#[test]
fn handle_drag_maps_concealed_and_replaced_ranges_to_model_bytes() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(300.0, 80.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("ed")
                .single_line()
                .conceal([0..2, 4..6])
                .replace_range(7..11, "X")
                .text_byte_order(true)
                .on_edit(|e: &mut TextEdit| e)
                .size(260.0, 32.0),
        )
    }
    // Model: "**hm** abcd wail" (16B) -> Display: "hm X wail" (9B).
    let mut edit = TextEdit::new("**hm** abcd wail");
    edit.focused = true;
    edit.set_selection(3, 7);
    let mut rt = Runtime::new(edit, view, (300.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let i = rt.core().focused_index().unwrap();
    let n = &rt.core().tree.nodes[i];
    assert_eq!(n.text_spec().unwrap().display_str(n.input.as_deref()), "hm X wail");

    let snap = rt.core().touch_selection_snapshot().expect("range snapshot");
    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;
    let x_w = display_cell_left(&rt, "ed", 5);
    let x_m = display_cell_left(&rt, "ed", 1);

    assert!(rt.core_mut().touch_handle_grab(Handle::End, snap.end.unwrap().x, mid_y));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, x_w, mid_y)));
    assert_eq!(rt.state.range(), (3, 12), "display byte 5 must map to model byte 12");
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, 250.0, mid_y)));
    assert_eq!(rt.state.range(), (3, 16), "trailing display end must map to model byte 16");
    rt.core_mut().touch_handle_release();

    rt.update(|e, _| e.set_selection(12, 16));
    rt.frame(0.0);
    let snap2 = rt.core().touch_selection_snapshot().expect("tail snapshot");
    assert!(rt.core_mut().touch_handle_grab(Handle::Start, snap2.start.x, mid_y));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, x_m, mid_y)));
    assert_eq!(rt.state.range(), (3, 16), "display byte 1 must map to model byte 3");
    rt.core_mut().touch_handle_release();

    assert!(rt.state.concealed().is_empty());
    assert!(rt.state.replacements().is_empty());
    assert!(!rt.state.is_byte_order());
}

#[test]
fn text_geometry_snapshot_and_handle_drag_follow_custom_lines() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let lines = vec![
            TextGeometryLine {
                range: 0..6,
                rect: [0.0, 0.0, 120.0, 20.0],
                carets: (0..=6).map(|k| k as f32 * 20.0).collect(),
            },
            TextGeometryLine {
                range: 6..10,
                rect: [0.0, 24.0, 80.0, 20.0],
                carets: (0..=4).map(|k| k as f32 * 20.0).collect(),
            },
        ];
        col()
            .size(240.0, 120.0)
            .child(el().size(240.0, 10.0))
            .child(
                text_input(edit, TextStyle::new(14.0, 400.0))
                    .key("geom")
                    .text_geometry(lines)
                    .on_edit(|e: &mut TextEdit| e)
                    .size(200.0, 80.0),
            )
    }
    let mut edit = TextEdit::new("alpha beta");
    edit.focused = true;
    edit.set_caret(2);
    let mut rt = Runtime::new(edit, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let i = rt.core().focused_index().unwrap();
    let rect = rt.core().drawn_box(i);
    rt.core_mut().tree.nodes[i].set_text_layout(None);

    let csnap = rt.core().touch_selection_snapshot().expect("geometry caret snapshot");
    assert_eq!(csnap.kind, TouchSelectionKind::FieldCaret);
    assert!((csnap.start.x - (rect[0] + 40.0)).abs() < 0.01);
    assert!((csnap.start.top - rect[1]).abs() < 0.01);
    assert!((csnap.start.bottom - (rect[1] + 20.0)).abs() < 0.01);
    assert!(csnap.start.visible && csnap.end.is_none() && csnap.editable && !csnap.can_copy);

    rt.update(|e, _| e.set_selection(2, 8));
    rt.frame(0.0);
    let i = rt.core().focused_index().unwrap();
    rt.core_mut().tree.nodes[i].set_text_layout(None);
    rt.core_mut().host.zoom.k = 1.5;
    let rsnap = rt.core().touch_selection_snapshot().expect("zoomed geometry range snapshot");
    rt.core_mut().host.zoom.k = 1.0;
    assert_eq!(rsnap.kind, TouchSelectionKind::FieldRange);
    assert!((rsnap.start.x - (rect[0] + 40.0) * 1.5).abs() < 0.01);
    let end = rsnap.end.expect("end anchor");
    assert!((end.x - (rect[0] + 40.0) * 1.5).abs() < 0.01);
    assert!((end.top - (rect[1] + 24.0) * 1.5).abs() < 0.01);
    assert!((rsnap.content_rect[2] - (rect[0] + 120.0) * 1.5).abs() < 0.01);
    assert!((rsnap.content_rect[3] - (rect[1] + 44.0) * 1.5).abs() < 0.01);

    rt.update(|e, _| e.set_selection(0, 6));
    rt.frame(0.0);
    let i = rt.core().focused_index().unwrap();
    rt.core_mut().tree.nodes[i].set_text_layout(None);
    let wrap_snap = rt.core().touch_selection_snapshot().expect("soft-wrap range snapshot");
    let wrap_end = wrap_snap.end.expect("wrap end anchor");
    assert!((wrap_end.x - (rect[0] + 120.0)).abs() < 0.01);
    assert!((wrap_end.top - rect[1]).abs() < 0.01);

    assert!(rt.core_mut().touch_handle_grab(Handle::End, wrap_end.x, rect[1] + 10.0));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, rect[0] + 60.0, rect[1] + 34.0)));
    assert_eq!(rt.state.range(), (0, 9), "line 1 caret 3 must map to byte 9");
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, rect[0] + 40.0, rect[1] + 10.0)));
    assert_eq!(rt.state.range(), (0, 2), "line 0 caret 2 must map to byte 2");
    rt.core_mut().touch_handle_release();
}

#[test]
fn secure_ancestor_blocks_snapshot_copy_and_mid_drag_disable_releases_handle() {
    struct S {
        edit: TextEdit,
        secure: bool,
        read_only: bool,
        disabled: bool,
        modal: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let inp = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("ed")
            .single_line()
            .read_only(s.read_only)
            .disabled(s.disabled)
            .on_edit(|s: &mut S| &mut s.edit)
            .size(260.0, 32.0);
        let mut wrap = col().size(280.0, 60.0).child(inp);
        if s.secure {
            wrap = wrap.secure();
        }
        let mut root = col().size(300.0, 120.0).child(wrap);
        if s.modal {
            root = root.child(el().absolute(0.0, 0.0).size(80.0, 80.0).modal(false, |_: &mut S| {}));
        }
        root
    }
    let mut edit = TextEdit::new("secret token");
    edit.focused = true;
    edit.set_selection(0, 6);
    let state = S { edit, secure: true, read_only: false, disabled: false, modal: false };
    let mut rt = Runtime::new(state, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let snap = rt.core().touch_selection_snapshot().expect("secure ancestor range snapshot");
    assert_eq!(snap.kind, TouchSelectionKind::FieldRange);
    assert!(!snap.can_copy, "secure ancestor must block snapshot can_copy");
    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;
    assert!(rt.core_mut().touch_handle_grab(Handle::End, snap.end.unwrap().x, mid_y));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, 250.0, mid_y)));
    assert_eq!(rt.state.edit.range(), (0, 12));
    assert!(!rt.state.edit.is_secure(), "inherited secure container must leave edit unmasked");
    rt.with_scoped_driver(|core, app| core.note_primary_selection(app));
    assert!(!rt.core().edit.primary.claim, "secure ancestor must block PRIMARY selection export");
    rt.core_mut().touch_handle_release();

    rt.core_mut().primary_selection_lost();
    rt.update(|s, _| {
        s.secure = false;
        s.edit.set_selection(0, 6);
    });
    rt.frame(0.0);
    let plain = rt.core().touch_selection_snapshot().expect("plain range snapshot");
    assert!(plain.can_copy);
    assert!(rt.core_mut().touch_handle_grab(Handle::End, plain.end.unwrap().x, mid_y));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, 250.0, mid_y)));
    rt.with_scoped_driver(|core, app| core.note_primary_selection(app));
    assert!(rt.core().edit.primary.claim, "non-secure drag must export PRIMARY selection");
    rt.core_mut().touch_handle_release();

    rt.update(|s, _| s.modal = true);
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none(), "modal must suppress snapshot");
    assert!(!rt.core_mut().touch_handle_grab(Handle::End, plain.end.unwrap().x, mid_y));

    rt.update(|s, _| {
        s.modal = false;
        s.edit.focused = true;
        s.edit.set_caret(0);
    });
    rt.frame(0.0);
    let csnap = rt.core().touch_selection_snapshot().expect("caret snapshot");
    assert!(rt.core_mut().touch_handle_grab(Handle::Caret, csnap.start.x, mid_y));
    rt.update(|s, _| s.read_only = true);
    rt.frame(0.0);
    assert!(!rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, 200.0, mid_y)));
    assert!(!rt.core().edit.handle_drag.is_active(), "mid-drag read_only must release caret");
    assert_eq!(rt.state.edit.range(), (0, 0));

    rt.update(|s, _| {
        s.read_only = false;
        s.edit.set_selection(0, 6);
    });
    rt.frame(0.0);
    let rsnap = rt.core().touch_selection_snapshot().expect("range snapshot before disable");
    assert!(rt.core_mut().touch_handle_grab(Handle::End, rsnap.end.unwrap().x, mid_y));
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none());
    assert!(!rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, 250.0, mid_y)));
    assert!(!rt.core().edit.handle_drag.is_active(), "mid-drag disable must release handle");
    assert_eq!(rt.state.edit.range(), (0, 6));
}
