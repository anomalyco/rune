use std::borrow::Cow;
use std::cell::Cell;

use rune::a11y::{Action as Ak, ActionData};
use rune::{
    Cx, Direction, El, Env, GrowthSpec, Haptic, ImpactStrength, Key, KeyEvent, Mods, Runtime, ScrollSpec, TouchPhase, col,
    text,
};

use super::{
    SwipeAction, SwipeActionTone, SwipeActions, SwipeRow, SwipeSide, SwipeState, swipe_action_key,
    swipe_context_menu,
};
use crate::{Kit, ListRow, root};

thread_local! {
    static SWIPE_VIEW_BUILDS: Cell<usize> = const { Cell::new(0) };
}

struct App {
    swipe: SwipeState<usize>,
    direction: Direction,
    reduced: bool,
    log: Vec<(usize, &'static str)>,
    taps: Vec<usize>,
    count: usize,
}

impl App {
    fn new() -> Self {
        Self {
            swipe: SwipeState::new(),
            direction: Direction::Ltr,
            reduced: false,
            log: Vec::new(),
            taps: Vec::new(),
            count: 20,
        }
    }
}

fn row_actions(idx: usize) -> SwipeActions {
    SwipeActions::new()
        .leading(
            SwipeAction::new("pin", "Pin")
                .tone(SwipeActionTone::Accent)
                .on_trigger(move |s: &mut App| s.log.push((idx, "pin"))),
        )
        .trailing(
            SwipeAction::new("archive", "Archive")
                .tone(SwipeActionTone::Info)
                .on_trigger(move |s: &mut App| s.log.push((idx, "archive"))),
        )
        .trailing(
            SwipeAction::new("delete", "Delete")
                .danger()
                .on_trigger(move |s: &mut App| s.log.push((idx, "delete"))),
        )
        .trailing(
            SwipeAction::new("locked", "Locked")
                .disabled(true)
                .on_trigger(move |s: &mut App| s.log.push((idx, "locked"))),
        )
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    SWIPE_VIEW_BUILDS.with(|c| c.set(c.get() + 1));
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let dir = s.direction;
    let reduced = s.reduced || cx.is_reduced_motion();

    let list = col()
        .key("inbox-scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .child(
            col()
                .key("inbox-list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    s.count,
                    48.0,
                    |_, i| Cow::Owned(format!("row-{i}")),
            move |state: &App, i| {
                let row_kit = Kit::neutral(true);
                let inner = ListRow::new(format!("Message {i}"))
                    .description("Swipe left or right")
                    .on_press(move |st: &mut App| st.taps.push(i))
                    .build(&row_kit)
                    .h(48.0);
                SwipeRow::new(format!("row-{i}"), i, &state.swipe, inner)
                    .role("listitem")
                    .label(format!("Message {i}"))
                    .direction(dir)
                    .reduced_motion(reduced)
                    .actions(row_actions(i))
                    .bind(|st: &mut App| &mut st.swipe)
                    .build(&row_kit)
            },
        ),
        );

    swipe_context_menu(
        "inbox",
        &s.swipe,
        |st: &mut App| &mut st.swipe,
        |id| row_actions(*id),
        &k,
        &mut layer,
    );

    root(col().w_full().h_full().child(list), layer)
}

fn settle(rt: &mut Runtime<App>) {
    rt.frame(0.0);
    rt.settle_all();
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn touch_partial_swipe_reveals_actions_and_switches_single_open_row() {
    let mut rt = Runtime::new(App::new(), view, (360.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Swipe row 0 right past 45% of 76 pt to reveal Pin (over pressable ListRow child!).
    SWIPE_VIEW_BUILDS.with(|c| c.set(0));
    rt.touch(1, TouchPhase::Started, 100.0, 24.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 160.0, 24.0, 0.2);
    assert_eq!(SWIPE_VIEW_BUILDS.with(Cell::get), 0, "drag move must stay live-only");
    rt.touch(1, TouchPhase::Ended, 160.0, 24.0, 0.5);
    settle(&mut rt);

    assert_eq!(rt.state.swipe.open_row(), Some((&0, SwipeSide::Leading)));
    assert!(rt.state.taps.is_empty(), "touch swipe must cancel ListRow press");

    // Tap revealed Pin button -> triggers action and closes row.
    rt.click(&swipe_action_key("row-0", "pin"));
    settle(&mut rt);
    assert_eq!(rt.state.log, vec![(0, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), None);

    // Reveal trailing actions on row 0, then start swiping row 1 -> row 0 closes automatically.
    rt.touch(2, TouchPhase::Started, 300.0, 24.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 140.0, 24.0, 1.3);
    rt.touch(2, TouchPhase::Ended, 140.0, 24.0, 1.6);
    settle(&mut rt);
    assert_eq!(rt.state.swipe.open_row(), Some((&0, SwipeSide::Trailing)));

    rt.touch(3, TouchPhase::Started, 60.0, 72.0, 2.0);
    rt.touch(3, TouchPhase::Moved, 125.0, 72.0, 2.3);
    rt.touch(3, TouchPhase::Ended, 125.0, 72.0, 2.6);
    settle(&mut rt);
    assert_eq!(rt.state.swipe.open_row(), Some((&1, SwipeSide::Leading)));
    assert!(!rt.state.swipe.is_open(&0));
}

#[test]
fn touch_full_swipe_emits_single_haptic_and_commits_first_action() {
    let mut rt = Runtime::new(App::new(), view, (360.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);
    drop(rt.take_haptics());

    // Row 0 full swipe right (leading) past 62% of 360 (= 223.2 pt).
    // Haptics requested during handlers are committed at frame end (with zero view rebuilds).
    rt.touch(1, TouchPhase::Started, 20.0, 24.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 180.0, 24.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_haptics().is_empty(), "no haptic before commit threshold");

    // Once the touch drag has claimed (and first-touch modality has switched), further moves and
    // commit-threshold haptics must stay strictly live-only with zero view rebuilds.
    rt.check_live_only(false);
    SWIPE_VIEW_BUILDS.with(|c| c.set(0));
    rt.touch(1, TouchPhase::Moved, 265.0, 24.0, 0.10);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_haptics(), vec![Haptic::Impact(ImpactStrength::Medium)]);

    // Moving further past threshold must NOT repeat the commit haptic.
    rt.touch(1, TouchPhase::Moved, 310.0, 24.0, 0.20);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_haptics().is_empty(), "haptic latch must suppress repeats");
    assert_eq!(SWIPE_VIEW_BUILDS.with(Cell::get), 0, "full swipe moves must stay live-only");
    rt.check_live_only(true);

    rt.touch(1, TouchPhase::Ended, 310.0, 24.0, 0.25);
    settle(&mut rt);
    assert_eq!(rt.state.log, vec![(0, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), None);

    // Full swipe left on row 1 commits first trailing action ("archive"), not "delete".
    // Trailing has 3 actions (3 * 76 = 228 pt); arm distance is max(223.2, 252) = 252 pt.
    rt.touch(2, TouchPhase::Started, 340.0, 72.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 60.0, 72.0, 1.10);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_haptics(), vec![Haptic::Impact(ImpactStrength::Medium)]);
    rt.touch(2, TouchPhase::Ended, 60.0, 72.0, 1.15);
    settle(&mut rt);
    assert_eq!(rt.state.log, vec![(0, "pin"), (1, "archive")]);
}

#[test]
fn cancelled_touch_swipe_does_not_commit_and_vertical_pan_scrolls_list() {
    let mut rt = Runtime::new(App::new(), view, (360.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Cancelled full swipe leaves log empty and row closed.
    rt.touch(1, TouchPhase::Started, 20.0, 24.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 280.0, 24.0, 0.10);
    rt.touch(1, TouchPhase::Cancelled, 280.0, 24.0, 0.15);
    settle(&mut rt);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.swipe.open_row(), None);

    // Vertical touch pan yields to virtual_rows scroll container.
    rt.touch(2, TouchPhase::Started, 180.0, 160.0, 0.5);
    for i in 1..=5 {
        rt.touch(2, TouchPhase::Moved, 180.0, 160.0 - i as f32 * 20.0, 0.5 + i as f64 * 0.02);
    }
    rt.touch(2, TouchPhase::Ended, 180.0, 60.0, 0.62);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.swipe.open_row(), None);
    assert!(rt.state.taps.is_empty());
}

#[test]
fn mouse_drag_does_not_swipe_and_click_still_presses_list_row() {
    let mut rt = Runtime::new(App::new(), view, (360.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Horizontal mouse drag never claims the press or opens a swipe tray (touch-only swipe).
    // Releasing inside row 0 keeps ListRow's own press intact.
    rt.pointer_down(40.0, 24.0);
    rt.pointer_move(220.0, 24.0);
    rt.pointer_up(220.0, 24.0);
    settle(&mut rt);
    assert_eq!(rt.state.swipe.open_row(), None);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.taps, vec![0]);

    // Normal mouse click on row 1 triggers ListRow::on_press.
    rt.pointer_down(120.0, 72.0);
    rt.pointer_up(120.0, 72.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, vec![0, 1]);
}

#[test]
fn secondary_press_and_keyboard_open_companion_context_menu() {
    let mut rt = Runtime::new(App::new(), view, (360.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Right-click row 0 opens root-level context menu containing Pin, Archive, Delete, Locked.
    rt.secondary_down(120.0, 24.0);
    rt.secondary_up(120.0, 24.0);
    settle(&mut rt);
    assert!(rt.state.swipe.context_menu_for(&0).is_some());
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "pin").is_some());
    assert!(find_a11y(&tree, "delete").is_some());

    // Click Delete menu item -> invokes callback and closes menu.
    rt.click("delete");
    settle(&mut rt);
    assert_eq!(rt.state.log, vec![(0, "delete")]);
    assert!(rt.state.swipe.context_menu().is_none());

    // Keyboard Shift+F10 when focus is inside row 1 bubbles up and opens its context menu.
    rt.pointer_down(120.0, 72.0);
    rt.pointer_up(120.0, 72.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::default() } });
    settle(&mut rt);
    assert!(rt.state.swipe.context_menu_for(&1).is_some());

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.swipe.context_menu().is_none());

    // ContextMenu key when focus is inside row 2 also opens the companion menu.
    rt.pointer_down(120.0, 120.0);
    rt.pointer_up(120.0, 120.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.swipe.context_menu_for(&2).is_some());
}

#[test]
fn accessibility_tree_exposes_enabled_actions_as_custom_actions() {
    let mut rt = Runtime::new(App::new(), view, (360.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    let dump = rt.accessibility_json();
    let row0 = find_a11y(&dump, "row-0").expect("row-0 in accessibility tree");
    let custom = row0["customActions"].as_array().expect("customActions on row-0");
    let names: Vec<&str> = custom.iter().filter_map(|a| a["description"].as_str()).collect();
    // Disabled "Locked" action is omitted from custom actions.
    assert_eq!(names, vec!["Pin", "Archive", "Delete"]);

    // Dispatching "Archive" via AccessKit CustomAction runs its handler.
    let archive_id = custom[1]["id"].as_i64().unwrap() as i32;
    assert!(rt.accessibility_action(
        "row-0",
        Ak::CustomAction,
        Some(ActionData::CustomAction(archive_id)),
    ));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![(0, "archive")]);
}

#[test]
fn rtl_mirrors_swipe_direction() {
    let mut app = App::new();
    app.direction = Direction::Rtl;
    app.reduced = true;
    let mut rt = Runtime::new(app, view, (360.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    // In RTL, dragging physically LEFT (-60 pt) reveals the Leading edge ("Pin").
    rt.touch(1, TouchPhase::Started, 260.0, 24.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 200.0, 24.0, 0.2);
    rt.touch(1, TouchPhase::Ended, 200.0, 24.0, 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.swipe.open_row(), Some((&0, SwipeSide::Leading)));
    assert_eq!(rt.state.swipe.physical_offset_for(&0, true), -76.0);
}

#[test]
fn works_with_custom_non_pressable_row_el() {
    struct Simple {
        swipe: SwipeState<u8>,
        done: bool,
    }
    fn simple_view(s: &Simple, _: &mut Cx<Simple>) -> El {
        let k = Kit::neutral(true);
        SwipeRow::new("custom", 1u8, &s.swipe, text("Custom plain row").h(44.0))
            .leading(SwipeAction::new("ok", "Done").on_trigger(|s: &mut Simple| s.done = true))
            .bind(|s: &mut Simple| &mut s.swipe)
            .build(&k)
    }
    let mut rt = Runtime::new(
        Simple { swipe: SwipeState::new(), done: false },
        simple_view,
        (320.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 20.0, 22.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 260.0, 22.0, 0.1);
    rt.touch(1, TouchPhase::Ended, 260.0, 22.0, 0.15);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.done);
}

#[cfg(feature = "sortable")]
#[test]
fn swipe_row_inside_sortable_list_hands_off_vertical_mouse_drag_from_row_background() {
    use crate::{SortableItem, SortableList, SortableState};

    struct Board {
        rows: Vec<String>,
        swipe: SwipeState<String>,
        sortable: SortableState,
    }

    fn board_view(s: &Board, _: &mut Cx<Board>) -> El {
        let k = Kit::neutral(true);
        let items = s.rows.iter().map(|id| {
            let row_el = SwipeRow::new(format!("swipe-{id}"), id.clone(), &s.swipe, text(id).h(40.0))
                .reduced_motion(true)
                .leading(SwipeAction::new("pin", "Pin").on_trigger(|_: &mut Board| {}))
                .bind(|st: &mut Board| &mut st.swipe)
                .build(&k);
            SortableItem::new(id, id, row_el)
        });
        let list = SortableList::new("sboard")
            .gap(4.0)
            .items(items)
            .state(&s.sortable, |st: &mut Board| &mut st.sortable)
            .on_move_tx(|st: &mut Board, mv, tx| {
                let item = st.rows.remove(mv.from_index);
                st.rows.insert(mv.to_index, item);
                tx.instant();
            })
            .build(&k);
        col().w_full().h_full().child(list)
    }

    let mut rt = Runtime::new(
        Board {
            rows: vec!["a".into(), "b".into(), "c".into()],
            swipe: SwipeState::new(),
            sortable: SortableState::new(),
        },
        board_view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let rect_of = |rt: &Runtime<Board>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
    };

    // 1. Vertical mouse drag starting on SwipeRow's background hands off to SortableList.
    let ra = rect_of(&rt, "swipe-a");
    let rc = rect_of(&rt, "swipe-c");
    let x = ra[0] + 40.0;
    let y0 = ra[1] + ra[3] * 0.5;
    let drop_y = rc[1] + rc[3] * 0.8;
    rt.pointer_move(x, y0);
    rt.pointer_down(x, y0);
    rt.pointer_move(x, y0 + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_id(), Some("a"));
    rt.pointer_move(x, drop_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, drop_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows, vec!["b", "c", "a"]);
    assert_eq!(rt.state.sortable.dragging_id(), None);
    assert_eq!(rt.state.swipe.open_row(), None);

    // 2. Horizontal mouse drag on SwipeRow's background yields SortableList and does not reorder.
    let rb = rect_of(&rt, "swipe-b");
    let bx = rb[0] + 30.0;
    let by = rb[1] + rb[3] * 0.5;
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_move(bx + 30.0, by);
    rt.pointer_move(bx + 30.0, by + 90.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_id(), None);
    rt.pointer_up(bx + 30.0, by + 90.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows, vec!["b", "c", "a"]);
    assert_eq!(rt.state.swipe.open_row(), None);

    // 3. Escape mid-vertical-mouse-drag cancels cleanly with no stuck drag state.
    let rb2 = rect_of(&rt, "swipe-b");
    rt.pointer_move(bx, rb2[1] + rb2[3] * 0.5);
    rt.pointer_down(bx, rb2[1] + rb2[3] * 0.5);
    rt.pointer_move(bx, rb2[1] + rb2[3] * 0.5 + 24.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_id(), Some("b"));
    rt.key(KeyEvent::from(Key::Escape));
    rt.pointer_up(bx, rb2[1] + rb2[3] * 0.5 + 24.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_id(), None);
    assert_eq!(rt.state.rows, vec!["b", "c", "a"]);

    // 4. Horizontal touch swipe still reveals SwipeRow actions without starting SortableList drag.
    let rb3 = rect_of(&rt, "swipe-b");
    let ty = rb3[1] + rb3[3] * 0.5;
    rt.touch(1, TouchPhase::Started, 20.0, ty, 0.0);
    rt.touch(1, TouchPhase::Moved, 80.0, ty, 0.1);
    rt.touch(1, TouchPhase::Ended, 80.0, ty, 0.2);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sortable.dragging_id(), None);
    assert_eq!(rt.state.swipe.open_row(), Some((&"b".to_string(), SwipeSide::Leading)));
}

#[test]
fn escape_without_context_menu_rest_pruning_and_action_width_sanitization() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune::el;

    use super::{DEFAULT_ACTION_WIDTH, LiveSwipeSlot, SwipeSlotMap, rest_swipe_slots};

    struct GuardApp {
        swipe: SwipeState<usize>,
        probe: Rc<RefCell<Option<Rc<RefCell<SwipeSlotMap>>>>>,
    }

    fn settle_guard(rt: &mut Runtime<GuardApp>) {
        rt.frame(0.0);
        rt.settle_all();
        for _ in 0..30 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    }

    fn guard_view(s: &GuardApp, _: &mut Cx<GuardApp>) -> El {
        let k = Kit::neutral(true);
        let child = el().key("guard-focus").w_full().h(48.0).focusable(true);
        let row_el = SwipeRow::new("guard-row", 0usize, &s.swipe, child)
            .reduced_motion(true)
            .context_menu(false)
            .action_width(f32::NAN)
            .leading(SwipeAction::new("pin", "Pin").on_trigger(|_: &mut GuardApp| {}))
            .bind(|st: &mut GuardApp| &mut st.swipe)
            .build(&k);
        if s.probe.borrow().is_none() {
            // Query without replacing the callback bound by `SwipeRow::build`'s `live_slot`.
            *s.probe.borrow_mut() = Some(rune::runtime_slot(SwipeSlotMap::default, None));
        }
        col().w_full().h_full().child(row_el)
    }

    let probe: Rc<RefCell<Option<Rc<RefCell<SwipeSlotMap>>>>> = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        GuardApp { swipe: SwipeState::new(), probe: Rc::clone(&probe) },
        guard_view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    settle_guard(&mut rt);

    // 1. Non-finite and non-positive `SwipeConfig::action_width` fall back to `DEFAULT_ACTION_WIDTH`.
    // Settle layout springs after each change: `SwipeRow::reduced_motion` only disables the row
    // offset spring, while the keyed action button's `prop::FRAME` still uses the runtime spring.
    let pin_key = swipe_action_key("guard-row", "pin");
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -12.0] {
        rt.update(|s, _| s.swipe.config_mut().action_width = bad);
        settle_guard(&mut rt);
        let w = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(pin_key.as_str()))
            .expect("pin button")
            .rect[2];
        assert!((w - DEFAULT_ACTION_WIDTH).abs() < 0.5, "bad={bad}: expected {DEFAULT_ACTION_WIDTH}, got {w}");
    }
    rt.update(|s, _| s.swipe.config_mut().action_width = 92.0);
    settle_guard(&mut rt);
    let custom_w = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(pin_key.as_str()))
        .expect("pin button")
        .rect[2];
    assert!((custom_w - 92.0).abs() < 0.5, "valid config action_width must pass through: {custom_w}");
    rt.update(|s, _| s.swipe.config_mut().action_width = DEFAULT_ACTION_WIDTH);
    settle_guard(&mut rt);

    // 2. With `context_menu(false)`, menu triggers stay suppressed while bare Escape still closes.
    rt.touch(1, TouchPhase::Started, 20.0, 24.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 80.0, 24.0, 0.2);
    rt.touch(1, TouchPhase::Ended, 80.0, 24.0, 0.4);
    settle_guard(&mut rt);
    assert!(rt.state.swipe.is_open(&0), "row should be open after leading touch swipe");

    rt.secondary_down(120.0, 24.0);
    rt.secondary_up(120.0, 24.0);
    settle_guard(&mut rt);
    assert!(rt.state.swipe.context_menu().is_none(), "secondary press must stay disabled");

    rt.update(|_, tx| tx.focus("guard-focus", true));
    settle_guard(&mut rt);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::NONE } });
    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::NONE });
    settle_guard(&mut rt);
    assert!(rt.state.swipe.context_menu().is_none(), "context-menu keys must stay disabled");

    for mods in [
        Mods { ctrl: true, ..Mods::NONE },
        Mods { shift: true, ..Mods::NONE },
        Mods { alt: true, ..Mods::NONE },
        Mods { cmd: true, ..Mods::NONE },
    ] {
        rt.key(KeyEvent { key: Key::Escape, mods });
        settle_guard(&mut rt);
        assert!(rt.state.swipe.is_open(&0), "modified Escape must not close open row");
    }
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
    settle_guard(&mut rt);
    assert!(!rt.state.swipe.is_open(&0), "bare Escape must close open row even with context_menu(false)");

    // 3. `live_slot` registers `rest_swipe_slots`, retaining held/active slots and shrinking when empty.
    let slots = probe.borrow().as_ref().expect("captured swipe slot map").clone();
    let held = Rc::new(LiveSwipeSlot::new());
    let dragging = Rc::new(LiveSwipeSlot::new());
    dragging.drag_active.set(true);
    {
        let mut map = slots.borrow_mut();
        map.0.insert("orphan".to_owned(), Rc::new(LiveSwipeSlot::new()));
        map.0.insert("held".to_owned(), Rc::clone(&held));
        map.0.insert("dragging".to_owned(), Rc::clone(&dragging));
    }
    rt.rest();
    {
        let map = slots.borrow();
        assert!(!map.0.contains_key("orphan"), "rt.rest() must prune unreferenced idle slots");
        assert!(map.0.contains_key("held"), "rt.rest() must retain slots with strong_count > 1");
        assert!(map.0.contains_key("dragging"), "rt.rest() must retain drag-active slots");
        assert!(map.0.contains_key("guard-row"), "rt.rest() must retain mounted row slot");
    }
    drop(dragging);
    rt.rest();
    assert!(slots.borrow().0.contains_key("dragging"), "drag-active slot survives with strong_count == 1");
    slots.borrow().0["dragging"].drag_active.set(false);
    drop(held);
    rt.rest();
    assert!(!slots.borrow().0.contains_key("dragging"));
    assert!(!slots.borrow().0.contains_key("held"));

    let mut standalone = SwipeSlotMap::default();
    standalone.0.insert("idle".to_owned(), Rc::new(LiveSwipeSlot::new()));
    rest_swipe_slots(&mut standalone, 0);
    assert!(standalone.0.is_empty() && standalone.0.capacity() == 0, "empty slot map must shrink_to_fit");
}

#[test]
fn context_menu_opens_without_swipe_actions_and_swiping_is_noop() {
    struct PostApp {
        swipe: SwipeState<u8>,
        copied: usize,
        allow_menu: bool,
    }

    fn post_menu_actions(id: u8) -> SwipeActions {
        if id == 0 {
            SwipeActions::new().leading(
                SwipeAction::new("copy", "Copy").on_trigger(|s: &mut PostApp| s.copied += 1),
            )
        } else {
            SwipeActions::new()
        }
    }

    fn post_view(s: &PostApp, _: &mut Cx<PostApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let inner = ListRow::new("Thread opener")
            .on_press(|_: &mut PostApp| {})
            .build(&k)
            .h(48.0);
        let row_el = SwipeRow::new("post-0", 0u8, &s.swipe, inner)
            .role("listitem")
            .label("Thread opener")
            .reduced_motion(true)
            .context_menu(s.allow_menu)
            .bind(|st: &mut PostApp| &mut st.swipe)
            .build(&k);
        swipe_context_menu(
            "thread",
            &s.swipe,
            |st: &mut PostApp| &mut st.swipe,
            |id| post_menu_actions(*id),
            &k,
            &mut layer,
        );
        root(col().w_full().h_full().child(row_el), layer)
    }

    fn settle_post(rt: &mut Runtime<PostApp>) {
        rt.frame(0.0);
        rt.settle_all();
        for _ in 0..30 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    }

    let mut rt = Runtime::new(
        PostApp { swipe: SwipeState::new(), copied: 0, allow_menu: true },
        post_view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_post(&mut rt);

    // Zero swipe actions -> no bogus accessibility custom actions and no swipe tray/offset.
    let tree = rt.accessibility_json();
    let row0 = find_a11y(&tree, "post-0").expect("post-0 in accessibility tree");
    assert!(row0["customActions"].as_array().is_none_or(|items| items.is_empty()));
    for (start_x, end_x) in [(20.0, 260.0), (300.0, 40.0)] {
        rt.touch(1, TouchPhase::Started, start_x, 24.0, 0.0);
        rt.touch(1, TouchPhase::Moved, end_x, 24.0, 0.15);
        rt.touch(1, TouchPhase::Ended, end_x, 24.0, 0.25);
        settle_post(&mut rt);
        assert_eq!(rt.state.swipe.open_row(), None);
        assert_eq!(rt.state.swipe.physical_offset_for(&0, false), 0.0);
    }

    // Right-click opens the companion context menu and invoking Copy fires its callback.
    rt.secondary_down(120.0, 24.0);
    rt.secondary_up(120.0, 24.0);
    settle_post(&mut rt);
    assert!(rt.state.swipe.context_menu_for(&0).is_some());
    assert!(find_a11y(&rt.accessibility_json(), "copy").is_some());
    rt.click("copy");
    settle_post(&mut rt);
    assert_eq!(rt.state.copied, 1);
    assert!(rt.state.swipe.context_menu().is_none());

    // Shift+F10 and ContextMenu key also open the menu when focus is inside the row.
    rt.pointer_down(120.0, 24.0);
    rt.pointer_up(120.0, 24.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::NONE } });
    settle_post(&mut rt);
    assert!(rt.state.swipe.context_menu_for(&0).is_some());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
    settle_post(&mut rt);
    assert!(rt.state.swipe.context_menu().is_none());

    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::NONE });
    settle_post(&mut rt);
    assert!(rt.state.swipe.context_menu_for(&0).is_some());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
    settle_post(&mut rt);

    // Explicit `context_menu(false)` keeps triggers suppressed.
    rt.update(|s, _| s.allow_menu = false);
    settle_post(&mut rt);
    rt.secondary_down(120.0, 24.0);
    rt.secondary_up(120.0, 24.0);
    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::NONE });
    settle_post(&mut rt);
    assert!(rt.state.swipe.context_menu().is_none());
}

#[test]
fn touch_full_swipe_distance_and_flick_commit_fire_haptic_and_commit_action() {
    use super::SwipeConfig;

    let mut app = App::new();
    app.swipe.set_config(
        SwipeConfig::default()
            .full_swipe_distance(Some(64.0))
            .flick_commit_velocity(Some(500.0))
            .flick_commit_min_distance(16.0)
            .trailing_full_swipe(false),
    );
    let mut rt = Runtime::new(app, view, (390.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);
    drop(rt.take_haptics());

    // 1. Slow drag past 64 pt (below 76 pt tray width and old 100 pt floor) arms with haptic and commits once.
    rt.touch(1, TouchPhase::Started, 20.0, 24.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 78.0, 24.0, 0.20);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_haptics().is_empty(), "58 pt is below 64 pt threshold");
    rt.touch(1, TouchPhase::Moved, 88.0, 24.0, 0.40);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_haptics(), vec![Haptic::Impact(ImpactStrength::Medium)]);
    rt.touch(1, TouchPhase::Ended, 88.0, 24.0, 0.60);
    settle(&mut rt);
    assert!(rt.take_haptics().is_empty(), "no duplicate haptic on release after arm");
    assert_eq!(rt.state.log, vec![(0, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), None);

    // 2. Quick same-frame flick (28 pt in 0.03 s = 933 pt/s >= 500, >= 16 pt min, < 64 pt full swipe)
    //    commits row 1's first leading action with the haptic at commit.
    rt.touch(2, TouchPhase::Started, 20.0, 72.0, 1.00);
    rt.touch(2, TouchPhase::Moved, 48.0, 72.0, 1.03);
    rt.touch(2, TouchPhase::Ended, 48.0, 72.0, 1.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_haptics(), vec![Haptic::Impact(ImpactStrength::Medium)]);
    assert_eq!(rt.state.log, vec![(0, "pin"), (1, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), None);

    // 3. Fast flick below flick_commit_min_distance (12 pt < 16 pt) does not commit; opens tray instead.
    rt.touch(3, TouchPhase::Started, 20.0, 120.0, 2.00);
    rt.touch(3, TouchPhase::Moved, 32.0, 120.0, 2.015);
    rt.touch(3, TouchPhase::Ended, 32.0, 120.0, 2.02);
    settle(&mut rt);
    assert!(rt.take_haptics().is_empty());
    assert_eq!(rt.state.log, vec![(0, "pin"), (1, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), Some((&2, SwipeSide::Leading)));

    // 4. Fast flick toward trailing side (trailing_full_swipe == false) never commits; opens tray.
    rt.touch(4, TouchPhase::Started, 320.0, 72.0, 3.00);
    rt.touch(4, TouchPhase::Moved, 280.0, 72.0, 3.03);
    rt.touch(4, TouchPhase::Ended, 280.0, 72.0, 3.04);
    settle(&mut rt);
    assert!(rt.take_haptics().is_empty());
    assert_eq!(rt.state.log, vec![(0, "pin"), (1, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), Some((&1, SwipeSide::Trailing)));

    // 5. RTL mirrors flick-commit: fast physical-left flick commits Leading ("pin") with haptic.
    rt.update(|s, _| {
        s.direction = Direction::Rtl;
        drop(s.swipe.close());
    });
    settle(&mut rt);
    drop(rt.take_haptics());
    rt.touch(5, TouchPhase::Started, 320.0, 24.0, 4.00);
    rt.touch(5, TouchPhase::Moved, 290.0, 24.0, 4.03);
    rt.touch(5, TouchPhase::Ended, 290.0, 24.0, 4.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_haptics(), vec![Haptic::Impact(ImpactStrength::Medium)]);
    assert_eq!(rt.state.log, vec![(0, "pin"), (1, "pin"), (0, "pin")]);
    assert_eq!(rt.state.swipe.open_row(), None);
}
