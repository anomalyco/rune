use super::*;
use crate::{Cx, El, Env, Runtime, TextEdit, TextGeometryLine, TextStyle, col, el, text_input};

fn display_cell_left<S: 'static>(rt: &Runtime<S>, key: &str, display_byte: usize) -> f32 {
    let c = rt.core();
    let i = c.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let n = c.tree.node(i);
    let (spec, flow, s) = (n.text_spec().unwrap(), n.text_layout().unwrap().view(), c.env.scale);
    let [mut ox, _] = links::origin(c.node_inset(n), spec, flow, c.drawn_box(i), s, 1.0);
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
    let n = rt.core().tree.node(i);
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
    rt.core_mut().tree.node_mut(i).set_text_layout(None);

    let csnap = rt.core().touch_selection_snapshot().expect("geometry caret snapshot");
    assert_eq!(csnap.kind, TouchSelectionKind::FieldCaret);
    assert!((csnap.start.x - (rect[0] + 40.0)).abs() < 0.01);
    assert!((csnap.start.top - rect[1]).abs() < 0.01);
    assert!((csnap.start.bottom - (rect[1] + 20.0)).abs() < 0.01);
    assert!(csnap.start.visible && csnap.end.is_none() && csnap.editable && !csnap.can_copy);

    rt.update(|e, _| e.set_selection(2, 8));
    rt.frame(0.0);
    let i = rt.core().focused_index().unwrap();
    rt.core_mut().tree.node_mut(i).set_text_layout(None);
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
    rt.core_mut().tree.node_mut(i).set_text_layout(None);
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

fn soft_wrap_lines() -> Vec<TextGeometryLine> {
    vec![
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
    ]
}

#[test]
fn caret_handle_drag_reports_change_on_soft_wrap_affinity_flip() {
    use crate::runtime::selection::blink::{BlinkEvent, BlinkMode, CaretFingerprint};
    use crate::text::Affinity;

    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(240.0, 120.0).child(el().size(240.0, 10.0)).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("geom")
                .text_geometry(soft_wrap_lines())
                .on_edit(|e: &mut TextEdit| e)
                .size(200.0, 80.0),
        )
    }
    let mut edit = TextEdit::new("alpha beta");
    edit.focused = true;
    edit.set_caret(6);
    let mut rt = Runtime::new(edit, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let i = rt.core().focused_index().unwrap();
    let node_id = rt.core().tree.node(i).id;
    let rect = rt.core().drawn_box(i);
    rt.core_mut().tree.node_mut(i).set_text_layout(None);
    assert!(rt.core_mut().touch_handle_grab(Handle::Caret, rect[0], rect[1] + 34.0));

    let arm_blink = |rt: &mut Runtime<TextEdit>| {
        rt.core_mut().commit.dirty = false;
        let target = CaretFingerprint::for_input(node_id, &rt.state);
        let _ = rt.core_mut().edit.caret_blink.step(BlinkEvent::Observe {
            target,
            mode: BlinkMode::Pulse { period: 1.0 },
            now: 0.0,
        });
        assert!(rt.core().edit.caret_blink.is_target_node(node_id));
    };

    arm_blink(&mut rt);
    assert!(!rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, rect[0], rect[1] + 34.0)));
    assert_eq!((rt.state.range(), rt.state.affinity), ((6, 6), Affinity::Downstream));
    assert!(!rt.core().commit.dirty);
    assert!(rt.core().edit.caret_blink.is_target_node(node_id));

    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, rect[0] + 120.0, rect[1] + 10.0)));
    assert_eq!((rt.state.range(), rt.state.affinity), ((6, 6), Affinity::Upstream));
    assert!(rt.core().commit.dirty, "affinity flip must mark commit dirty for redraw");
    assert!(!rt.core().edit.caret_blink.is_target_node(node_id), "affinity flip must call caret_blink.activity()");

    arm_blink(&mut rt);
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, rect[0], rect[1] + 34.0)));
    assert_eq!((rt.state.range(), rt.state.affinity), ((6, 6), Affinity::Downstream));
    assert!(rt.core().commit.dirty);
    assert!(!rt.core().edit.caret_blink.is_target_node(node_id));
    rt.core_mut().touch_handle_release();
}

#[test]
fn rotated_text_geometry_snapshot_matches_forward_transform() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(400.0, 300.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("rot")
                .absolute(100.0, 110.0)
                .size(200.0, 80.0)
                .rotate(0.5)
                .text_geometry(soft_wrap_lines())
                .on_edit(|e: &mut TextEdit| e),
        )
    }
    let mut edit = TextEdit::new("alpha beta");
    edit.focused = true;
    edit.set_caret(2);
    let mut rt = Runtime::new(edit, view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let i = rt.core().focused_index().unwrap();
    let s = rt.core().env.scale;
    let turn = rt.core().turn_of(i).expect("rotated field must have a Turn");
    let base = rt.core().paint.unturned_drawn.get(i).copied().expect("unturned box").0;
    let drawn = rt.core().drawn_box(i);
    assert!((base[0] - drawn[0]).abs() > 1.0, "rotation must shift drawn AABB from unturned box");
    rt.core_mut().tree.node_mut(i).set_text_layout(None);

    let fwd_pt = |t: crate::runtime::turn::Turn, b0: [f32; 4], gx: f32, gy: f32| {
        let b = t.bbox([(b0[0] + gx) * s, (b0[1] + gy) * s, (b0[0] + gx) * s, (b0[1] + gy) * s]);
        [b[0] / s, b[1] / s]
    };
    let csnap = rt.core().touch_selection_snapshot().expect("rotated caret snapshot");
    assert_eq!(csnap.kind, TouchSelectionKind::FieldCaret);
    assert!(csnap.start.visible);
    let [ex, ey] = fwd_pt(turn, base, 40.0, 10.0);
    let seg = turn.bbox([(base[0] + 40.0) * s, base[1] * s, (base[0] + 40.0) * s, (base[1] + 20.0) * s]).map(|v| v / s);
    assert!((csnap.start.x - ex).abs() < 0.05);
    assert!(((csnap.start.top + csnap.start.bottom) * 0.5 - ey).abs() < 0.05);
    assert!((csnap.start.top - seg[1]).abs() < 0.05);
    assert!((csnap.start.bottom - seg[3]).abs() < 0.05);
    let inv = rt.core().input_geometry_point(i, csnap.start.x, (csnap.start.top + csnap.start.bottom) * 0.5).unwrap();
    assert!((inv[0] - 40.0).abs() < 0.1 && (inv[1] - 10.0).abs() < 0.1);

    rt.update(|e, _| e.set_selection(2, 8));
    rt.frame(0.0);
    let i = rt.core().focused_index().unwrap();
    let turn = rt.core().turn_of(i).expect("rotated field turn");
    let base = rt.core().paint.unturned_drawn.get(i).copied().expect("unturned box").0;
    rt.core_mut().tree.node_mut(i).set_text_layout(None);
    rt.core_mut().host.zoom.k = 1.5;
    let rsnap = rt.core().touch_selection_snapshot().expect("zoomed rotated range snapshot");
    rt.core_mut().host.zoom.k = 1.0;
    let end = rsnap.end.expect("rotated end anchor");
    let [end_x, end_y] = fwd_pt(turn, base, 40.0, 34.0);
    assert!((end.x - end_x * 1.5).abs() < 0.05);
    assert!(((end.top + end.bottom) * 0.5 - end_y * 1.5).abs() < 0.05);
    let b0 = turn.bbox([(base[0] + 40.0) * s, base[1] * s, (base[0] + 120.0) * s, (base[1] + 20.0) * s]).map(|v| v / s);
    let b1 = turn.bbox([base[0] * s, (base[1] + 24.0) * s, (base[0] + 40.0) * s, (base[1] + 44.0) * s]).map(|v| v / s);
    let exp = [b0[0].min(b1[0]), b0[1].min(b1[1]), b0[2].max(b1[2]), b0[3].max(b1[3])].map(|v| v * 1.5);
    for k in 0..4 {
        assert!((rsnap.content_rect[k] - exp[k]).abs() < 0.05, "edge {k}: got {}, exp {}", rsnap.content_rect[k], exp[k]);
    }

    let [tx, ty] = fwd_pt(turn, base, 60.0, 34.0);
    assert!(rt.core_mut().touch_handle_grab(Handle::End, end_x, end_y));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, tx, ty)));
    assert_eq!(rt.state.range(), (2, 9));
    rt.core_mut().touch_handle_release();
}

#[test]
fn cx_touch_selection_snapshot_blocks_copy_under_secure_ancestor() {
    use std::cell::RefCell;

    struct S {
        edit: TextEdit,
        secure: bool,
        seen: RefCell<Option<TouchSelectionSnapshot>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        *s.seen.borrow_mut() = cx.touch_selection_snapshot();
        let inp = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("ed")
            .single_line()
            .on_edit(|s: &mut S| &mut s.edit)
            .size(260.0, 32.0);
        let mut wrap = col().size(280.0, 60.0).child(inp);
        if s.secure {
            wrap = wrap.secure();
        }
        col().size(300.0, 120.0).child(wrap)
    }
    let mut edit = TextEdit::new("secret token");
    edit.focused = true;
    edit.set_selection(0, 6);
    let mut rt = Runtime::new(S { edit, secure: true, seen: RefCell::new(None) }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let staged = rt.state.seen.borrow().expect("Cx snapshot under secure ancestor");
    assert_eq!(staged.kind, TouchSelectionKind::FieldRange);
    assert!(staged.editable && !staged.can_copy, "Cx snapshot must block can_copy under .secure() ancestor");
    let live = rt.core().touch_selection_snapshot_in_tree(None).expect("live snapshot");
    assert!(!live.can_copy, "live snapshot_in must block can_copy under .secure() ancestor");

    rt.update(|s, _| s.secure = false);
    rt.frame(0.0);
    assert!(rt.state.seen.borrow().expect("plain Cx snapshot").can_copy);
    assert!(rt.core().touch_selection_snapshot_in_tree(None).unwrap().can_copy);

    rt.update(|s, _| s.secure = true);
    rt.frame(0.0);
    assert!(!rt.state.seen.borrow().expect("re-secured Cx snapshot").can_copy);
}

#[test]
fn touch_selection_handles_and_kind_match_full_snapshot() {
    use crate::{Ime, TouchPhase, text};

    fn check<S: 'static>(rt: &Runtime<S>, label: &str) {
        let c = rt.core();
        let full = c.touch_selection_snapshot();
        assert_eq!(
            c.touch_selection_kind_and_rev(),
            full.map(|s| (s.kind, s.revision)),
            "{label}: kind_and_rev",
        );
        assert_eq!(
            c.touch_selection_handles(),
            full.map(|s| TouchSelectionSnapshot { content_rect: [0.0; 4], ..s }),
            "{label}: handles",
        );
    }

    struct S {
        edit: TextEdit,
        read_only: bool,
        disabled: bool,
        modal: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let inp = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("ed")
            .read_only(s.read_only)
            .disabled(s.disabled)
            .on_edit(|s: &mut S| &mut s.edit)
            .size(200.0, 48.0);
        let mut root = col().size(260.0, 120.0).child(inp);
        if s.modal {
            root = root.child(el().absolute(0.0, 0.0).size(80.0, 80.0).modal(false, |_: &mut S| {}));
        }
        root
    }

    let prose = "alpha beta gamma delta epsilon zeta eta theta iota kappa\n".repeat(20);
    let mut rt = Runtime::new(
        S { edit: TextEdit::new(prose.clone()), read_only: false, disabled: false, modal: false },
        view,
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none());
    check(&rt, "unfocused");

    rt.update(|s, _| { s.edit.focused = true; s.edit.set_caret(5); });
    rt.frame(0.0);
    assert_eq!(rt.core().touch_selection_kind_and_rev().map(|(k, _)| k), Some(TouchSelectionKind::FieldCaret));
    check(&rt, "field-caret");

    rt.update(|s, _| s.edit.set_selection(0, prose.len()));
    rt.frame(0.0);
    let full_range = rt.core().touch_selection_snapshot().expect("field range");
    assert_eq!(full_range.kind, TouchSelectionKind::FieldRange);
    assert_eq!(rt.core().touch_selection_handles().expect("handles").content_rect, [0.0; 4]);
    check(&rt, "field-range-all");

    rt.update(|s, _| s.read_only = true);
    rt.frame(0.0);
    assert!(!rt.core().touch_selection_handles().expect("ro range").editable);
    check(&rt, "read-only-range");

    rt.update(|s, _| s.edit.set_caret(3));
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none());
    check(&rt, "read-only-caret");

    rt.update(|s, _| { s.read_only = false; s.edit.set_selection(0, 10); s.disabled = true; });
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none());
    check(&rt, "disabled");

    rt.update(|s, _| { s.disabled = false; s.modal = true; });
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none());
    check(&rt, "modal");

    rt.update(|s, _| { s.modal = false; s.edit.focused = true; s.edit.set_caret(2); });
    rt.frame(0.0);
    rt.ime(Ime::Preedit("xyz".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    assert_eq!(
        rt.core().touch_selection_snapshot().map(|s| s.kind),
        Some(TouchSelectionKind::FieldCaret),
    );
    check(&rt, "preedit-caret");

    rt.ime(Ime::Preedit("xyz".into(), Some((1, 3)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none());
    check(&rt, "preedit-range");

    // Missing layout without text_geometry returns None cleanly.
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.update(|s, _| { s.edit.focused = true; s.edit.set_selection(0, 10); });
    rt.frame(0.0);
    let fi = rt.core().focused_index().unwrap();
    rt.core_mut().tree.node_mut(fi).set_text_layout(None);
    assert!(rt.core().touch_selection_snapshot().is_none());
    check(&rt, "missing-layout");

    // Custom TextGeometryLine: caret, range, and empty geometry (`None`).
    struct G { edit: TextEdit, empty: bool }
    fn gview(g: &G, _: &mut Cx<G>) -> El {
        let lines = if g.empty {
            Vec::new()
        } else {
            vec![
                TextGeometryLine { range: 0..6, rect: [0.0, 0.0, 120.0, 20.0], carets: (0..=6).map(|k| k as f32 * 20.0).collect() },
                TextGeometryLine { range: 6..10, rect: [0.0, 24.0, 80.0, 20.0], carets: (0..=4).map(|k| k as f32 * 20.0).collect() },
            ]
        };
        col().size(240.0, 120.0).child(
            text_input(&g.edit, TextStyle::new(14.0, 400.0))
                .key("g")
                .text_geometry(lines)
                .on_edit(|g: &mut G| &mut g.edit)
                .size(200.0, 80.0),
        )
    }
    let mut gedit = TextEdit::new("alpha beta");
    gedit.focused = true;
    gedit.set_caret(2);
    let mut grt = Runtime::new(G { edit: gedit, empty: false }, gview, (240.0, 120.0), Env::new(true, 1.0));
    grt.frame(0.0);
    let gi = grt.core().focused_index().unwrap();
    grt.core_mut().tree.node_mut(gi).set_text_layout(None);
    check(&grt, "geometry-caret");

    grt.update(|g, _| g.edit.set_selection(2, 8));
    grt.frame(0.0);
    let gi = grt.core().focused_index().unwrap();
    grt.core_mut().tree.node_mut(gi).set_text_layout(None);
    assert_eq!(grt.core().touch_selection_kind_and_rev().map(|(k, _)| k), Some(TouchSelectionKind::FieldRange));
    check(&grt, "geometry-range");

    grt.update(|g, _| g.empty = true);
    grt.frame(0.0);
    let gi = grt.core().focused_index().unwrap();
    grt.core_mut().tree.node_mut(gi).set_text_layout(None);
    assert!(grt.core().touch_selection_snapshot().is_none());
    check(&grt, "geometry-empty");

    // Selectable text range (and hidden selection UI).
    fn sview(_: &(), _: &mut Cx<()>) -> El {
        col().key("grp").selection_group(true).size(260.0, 120.0)
            .child(text("first selectable line").font(TextStyle::new(14.0, 400.0)).key("l1").selectable(true))
            .child(text("second selectable line").font(TextStyle::new(14.0, 400.0)).key("l2").selectable(true))
    }
    let mut srt = Runtime::new((), sview, (260.0, 120.0), Env::new(true, 1.0));
    srt.frame(0.0);
    check(&srt, "selectable-none");
    let (_, ly) = srt.find("l1").unwrap();
    let l1_rect = srt.presented("l1").unwrap().0;
    srt.touch(1, TouchPhase::Started, l1_rect[0] + 10.0, ly, 0.0);
    srt.frame(0.6);
    srt.touch(1, TouchPhase::Ended, l1_rect[0] + 10.0, ly, 0.6);
    srt.frame(0.0);
    assert_eq!(srt.core().touch_selection_kind_and_rev().map(|(k, _)| k), Some(TouchSelectionKind::SelectableRange));
    check(&srt, "selectable-range");
}

#[test]
fn caret_handle_stays_visible_drags_and_opens_menu_during_preedit() {
    use crate::Ime;

    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(360.0, 80.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("ed")
                .single_line()
                .on_edit(|e: &mut TextEdit| e)
                .size(320.0, 32.0),
        )
    }

    let mut edit = TextEdit::new("hello wonderful world");
    edit.focused = true;
    edit.set_caret(9);
    let mut rt = Runtime::new(edit, view, (360.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let plain = rt.core().touch_selection_snapshot().expect("plain caret");
    assert_eq!(plain.kind, TouchSelectionKind::FieldCaret);

    // Simulate Android setComposingRegion(6, 15) with the caret inside "wonderful" ("won|derful").
    rt.ime(Ime::Select(6..15));
    rt.ime(Ime::Preedit("wonderful".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.preedit(), Some(("wonderful", Some((3, 3)))));

    let snap = rt.core().touch_selection_snapshot().expect("caret stays visible during preedit");
    assert_eq!(snap.kind, TouchSelectionKind::FieldCaret);
    assert!(snap.end.is_none());
    assert!(snap.can_select_all);
    assert!((snap.start.x - plain.start.x).abs() < 0.5);
    assert_eq!(
        rt.core().touch_selection_snapshot_in_tree(None).map(|s| s.kind),
        Some(TouchSelectionKind::FieldCaret),
    );
    assert_eq!(
        rt.core().touch_selection_kind_and_rev(),
        Some((TouchSelectionKind::FieldCaret, snap.revision)),
    );

    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;
    assert!(!rt.core_mut().touch_handle_grab(Handle::Start, snap.start.x, mid_y));
    assert!(!rt.core_mut().touch_handle_grab(Handle::End, snap.start.x, mid_y));

    // Dragging the caret handle commits the composition and places the caret at the hit offset.
    let target_x = display_cell_left(&rt, "ed", 2);
    assert!(rt.core_mut().touch_handle_grab(Handle::Caret, snap.start.x, mid_y));
    assert!(rt.with_scoped_driver(|core, app| core.touch_handle_drag(app, target_x, mid_y)));
    rt.core_mut().touch_handle_release();
    assert!(rt.state.edit.preedit().is_none());
    assert_eq!(rt.state.edit.text, "hello wonderful world");
    assert_eq!(rt.state.edit.range(), (2, 2));
    assert!(rt.core().edit.ime_reset);

    // Tapping the caret handle for the text menu commits the composition at the visible cursor.
    rt.core_mut().edit.ime_reset = false;
    rt.ime(Ime::Select(6..15));
    rt.ime(Ime::Preedit("wonderful".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.with_scoped_driver(|core, app| core.open_selection_text_menu(app)));
    assert!(rt.state.edit.preedit().is_none());
    assert_eq!(rt.state.edit.text, "hello wonderful world");
    assert_eq!(rt.state.edit.range(), (9, 9));
    assert!(rt.core().edit.ime_reset);
    assert!(rt.core().popup_menu().is_some());
}
