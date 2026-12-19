//! Unit tests for `El::freeze_while_selected` across declarative view rebuilds, `LiveText`,
//! `live_text_reflow`, `memo`, `selection_group`, `.secure()`, width relayout, native copy,
//! Web `sync_copy` (`copy_text()`), and Web a11y.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use crate::el::{El, col, el, row, text, text_input};
use crate::memo::memo;
use crate::runtime::{Env, Runtime};
use crate::{Cx, Key, KeyEvent, LiveText, Mods, TextEdit, TextStyle, Tx};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn text_of<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .and_then(|n| n.text_spec())
        .map(|t| t.content_str().to_owned())
        .unwrap_or_else(|| panic!("missing text node {key:?}"))
}

fn byte_x<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> f32 {
    let i = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = &rt.core().tree.nodes[i];
    let left = rt.core().node_target(i)[0] + rt.core().node_inset(n)[0];
    if byte == 0 {
        return left + 0.5;
    }
    let scale = rt.core().env.scale;
    let flow = n.text_layout().expect("laid-out text").view();
    let max_x = flow
        .range_boxes(0, byte, true)
        .into_iter()
        .map(|(bb, _)| bb.x1 / scale)
        .fold(0.0f32, f32::max);
    left + max_x
}

fn mid_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    let r = rect_of(rt, key);
    r[1] + r[3] * 0.5
}

fn cmd_c<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: Mods { cmd: true, ..Mods::default() },
    });
    rt.frame(0.0);
}

fn click_blank<S: 'static>(rt: &mut Runtime<S>) {
    let b = rect_of(rt, "blank");
    let (x, y) = (b[0] + b[2] * 0.5, b[1] + b[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[derive(Clone)]
struct CounterState {
    value: String,
    freeze: bool,
    show: bool,
    secure: bool,
    click_slop: Option<f32>,
}

impl Default for CounterState {
    fn default() -> Self {
        Self {
            value: "1234".into(),
            freeze: true,
            show: true,
            secure: false,
            click_slop: None,
        }
    }
}

fn counter_view(s: &CounterState, _: &mut Cx<CounterState>) -> El {
    let mut root = col()
        .key("root")
        .size(360.0, 220.0)
        .padding(10.0)
        .gap(8.0);
    if s.show {
        let mut lbl = text(s.value.clone())
            .key("counter")
            .font(style())
            .self_start()
            .selectable(true)
            .freeze_while_selected(s.freeze);
        if let Some(slop) = s.click_slop {
            lbl = lbl.on_press(|_: &mut CounterState| {}).click_slop(slop);
        }
        if s.secure {
            lbl = lbl.secure();
        }
        root = root.child(lbl);
    }
    root.child(text(s.value.clone()).key("sibling").font(style()))
        .child(el().key("btn").size(60.0, 24.0).focusable(true))
        .child(el().key("blank").size(200.0, 60.0))
}

#[test]
fn counter_alternating_keeps_selection_display_copy_and_a11y_while_sibling_updates() {
    let mut rt = Runtime::new(CounterState::default(), counter_view, (360.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);

    assert_eq!(rt.selected_text().as_deref(), Some("12"));
    assert_eq!(rt.copy_text().as_deref(), Some("12"));
    assert_eq!(text_of(&rt, "counter"), "1234");
    assert_eq!(text_of(&rt, "sibling"), "1234");

    // Alternate 1234 <-> 5678 multiple times while selection is held.
    for next in ["5678", "1234", "5678"] {
        rt.update(|s, _| s.value = next.into());
        rt.frame(0.0);
        assert_eq!(text_of(&rt, "counter"), "1234", "frozen counter must keep displayed snapshot");
        assert_eq!(text_of(&rt, "sibling"), next, "unselected sibling must redraw freely");
        assert_eq!(rt.selected_text().as_deref(), Some("12"));
        assert_eq!(rt.copy_text().as_deref(), Some("12"));
    }

    // Native Cmd+C copies the frozen selection.
    cmd_c(&mut rt);
    assert_eq!(rt.take_copy_request().as_deref(), Some("12"));

    // Web a11y stays consistent with the frozen displayed text while sibling reflects latest value.
    let a11y_texts: Vec<String> = rt.web_a11y_items().into_iter().map(|it| it.text).collect();
    assert!(a11y_texts.iter().any(|t| t == "1234"), "a11y must expose frozen text: {a11y_texts:?}");
    assert!(a11y_texts.iter().any(|t| t == "5678"), "a11y must expose live sibling: {a11y_texts:?}");

    // Clearing selection reveals the latest committed value immediately.
    click_blank(&mut rt);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.copy_text(), None);
    assert_eq!(text_of(&rt, "counter"), "5678");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());
}

#[test]
fn update_between_pointer_down_and_first_drag_move_still_selects_original_digits() {
    // 1. Plain selectable press (`Phase::Dragging` with anchor == focus).
    let mut rt = Runtime::new(CounterState::default(), counter_view, (360.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    assert!(!rt.core().edit.selectable.frozen_texts.is_empty(), "press-down must latch snapshot before drag");

    // Value updates BEFORE any drag movement arrives.
    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234", "snapshot must survive update before first drag move");
    assert_eq!(text_of(&rt, "sibling"), "5678");
    assert!(rt.core().edit.selectable.phase.dragging(), "drag must stay active");

    // Drag across the first two digits and release.
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));
    assert_eq!(rt.copy_text().as_deref(), Some("12"));
    assert_eq!(text_of(&rt, "counter"), "1234");

    // 2. Armed press (`Phase::Armed` via `click_slop`): update arrives while armed before crossing slop.
    let mut armed_rt = Runtime::new(
        CounterState { click_slop: Some(4.0), ..CounterState::default() },
        counter_view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    armed_rt.frame(0.0);
    let ay = mid_y(&armed_rt, "counter");
    let ax0 = byte_x(&armed_rt, "counter", 0);
    let ax2 = byte_x(&armed_rt, "counter", 2);
    armed_rt.pointer_move(ax0, ay);
    armed_rt.pointer_down(ax0, ay);
    assert!(armed_rt.core().edit.selectable.phase.drag_active());
    assert!(!armed_rt.core().edit.selectable.phase.dragging(), "must be Armed while within click_slop");
    assert!(!armed_rt.core().edit.selectable.frozen_texts.is_empty(), "armed press must latch snapshot");

    armed_rt.update(|s, _| s.value = "5678".into());
    armed_rt.frame(0.0);
    assert_eq!(text_of(&armed_rt, "counter"), "1234");

    let drag_end = ax2.max(ax0 + 6.0);
    armed_rt.pointer_move(drag_end, ay);
    armed_rt.pointer_up(drag_end, ay);
    armed_rt.frame(0.0);
    let sel = armed_rt.selected_text().expect("drag after armed update must select");
    assert!(sel.starts_with("12"), "expected selection from frozen 1234, got {sel:?}");
}

#[test]
fn clear_bare_click_cancel_focus_flag_off_and_unmount_release_and_relayout() {
    // 1. Width stays pinned while selected, then relayouts cleanly on clear.
    let mut rt = Runtime::new(CounterState::default(), counter_view, (360.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let w_short = rect_of(&rt, "counter")[2];

    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);

    rt.update(|s, _| s.value = "1234567890".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234");
    assert!((rect_of(&rt, "counter")[2] - w_short).abs() < 0.01, "frozen width must stay pinned");

    click_blank(&mut rt);
    assert_eq!(text_of(&rt, "counter"), "1234567890");
    assert!(rect_of(&rt, "counter")[2] > w_short + 10.0, "unfreezing must relayout wider text");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    // 2. Bare click (pointer down -> update -> pointer up without drag) releases immediately.
    rt.update(|s, _| s.value = "1234".into());
    rt.frame(0.0);
    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234");
    rt.pointer_up(x0, y);
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "5678", "bare click release must reveal latest value");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    // 3. Cancelled gesture before drag releases immediately.
    rt.update(|s, _| s.value = "1234".into());
    rt.frame(1.0);
    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234");
    rt.cancel_pointer();
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "5678", "cancelled gesture must reveal latest value");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    // 4. Programmatic `Tx::clear_text_selection()` reveals latest value in one frame.
    rt.update(|s, _| s.value = "1234".into());
    rt.frame(1.0);
    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234");
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "5678", "Tx::clear_text_selection must reveal in same frame");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    // 5. Focus moving elsewhere (Tab to sibling button) clears selection and reveals latest value.
    rt.update(|s, _| s.value = "1234".into());
    rt.frame(0.0);
    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234");
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(text_of(&rt, "counter"), "5678");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    // 6. Turning `freeze_while_selected(false)` off releases snapshot and reveals latest value.
    rt.update(|s, _| { s.value = "1234".into(); s.freeze = true; });
    rt.frame(0.0);
    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "counter"), "1234");
    rt.update(|s, _| s.freeze = false);
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(text_of(&rt, "counter"), "5678");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    // 7. Unmounting releases snapshot cleanly with zero stale entries.
    rt.update(|s, _| { s.value = "1234".into(); s.freeze = true; });
    rt.frame(0.0);
    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);
    assert!(!rt.core().edit.selectable.frozen_texts.is_empty());
    rt.update(|s, _| s.show = false);
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert!(rt.core().edit.selectable.frozen_texts.is_empty(), "unmount must not leak snapshots");
}

#[test]
fn web_sync_copy_preserves_copy_text_across_updates_and_clears_on_deselect() {
    let mut rt = Runtime::new(CounterState::default(), counter_view, (360.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Mirrors `platform/web/input.rs` `sync_copy` cache loop.
    fn sync(rt: &Runtime<CounterState>, copy_cache: &mut String, synced: &mut Vec<String>) {
        let next = rt.copy_text().unwrap_or_default();
        if *copy_cache != next {
            *copy_cache = next;
            synced.push(copy_cache.clone());
        }
    }

    let mut copy_cache = String::new();
    let mut synced: Vec<String> = Vec::new();

    sync(&rt, &mut copy_cache, &mut synced);
    assert!(synced.is_empty());

    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);
    sync(&rt, &mut copy_cache, &mut synced);
    assert_eq!(copy_cache, "12");
    assert_eq!(synced, vec!["12"]);

    for next in ["5678", "1234", "5678"] {
        rt.update(|s, _| s.value = next.into());
        rt.frame(0.0);
        sync(&rt, &mut copy_cache, &mut synced);
        assert_eq!(copy_cache, "12", "web sync_copy must keep copyText across updates");
    }
    assert_eq!(synced, vec!["12"], "no spurious clear/resync while frozen");

    click_blank(&mut rt);
    sync(&rt, &mut copy_cache, &mut synced);
    assert_eq!(copy_cache, "");
    assert_eq!(synced, vec!["12", ""]);
}

#[test]
fn default_opt_in_off_preserves_existing_drop_behavior() {
    let mut rt = Runtime::new(
        CounterState { freeze: false, ..CounterState::default() },
        counter_view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let y = mid_y(&rt, "counter");
    let x0 = byte_x(&rt, "counter", 0);
    let x2 = byte_x(&rt, "counter", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());

    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None, "default behavior drops selection on rewrite");
    assert_eq!(rt.copy_text(), None);
    assert_eq!(text_of(&rt, "counter"), "5678");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());
}

#[test]
fn secure_elements_never_freeze_or_retain_snapshots() {
    // 1. Static `.secure()` element cannot select or freeze.
    let mut rt = Runtime::new(
        CounterState { secure: true, ..CounterState::default() },
        counter_view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let r = rect_of(&rt, "counter");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_move(r[0] + 1.0, y);
    rt.pointer_down(r[0] + 1.0, y);
    rt.pointer_move(r[0] + r[2] - 1.0, y);
    rt.pointer_up(r[0] + r[2] - 1.0, y);
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert!(rt.core().edit.selectable.frozen_texts.is_empty(), "secure element must never freeze");

    // 2. Dynamically toggling `.secure()` ON while frozen immediately discards snapshot.
    let mut dyn_rt = Runtime::new(CounterState::default(), counter_view, (360.0, 220.0), Env::new(true, 1.0));
    dyn_rt.frame(0.0);
    let y = mid_y(&dyn_rt, "counter");
    let x0 = byte_x(&dyn_rt, "counter", 0);
    let x2 = byte_x(&dyn_rt, "counter", 2);
    dyn_rt.pointer_move(x0, y);
    dyn_rt.pointer_down(x0, y);
    dyn_rt.pointer_move(x2, y);
    dyn_rt.pointer_up(x2, y);
    dyn_rt.frame(0.0);
    assert_eq!(dyn_rt.selected_text().as_deref(), Some("12"));
    assert!(!dyn_rt.core().edit.selectable.frozen_texts.is_empty());

    dyn_rt.update(|s, _| {
        s.value = "5678".into();
        s.secure = true;
    });
    dyn_rt.frame(0.0);
    assert_eq!(dyn_rt.selected_text(), None);
    assert_eq!(dyn_rt.copy_text(), None);
    assert!(dyn_rt.core().edit.selectable.frozen_texts.is_empty(), "switching to secure must purge snapshot");
}

#[test]
fn selection_group_inherits_freeze_and_respects_child_opt_out() {
    #[derive(Default)]
    struct GroupState {
        tick: u32,
        opt_out_changed: bool,
    }
    fn view(s: &GroupState, _: &mut Cx<GroupState>) -> El {
        let t = s.tick;
        let b_text = if s.opt_out_changed { format!("B:{t}") } else { "B:fixed".into() };
        col()
            .key("root")
            .size(360.0, 260.0)
            .padding(10.0)
            .gap(6.0)
            .child(
                col()
                    .key("grp")
                    .selection_group(true)
                    .freeze_while_selected(true)
                    .gap(4.0)
                    .child(text(format!("A:{t}")).key("a").font(style()).selectable(true))
                    .child(text(format!("M:{t}")).key("m").font(style()).selectable(true))
                    .child(
                        text(b_text)
                            .key("b")
                            .font(style())
                            .selectable(true)
                            .freeze_while_selected(false),
                    )
                    .child(text(format!("D:{t}")).key("d").font(style()).selectable(true)),
            )
            .child(el().key("blank").size(200.0, 60.0))
    }

    let mut rt = Runtime::new(GroupState { tick: 1, opt_out_changed: false }, view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Drag across A and M; D stays unselected and must keep updating.
    let ay = mid_y(&rt, "a");
    let my = mid_y(&rt, "m");
    let ax0 = byte_x(&rt, "a", 0);
    let mr = rect_of(&rt, "m");
    rt.pointer_move(ax0, ay);
    rt.pointer_down(ax0, ay);
    rt.pointer_move(mr[0] + mr[2] + 4.0, my);
    rt.pointer_up(mr[0] + mr[2] + 4.0, my);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("A:1\nM:1"));

    rt.update(|s, _| s.tick = 2);
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "a"), "A:1");
    assert_eq!(text_of(&rt, "m"), "M:1");
    assert_eq!(text_of(&rt, "d"), "D:2", "unselected sibling in same group must update freely");
    assert_eq!(rt.copy_text().as_deref(), Some("A:1\nM:1"));

    // Extend into opted-out child B, then mutate B: group selection drops and A/M immediately reveal tick 3.
    let br = rect_of(&rt, "b");
    let by = mid_y(&rt, "b");
    rt.pointer_move(ax0, ay);
    rt.pointer_down(ax0, ay);
    rt.pointer_move(br[0] + br[2] + 4.0, by);
    rt.pointer_up(br[0] + br[2] + 4.0, by);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("A:1\nM:1\nB:fixed"));

    rt.update(|s, _| {
        s.tick = 3;
        s.opt_out_changed = true;
    });
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None, "rewriting opted-out group member drops selection");
    assert_eq!(text_of(&rt, "a"), "A:3", "unfrozen A must reveal latest value in same frame");
    assert_eq!(text_of(&rt, "m"), "M:3", "unfrozen M must reveal latest value in same frame");
    assert_eq!(text_of(&rt, "b"), "B:3");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());
}

#[test]
fn live_text_live_text_reflow_and_memo_freeze_and_unfreeze_cleanly() {
    struct LiveState {
        live: LiveText,
        reflow: LiveText,
        memo_val: String,
    }
    fn view(s: &LiveState, _: &mut Cx<LiveState>) -> El {
        let mv = s.memo_val.clone();
        col()
            .key("root")
            .size(360.0, 260.0)
            .padding(10.0)
            .gap(8.0)
            .child(
                text("0000")
                    .key("live")
                    .font(style())
                    .selectable(true)
                    .freeze_while_selected(true)
                    .live_text(&s.live),
            )
            .child(
                row().child(
                    text("0000")
                        .key("reflow")
                        .font(style())
                        .selectable(true)
                        .freeze_while_selected(true)
                        .live_text_reflow(&s.reflow),
                ),
            )
            .child(memo("memo_lbl", mv.clone(), move || {
                text(mv.clone())
                    .font(style())
                    .selectable(true)
                    .freeze_while_selected(true)
            }))
            .child(el().key("blank").size(200.0, 60.0))
    }

    let mut rt = Runtime::new(
        LiveState {
            live: LiveText::new("1234"),
            reflow: LiveText::new("1234"),
            memo_val: "1234".into(),
        },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "live"), "1234");
    assert_eq!(text_of(&rt, "reflow"), "1234");
    assert_eq!(text_of(&rt, "memo_lbl"), "1234");

    // 1. Plain `live_text` stays frozen across `LiveText::set`, then latches on deselect.
    let y = mid_y(&rt, "live");
    let x0 = byte_x(&rt, "live", 0);
    let x2 = byte_x(&rt, "live", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));

    assert!(rt.state.live.set("5678"));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "live"), "1234");
    assert_eq!(rt.copy_text().as_deref(), Some("12"));

    click_blank(&mut rt);
    assert_eq!(text_of(&rt, "live"), "5678", "live_text must latch latest value on deselect");

    // 2. `live_text_reflow` keeps text and width pinned while frozen, then reflows on deselect.
    let w_before = rect_of(&rt, "reflow")[2];
    let ry = mid_y(&rt, "reflow");
    let rx0 = byte_x(&rt, "reflow", 0);
    let rx2 = byte_x(&rt, "reflow", 2);
    rt.pointer_move(rx0, ry);
    rt.pointer_down(rx0, ry);
    rt.pointer_move(rx2, ry);
    rt.pointer_up(rx2, ry);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));

    assert!(rt.state.reflow.set_instant("1234567890"));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "reflow"), "1234");
    assert!((rect_of(&rt, "reflow")[2] - w_before).abs() < 0.01);
    assert_eq!(rt.copy_text().as_deref(), Some("12"));

    click_blank(&mut rt);
    assert_eq!(text_of(&rt, "reflow"), "1234567890");
    assert!(rect_of(&rt, "reflow")[2] > w_before + 10.0, "live_text_reflow must reflow wider on unfreeze");

    // 3. `memo` with changing inputs does not cache frozen override past deselect.
    let my = mid_y(&rt, "memo_lbl");
    let mx0 = byte_x(&rt, "memo_lbl", 0);
    let mx2 = byte_x(&rt, "memo_lbl", 2);
    rt.pointer_move(mx0, my);
    rt.pointer_down(mx0, my);
    rt.pointer_move(mx2, my);
    rt.pointer_up(mx2, my);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));

    rt.update(|s, _| s.memo_val = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "memo_lbl"), "1234");
    assert_eq!(rt.copy_text().as_deref(), Some("12"));

    click_blank(&mut rt);
    assert_eq!(text_of(&rt, "memo_lbl"), "5678", "memo must reveal latest value after unfreeze");
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());
}
#[test]
fn container_subtree_opt_in_child_opt_out_and_text_input_untouched() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    struct SubtreeState {
        value: String,
        edit: TextEdit,
    }
    fn view(s: &SubtreeState, _: &mut Cx<SubtreeState>) -> El {
        col()
            .key("root")
            .size(360.0, 240.0)
            .padding(10.0)
            .gap(6.0)
            .freeze_while_selected(true)
            .child(text(s.value.clone()).key("inherited").font(style()).self_start().selectable(true))
            .child(
                text(s.value.clone())
                    .key("opted_out")
                    .font(style())
                    .self_start()
                    .selectable(true)
                    .freeze_while_selected(false),
            )
            .child(
                text_input(&s.edit, style())
                    .key("field")
                    .w(200.0)
                    .h(24.0)
                    .on_edit(|st: &mut SubtreeState| &mut st.edit),
            )
            .child(el().key("blank").size(200.0, 40.0))
    }

    let mut rt = Runtime::new(
        SubtreeState { value: "1234".into(), edit: TextEdit::new("abcd") },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Inherited child freezes when selected; opted-out sibling keeps updating.
    let y = mid_y(&rt, "inherited");
    let x0 = byte_x(&rt, "inherited", 0);
    let x2 = byte_x(&rt, "inherited", 2);
    rt.pointer_move(x0, y);
    rt.pointer_down(x0, y);
    rt.pointer_move(x2, y);
    rt.pointer_up(x2, y);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));

    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "inherited"), "1234");
    assert_eq!(text_of(&rt, "opted_out"), "5678");
    assert_eq!(rt.copy_text().as_deref(), Some("12"));

    // Opted-out child drops selection on update as normal.
    click_blank(&mut rt);
    assert_eq!(text_of(&rt, "inherited"), "5678");
    let oy = mid_y(&rt, "opted_out");
    let ox0 = byte_x(&rt, "opted_out", 0);
    let ox2 = byte_x(&rt, "opted_out", 2);
    rt.pointer_move(ox0, oy);
    rt.pointer_down(ox0, oy);
    rt.pointer_move(ox2, oy);
    rt.pointer_up(ox2, oy);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("56"));
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());
    rt.update(|s, _| s.value = "9012".into());
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(text_of(&rt, "opted_out"), "9012");

    // Editable text_input under a `freeze_while_selected(true)` ancestor never freezes.
    let fr = rect_of(&rt, "field");
    let fy = fr[1] + fr[3] * 0.5;
    rt.pointer_move(fr[0] + 2.0, fy);
    rt.pointer_down(fr[0] + 2.0, fy);
    rt.pointer_move(fr[0] + 40.0, fy);
    rt.pointer_up(fr[0] + 40.0, fy);
    rt.frame(0.0);
    assert!(rt.core().edit.selectable.frozen_texts.is_empty(), "text_input must never freeze");
    rt.update(|s, _| s.edit.replace_text("wxyz"));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "wxyz");
}

#[test]
fn secure_ancestor_blocks_freeze_static_and_dynamic() {
    struct AncestorState {
        value: String,
        ancestor_secure: bool,
    }
    fn view(s: &AncestorState, _: &mut Cx<AncestorState>) -> El {
        let mut wrap = col()
            .key("wrap")
            .freeze_while_selected(true)
            .child(
                text(s.value.clone())
                    .key("secret")
                    .font(style())
                    .self_start()
                    .selectable(true)
                    .freeze_while_selected(true),
            );
        if s.ancestor_secure {
            wrap = wrap.secure();
        }
        col()
            .key("root")
            .size(360.0, 220.0)
            .padding(10.0)
            .gap(6.0)
            .child(wrap)
            .child(el().key("blank").size(200.0, 40.0))
    }

    // 1. Static `.secure()` ancestor prevents any descendant snapshot even with explicit opt-in.
    let mut static_rt = Runtime::new(
        AncestorState { value: "1234".into(), ancestor_secure: true },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    static_rt.frame(0.0);
    let y = mid_y(&static_rt, "secret");
    let x0 = byte_x(&static_rt, "secret", 0);
    let x2 = byte_x(&static_rt, "secret", 2);
    static_rt.pointer_move(x0, y);
    static_rt.pointer_down(x0, y);
    static_rt.pointer_move(x2, y);
    static_rt.pointer_up(x2, y);
    static_rt.frame(0.0);
    assert!(
        static_rt.core().edit.selectable.frozen_texts.is_empty(),
        "selectable text inside col().secure() must never store a frozen snapshot",
    );
    static_rt.update(|s, _| s.value = "5678".into());
    static_rt.frame(0.0);
    assert_eq!(text_of(&static_rt, "secret"), "5678");
    assert!(static_rt.core().edit.selectable.frozen_texts.is_empty());

    // 2. Dynamically toggling `.secure()` ON on an ancestor purges an active snapshot immediately.
    let mut dyn_rt = Runtime::new(
        AncestorState { value: "1234".into(), ancestor_secure: false },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    dyn_rt.frame(0.0);
    let dy = mid_y(&dyn_rt, "secret");
    let dx0 = byte_x(&dyn_rt, "secret", 0);
    let dx2 = byte_x(&dyn_rt, "secret", 2);
    dyn_rt.pointer_move(dx0, dy);
    dyn_rt.pointer_down(dx0, dy);
    dyn_rt.pointer_move(dx2, dy);
    dyn_rt.pointer_up(dx2, dy);
    dyn_rt.frame(0.0);
    assert_eq!(dyn_rt.selected_text().as_deref(), Some("12"));
    assert!(!dyn_rt.core().edit.selectable.frozen_texts.is_empty());

    dyn_rt.update(|s, _| s.value = "5678".into());
    dyn_rt.frame(0.0);
    assert_eq!(text_of(&dyn_rt, "secret"), "1234");

    dyn_rt.update(|s, _| {
        s.ancestor_secure = true;
        s.value = "9012".into();
    });
    dyn_rt.frame(0.0);
    assert!(
        dyn_rt.core().edit.selectable.frozen_texts.is_empty(),
        "toggling ancestor .secure() on must immediately purge frozen snapshots",
    );
    assert_eq!(text_of(&dyn_rt, "secret"), "9012");

    // Re-selecting while ancestor remains `.secure()` still never creates a snapshot.
    let dy2 = mid_y(&dyn_rt, "secret");
    let dx0_2 = byte_x(&dyn_rt, "secret", 0);
    let dx2_2 = byte_x(&dyn_rt, "secret", 2);
    dyn_rt.pointer_move(dx0_2, dy2);
    dyn_rt.pointer_down(dx0_2, dy2);
    dyn_rt.pointer_move(dx2_2, dy2);
    dyn_rt.pointer_up(dx2_2, dy2);
    dyn_rt.frame(0.0);
    assert!(dyn_rt.core().edit.selectable.frozen_texts.is_empty());
}

#[test]
fn secure_revealed_text_never_freezes() {
    struct RevealedState {
        value: String,
    }
    fn view(s: &RevealedState, _: &mut Cx<RevealedState>) -> El {
        col()
            .key("root")
            .size(360.0, 220.0)
            .padding(10.0)
            .gap(6.0)
            .freeze_while_selected(true)
            .child(
                text(s.value.clone())
                    .key("sec_rev")
                    .font(style())
                    .self_start()
                    .secure()
                    .revealed(true)
                    .selectable(true)
                    .freeze_while_selected(true),
            )
            .child(
                text(s.value.clone())
                    .key("rev_only")
                    .font(style())
                    .self_start()
                    .revealed(true)
                    .selectable(true)
                    .freeze_while_selected(true),
            )
            .child(el().key("blank").size(200.0, 40.0))
    }

    let mut rt = Runtime::new(
        RevealedState { value: "1234".into() },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. `.secure().revealed(true)` text cannot select or freeze.
    let sr = rect_of(&rt, "sec_rev");
    let sy = sr[1] + sr[3] * 0.5;
    rt.pointer_move(sr[0] + 1.0, sy);
    rt.pointer_down(sr[0] + 1.0, sy);
    rt.pointer_move(sr[0] + sr[2] - 1.0, sy);
    rt.pointer_up(sr[0] + sr[2] - 1.0, sy);
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert!(
        rt.core().edit.selectable.frozen_texts.is_empty(),
        "secure().revealed(true) text must never store a frozen snapshot",
    );

    // 2. Plain `.revealed(true)` (`secure_revealed == true`) selectable text never freezes.
    let ry = mid_y(&rt, "rev_only");
    let rx0 = byte_x(&rt, "rev_only", 0);
    let rx2 = byte_x(&rt, "rev_only", 2);
    rt.pointer_move(rx0, ry);
    rt.pointer_down(rx0, ry);
    rt.pointer_move(rx2, ry);
    rt.pointer_up(rx2, ry);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("12"));
    assert!(
        rt.core().edit.selectable.frozen_texts.is_empty(),
        "secure_revealed text must never store a frozen snapshot",
    );

    rt.update(|s, _| s.value = "5678".into());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "rev_only"), "5678");
    assert_eq!(rt.selected_text(), None);
    assert!(rt.core().edit.selectable.frozen_texts.is_empty());
}