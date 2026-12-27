//! Unit and runtime tests for app-owned [`MenuState`] (`Menu::open_state`, `Menu::open_state_lens`,
//! `Menu::on_toggle`, `MenuItem::submenu_entries`, and `MenuItem::close_on_select`).

use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, PointerButton, Runtime, Tx, WheelEvent, col, el, row};
use rune::rune_json::Value;

use crate::{
    Button, Kit, Menu, MenuEntry, MenuEvent, MenuItem, MenuPhase, MenuState, headless::Lens, root,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn has_el<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn click_el<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).target;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn menu_state_machine_transitions_and_submenu_path() {
    let mut state = MenuState::new();
    assert_eq!(state, MenuState::default());
    assert_eq!(state.phase(), MenuPhase::Closed);
    assert!(!state.is_open());
    assert!(state.open_submenu_path().is_empty());

    let started_open = MenuState::with_open(true);
    assert_eq!(started_open.phase(), MenuPhase::Open);
    assert!(started_open.is_open());
    assert!(!MenuState::with_open(false).is_open());

    state.open();
    assert!(state.is_open());
    state.set_submenu_open(&["export".into()], true);
    assert_eq!(state.open_submenu_path(), ["export"]);
    state.set_submenu_open(&["export".into(), "more".into()], true);
    assert_eq!(state.open_submenu_path(), ["export", "more"]);

    // Idempotent Open preserves open_submenu path.
    state.step(MenuEvent::Open);
    assert!(state.is_open());
    assert_eq!(state.open_submenu_path(), ["export", "more"]);

    // Closing a non-matching sibling is a no-op; closing the leaf truncates to its parent.
    state.set_submenu_open(&["share".into()], false);
    assert_eq!(state.open_submenu_path(), ["export", "more"]);
    state.set_submenu_open(&["export".into(), "more".into()], false);
    assert_eq!(state.open_submenu_path(), ["export"]);

    // Closing clears open_submenu.
    state.close();
    assert_eq!(state.phase(), MenuPhase::Closed);
    assert!(state.open_submenu_path().is_empty());

    // Toggle Open -> Closed and Closed -> Open both clear open_submenu.
    state.toggle();
    assert!(state.is_open());
    state.set_submenu_open(&["share".into()], true);
    state.toggle();
    assert!(!state.is_open());
    assert!(state.open_submenu_path().is_empty());

    // Closed -> Open via Toggle clears any stale path as well.
    state.set_submenu_open(&["stale".into()], true);
    state.step(MenuEvent::Toggle);
    assert!(state.is_open());
    assert!(state.open_submenu_path().is_empty());
}

#[test]
fn trigger_toggle_dismiss_and_item_pick_lifecycle() {
    #[derive(Default)]
    struct App {
        menu: MenuState,
        modal: bool,
        wrap: bool,
        events: Vec<String>,
        closes: usize,
        bg_middle: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger_btn = Button::new("File")
            .on_press(|a: &mut App| a.events.push(format!("btn:{}", a.menu.is_open())))
            .build(&k)
            .key("file-btn");
        let trigger = Menu::new("file")
            .trigger(trigger_btn)
            .modal(s.modal)
            .modal_wheel_outside(true)
            .open_state(&s.menu, |a: &mut App| &mut a.menu)
            .on_toggle(|a: &mut App| a.events.push(format!("toggle:{}", a.menu.is_open())))
            .on_close(|a: &mut App| {
                a.closes += 1;
                a.events.push(format!("close:{}", a.menu.is_open()));
            })
            .item(
                MenuItem::new("Save")
                    .key("save")
                    .access_key('s')
                    .on_select(|a: &mut App| {
                        a.events.push(format!("save:{}", a.menu.is_open()));
                    }),
            )
            .item(MenuItem::new("No-Op").key("noop").access_key('n'))
            .item(
                MenuItem::new("Word Wrap")
                    .key("wrap")
                    .access_key('w')
                    .checked(s.wrap)
                    .close_on_select(false)
                    .on_select(|a: &mut App| {
                        a.wrap = !a.wrap;
                        a.events.push(format!("wrap:{}", a.menu.is_open()));
                    }),
            )
            .item(MenuItem::new("Disabled").key("dis").disabled(true))
            .build(&k, &mut layer);
        root(
            col()
                .w_full()
                .h_full()
                .padding(16.0)
                .on_middle_press(|a: &mut App| a.bg_middle += 1)
                .child(trigger),
            layer,
        )
    }

    let mut rt = Runtime::new(
        App { modal: true, ..App::default() },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!has_el(&rt, "file-menu"));

    // 1. Trigger click preserves Button::on_press, toggles MenuState, and runs on_toggle observer.
    click_el(&mut rt, "file-btn");
    assert!(rt.state.menu.is_open());
    assert!(has_el(&rt, "file-menu"));
    assert_eq!(rt.state.events, ["btn:false", "toggle:true"]);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "file-btn").expect("file trigger"), "expanded"));

    // 2. Escape dismisses and closes MenuState BEFORE on_close runs.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "file-menu"));
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.events.last().map(String::as_str), Some("close:false"));

    // 3. Outside primary click dismisses modal menu.
    click_el(&mut rt, "file-btn");
    assert!(rt.state.menu.is_open());
    rt.pointer_down(440.0, 320.0);
    rt.pointer_up(440.0, 320.0);
    settle(&mut rt);
    assert!(!rt.state.menu.is_open());
    assert_eq!(rt.state.closes, 2);

    // 4. Outside wheel dismisses when modal_wheel_outside(true).
    click_el(&mut rt, "file-btn");
    assert!(rt.state.menu.is_open());
    rt.wheel_event(WheelEvent::new(0.0, -24.0).at(440.0, 320.0));
    settle(&mut rt);
    assert!(!rt.state.menu.is_open());
    assert_eq!(rt.state.closes, 3);

    // 5a. Modal middle click inside menu does NOT dismiss; modal middle click outside dismisses
    // and consumes the click (closing MenuState before on_close).
    click_el(&mut rt, "file-btn");
    assert!(rt.state.menu.is_open());
    let save_rect = find_el(&rt, "save").target;
    let (sx, sy) = (save_rect[0] + save_rect[2] * 0.5, save_rect[1] + save_rect[3] * 0.5);
    rt.button_down(sx, sy, PointerButton::Middle);
    rt.button_up(sx, sy, PointerButton::Middle);
    settle(&mut rt);
    assert!(rt.state.menu.is_open(), "modal middle click inside menu must not dismiss");
    assert_eq!(rt.state.closes, 3);
    rt.button_down(440.0, 320.0, PointerButton::Middle);
    rt.button_up(440.0, 320.0, PointerButton::Middle);
    settle(&mut rt);
    assert!(!rt.state.menu.is_open(), "modal middle click outside must dismiss");
    assert!(!has_el(&rt, "file-menu"));
    assert_eq!(rt.state.closes, 4);
    assert_eq!(rt.state.bg_middle, 0, "modal middle click outside must be consumed");

    // 5b. Non-modal middle click outside dismisses and closes MenuState before on_close.
    rt.update(|a, _| a.modal = false);
    settle(&mut rt);
    click_el(&mut rt, "file-btn");
    assert!(rt.state.menu.is_open());
    rt.button_down(440.0, 320.0, PointerButton::Middle);
    rt.button_up(440.0, 320.0, PointerButton::Middle);
    settle(&mut rt);
    assert!(!rt.state.menu.is_open());
    assert_eq!(rt.state.closes, 5);

    // 6. close_on_select(false) keeps menu open while running on_select; disabled item is a no-op.
    rt.update(|a, _| a.modal = true);
    settle(&mut rt);
    click_el(&mut rt, "file-btn");
    click_el(&mut rt, "wrap");
    assert!(rt.state.wrap);
    assert!(rt.state.menu.is_open());
    assert_eq!(rt.state.events.last().map(String::as_str), Some("wrap:true"));
    click_el(&mut rt, "dis");
    assert!(rt.state.menu.is_open());

    // 7. Picking an item with on_select closes MenuState BEFORE on_select (without calling on_close).
    let closes_before = rt.state.closes;
    click_el(&mut rt, "save");
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "file-menu"));
    assert_eq!(rt.state.events.last().map(String::as_str), Some("save:false"));
    assert_eq!(rt.state.closes, closes_before);

    // 8. Picking an enabled item WITHOUT on_select still closes MenuState.
    click_el(&mut rt, "file-btn");
    assert!(rt.state.menu.is_open());
    click_el(&mut rt, "noop");
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "file-menu"));

    // 9. Mnemonic activation honors close_on_select(false) and closes even without on_select.
    click_el(&mut rt, "file-btn");
    rt.update(|_, tx| tx.set_keyboard_cues(true));
    settle(&mut rt);
    press_key(&mut rt, Key::Text("w".into()));
    assert!(!rt.state.wrap);
    assert!(rt.state.menu.is_open());
    assert!(rt.keyboard_cues());
    press_key(&mut rt, Key::Text("n".into()));
    assert!(!rt.state.menu.is_open());
    assert!(!rt.keyboard_cues());
}

#[test]
fn nested_submenu_entries_hydration_composition_and_close_on_select() {
    #[derive(Default)]
    struct App {
        menu: MenuState,
        pin_export: bool,
        sub_log: Vec<(String, bool, Vec<String>)>,
        picked: Vec<(String, bool, Vec<String>)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let deep = vec![
            MenuEntry::item(
                MenuItem::new("SVG").key("svg").on_select(|a: &mut App| {
                    a.picked.push((
                        "svg".into(),
                        a.menu.is_open(),
                        a.menu.open_submenu_path().to_vec(),
                    ));
                }),
            ),
            MenuEntry::item(
                MenuItem::new("Keep Open")
                    .key("keep-sub")
                    .checked(s.pin_export)
                    .close_on_select(false)
                    .on_select(|a: &mut App| {
                        a.pin_export = !a.pin_export;
                        a.picked.push((
                            "keep-sub".into(),
                            a.menu.is_open(),
                            a.menu.open_submenu_path().to_vec(),
                        ));
                    }),
            ),
        ];
        let export_sub = vec![
            MenuEntry::item(MenuItem::new("PDF").key("pdf")),
            MenuEntry::item(
                MenuItem::new("More").key("more").submenu_entries(deep).on_submenu(
                    |a: &mut App, open| {
                        a.sub_log.push((
                            "more".into(),
                            open,
                            a.menu.open_submenu_path().to_vec(),
                        ));
                    },
                ),
            ),
        ];
        let share_sub = vec![MenuEntry::item(MenuItem::new("Mail").key("mail"))];
        let trigger = Menu::new("file")
            .trigger(Button::new("File").build(&k).key("file-btn"))
            .open_state(&s.menu, |a: &mut App| &mut a.menu)
            .item(
                MenuItem::new("Export").key("export").submenu_entries(export_sub).on_submenu(
                    |a: &mut App, open| {
                        a.sub_log.push((
                            "export".into(),
                            open,
                            a.menu.open_submenu_path().to_vec(),
                        ));
                    },
                ),
            )
            .item(MenuItem::new("Share").key("share").submenu_entries(share_sub))
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (720.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Open root -> Export -> More (2 nested levels).
    click_el(&mut rt, "file-btn");
    click_el(&mut rt, "export");
    assert_eq!(rt.state.menu.open_submenu_path(), ["export"]);
    assert!(has_el(&rt, "export-sub-menu"));
    assert_eq!(rt.state.sub_log.last(), Some(&("export".into(), true, vec!["export".into()])));

    click_el(&mut rt, "more");
    assert_eq!(rt.state.menu.open_submenu_path(), ["export", "more"]);
    assert!(has_el(&rt, "more-sub-menu"));
    assert_eq!(
        rt.state.sub_log.last(),
        Some(&("more".into(), true, vec!["export".into(), "more".into()]))
    );

    // close_on_select(false) inside a nested submenu keeps both MenuState and submenus open.
    click_el(&mut rt, "keep-sub");
    assert!(rt.state.pin_export);
    assert!(rt.state.menu.is_open());
    assert_eq!(rt.state.menu.open_submenu_path(), ["export", "more"]);
    assert!(has_el(&rt, "export-sub-menu") && has_el(&rt, "more-sub-menu"));

    // Picking a regular nested item closes submenus + MenuState BEFORE on_select runs.
    click_el(&mut rt, "svg");
    assert!(!rt.state.menu.is_open());
    assert!(rt.state.menu.open_submenu_path().is_empty());
    assert!(!has_el(&rt, "file-menu"));
    assert_eq!(rt.state.picked.last(), Some(&("svg".into(), false, Vec::new())));

    // Reopen -> Export -> More -> Escape inside More closes only More; clicking Share switches.
    click_el(&mut rt, "file-btn");
    click_el(&mut rt, "export");
    click_el(&mut rt, "more");
    assert_eq!(rt.state.menu.open_submenu_path(), ["export", "more"]);
    rt.update(|_, tx| tx.focus("svg", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.menu.is_open());
    assert_eq!(rt.state.menu.open_submenu_path(), ["export"]);
    assert!(!has_el(&rt, "more-sub-menu"));
    assert!(has_el(&rt, "export-sub-menu"));

    click_el(&mut rt, "share");
    assert_eq!(rt.state.menu.open_submenu_path(), ["share"]);
    assert!(!has_el(&rt, "export-sub-menu"));
    assert!(has_el(&rt, "share-sub-menu"));

    // Root Escape closes both Share and MenuState.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.menu.is_open());
    assert!(rt.state.menu.open_submenu_path().is_empty());
}

#[test]
fn split_build_trigger_and_build_overlay_in_memo_with_open_state() {
    #[derive(Default)]
    struct App {
        menu: MenuState,
        picked: Vec<String>,
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let builds = s.memo_builds.clone();
        let snapshot = MenuState::with_open(s.menu.is_open());
        let kit_memo = k.clone();

        let panel = rune::memo("split-menu-panel", s.menu.is_open(), move || {
            builds.set(builds.get() + 1);
            let btn = Button::new("Actions").build(&kit_memo).key("split-btn");
            let trigger = Menu::new("split")
                .trigger(btn)
                .open_state(&snapshot, |a: &mut App| &mut a.menu)
                .build_trigger(&kit_memo);
            col().w(180.0).h(48.0).clip_soft(0.0).child(trigger)
        });

        let mut layer = Vec::new();
        Menu::new("split")
            .open_state(&s.menu, |a: &mut App| &mut a.menu)
            .item(MenuItem::new("Rename").key("rename").on_select(|a: &mut App| {
                a.picked.push("rename".into());
            }))
            .item(
                MenuItem::new("More").key("more").submenu_entries(vec![MenuEntry::item(
                    MenuItem::new("Archive").key("archive").on_select(|a: &mut App| {
                        a.picked.push("archive".into());
                    }),
                )]),
            )
            .build_overlay(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(panel), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (560.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.memo_builds.get(), 1);
    assert!(!has_el(&rt, "split-menu"));

    // Clicking memoized trigger toggles MenuState and mounts the root overlay.
    click_el(&mut rt, "split-btn");
    assert!(rt.state.menu.is_open());
    assert!(has_el(&rt, "split-menu"));
    let builds_while_open = rt.state.memo_builds.get();

    // Navigating submenus does not invalidate the memoized trigger keyed on is_open().
    click_el(&mut rt, "more");
    assert_eq!(rt.state.menu.open_submenu_path(), ["more"]);
    assert!(has_el(&rt, "more-sub-menu"));
    assert_eq!(rt.state.memo_builds.get(), builds_while_open);

    // Picking a submenu item closes both submenu and MenuState.
    click_el(&mut rt, "archive");
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "split-menu"));
    assert_eq!(rt.state.picked, ["archive"]);
}

#[test]
fn open_vs_open_state_precedence_lens_call_order_and_disabled_triggers() {
    #[derive(Default)]
    struct App {
        a: MenuState,
        b: MenuState,
        c: MenuState,
        order_log: Vec<String>,
        disabled_state: MenuState,
        aria_disabled_state: MenuState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let lens_a: Lens<MenuState> = Rc::new(super::state::pin_lens(|st| &mut st.downcast::<App>().a));

        // open(true) followed by open_state_lens(&closed) -> open_state_lens wins (closed).
        let m_a = Menu::new("ma")
            .trigger(Button::new("A").build(&k).key("a-btn"))
            .on_toggle(|a: &mut App| a.order_log.push(format!("toggle-first:{}", a.a.is_open())))
            .on_close(|a: &mut App| a.order_log.push(format!("close-first:{}", a.a.is_open())))
            .open(true)
            .open_state_lens(&s.a, lens_a)
            .item(MenuItem::new("Go").key("a-go"))
            .build(&k, &mut layer);

        // open_state(&open) followed by open(false) -> open(false) wins (closed).
        let m_b = Menu::new("mb")
            .trigger(Button::new("B").build(&k).key("b-btn"))
            .open_state(&s.b, |a: &mut App| &mut a.b)
            .open(false)
            .item(MenuItem::new("Go").key("b-go"))
            .build(&k, &mut layer);

        // open_state(&open) followed by open(true) -> open(true) wins and clears state_lens.
        let m_c = Menu::new("mc")
            .trigger(Button::new("C").build(&k).key("c-btn"))
            .open_state(&s.c, |a: &mut App| &mut a.c)
            .open(true)
            .item(MenuItem::new("NoMut").key("c-item"))
            .build(&k, &mut layer);

        // Disabled and aria_disabled triggers must not toggle MenuState.
        let m_dis = Menu::new("mdis")
            .trigger(Button::new("Dis").disabled(true).build(&k).key("dis-btn"))
            .open_state(&s.disabled_state, |a: &mut App| &mut a.disabled_state)
            .item(MenuItem::new("Hidden").key("dis-item"))
            .build(&k, &mut layer);
        let m_aria = Menu::new("maria")
            .trigger(el().key("aria-btn").size(60.0, 24.0).focusable(true).aria_disabled(true))
            .open_state(&s.aria_disabled_state, |a: &mut App| &mut a.aria_disabled_state)
            .item(MenuItem::new("Hidden").key("aria-item"))
            .build(&k, &mut layer);

        root(
            row()
                .w_full()
                .h_full()
                .gap(8.0)
                .padding(16.0)
                .child(m_a)
                .child(m_b)
                .child(m_c)
                .child(m_dis)
                .child(m_aria),
            layer,
        )
    }

    let mut rt = Runtime::new(
        App { b: MenuState::with_open(true), c: MenuState::with_open(true), ..App::default() },
        view,
        (600.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Precedence checks.
    assert!(!has_el(&rt, "ma-menu"), "open_state_lens after open(true) wins");
    assert!(!has_el(&rt, "mb-menu"), "open(false) after open_state(open) wins");
    assert!(has_el(&rt, "mc-menu"), "open(true) after open_state(open) wins");

    // Clicking item in mc must leave s.c open because open(true) cleared state_lens.
    click_el(&mut rt, "c-item");
    assert!(rt.state.c.is_open(), "open(true) must clear state_lens so item pick does not close s.c");

    // on_toggle / on_close registered BEFORE open_state_lens still observe post-transition MenuState.
    click_el(&mut rt, "a-btn");
    assert!(rt.state.a.is_open());
    assert_eq!(rt.state.order_log, ["toggle-first:true"]);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.a.is_open());
    assert_eq!(rt.state.order_log, ["toggle-first:true", "close-first:false"]);

    // Disabled and aria_disabled triggers refuse pointer clicks and never open MenuState.
    click_el(&mut rt, "dis-btn");
    assert!(!rt.state.disabled_state.is_open());
    assert!(!has_el(&rt, "mdis-menu"));

    click_el(&mut rt, "aria-btn");
    assert!(!rt.state.aria_disabled_state.is_open());
    assert!(!has_el(&rt, "maria-menu"));
}

#[test]
fn dynamic_list_row_removal_closes_state_before_on_select() {
    struct Row {
        id: u32,
        name: &'static str,
        menu: MenuState,
    }

    struct App {
        rows: Vec<Row>,
        deleted: Vec<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut list = col().gap(6.0);
        for row_item in &s.rows {
            let id = row_item.id;
            let trigger = Menu::new(format!("row-{id}"))
                .trigger(Button::new(row_item.name).build(&k).key(format!("row-btn-{id}")))
                .open_state(&row_item.menu, move |a: &mut App| {
                    &mut a
                        .rows
                        .iter_mut()
                        .find(|r| r.id == id)
                        .expect("row must exist while MenuState closes before on_select")
                        .menu
                })
                .item(
                    MenuItem::new("Delete")
                        .key(format!("del-{id}"))
                        .on_select(move |a: &mut App| {
                            a.deleted.push(id);
                            a.rows.retain(|r| r.id != id);
                        }),
                )
                .build(&k, &mut layer);
            list = list.child(trigger);
        }
        root(col().w_full().h_full().padding(16.0).child(list), layer)
    }

    let mut rt = Runtime::new(
        App {
            rows: vec![
                Row { id: 1, name: "Alpha", menu: MenuState::new() },
                Row { id: 2, name: "Beta", menu: MenuState::new() },
                Row { id: 3, name: "Gamma", menu: MenuState::new() },
            ],
            deleted: Vec::new(),
        },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Open row 2's menu and delete row 2 in on_select: must close MenuState before removal.
    click_el(&mut rt, "row-btn-2");
    assert!(rt.state.rows[1].menu.is_open());
    assert!(has_el(&rt, "row-2-menu"));
    click_el(&mut rt, "del-2");
    assert_eq!(rt.state.deleted, [2]);
    assert_eq!(rt.state.rows.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 3]);
    assert!(!has_el(&rt, "row-2-menu"));
}

#[test]
fn live_only_in_user_observers_does_not_suppress_menu_state_rebuilds() {
    #[derive(Default)]
    struct App {
        menu: MenuState,
        toggles: usize,
        closes: usize,
        picks: usize,
        sub_events: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(
            MenuItem::new("PDF")
                .key("live-pdf")
                .access_key('p')
                .on_select_tx(|a: &mut App, tx: &mut Tx| {
                    a.picks += 1;
                    tx.live_only();
                }),
        )];
        let trigger = Menu::new("live")
            .trigger(Button::new("Live").build(&k).key("live-btn"))
            .open_state(&s.menu, |a: &mut App| &mut a.menu)
            .on_toggle_tx(|a: &mut App, tx: &mut Tx| {
                a.toggles += 1;
                tx.live_only();
            })
            .on_close_tx(|a: &mut App, tx: &mut Tx| {
                a.closes += 1;
                tx.live_only();
            })
            .item(
                MenuItem::new("Save")
                    .key("live-save")
                    .access_key('s')
                    .on_select_tx(|a: &mut App, tx: &mut Tx| {
                        a.picks += 1;
                        tx.live_only();
                    }),
            )
            .item(
                MenuItem::new("Export")
                    .key("live-export")
                    .submenu_entries(sub)
                    .on_submenu_tx(|a: &mut App, _open: bool, tx: &mut Tx| {
                        a.sub_events += 1;
                        tx.live_only();
                    }),
            )
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (640.0, 360.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);

    // 1. Trigger toggle with live_only() observer still mounts the menu.
    click_el(&mut rt, "live-btn");
    assert!(rt.state.menu.is_open());
    assert!(has_el(&rt, "live-menu"), "on_toggle_tx calling live_only must not skip mount");
    assert_eq!(rt.state.toggles, 1);

    // 2. Submenu open with live_only() observer still mounts the submenu.
    click_el(&mut rt, "live-export");
    assert_eq!(rt.state.menu.open_submenu_path(), ["live-export"]);
    assert!(has_el(&rt, "live-export-sub-menu"), "on_submenu_tx calling live_only must not skip mount");
    assert_eq!(rt.state.sub_events, 1);

    // 3. Item pick with live_only() observer still unmounts the menu and submenu.
    click_el(&mut rt, "live-pdf");
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "live-menu"), "on_select_tx calling live_only must not skip unmount");
    assert!(!has_el(&rt, "live-export-sub-menu"));
    assert_eq!(rt.state.picks, 1);

    // 4. Mnemonic pick with live_only() observer still unmounts the menu.
    click_el(&mut rt, "live-btn");
    assert!(has_el(&rt, "live-menu"));
    press_key(&mut rt, Key::Text("s".into()));
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "live-menu"), "mnemonic on_select_tx calling live_only must not skip unmount");
    assert_eq!(rt.state.picks, 2);

    // 5. Escape dismiss with live_only() observer still unmounts the menu.
    click_el(&mut rt, "live-btn");
    assert!(has_el(&rt, "live-menu"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.menu.is_open());
    assert!(!has_el(&rt, "live-menu"), "on_close_tx calling live_only must not skip unmount");
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn deep_menu_entry_drop_and_walkers_do_not_overflow_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let depth = 10_000usize;
            let mut entry = MenuEntry::item(MenuItem::new("leaf").key("leaf"));
            for _ in 0..depth {
                entry = MenuEntry::item(
                    MenuItem::new("sub").key("s").submenu(vec![entry], true),
                );
            }
            let entries = vec![entry];
            let mut closers = Vec::new();
            super::wiring::open_submenus(&entries, &mut closers);
            assert!(closers.is_empty());
            let keys = super::state::open_menu_surface_keys("root", &entries);
            assert_eq!(keys.len(), depth + 1);
            drop(entries);
        })
        .unwrap();
    handle.join().unwrap();
}
