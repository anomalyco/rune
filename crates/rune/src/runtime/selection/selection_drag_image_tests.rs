//! Headless `Runtime` tests for `El::selection_drag_image`, `El::selection_drag_image_handler`,
//! and `El::selection_drag_image_any` on read-only selectable text, selection groups, and
//! `text_input` fields.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::*;
use crate::text::Affinity;
use crate::{
    Cx, DragImage, El, Env, Runtime, TextEdit, TextSelection, TextStyle, col, text, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn swatch(rgba: [u8; 4], size: (f32, f32)) -> DragImage {
    DragImage::rgba(2, 2, &rgba.repeat(4))
        .expect("2x2 rgba drag image")
        .size(size.0, size.1)
}

fn text_point_at<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize, frac: f32) -> (f32, f32) {
    let i = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = rt.tree.node(i);
    let spec = n.text().unwrap();
    let flow = n.text_layout().unwrap().view();
    let piece = flow.piece_at(byte);
    let (l, local_byte) = (piece.layout, piece.shaped(byte));
    let s = rt.env.scale;
    let vc = l
        .lines()
        .flat_map(|ln| ln.visual_clusters())
        .find(|vc| vc.cluster.text_range().contains(&local_byte))
        .unwrap();
    let (x0, adv) = (vc.x0, vc.x1 - vc.x0);
    let cur = crate::text::Cursor::from_byte_index(l, local_byte, Affinity::Downstream);
    let bb = crate::text::cursor_geometry(&cur, l, 1.0);
    let rect = rt.drawn_box(i);
    let [ox, oy] = links::origin(rt.node_inset(n), spec, flow, rect, s, 1.0);
    (ox + (x0 + adv * frac) / s, oy + (piece.y + (bb.y0 + bb.y1) * 0.5) / s)
}

fn drag_out_from<S: 'static>(rt: &mut Runtime<S>, at: (f32, f32)) -> crate::drag_out::DragOutStart {
    rt.pointer_move(at.0, at.1);
    rt.pointer_down(at.0, at.1);
    rt.pointer_move(at.0 + 40.0, at.1 + 20.0);
    rt.pointer_move(-20.0, at.1 + 20.0);
    rt.take_drag_out().expect("expected OS drag_out handoff")
}

struct GroupState {
    image: Option<DragImage>,
    seen: RefCell<Vec<String>>,
    calls: Cell<usize>,
}

#[test]
fn selection_group_drag_image_attaches_custom_picture_and_none_keeps_default() {
    let badge = swatch([220, 40, 40, 255], (96.0, 24.0)).hotspot(12.0, 12.0);
    let state = GroupState {
        image: Some(badge.clone()),
        seen: RefCell::new(Vec::new()),
        calls: Cell::new(0),
    };
    fn view(_: &GroupState, _: &mut Cx<GroupState>) -> El {
        let st = style();
        col()
            .size(400.0, 200.0)
            .selection_group(true)
            .selection_drag_image(|s: &GroupState, sel: &TextSelection| {
                s.calls.set(s.calls.get() + 1);
                s.seen.borrow_mut().push(sel.text().to_owned());
                s.image.clone()
            })
            .child(text("One word in a paragraph.").key("p1").font(st).w_full().selectable(true))
            .child(text("Second paragraph.").key("p2").font(st).w_full().selectable(true))
    }

    let mut rt = Runtime::new(state, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);

    rt.update(|_, tx| tx.select_text("p1", 0..8));
    rt.frame(0.02);
    let at = text_point_at(&rt, "p1", 2, 0.5);
    let drag = drag_out_from(&mut rt, at);
    assert_eq!(drag.item.plain_text(), Some("One word"));
    assert_eq!(drag.item.drag_image(), Some(&badge));
    assert_eq!(rt.state.calls.get(), 1);
    assert_eq!(*rt.state.seen.borrow(), vec!["One word".to_owned()]);

    // Returning None keeps the default snapshot contract (no DragImage, full element rect).
    rt.update(|s, _| s.image = None);
    rt.frame(0.02);
    let drag_default = drag_out_from(&mut rt, at);
    assert_eq!(drag_default.item.plain_text(), Some("One word"));
    assert!(drag_default.item.drag_image().is_none());
    assert_eq!(drag_default.rect[2], 400.0);
    assert_eq!(rt.state.calls.get(), 2);
}

#[test]
fn nearest_covering_provider_wins_and_pointer_leave_keeps_image() {
    let outer = swatch([10, 20, 200, 255], (120.0, 28.0));
    let leaf = swatch([10, 200, 40, 255], (64.0, 20.0));
    struct S {
        outer: DragImage,
        leaf: DragImage,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = style();
        let leaf_img = s.leaf.clone();
        col()
            .size(400.0, 200.0)
            .selection_group(true)
            .selection_drag_image_handler(|sr, _| sr.cast::<S>().map(|s| s.outer.clone()))
            .child(
                text("Alpha beta")
                    .key("a")
                    .font(st)
                    .w_full()
                    .selectable(true)
                    .selection_drag_image_any(move |_| Some(leaf_img.clone())),
            )
            .child(text("Gamma delta").key("b").font(st).w_full().selectable(true))
    }

    let mut rt = Runtime::new(
        S { outer: outer.clone(), leaf: leaf.clone() },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);

    // Single-leaf selection picks the nearer leaf hook, and pointer_leave() preserves it.
    rt.update(|_, tx| tx.select_text("a", 0..5));
    rt.frame(0.02);
    let at_a = text_point_at(&rt, "a", 1, 0.5);
    rt.pointer_move(at_a.0, at_a.1);
    rt.pointer_down(at_a.0, at_a.1);
    rt.pointer_move(at_a.0 + 30.0, at_a.1 + 10.0);
    rt.pointer_leave();
    let single = rt.take_drag_out().expect("drag_out on pointer_leave");
    assert_eq!(single.item.plain_text(), Some("Alpha"));
    assert_eq!(single.item.drag_image(), Some(&leaf));

    // Cross-node selection skips the leaf-only hook and picks the enclosing group hook.
    rt.update(|_, tx| tx.select_text_span("a", 6, "b", 5));
    rt.frame(0.02);
    let at_beta = text_point_at(&rt, "a", 7, 0.5);
    let cross = drag_out_from(&mut rt, at_beta);
    assert_eq!(cross.item.plain_text(), Some("beta\nGamma"));
    assert_eq!(cross.item.drag_image(), Some(&outer));
}

#[test]
fn text_input_selection_drag_image_and_zst_cache_and_os_drag_off() {
    let badge = swatch([255, 180, 0, 255], (80.0, 22.0));
    struct S {
        edit: TextEdit,
        badge: DragImage,
        seen: RefCell<Vec<(String, bool)>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = style();
        col().size(400.0, 120.0).padding(8.0).child(
            text_input(&s.edit, st)
                .single_line()
                .key("inp")
                .size(300.0, 28.0)
                .on_edit(|a: &mut S| &mut a.edit)
                .selection_drag_image(|a: &S, sel| {
                    a.seen.borrow_mut().push((sel.text().to_owned(), sel.backward()));
                    Some(a.badge.clone())
                }),
        )
    }

    let mut edit = TextEdit::new("hello world");
    edit.anchor = 11;
    edit.focus = 6;
    let mut rt = Runtime::new(
        S { edit, badge: badge.clone(), seen: RefCell::new(Vec::new()) },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(false);
    rt.update(|_, tx| tx.focus("inp", false));
    rt.frame(0.0);

    let at = text_point_at(&rt, "inp", 8, 0.5);
    // With OS drag disabled, the hook is not invoked at all.
    rt.pointer_move(at.0, at.1);
    rt.pointer_down(at.0, at.1);
    rt.pointer_move(at.0 + 30.0, at.1 + 40.0);
    rt.pointer_up(at.0 + 30.0, at.1 + 40.0);
    assert!(rt.take_drag_out().is_none());
    assert!(rt.state.seen.borrow().is_empty());

    // With OS drag enabled, the hook runs and supplies the custom DragImage.
    rt.set_os_drag(true);
    let drag = drag_out_from(&mut rt, at);
    assert_eq!(drag.item.plain_text(), Some("world"));
    assert_eq!(drag.item.drag_image(), Some(&badge));
    assert_eq!(*rt.state.seen.borrow(), vec![("world".to_owned(), true)]);

    // Stateless ZST closures share one cached Rc allocation, and Handlers stays compact.
    fn zst_hook(_: &S, _: &TextSelection) -> Option<DragImage> {
        None
    }
    let e1 = col().selection_drag_image(zst_hook);
    let e2 = col().selection_drag_image(zst_hook);
    let h1 = e1.handlers.selection_drag_image.as_ref().unwrap();
    let h2 = e2.handlers.selection_drag_image.as_ref().unwrap();
    assert!(Rc::ptr_eq(h1, h2));
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<crate::el::Handlers>() <= 128);
}

#[test]
fn unset_selection_drag_image_leaves_default_snapshot_unchanged() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let st = style();
        col()
            .size(400.0, 120.0)
            .selection_group(true)
            .child(text("Plain selectable text.").key("p").font(st).w_full().selectable(true))
    }
    let mut rt = Runtime::new((), view, (400.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_text("p", 0..5));
    rt.frame(0.02);
    let at = text_point_at(&rt, "p", 2, 0.5);
    let drag = drag_out_from(&mut rt, at);
    assert_eq!(drag.item.plain_text(), Some("Plain"));
    assert!(drag.item.drag_image().is_none());
    assert_eq!(drag.rect[2], 400.0);
}
