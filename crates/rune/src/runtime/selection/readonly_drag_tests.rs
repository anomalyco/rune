//! Headless `Runtime` tests for copy-only dragging of selected read-only selectable text
//! (`El::selectable` and `El::selection_group`): click-below-threshold collapse, single-node and
//! multi-node OS `drag_out` handoff, drop into editable `text_input` and `El::on_drop_text`,
//! drop-onto-self no-op, modifier/double-click/opt-out preservation, cancel/blur/mutation
//! disarming, secure/uncopied guards, and `El::on_drag` / `El::drag_out` ancestor precedence.

use super::*;
use crate::drag_out::DRAG_THRESHOLD;
use crate::el::{Drag, Phase as DragPhase};
use crate::text::Affinity;
use crate::{
    Cursor, Cx, DragItem, DragOutcome, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime,
    TextEdit, TextStyle, col, el, text, text_input,
};

struct State {
    dst: TextEdit,
    ro: TextEdit,
    drops: Vec<String>,
    row_presses: usize,
    row_drags: Vec<DragPhase>,
    dst_changes: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            dst: TextEdit::new("target box"),
            ro: TextEdit::new("read only"),
            drops: Vec::new(),
            row_presses: 0,
            row_drags: Vec::new(),
            dst_changes: 0,
        }
    }
}

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let st = style();
    col()
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(6.0)
        .child(text("hello world").key("single").font(st).selectable(true).size(260.0, 22.0))
        .child(
            col()
                .key("grp")
                .selection_group(true)
                .gap(2.0)
                .child(text("Alpha beta").key("g1").font(st).selectable(true).size(260.0, 22.0))
                .child(text("Gamma delta").key("g2").font(st).selectable(true).size(260.0, 22.0)),
        )
        .child(
            text_input(&s.dst, st)
                .single_line()
                .key("dst")
                .size(260.0, 24.0)
                .on_edit(|a: &mut State| &mut a.dst)
                .on_input_change(|a: &mut State, _| a.dst_changes += 1),
        )
        .child(
            text_input(&s.ro, st)
                .single_line()
                .read_only(true)
                .key("ro")
                .size(260.0, 24.0)
                .on_edit(|a: &mut State| &mut a.ro),
        )
        .child(
            el().key("drop-zone")
                .size(260.0, 22.0)
                .on_drop_text(|a: &mut State, txt, _| a.drops.push(txt.to_owned())),
        )
        .child(
            el().key("click-row")
                .size(260.0, 22.0)
                .on_press(|a: &mut State| a.row_presses += 1)
                .child(text("click me").key("click-text").font(st).selectable(true).size(260.0, 22.0)),
        )
        .child(
            el().key("drag-row")
                .size(260.0, 22.0)
                .on_drag(|a: &mut State, d: &mut Drag, _| a.row_drags.push(d.phase))
                .child(text("row text").key("drag-text").font(st).selectable(true).size(260.0, 22.0)),
        )
        .child(
            el().key("card")
                .size(260.0, 22.0)
                .drag_out(|_: &State| Some(DragItem::new().text("card-payload")))
                .child(text("card text").key("card-text").font(st).selectable(true).size(260.0, 22.0)),
        )
        .child(
            text("hidden")
                .key("uncopied")
                .font(st)
                .selectable(true)
                .uncopied(0..6)
                .size(260.0, 22.0),
        )
}

fn runtime() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.double_click_interval = 0.4;
    rt.frame(0.0);
    rt
}

fn text_point_at<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize, frac: f32) -> (f32, f32) {
    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = &rt.tree.nodes[i];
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
    let [ox, oy] = links::origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
    (ox + (x0 + adv * frac) / s, oy + (piece.y + (bb.y0 + bb.y1) * 0.5) / s)
}

fn input_byte_edge<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> (f32, f32) {
    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = &rt.tree.nodes[i];
    let spec = n.text().unwrap();
    let inp = n.input.as_deref().unwrap();
    let disp = inp.edit.display_index(byte);
    let flow = n.text_layout().unwrap().view();
    let s = rt.env.scale;
    let rect = rt.drawn_box(i);
    let [ox, oy] = links::origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
    let bb = flow.caret(disp, Affinity::Downstream, 1.5 * s);
    (ox + bb.x0 / s + 0.25, oy + ((bb.y0 + bb.y1) * 0.5) / s)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

#[test]
fn single_node_and_selection_group_start_copy_only_os_drag_and_keep_selection() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.select_text("single", 6..11));
    rt.frame(1.0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));

    let pt = text_point_at(&rt, "single", 8, 0.5);
    rt.pointer_move(pt.0, pt.1);
    assert_eq!(rt.cursor(), Cursor::Default, "hovering draggable selection shows arrow cursor");

    rt.pointer_down(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"), "press keeps selection intact");
    assert!(!rt.core().edit.text_drag.is_active());

    // Move past threshold inside window -> active copy-only drag, no OS drag yet.
    let step = DRAG_THRESHOLD + 6.0;
    rt.pointer_move(pt.0 + step, pt.1);
    assert!(rt.core().edit.text_drag.is_active());
    assert_eq!(rt.selected_text().as_deref(), Some("world"));
    assert!(rt.take_drag_out().is_none());

    // Leave window -> copy-only OS drag-out carrying plain text and keeping selection intact.
    rt.pointer_move(-15.0, pt.1);
    let start = rt.take_drag_out().expect("OS drag-out started for selectable text");
    assert_eq!(start.item.plain_text(), Some("world"));
    assert!(!start.item.allows_move(), "read-only selection drag must be copy-only");
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Moved));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));

    // Multi-node `El::selection_group` drag from the second node carries full joined selection.
    rt.update(|_, tx| tx.select_all_text("grp"));
    rt.frame(1.0);
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta\nGamma delta"));

    let g2 = text_point_at(&rt, "g2", 3, 0.5);
    rt.pointer_down(g2.0, g2.1);
    rt.pointer_move(-15.0, g2.1);
    let grp_start = rt.take_drag_out().expect("OS drag-out started for selection_group");
    assert_eq!(grp_start.item.plain_text(), Some("Alpha beta\nGamma delta"));
    assert!(!grp_start.item.allows_move());
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta\nGamma delta"));
}

#[test]
fn click_below_threshold_collapses_and_outside_or_disabled_starts_new_selection() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.select_text("single", 6..11));
    rt.frame(1.0);

    // Press inside selection, jitter below threshold, release -> collapses to click point.
    let pt = text_point_at(&rt, "single", 8, 0.5);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_move(pt.0 + 1.0, pt.1);
    assert!(!rt.core().edit.text_drag.is_active());
    assert_eq!(rt.selected_text().as_deref(), Some("world"));
    rt.pointer_up(pt.0 + 1.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text(), None);
    let (_, range) = rt.text_selection().expect("collapsed selection retained on node");
    assert_eq!(range.start, range.end);

    // Press outside selection starts a new selection immediately without arming text drag.
    rt.update(|_, tx| tx.select_text("single", 6..11));
    rt.frame(1.0);
    let h = text_point_at(&rt, "single", 0, 0.25);
    let o = text_point_at(&rt, "single", 4, 0.85);
    rt.pointer_down(h.0, h.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(o.0, o.1);
    rt.pointer_up(o.0, o.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("hello"));

    // text_drag_and_drop == false clears selection and re-selects instead of dragging.
    rt.set_text_drag_and_drop(false);
    rt.update(|_, tx| tx.select_text("single", 0..11));
    rt.frame(1.0);
    let w = text_point_at(&rt, "single", 6, 0.25);
    rt.pointer_down(w.0, w.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(-15.0, w.1);
    assert!(rt.take_drag_out().is_none());
    rt.pointer_up(-15.0, w.1);
}

#[test]
fn double_click_shift_click_and_modifiers_keep_standard_selection_behavior() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.select_text("single", 0..11));
    rt.frame(1.0);

    // Double-click inside full-line selection selects the clicked word ("world").
    let w = text_point_at(&rt, "single", 8, 0.5);
    rt.pointer_down(w.0, w.1);
    rt.pointer_up(w.0, w.1);
    rt.frame(0.05);
    rt.pointer_down(w.0, w.1);
    rt.pointer_up(w.0, w.1);
    rt.frame(1.0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));

    // Shift-click inside selection extends/shrinks without arming drag.
    rt.update(|_, tx| tx.select_text("single", 0..11));
    rt.frame(1.0);
    let l = text_point_at(&rt, "single", 2, 0.25);
    rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
    rt.pointer_down(l.0, l.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_up(l.0, l.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    rt.frame(1.0);
    let selected = rt.selected_text().expect("shift-click keeps non-empty range");
    assert!(selected.len() < "hello world".len(), "got {selected:?}");

    // Ctrl and Alt clicks inside selection do not arm read-only text drag.
    for mods in [Mods::CTRL, Mods::ALT] {
        rt.update(|_, tx| tx.select_text("single", 6..11));
        rt.frame(1.0);
        rt.physical_input(PhysicalInput::Modifiers(mods));
        rt.pointer_down(w.0, w.1);
        assert!(!rt.core().edit.text_drag.is_engaged(), "mods={mods:?} must not arm drag");
        rt.pointer_move(-15.0, w.1);
        assert!(rt.take_drag_out().is_none());
        rt.pointer_up(-15.0, w.1);
        rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    }
}

#[test]
fn drop_into_input_or_drop_zone_copies_and_self_drop_is_noop() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.select_text("single", 6..11));
    rt.frame(1.0);

    // Dropping back onto the read-only source is a clean no-op keeping selection intact.
    let src = text_point_at(&rt, "single", 7, 0.5);
    let far = text_point_at(&rt, "single", 0, 0.25);
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(far.0, far.1);
    assert!(rt.core().edit.text_drag.is_active());
    assert!(rt.core().text_drag_drop_caret().is_none());
    rt.pointer_move(src.0, src.1);
    rt.pointer_up(src.0, src.1);
    rt.frame(1.0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));
    assert_eq!(rt.state.dst.text, "target box");

    // Dropping onto an editable text_input inserts copied text and focuses target.
    let dst_pt = input_byte_edge(&rt, "dst", 0);
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(dst_pt.0, dst_pt.1);
    assert_eq!(rt.cursor(), Cursor::Copy);
    let (dc_path, dc_byte) = rt.core().text_drag_drop_caret().expect("drop caret in dst");
    assert!(dc_path.ends_with("dst"));
    assert_eq!(dc_byte, 0);
    rt.pointer_up(dst_pt.0, dst_pt.1);
    rt.frame(1.0);
    assert_eq!(rt.state.dst.text, "worldtarget box");
    assert_eq!(rt.state.dst_changes, 1);

    // Read-only source text itself was never mutated.
    let single_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("single")).unwrap();
    assert_eq!(single_node.text().unwrap().content_str(), "hello world");

    // Dropping onto a read-only text_input does not mutate it and keeps selection intact.
    rt.update(|_, tx| tx.select_text("single", 0..5));
    rt.frame(1.0);
    let h = text_point_at(&rt, "single", 2, 0.5);
    let ro_pt = input_byte_edge(&rt, "ro", 0);
    rt.pointer_down(h.0, h.1);
    rt.pointer_move(ro_pt.0, ro_pt.1);
    assert!(rt.core().text_drag_drop_caret().is_none());
    rt.pointer_up(ro_pt.0, ro_pt.1);
    rt.frame(1.0);
    assert_eq!(rt.state.ro.text, "read only");
    assert_eq!(rt.selected_text().as_deref(), Some("hello"));

    // Dropping onto an explicit `El::on_drop_text` zone delivers plain text.
    let dz = rect_of(&rt, "drop-zone");
    rt.pointer_down(h.0, h.1);
    rt.pointer_move(dz[0] + 20.0, dz[1] + 10.0);
    rt.pointer_up(dz[0] + 20.0, dz[1] + 10.0);
    rt.frame(1.0);
    assert_eq!(rt.state.drops, ["hello"]);
}

#[test]
fn cancel_blur_focus_shift_and_selection_mutation_disarm_cleanly() {
    let mut rt = runtime();
    let arm = |rt: &mut Runtime<State>| {
        rt.update(|_, tx| tx.select_text("single", 6..11));
        rt.frame(1.0);
        let pt = text_point_at(rt, "single", 8, 0.5);
        rt.pointer_down(pt.0, pt.1);
        assert!(rt.core().edit.text_drag.is_engaged());
        pt
    };

    // 1. pointer cancel while pending.
    let pt = arm(&mut rt);
    rt.cancel_pointer();
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(-15.0, pt.1);
    assert!(rt.take_drag_out().is_none());
    assert_eq!(rt.selected_text().as_deref(), Some("world"));

    // 2. Escape while active.
    let pt = arm(&mut rt);
    rt.pointer_move(pt.0 + DRAG_THRESHOLD + 8.0, pt.1);
    assert!(rt.core().edit.text_drag.is_active());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_up(pt.0 + DRAG_THRESHOLD + 8.0, pt.1);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));

    // 3. Window blur while pending.
    let pt = arm(&mut rt);
    rt.window_focus(false);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.window_focus(true);
    rt.pointer_up(pt.0, pt.1);

    // 4. Selection cleared programmatically while pending.
    let pt = arm(&mut rt);
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_up(pt.0, pt.1);

    // 5. Focus moved to an unrelated input while pending.
    let pt = arm(&mut rt);
    rt.update(|_, tx| tx.focus("dst", false));
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_up(pt.0, pt.1);
}

#[test]
fn respects_on_press_on_drag_drag_out_ancestors_and_uncopied_or_secure_text() {
    let mut rt = runtime();

    // Dragging inside a clickable row suppresses `on_press`; clicking fires `on_press`.
    rt.update(|_, tx| tx.select_text("click-text", 0..5));
    rt.frame(1.0);
    let cp = text_point_at(&rt, "click-text", 2, 0.5);
    rt.pointer_down(cp.0, cp.1);
    rt.pointer_move(cp.0 + DRAG_THRESHOLD + 10.0, cp.1);
    assert!(rt.core().edit.text_drag.is_active());
    rt.pointer_up(cp.0 + DRAG_THRESHOLD + 10.0, cp.1);
    rt.frame(1.0);
    assert_eq!(rt.state.row_presses, 0, "dragging selected text suppresses ancestor on_press");

    rt.pointer_down(cp.0, cp.1);
    rt.pointer_up(cp.0, cp.1);
    rt.frame(1.0);
    assert_eq!(rt.state.row_presses, 1, "plain click clears selection and fires on_press");
    assert_eq!(rt.selected_text(), None);

    // `El::on_drag` ancestor keeps ownership of drag.
    rt.update(|_, tx| tx.select_text("drag-text", 0..3));
    rt.frame(1.0);
    let dp = text_point_at(&rt, "drag-text", 1, 0.5);
    rt.pointer_down(dp.0, dp.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(dp.0 + DRAG_THRESHOLD + 10.0, dp.1);
    rt.pointer_up(dp.0 + DRAG_THRESHOLD + 10.0, dp.1);
    rt.frame(1.0);
    assert!(rt.state.row_drags.contains(&DragPhase::Move));

    // `El::drag_out` ancestor keeps ownership of drag-out.
    rt.update(|_, tx| tx.select_text("card-text", 0..4));
    rt.frame(1.0);
    let kp = text_point_at(&rt, "card-text", 2, 0.5);
    rt.pointer_down(kp.0, kp.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(kp.0 + DRAG_THRESHOLD + 10.0, kp.1);
    let card = rt.take_drag_out().expect("ancestor drag_out must win");
    assert_eq!(card.item.plain_text(), Some("card-payload"));
    rt.pointer_up(kp.0 + DRAG_THRESHOLD + 10.0, kp.1);

    // Uncopied-only selection does not emit an empty drag or stay stuck.
    rt.update(|_, tx| tx.select_text("uncopied", 0..6));
    rt.frame(1.0);
    let up = text_point_at(&rt, "uncopied", 2, 0.5);
    rt.pointer_down(up.0, up.1);
    rt.pointer_move(-15.0, up.1);
    assert!(rt.take_drag_out().is_none());
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_up(-15.0, up.1);
}

#[test]
fn standalone_selectable_without_text_input_drags_out_and_excludes_secure_from_has_drag_out() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(260.0, 100.0)
                .padding(16.0)
                .child(text("solo copy").key("solo").font(style()).selectable(true).size(200.0, 22.0))
        },
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);
    assert!(rt.core().has_drag_out());

    rt.set_text_drag_and_drop(false);
    assert!(!rt.core().has_drag_out());
    rt.set_text_drag_and_drop(true);

    rt.update(|_, tx| tx.select_text("solo", 0..4));
    rt.frame(1.0);
    let sp = text_point_at(&rt, "solo", 2, 0.5);
    rt.pointer_down(sp.0, sp.1);
    rt.pointer_move(-15.0, sp.1);
    let start = rt.take_drag_out().expect("standalone selectable drags via SELECTION_HOOK");
    assert_eq!(start.item.plain_text(), Some("solo"));
    assert!(!start.item.allows_move());

    // Secure selectable text never reports `has_drag_out()` or drags out.
    let mut sec = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(260.0, 100.0)
                .padding(16.0)
                .child(text("top secret").key("sec").font(style()).selectable(true).secure().size(200.0, 22.0))
                .child(
                    col()
                        .secure()
                        .child(text("nested").key("sec-in").font(style()).selectable(true).size(200.0, 22.0)),
                )
        },
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    sec.window_focus(true);
    sec.set_os_drag(true);
    sec.frame(0.0);
    assert!(!sec.core().has_drag_out());
}
