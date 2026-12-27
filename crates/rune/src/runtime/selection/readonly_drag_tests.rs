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

fn input_byte_edge<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> (f32, f32) {
    let i = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = rt.tree.node(i);
    let spec = n.text().unwrap();
    let inp = n.input.as_deref().unwrap();
    let disp = inp.edit.display_index(byte);
    let flow = n.text_layout().unwrap().view();
    let s = rt.env.scale;
    let rect = rt.drawn_box(i);
    let [ox, oy] = links::origin(rt.node_inset(n), spec, flow, rect, s, 1.0);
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
    let single_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("single")).unwrap();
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

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
#[ignore = "invoked in a fresh child process by selection_only_tree_sets_drag_out_used"]
fn selection_only_tree_sets_drag_out_used_child() {
    use std::sync::atomic::Ordering;

    assert!(!crate::el::used::drag_out_used(), "fresh process must start with drag_out_used false");
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(200.0, 60.0)
                .child(text("solo").key("solo").font(style()).selectable(true).size(120.0, 22.0))
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!crate::el::used::USED_DRAG_OUT.load(Ordering::Relaxed));
    #[cfg(feature = "text-edit")]
    assert!(!crate::el::used::USED_EDIT.load(Ordering::Relaxed));
    assert!(crate::el::used::drag_out_used(), "selection-only tree must enable drag_out_used");
    assert!(crate::drag_out::drag_out_hook_registered());
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn selection_only_tree_sets_drag_out_used() {
    let exe = std::env::current_exe().expect("test binary path");
    let filter = format!(
        "{}::selection_only_tree_sets_drag_out_used_child",
        module_path!().strip_prefix("rune::").unwrap_or(module_path!())
    );
    let out = std::process::Command::new(exe)
        .args(["--exact", &filter, "--ignored", "--nocapture"])
        .output()
        .expect("spawn isolated drag_out_used probe");
    assert!(
        out.status.success(),
        "isolated drag_out_used probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn cancelling_pending_or_active_drag_drops_press_without_firing_ancestor_on_press() {
    #[derive(Clone, Copy, Debug)]
    enum CancelKind { ClearSelection, MutateSelection, FocusOther, Escape, Blur, PointerCancel }

    for active in [false, true] {
        for kind in [
            CancelKind::ClearSelection,
            CancelKind::MutateSelection,
            CancelKind::FocusOther,
            CancelKind::Escape,
            CancelKind::Blur,
            CancelKind::PointerCancel,
        ] {
            let mut rt = runtime();
            rt.update(|_, tx| tx.select_text("click-text", 0..5));
            rt.frame(1.0);
            let cp = text_point_at(&rt, "click-text", 2, 0.5);
            rt.pointer_down(cp.0, cp.1);
            assert!(rt.core().edit.text_drag.is_engaged(), "active={active} kind={kind:?}");
            let mut up = cp;
            if active {
                up = (cp.0 + DRAG_THRESHOLD + 8.0, cp.1);
                rt.pointer_move(up.0, up.1);
                assert!(rt.core().edit.text_drag.is_active(), "kind={kind:?}");
            }
            match kind {
                CancelKind::ClearSelection => {
                    rt.update(|_, tx| tx.clear_text_selection());
                    rt.frame(1.0 / 60.0);
                }
                CancelKind::MutateSelection => {
                    rt.update(|_, tx| tx.select_text("single", 0..3));
                    rt.frame(1.0 / 60.0);
                }
                CancelKind::FocusOther => {
                    rt.update(|_, tx| tx.focus("dst", false));
                    rt.frame(1.0 / 60.0);
                }
                CancelKind::Escape => rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE }),
                CancelKind::Blur => {
                    rt.window_focus(false);
                    rt.window_focus(true);
                }
                CancelKind::PointerCancel => rt.cancel_pointer(),
            }
            assert!(!rt.core().edit.text_drag.is_engaged(), "active={active} kind={kind:?}");
            assert!(!rt.core().pointer_captured(), "active={active} kind={kind:?} retained capture");
            rt.pointer_up(up.0, up.1);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.row_presses, 0, "active={active} kind={kind:?} fired on_press");
        }
    }

    // Uncancelled quick click below threshold still collapses selection and fires ancestor on_press.
    let mut rt = runtime();
    rt.update(|_, tx| tx.select_text("click-text", 0..5));
    rt.frame(1.0);
    let cp = text_point_at(&rt, "click-text", 2, 0.5);
    rt.pointer_down(cp.0, cp.1);
    rt.pointer_move(cp.0 + 1.0, cp.1);
    rt.pointer_up(cp.0 + 1.0, cp.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.row_presses, 1);
    assert_eq!(rt.selected_text(), None);
}

#[test]
fn demoted_readonly_input_preserves_drag_selection_false_without_growing_hot_structs() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104);
        assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
        assert!(std::mem::size_of::<crate::el::TextCold>() <= 96);
    }
    struct DemoState { off: TextEdit, on: TextEdit, allow_drag: bool }
    let mut rt = Runtime::new(
        DemoState {
            off: TextEdit::new("no drag here"),
            on: TextEdit::new("drag me here"),
            allow_drag: false,
        },
        |s: &DemoState, _: &mut Cx<DemoState>| {
            let st = style();
            col()
                .size(260.0, 120.0)
                .padding(16.0)
                .gap(6.0)
                .child(
                    text_input(&s.off, st)
                        .single_line()
                        .read_only(true)
                        .selectable(true)
                        .drag_selection(s.allow_drag)
                        .key("ro-off")
                        .size(220.0, 22.0),
                )
                .child(
                    text_input(&s.on, st)
                        .single_line()
                        .read_only(true)
                        .selectable(true)
                        .key("ro-on")
                        .size(220.0, 22.0),
                )
        },
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);

    let off_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("ro-off")).unwrap();
    let on_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("ro-on")).unwrap();
    assert!(rt.tree.node(off_i).input.is_none(), "ro-off must demote");
    assert!(rt.tree.node(on_i).input.is_none(), "ro-on must demote");
    assert!(rt.tree.node(off_i).text().unwrap().cold.no_drag_selection);
    assert!(!rt.tree.node(on_i).text().unwrap().cold.no_drag_selection);
    assert!(!rt.core().can_drag_selection_out(off_i));
    assert!(rt.core().can_drag_selection_out(on_i));

    rt.update(|_, tx| tx.select_text("ro-off", 0..7));
    rt.frame(1.0);
    let pt = text_point_at(&rt, "ro-off", 3, 0.5);
    rt.pointer_move(pt.0, pt.1);
    assert_eq!(rt.cursor(), Cursor::Text);
    rt.pointer_down(pt.0, pt.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(-15.0, pt.1);
    assert!(rt.take_drag_out().is_none());
    rt.pointer_up(-15.0, pt.1);

    // Re-enabling drag_selection on the demoted field updates the node and allows dragging.
    rt.update(|s, _| s.allow_drag = true);
    rt.frame(1.0);
    let off_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("ro-off")).unwrap();
    assert!(rt.core().can_drag_selection_out(off_i));
    rt.update(|_, tx| tx.select_text("ro-off", 0..7));
    rt.frame(1.0);
    let pt = text_point_at(&rt, "ro-off", 3, 0.5);
    rt.pointer_move(pt.0, pt.1);
    assert_eq!(rt.cursor(), Cursor::Default);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_move(-15.0, pt.1);
    assert_eq!(rt.take_drag_out().expect("drag after re-enable").item.plain_text(), Some("no drag"));

    // A runtime containing only an opted-out demoted field reports has_drag_out() == false.
    let mut only_off = Runtime::new(
        TextEdit::new("locked"),
        |e: &TextEdit, _: &mut Cx<TextEdit>| {
            col().size(200.0, 60.0).child(
                text_input(e, style())
                    .single_line()
                    .read_only(true)
                    .selectable(true)
                    .drag_selection(false)
                    .size(160.0, 22.0),
            )
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    only_off.set_os_drag(true);
    only_off.frame(0.0);
    assert!(!only_off.core().has_drag_out());
}

#[test]
fn oversized_selection_truncates_plain_at_utf8_boundary_and_drops_oversized_html() {
    use crate::drag_out::MAX_CUSTOM_DATA_BYTES;

    fn make_padded(head: &str, fill: u8, count: usize, tail: &str) -> String {
        let mut buf = Vec::with_capacity(head.len() + count + tail.len());
        buf.extend_from_slice(head.as_bytes());
        buf.resize(head.len() + count, fill);
        buf.extend_from_slice(tail.as_bytes());
        String::from_utf8(buf).unwrap()
    }
    let mut rt = Runtime::new(
        0u8,
        |s: &u8, _: &mut Cx<u8>| {
            let m = *s;
            col()
                .size(260.0, 100.0)
                .padding(16.0)
                .child(
                    text("big")
                        .key("big")
                        .font(style())
                        .selectable(true)
                        .size(200.0, 22.0)
                        .selection_copy(move |_| match m {
                            0 => Some(make_padded("", b'a', MAX_CUSTOM_DATA_BYTES - 1, "🦀tail")),
                            1 => Some(make_padded("", b'b', MAX_CUSTOM_DATA_BYTES - 2, "中tail")),
                            _ => Some("short".to_owned()),
                        })
                        .selection_copy_html(move |_| match m {
                            0 | 2 => Some(make_padded("<b>", b'x', MAX_CUSTOM_DATA_BYTES, "</b>")),
                            _ => Some("<b>ok</b>".to_owned()),
                        }),
                )
        },
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);

    for (m, expected_len, fill, expected_html) in [
        (0u8, MAX_CUSTOM_DATA_BYTES - 1, Some(b'a'), None),
        (1u8, MAX_CUSTOM_DATA_BYTES - 2, Some(b'b'), Some(b"<b>ok</b>".as_slice())),
        (2u8, 5, None, None),
    ] {
        rt.update(|s, tx| {
            *s = m;
            tx.select_text("big", 0..3);
        });
        rt.frame(1.0);
        let pt = text_point_at(&rt, "big", 1, 0.5);
        rt.pointer_down(pt.0, pt.1);
        rt.pointer_move(pt.0 + DRAG_THRESHOLD + 6.0, pt.1);
        assert!(rt.core().edit.text_drag.is_active(), "mode={m} must start drag");
        assert!(rt.text_selection().is_some_and(|(_, r)| r.start == 0 && r.end == 3), "mode={m} collapsed selection");
        rt.pointer_move(-15.0, pt.1);
        let start = rt.take_drag_out().expect("oversized drag must hand off");
        let plain = start.item.plain_text().expect("plain payload");
        assert_eq!(plain.len(), expected_len, "mode={m}");
        if let Some(byte) = fill {
            assert!(plain.bytes().all(|b| b == byte), "mode={m}");
        } else {
            assert_eq!(plain, "short");
        }
        assert_eq!(start.item.data_for("text/html"), expected_html, "mode={m}");
        assert!(rt.text_selection().is_some_and(|(_, r)| r.start == 0 && r.end == 3), "mode={m} kept selection");
    }
}

#[test]
fn pointer_release_lost_cancels_pending_and_active_text_drag_without_dropping() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.select_text("single", 6..11));
    rt.frame(1.0);
    let src = text_point_at(&rt, "single", 8, 0.5);

    // 1. Active selectable drag hovering an editable text_input must cancel, not insert.
    let dst_pt = input_byte_edge(&rt, "dst", 0);
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(dst_pt.0, dst_pt.1);
    assert!(rt.core().edit.text_drag.is_active());
    assert!(rt.core().text_drag_drop_caret().is_some());
    rt.pointer_release_lost(dst_pt.0, dst_pt.1);
    rt.frame(1.0);
    assert!(!rt.core().edit.text_drag.is_engaged());
    assert!(!rt.core().pointer_captured());
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(rt.state.dst.text, "target box");
    assert_eq!(rt.state.dst_changes, 0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));

    // 2. Active selectable drag hovering an on_drop_text zone must cancel, not drop.
    let dz = rect_of(&rt, "drop-zone");
    rt.pointer_down(src.0, src.1);
    rt.pointer_move(dz[0] + 20.0, dz[1] + 10.0);
    rt.pointer_release_lost(dz[0] + 20.0, dz[1] + 10.0);
    rt.frame(1.0);
    assert!(rt.state.drops.is_empty());

    // 3. Pending selectable drag inside an ancestor on_press must cancel without pressing or collapsing.
    rt.update(|_, tx| tx.select_text("click-text", 0..5));
    rt.frame(1.0);
    let cp = text_point_at(&rt, "click-text", 2, 0.5);
    rt.pointer_down(cp.0, cp.1);
    assert!(rt.core().edit.text_drag.is_engaged());
    rt.pointer_release_lost(cp.0, cp.1);
    rt.frame(1.0);
    assert!(!rt.core().edit.text_drag.is_engaged());
    assert!(!rt.core().pointer_captured());
    assert_eq!(rt.state.row_presses, 0);
    assert_eq!(rt.selected_text().as_deref(), Some("click"));

    // 4. Active text_input selection drag must also cancel without mutating the field.
    rt.update(|_, tx| tx.focus("dst", false));
    rt.frame(1.0);
    rt.update(|s, _| {
        s.dst.focused = true;
        s.dst.set_selection(0, 6);
    });
    rt.frame(1.0);
    let in_src = input_byte_edge(&rt, "dst", 2);
    let in_dst = input_byte_edge(&rt, "dst", 10);
    rt.pointer_down(in_src.0, in_src.1);
    rt.pointer_move(in_dst.0, in_dst.1);
    assert!(rt.core().edit.text_drag.is_active());
    rt.pointer_release_lost(in_dst.0, in_dst.1);
    rt.frame(1.0);
    assert!(!rt.core().edit.text_drag.is_engaged());
    assert!(!rt.core().pointer_captured());
    assert_eq!(rt.state.dst.text, "target box");
    assert_eq!(rt.state.dst_changes, 0);
}

#[test]
fn bounded_copy_extraction_caps_single_piece_and_stops_when_full() {
    use crate::el::TextSpec;
    use crate::runtime::selectable::copy_slice_aligned_capped;

    let cap = 4096usize;
    let body = format!("{}{}", "a".repeat(cap - 1), "🦀");
    let big = format!("{body}{}", "z".repeat(65_536));
    let spec = TextSpec::new(big.into());
    let (out, truncated) = spec.copy_slice_capped(0, spec.content.len() as u32, cap).unwrap();
    assert!(truncated);
    assert_eq!(out.len(), cap - 1);
    assert!(out.capacity() <= cap);
    assert!(out.bytes().all(|b| b == b'a'));

    let mut cut_spec = TextSpec::new(format!("skip{body}{}", "z".repeat(65_536)).into());
    cut_spec.cold.uncopied = vec![(0, 4)];
    let (cut_out, cut_trunc) = cut_spec.copy_slice_capped(0, cut_spec.content.len() as u32, cap).unwrap();
    assert!(cut_trunc);
    assert_eq!(cut_out.len(), cap - 1);
    assert!(cut_out.capacity() <= cap);
    assert!(cut_out.bytes().all(|b| b == b'a'));

    let mut unaligned = TextSpec::new(format!("é{}🦀{}", "b".repeat(127), "z".repeat(1024)).into());
    unaligned.cold.uncopied = vec![(0, 1)];
    let (ua_out, ua_trunc) = copy_slice_aligned_capped(&unaligned, 0, unaligned.content.len(), 128).unwrap();
    assert!(ua_trunc);
    assert_eq!(ua_out.len(), 127);
    assert!(ua_out.capacity() <= 128);
    assert!(ua_out.bytes().all(|b| b == b'b'));

    let rt = runtime();
    let idx = |key: &str| rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let (g1, g2) = (idx("g1"), idx("g2"));
    assert_eq!(rt.core().join_mounted_ranges(&[(g1, 0, 10)], 10, |_, _, _| {}), ("Alpha beta".into(), false));

    let mut seen = 0usize;
    let exact_full = rt.core().join_mounted_ranges(&[(g1, 0, 10), (g2, 0, 11)], 10, |_, _, _| seen += 1);
    assert_eq!((exact_full.0.as_str(), exact_full.1, seen), ("Alpha beta", true, 1));

    seen = 0;
    let zero_cap = rt.core().join_mounted_ranges(&[(g1, 0, 10), (g2, 0, 11)], 0, |_, _, _| seen += 1);
    assert_eq!((zero_cap.0.as_str(), zero_cap.1, seen), ("", true, 0));

    let mut u_rt = Runtime::new(
        (),
        |_: &(), _| {
            col()
                .size(200.0, 60.0)
                .selection_group(true)
                .child(text("ab🦀").key("u1").font(style()).selectable(true).size(160.0, 22.0))
                .child(text("z").key("u2").font(style()).selectable(true).size(160.0, 22.0))
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    u_rt.frame(0.0);
    let uidx = |key: &str| u_rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let (u1, u2) = (uidx("u1"), uidx("u2"));
    seen = 0;
    let utf8_stop = u_rt.core().join_mounted_ranges(&[(u1, 0, 6), (u2, 0, 1)], 3, |_, _, _| seen += 1);
    assert_eq!((utf8_stop.0.as_str(), utf8_stop.1, seen), ("ab", true, 1));
    assert_eq!(u_rt.core().join_mounted_ranges(&[(u1, 2, 6)], 1, |_, _, _| {}), (String::new(), true));
}

#[test]
fn selectable_text_drag_selection_false_opts_out_per_element() {
    // Default `true` on a plain text element must not allocate `TextCold`.
    let plain = text("hello").selectable(true).drag_selection(true);
    assert!(plain.text.as_deref().unwrap().cold.get().is_none());

    let mut rt = Runtime::new(
        false,
        |allow: &bool, _: &mut Cx<bool>| {
            col()
                .size(260.0, 100.0)
                .padding(16.0)
                .gap(6.0)
                .child(
                    text("no drag here")
                        .key("page")
                        .font(style())
                        .selectable(true)
                        .drag_selection(*allow)
                        .size(220.0, 22.0),
                )
                .child(
                    text("drag me")
                        .key("other")
                        .font(style())
                        .selectable(true)
                        .size(220.0, 22.0),
                )
        },
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.set_os_drag(true);
    rt.frame(0.0);

    let page_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("page")).unwrap();
    let other_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("other")).unwrap();
    assert!(!rt.core().can_drag_selection_out(page_i));
    assert!(rt.core().can_drag_selection_out(other_i));

    rt.update(|_, tx| tx.select_text("page", 0..7));
    rt.frame(1.0);
    let pt = text_point_at(&rt, "page", 3, 0.5);
    rt.pointer_move(pt.0, pt.1);
    assert_eq!(rt.cursor(), Cursor::Text);
    rt.pointer_down(pt.0, pt.1);
    assert!(!rt.core().edit.text_drag.is_engaged());
    rt.pointer_move(-15.0, pt.1);
    assert!(rt.take_drag_out().is_none());
    rt.pointer_up(-15.0, pt.1);

    rt.update(|allow, _| *allow = true);
    rt.frame(1.0);
    let page_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("page")).unwrap();
    assert!(rt.core().can_drag_selection_out(page_i));
}
