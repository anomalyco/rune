use std::cell::Cell;
use std::rc::Rc;

use rune::{
    Cx, Direction, El, Env, HasPopup, Key, KeyEvent, Mods, PointerPress, Runtime, col, el, row,
    text,
};

use crate::{
    HoverGate, Listbox, ListboxItem, Menu, MenuEntry, MenuEvent, MenuItem, MenuPhase, MenuState,
    RovingFocus, RovingOutcome, SubmenuKeyAction, context_menu, decode_submenu_key,
    is_submenu_close_key, is_submenu_open_key, root, submenu_arrows,
};

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn text_key(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn roving_focus_keeps_space_inside_live_type_ahead_prefix() {
    let labels = ["Last 24 hours", "Last 7 days", "Most visited", "Mute"];
    let mut rf = RovingFocus::vertical().space_activates(true).active(Some(2));

    assert!(!rf.is_type_ahead_active(0.0));
    assert_eq!(
        rf.handle_key(&text_key("l"), Direction::Ltr, 0.0, 4, |i| labels[i], |_| false),
        RovingOutcome::Moved(0),
    );
    assert!(rf.is_type_ahead_active(0.1));
    for (ch, t) in [("a", 0.1), ("s", 0.2), ("t", 0.3), (" ", 0.4)] {
        assert_eq!(
            rf.handle_key(&text_key(ch), Direction::Ltr, t, 4, |i| labels[i], |_| false),
            RovingOutcome::Moved(0),
            "expected {ch:?} to stay in type-ahead without activating",
        );
    }
    assert_eq!(
        rf.handle_key(&text_key("7"), Direction::Ltr, 0.5, 4, |i| labels[i], |_| false),
        RovingOutcome::Moved(1),
    );

    // Unmatched trailing Space during a live prefix must not activate either.
    assert_eq!(
        rf.handle_key(&text_key("m"), Direction::Ltr, 2.0, 4, |i| labels[i], |_| false),
        RovingOutcome::Moved(2),
    );
    assert_eq!(
        rf.handle_key(&text_key("u"), Direction::Ltr, 2.1, 4, |i| labels[i], |_| false),
        RovingOutcome::Moved(3),
    );
    assert_eq!(
        rf.handle_key(&text_key(" "), Direction::Ltr, 2.2, 4, |i| labels[i], |_| false),
        RovingOutcome::Ignored,
    );

    // After the pause expires, Space activates the active item again.
    assert!(!rf.is_type_ahead_active(4.0));
    assert_eq!(
        rf.handle_key(&text_key(" "), Direction::Ltr, 4.0, 4, |i| labels[i], |_| false),
        RovingOutcome::Activate(3),
    );
}

#[derive(Default)]
struct TypeAheadApp {
    use_listbox: bool,
    chosen: Option<String>,
    active_moves: usize,
}

const TA_ITEMS: [&str; 5] = ["Last 24 hours", "Last 7 days", "Most visited", "Mute", "Xylophone"];

fn type_ahead_view(s: &TypeAheadApp, _: &mut Cx<TypeAheadApp>) -> El {
    let items = TA_ITEMS.map(|w| ListboxItem::new(w, w).visual(el().size(120.0, 20.0)));
    let list = if s.use_listbox {
        Listbox::new("m-menu")
            .items(items)
            .on_active(|s: &mut TypeAheadApp, _| s.active_moves += 1)
            .on_choose(|s: &mut TypeAheadApp, _, id| s.chosen = Some(id.to_owned()))
            .build()
    } else {
        Menu::new("m")
            .items(items)
            .on_active(|s: &mut TypeAheadApp, _| s.active_moves += 1)
            .on_choose(|s: &mut TypeAheadApp, _, id| s.chosen = Some(id.to_owned()))
            .build()
    };
    el().size(400.0, 400.0).child(list)
}

fn make_ta_rt(use_listbox: bool, start_id: &str) -> Runtime<TypeAheadApp> {
    let mut rt = Runtime::new(
        TypeAheadApp { use_listbox, ..Default::default() },
        type_ahead_view,
        (400.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.1);
    let start_key = format!("m-menu-item-{start_id}");
    rt.update(|_, tx| tx.focus(start_key, true));
    rt.frame(0.1);
    rt
}

fn type_seq(rt: &mut Runtime<TypeAheadApp>, seq: &str) {
    for ch in seq.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        rt.frame(0.05);
    }
}

#[test]
fn menu_and_listbox_type_ahead_accumulates_cycles_and_guards_space() {
    for use_listbox in [false, true] {
        // Multi-letter prefix accumulates across keystrokes and view rebuilds.
        let mut rt = make_ta_rt(use_listbox, "Last 24 hours");
        type_seq(&mut rt, "mu");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Mute"));
        assert_eq!(rt.state.chosen, None);
        assert!(rt.state.active_moves >= 2);

        // Space in the middle of a phrase continues matching and never chooses.
        let mut rt = make_ta_rt(use_listbox, "Most visited");
        type_seq(&mut rt, "last ");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Last 24 hours"));
        assert_eq!(rt.state.chosen, None);
        type_seq(&mut rt, "7");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Last 7 days"));
        assert_eq!(rt.state.chosen, None);

        // After the pause expires, Space activates the focused item.
        rt.frame(1.5);
        type_seq(&mut rt, " ");
        assert_eq!(rt.state.chosen.as_deref(), Some("Last 7 days"));

        // Unmatched Space while a prefix is live does not fall through to press the focused row.
        let mut rt = make_ta_rt(use_listbox, "Last 24 hours");
        type_seq(&mut rt, "mu ");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Mute"));
        assert_eq!(rt.state.chosen, None);

        // Unmatched trailing letter does not fall through to focus_group single-letter jump.
        let mut rt = make_ta_rt(use_listbox, "Last 24 hours");
        type_seq(&mut rt, "mx");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Most visited"));

        // Repeated single letter still cycles through matching items.
        let mut rt = make_ta_rt(use_listbox, "Last 24 hours");
        type_seq(&mut rt, "m");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Most visited"));
        type_seq(&mut rt, "m");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Mute"));
        type_seq(&mut rt, "m");
        assert_eq!(focused_key(&rt).as_deref(), Some("m-menu-item-Most visited"));
    }
}

#[test]
fn menu_state_and_submenu_key_helpers_cover_ltr_and_rtl() {
    let mut state = MenuState::new();
    assert_eq!(state.phase(), MenuPhase::Closed);
    assert!(!state.is_submenu_open(&["export".into()]));

    state.open();
    assert!(state.open_submenu(&["export".into()]));
    assert!(!state.open_submenu(&["export".into()]));
    assert!(state.open_submenu(&["export".into(), "image".into()]));
    assert!(state.is_submenu_open(&["export".into()]));
    assert!(state.is_submenu_open(&["export".into(), "image".into()]));
    assert!(!state.is_submenu_open(&["share".into()]));
    assert!(!state.is_submenu_open(&[]));

    assert_eq!(state.close_innermost_submenu().as_deref(), Some("image"));
    assert_eq!(state.open_submenu_path(), ["export"]);
    assert!(!state.close_submenu(&["share".into()]));
    assert!(state.clear_submenus());
    assert!(!state.clear_submenus());
    assert!(state.is_open());

    state.open_submenu(&["share".into()]);
    state.step(MenuEvent::Close);
    assert!(!state.is_open());
    assert!(state.open_submenu_path().is_empty());

    assert_eq!(submenu_arrows(Direction::Ltr), (Key::Right, Key::Left));
    assert_eq!(submenu_arrows(Direction::Rtl), (Key::Left, Key::Right));
    assert_eq!(decode_submenu_key(&key(Key::Right), Direction::Ltr), Some(SubmenuKeyAction::Open));
    assert_eq!(decode_submenu_key(&key(Key::Left), Direction::Ltr), Some(SubmenuKeyAction::Close));
    assert_eq!(decode_submenu_key(&key(Key::Escape), Direction::Ltr), Some(SubmenuKeyAction::Close));
    assert_eq!(decode_submenu_key(&key(Key::Left), Direction::Rtl), Some(SubmenuKeyAction::Open));
    assert_eq!(decode_submenu_key(&key(Key::Right), Direction::Rtl), Some(SubmenuKeyAction::Close));
    assert_eq!(decode_submenu_key(&key(Key::Down), Direction::Ltr), None);

    let shifted = KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } };
    assert_eq!(decode_submenu_key(&shifted, Direction::Ltr), None);
    assert!(!is_submenu_open_key(&shifted, Direction::Ltr));
    assert!(!is_submenu_close_key(&shifted, Direction::Rtl));

    assert!(is_submenu_open_key(&key(Key::Right), Direction::Ltr));
    assert!(is_submenu_open_key(&key(Key::Left), Direction::Rtl));
    assert!(is_submenu_open_key(&key(Key::Enter), Direction::Ltr));
    assert!(is_submenu_open_key(&text_key(" "), Direction::Ltr));
    assert!(!is_submenu_open_key(&key(Key::Left), Direction::Ltr));
    assert!(is_submenu_close_key(&key(Key::Left), Direction::Ltr));
    assert!(is_submenu_close_key(&key(Key::Right), Direction::Rtl));
    assert!(is_submenu_close_key(&key(Key::Escape), Direction::Ltr));
}

#[test]
fn menu_entries_skip_non_items_and_emit_separator_and_group_roles() {
    #[derive(Default)]
    struct App {
        active: Vec<usize>,
        chosen: Option<(usize, String)>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let menu = Menu::new("edit")
            .group_label("Clipboard")
            .item(MenuItem::new("cut", "Cut"))
            .entry(MenuEntry::item(MenuItem::new("copy", "Copy")))
            .separator()
            .custom(el().key("status-row").size(120.0, 18.0).child(text("Ready")))
            .entries([MenuEntry::Label("Danger".into()), MenuEntry::item(MenuItem::new("del", "Delete"))])
            .group_label("Empty trailing")
            .render_item(|st| row().size(120.0, 22.0).child(text(st.label)))
            .render_separator(|| el().size(120.0, 1.0))
            .render_label(|lbl| row().size(120.0, 16.0).child(text(lbl)))
            .on_active(|s: &mut App, idx| s.active.push(idx))
            .on_choose(|s: &mut App, idx, id| s.chosen = Some((idx, id.to_owned())))
            .build();
        col().size(300.0, 300.0).child(menu)
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.1);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "edit-menu-group-0").unwrap()["role"], "group");
    assert_eq!(find_a11y(&tree, "edit-menu-sep-3").unwrap()["role"], "separator");
    assert_eq!(find_a11y(&tree, "edit-menu-group-5").unwrap()["role"], "group");
    // Trailing label with no following item emits no empty group.
    assert!(find_a11y(&tree, "edit-menu-group-7").is_none());

    // Arrow keys skip separator, custom row, and group labels; indices count only items.
    rt.update(|_, tx| tx.focus("edit-menu-item-copy", true));
    rt.frame(0.05);
    rt.key(key(Key::Down));
    rt.frame(0.05);
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-menu-item-del"));
    assert_eq!(rt.state.active, vec![2]);

    // Type-ahead jumps across non-item rows and ignores label/custom text.
    rt.key(text_key("c"));
    rt.frame(0.05);
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-menu-item-cut"));
    rt.key(key(Key::Enter));
    rt.frame(0.05);
    assert_eq!(rt.state.chosen, Some((0, "cut".to_owned())));
}

#[test]
fn menu_submenu_callbacks_follow_ltr_and_rtl_keys() {
    #[derive(Default)]
    struct App {
        rtl: bool,
        opened: Vec<String>,
        chosen: Vec<String>,
        closed: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let menu = Menu::new("sub")
            .item(MenuItem::new("plain", "Plain"))
            .item(MenuItem::new("export", "Export").has_popup(HasPopup::Menu).expanded(false))
            .render_item(|st| row().size(120.0, 22.0).child(text(st.label)))
            .on_open_submenu(|s: &mut App, _, id| s.opened.push(id.to_owned()))
            .on_close_submenu(|s: &mut App| s.closed += 1)
            .on_choose(|s: &mut App, _, id| s.chosen.push(id.to_owned()))
            .build();
        let host = col().size(300.0, 200.0).child(menu);
        if s.rtl { host.dir(Direction::Rtl) } else { host }
    }

    for (rtl, enter_key, leave_key) in [(false, Key::Right, Key::Left), (true, Key::Left, Key::Right)] {
        let mut rt = Runtime::new(
            App { rtl, ..Default::default() },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.1);

        // Plain item ignores enter arrow.
        rt.update(|_, tx| tx.focus("sub-menu-item-plain", true));
        rt.frame(0.05);
        rt.key(key(enter_key.clone()));
        rt.frame(0.05);
        assert!(rt.state.opened.is_empty());

        // Submenu item opens on enter arrow and Enter (without calling on_choose).
        rt.update(|_, tx| tx.focus("sub-menu-item-export", true));
        rt.frame(0.05);
        rt.key(key(enter_key));
        rt.frame(0.05);
        rt.key(key(Key::Enter));
        rt.frame(0.05);
        assert_eq!(rt.state.opened, vec!["export", "export"]);
        assert!(rt.state.chosen.is_empty());

        // Leave arrow and Escape each trigger on_close_submenu.
        rt.key(key(leave_key));
        rt.frame(0.05);
        rt.key(key(Key::Escape));
        rt.frame(0.05);
        assert_eq!(rt.state.closed, 2);
    }
}

#[test]
fn context_menu_and_anchor_rect_position_and_leave_target_unannotated() {
    struct App {
        point: Option<PointerPress>,
        rect_menu: MenuState,
        closed_observer: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let area = el().key("canvas").role("region").label("Canvas").size(200.0, 200.0);
        let ctx = context_menu("ctx", area, s.point)
            .item(MenuItem::new("reload", "Reload").visual(el().size(100.0, 24.0)))
            .build_anchored(&mut layer);

        Menu::new("rect")
            .open_state(&s.rect_menu, |s: &mut App| &mut s.rect_menu)
            .anchor_rect([60.0, 80.0, 40.0, 20.0])
            .item(MenuItem::new("copy", "Copy").visual(el().size(100.0, 24.0)))
            .on_close(|s: &mut App| s.closed_observer += 1)
            .build_overlay(&mut layer);

        root(col().child(ctx), layer)
    }

    // Closed context menu leaves target area unannotated.
    let mut rt = Runtime::new(
        App { point: None, rect_menu: MenuState::new(), closed_observer: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let canvas = find_a11y(&tree, "canvas").unwrap();
    assert!(canvas.get("hasPopup").is_none());
    assert!(canvas.get("controls").is_none());
    assert!(!has_state(canvas, "expanded"));
    assert!(!has_state(canvas, "collapsed"));

    // Open context menu anchors flush at (120, 90) with zero gap and keeps target unannotated.
    rt.update(|s, _| s.point = Some(PointerPress { x: 120.0, y: 90.0 }));
    rt.frame(0.0);
    let ctx_rect = rt.presented("ctx-content").expect("ctx-content presented").0;
    assert_eq!(ctx_rect[0], 120.0);
    assert_eq!(ctx_rect[1], 90.0);
    let tree = rt.accessibility_json();
    let canvas = find_a11y(&tree, "canvas").unwrap();
    assert!(canvas.get("hasPopup").is_none());
    assert!(canvas.get("controls").is_none());

    // Open rect-anchored overlay sits below [60, 80, 40, 20] with default 4 pt gap (y = 104).
    rt.update(|s, _| {
        s.point = None;
        s.rect_menu.open();
        s.rect_menu.open_submenu(&["sub".into()]);
    });
    rt.frame(0.0);
    let rect = rt.presented("rect-content").expect("rect-content presented").0;
    assert_eq!(rect[0], 60.0);
    assert_eq!(rect[1], 104.0);

    // Escape closes MenuState (clearing submenu path) and invokes on_close observer.
    rt.update(|_, tx| tx.focus("rect-content-item-copy", true));
    rt.frame(0.0);
    rt.key(key(Key::Escape));
    rt.frame(0.0);
    assert!(!rt.state.rect_menu.is_open());
    assert!(rt.state.rect_menu.open_submenu_path().is_empty());
    assert_eq!(rt.state.closed_observer, 1);
}

#[test]
fn hover_gate_suppresses_stationary_and_scroll_hover_and_shares_slot() {
    let slot = Rc::new(Cell::new(None));
    let gate = HoverGate::new().with_hovered_slot(Rc::clone(&slot));
    let clone = gate.clone();

    assert!(!gate.has_moved());
    assert!(!gate.take());
    assert_eq!(gate.last_pos(), None);

    // Non-finite positions are ignored.
    gate.record_pos(f32::NAN, 10.0);
    gate.record_pos(10.0, f32::INFINITY);
    assert!(!gate.has_moved());

    // Distinct move arms once; repeating the same position does not re-arm.
    gate.record_pos(12.0, 24.0);
    assert_eq!(clone.last_pos(), Some((12.0, 24.0)));
    assert!(clone.take());
    assert!(!gate.take());
    gate.record_pos(12.0, 24.0);
    assert!(!gate.take());

    // Scroll disarms a pending move until the pointer moves again.
    gate.record_pos(13.0, 24.0);
    assert!(gate.has_moved());
    clone.on_scroll();
    assert!(!gate.take());
    gate.record_pos(13.0, 24.0);
    assert!(!gate.take());

    // Hovered row is shared via the injected slot and cleared on leave.
    gate.set_hovered(Some(3));
    assert_eq!(slot.get(), Some(3));
    assert_eq!(clone.hovered(), Some(3));
    assert_eq!(clone.replace_hovered(Some(5)), Some(3));
    gate.clear();
    assert_eq!(gate.last_pos(), None);
    assert_eq!(slot.get(), None);
    assert!(!gate.has_moved());
}

#[test]
fn popover_wrap_trigger_false_attaches_directly_without_extra_row() {
    use crate::{Placement, Popover};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut layer = Vec::new();
        let keyed = Popover::new("k")
            .trigger(el().key("my-btn").h(28.0))
            .wrap_trigger(false)
            .open(true)
            .modal(false)
            .placement(Placement::BottomStart)
            .gap(4.0)
            .content(col().size(120.0, 50.0))
            .build(&mut layer)
            .w(220.0);
        let unkeyed = Popover::new("u")
            .trigger(el().h(28.0))
            .wrap_trigger(false)
            .open(true)
            .modal(false)
            .placement(Placement::BottomStart)
            .gap(4.0)
            .content(col().size(120.0, 50.0))
            .build(&mut layer)
            .w(180.0);
        assert_eq!(keyed.key_ref(), Some("my-btn"));
        assert_eq!(unkeyed.key_ref(), Some("u-trigger"));
        root(col().padding(16.0).gap(80.0).child(keyed).child(unkeyed), layer)
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // No extra `k-trigger` wrapper row is inserted, and `.w(220.0)` lands on `my-btn` directly.
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("k-trigger")));
    let my_btn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("my-btn")).unwrap();
    assert_eq!(my_btn.rect[2], 220.0);
    let k_panel = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("k-content")).unwrap();
    assert!(k_panel.target[1] >= my_btn.target[1] + my_btn.target[3] + 3.5);

    let u_btn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("u-trigger")).unwrap();
    assert_eq!(u_btn.rect[2], 180.0);
    let u_panel = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("u-content")).unwrap();
    assert!(u_panel.target[1] >= u_btn.target[1] + u_btn.target[3] + 3.5);
}

#[test]
fn require_active_ignores_enter_until_an_item_is_highlighted() {
    let labels = ["Alpha", "Beta"];
    let mut rf = RovingFocus::vertical().space_activates(true).require_active(true);
    assert_eq!(
        rf.handle_key(&key(Key::Enter), Direction::Ltr, 0.0, 2, |i| labels[i], |_| false),
        RovingOutcome::Ignored,
    );
    assert_eq!(
        rf.handle_key(&text_key(" "), Direction::Ltr, 0.0, 2, |i| labels[i], |_| false),
        RovingOutcome::Ignored,
    );
    assert_eq!(
        rf.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 2, |i| labels[i], |_| false),
        RovingOutcome::Moved(0),
    );
    assert_eq!(
        rf.handle_key(&key(Key::Enter), Direction::Ltr, 0.0, 2, |i| labels[i], |_| false),
        RovingOutcome::Activate(0),
    );

    #[derive(Default)]
    struct App {
        chosen: Vec<String>,
        host_enters: usize,
        saw_active: Rc<Cell<bool>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let saw = Rc::clone(&s.saw_active);
        saw.set(false);
        let list = Listbox::new("pull")
            .require_active(true)
            .container(col().focusable(true))
            .item(ListboxItem::new("a", "Alpha"))
            .item(ListboxItem::new("b", "Beta"))
            .render_item(move |st| {
                if st.active {
                    saw.set(true);
                }
                row().size(120.0, 24.0).child(text(st.label))
            })
            .on_choose(|s: &mut App, _, id| s.chosen.push(id.to_owned()))
            .build();
        col().size(300.0, 200.0).child(list)
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Enter {
            s.host_enters += 1;
            true
        } else {
            false
        }
    });
    rt.frame(0.0);
    assert!(!rt.state.saw_active.get(), "no item should be highlighted initially");

    // Focus the container with no highlighted item: Enter passes through.
    rt.update(|_, tx| tx.focus("pull", true));
    rt.frame(0.05);
    rt.key(key(Key::Enter));
    rt.frame(0.05);
    assert!(rt.state.chosen.is_empty());
    assert_eq!(rt.state.host_enters, 1);

    // Arrow Down highlights the first item; Enter now activates it.
    rt.key(key(Key::Down));
    rt.frame(0.05);
    assert_eq!(focused_key(&rt).as_deref(), Some("pull-item-a"));
    rt.key(key(Key::Enter));
    rt.frame(0.05);
    assert_eq!(rt.state.chosen, ["a"]);
}

#[test]
fn menu_passive_mode_engages_only_on_arrows_and_passes_unrelated_keys() {
    #[derive(Default)]
    struct App {
        open: bool,
        active: Vec<usize>,
        chosen: Vec<String>,
        closes: usize,
        host_keys: Vec<&'static str>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let trigger = el().key("trig").size(100.0, 28.0).focusable(true).child(text("File"));
        let menu_trigger = Menu::new("glance")
            .trigger(trigger)
            .wrap_trigger(false)
            .open(s.open)
            .passive(true)
            .item(MenuItem::new("alpha", "Alpha"))
            .item(MenuItem::new("beta", "Beta"))
            .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
            .on_active(|s: &mut App, i| s.active.push(i))
            .on_choose(|s: &mut App, _, id| s.chosen.push(id.to_owned()))
            .on_close(|s: &mut App| {
                s.closes += 1;
                s.open = false;
            })
            .build_anchored(&mut layer);
        root(col().padding(16.0).child(menu_trigger), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        let tag = match &ev.key {
            Key::Text(t) if t == "a" => "a",
            Key::Home => "home",
            Key::Enter => "enter",
            Key::Escape => "escape",
            _ => return false,
        };
        s.host_keys.push(tag);
        true
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("trig", true));
    rt.frame(0.05);

    // Opening passively keeps focus on the trigger and does not wrap it.
    rt.update(|s, _| s.open = true);
    rt.frame(0.05);
    assert_eq!(focused_key(&rt).as_deref(), Some("trig"));
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("glance-trigger")));

    // Unrelated keys pass through without engaging selection or closing the menu.
    for ev in [text_key("a"), key(Key::Home), key(Key::Enter), key(Key::Escape)] {
        rt.key(ev);
        rt.frame(0.05);
    }
    assert!(rt.state.open);
    assert!(rt.state.active.is_empty());
    assert!(rt.state.chosen.is_empty());
    assert_eq!(rt.state.closes, 0);
    assert_eq!(rt.state.host_keys, ["a", "home", "enter", "escape"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("trig"));

    // Arrow Down engages selection and moves focus into the menu; Escape then dismisses it.
    rt.key(key(Key::Down));
    rt.frame(0.05);
    assert_eq!(focused_key(&rt).as_deref(), Some("glance-content-item-alpha"));
    assert_eq!(rt.state.active, [0]);
    rt.key(key(Key::Escape));
    rt.frame(0.05);
    assert!(!rt.state.open && rt.state.closes == 1);

    // Reopen passively, engage with Arrow Up (last item), and activate with Enter.
    rt.update(|s, tx| {
        s.open = true;
        tx.focus("trig", true);
    });
    rt.frame(0.05);
    rt.key(key(Key::Up));
    rt.frame(0.05);
    assert_eq!(focused_key(&rt).as_deref(), Some("glance-content-item-beta"));
    rt.key(key(Key::Enter));
    rt.frame(0.05);
    assert_eq!(rt.state.chosen, ["beta"]);

    // Outside click dismisses the passive menu via its non-modal scrim.
    rt.pointer_move(350.0, 250.0);
    rt.pointer_down(350.0, 250.0);
    rt.pointer_up(350.0, 250.0);
    rt.frame(0.05);
    assert!(!rt.state.open && rt.state.closes == 2);
}
