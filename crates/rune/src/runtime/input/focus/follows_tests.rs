//! Headless tests for roving `focus_group` auto-activation and [`El::no_focus_follows`] opt-out
//! (group-level WAI-ARIA manual activation, trailing non-tab/non-radio stops, and per-item
//! opt-out inside `focus_follows` groups).

use super::Node;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    send_key(rt, key, Mods::default());
}

fn repeat<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.repeat_key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn tab_el(key: &'static str, label: &'static str, selected: bool) -> El {
    el().key(key)
        .role("tab")
        .label(label)
        .size(60.0, 28.0)
        .focusable(true)
        .focus_selected(selected)
}

fn radio_el(key: &'static str, label: &'static str, selected: bool) -> El {
    el().key(key)
        .role("radio")
        .label(label)
        .size(60.0, 28.0)
        .focusable(true)
        .focus_selected(selected)
}

#[test]
fn default_tab_and_radio_groups_preserve_auto_activation() {
    #[derive(Default)]
    struct State {
        tab: usize,
        radio: usize,
        tab_presses: Vec<usize>,
        radio_presses: Vec<usize>,
    }

    const TAB_LABELS: [&str; 3] = ["Alpha", "Beta", "Gamma"];
    const RADIO_LABELS: [&str; 3] = ["Small", "Medium", "Large"];

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 160.0)
            .child(
                row().key("tabs").role("tablist").focus_group().children(
                    TAB_LABELS.iter().enumerate().map(|(i, label)| {
                        tab_el(label, label, s.tab == i).on_press(move |s: &mut State| {
                            s.tab = i;
                            s.tab_presses.push(i);
                        })
                    }),
                ),
            )
            .child(
                row().key("radios").role("radiogroup").focus_group().children(
                    RADIO_LABELS.iter().enumerate().map(|(i, label)| {
                        radio_el(label, label, s.radio == i).on_press(move |s: &mut State| {
                            s.radio = i;
                            s.radio_presses.push(i);
                        })
                    }),
                ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Tab enters the selected tab; Right, End, Home and type-select auto-activate by default.
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("Alpha"));
    assert!(rt.state.tab_presses.is_empty());

    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("Beta"));
    assert_eq!(rt.state.tab, 1);

    press(&mut rt, Key::End);
    assert_eq!(focused_key(&rt).as_deref(), Some("Gamma"));
    assert_eq!(rt.state.tab, 2);

    press(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("Alpha"));
    assert_eq!(rt.state.tab, 0);

    press(&mut rt, Key::Text("b".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("Beta"));
    assert_eq!(rt.state.tab, 1);
    assert_eq!(rt.state.tab_presses, [1, 2, 0, 1]);

    // Next Tab enters the radiogroup; arrows still auto-activate radio items by default.
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("Small"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("Medium"));
    assert_eq!(rt.state.radio, 1);
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("Large"));
    assert_eq!(rt.state.radio, 2);
    assert_eq!(rt.state.radio_presses, [1, 2]);
}

#[test]
fn manual_activation_tablist_moves_focus_without_pressing_until_enter_or_space() {
    #[derive(Default)]
    struct State {
        active: usize,
        presses: Vec<&'static str>,
        default_presses: usize,
    }

    const LABELS: [&str; 3] = ["Alpha", "Beta", "Gamma"];

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 140.0)
            .child(
                row().key("tabs")
                    .role("tablist")
                    .focus_group()
                    .no_focus_follows()
                    .children(LABELS.iter().enumerate().map(|(i, label)| {
                        tab_el(label, label, s.active == i).on_press(move |s: &mut State| {
                            s.active = i;
                            s.presses.push(label);
                        })
                    }))
                    .child(tab_el("Passive", "Passive", false)),
            )
            .child(
                el().key("ok")
                    .role("button")
                    .label("OK")
                    .size(60.0, 28.0)
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut State| s.default_presses += 1),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("Alpha"));

    // Left, Right, Home, End, and type-select move roving focus without firing on_press.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("Beta"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("Gamma"));
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("Beta"));
    press(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("Alpha"));
    press(&mut rt, Key::Text("g".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("Gamma"));
    assert!(rt.state.presses.is_empty(), "manual tablist must not press on roving moves");
    assert_eq!(rt.state.active, 0);

    // Enter activates the focused manual tab ahead of default_button; repeats and modified Enter do not.
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.active, 2);
    assert_eq!(rt.state.presses, ["Gamma"]);
    assert_eq!(rt.state.default_presses, 0);

    repeat(&mut rt, Key::Enter);
    send_key(&mut rt, Key::Enter, Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.presses, ["Gamma"]);
    assert_eq!(rt.state.default_presses, 0);

    // Space also activates the focused manual tab.
    press(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("Beta"));
    assert_eq!(rt.state.presses, ["Gamma"]);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.active, 1);
    assert_eq!(rt.state.presses, ["Gamma", "Beta"]);

    // App-driven selection changes do not hijack focus in a manual-activation group.
    rt.update(|s, _| s.active = 0);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("Beta"));

    // A manual tab without on_press does not swallow Enter away from default_button.
    press(&mut rt, Key::End);
    assert_eq!(focused_key(&rt).as_deref(), Some("Passive"));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.default_presses, 1);
}

#[test]
fn manual_activation_radiogroup_moves_focus_without_pressing_until_space() {
    #[derive(Default)]
    struct State {
        selected: usize,
        presses: Vec<usize>,
        default_presses: usize,
    }

    const LABELS: [&str; 3] = ["One", "Two", "Three"];

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 140.0)
            .child(
                row().key("radios")
                    .role("radiogroup")
                    .focus_group()
                    .no_focus_follows()
                    .children(LABELS.iter().enumerate().map(|(i, label)| {
                        radio_el(label, label, s.selected == i).on_press(move |s: &mut State| {
                            s.selected = i;
                            s.presses.push(i);
                        })
                    })),
            )
            .child(
                el().key("submit")
                    .role("button")
                    .label("Submit")
                    .size(60.0, 28.0)
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut State| s.default_presses += 1),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("One"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("Two"));
    press(&mut rt, Key::End);
    assert_eq!(focused_key(&rt).as_deref(), Some("Three"));
    press(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("One"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("Two"));
    assert!(rt.state.presses.is_empty(), "manual radiogroup must not press on arrows/Home/End");

    // Space activates the focused radio; Return still reaches default_button per WAI-ARIA/AppKit.
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.selected, 1);
    assert_eq!(rt.state.presses, [1]);

    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.default_presses, 1);
    assert_eq!(rt.state.presses, [1]);
}

#[test]
fn trailing_menu_button_in_tab_strip_never_opens_on_arrow_keys() {
    #[derive(Default)]
    struct State {
        active: usize,
        menu_opens: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 100.0).child(
            row().key("strip")
                .role("tablist")
                .focus_group()
                .child(
                    tab_el("tab-a", "Files", s.active == 0)
                        .on_press(|s: &mut State| s.active = 0),
                )
                .child(
                    tab_el("tab-b", "Search", s.active == 1)
                        .on_press(|s: &mut State| s.active = 1),
                )
                .child(
                    el().key("overflow")
                        .role("button")
                        .label("More tabs")
                        .size(40.0, 28.0)
                        .focusable(true)
                        .on_press(|s: &mut State| s.menu_opens += 1),
                ),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-a"));

    // Right onto a tab auto-activates the tab.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-b"));
    assert_eq!(rt.state.active, 1);
    assert_eq!(rt.state.menu_opens, 0);

    // Right (and End) onto the trailing menu button moves focus without opening the menu.
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("overflow"));
    assert_eq!(rt.state.menu_opens, 0, "Right arrow must never open trailing menu button");

    press(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-a"));
    assert_eq!(rt.state.active, 0);

    press(&mut rt, Key::End);
    assert_eq!(focused_key(&rt).as_deref(), Some("overflow"));
    assert_eq!(rt.state.menu_opens, 0, "End key must never open trailing menu button");

    // Space explicitly opens the overflow menu.
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.menu_opens, 1);
}

#[test]
fn per_item_no_focus_follows_opts_out_inside_focus_follows_group_and_default_tablist() {
    #[derive(Default)]
    struct State {
        row: usize,
        menu_opens: usize,
        tab: usize,
        opted_out_tab_presses: usize,
        tick: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0)
            .child(
                col().key("source-list")
                    .role("list")
                    .focus_group()
                    .focus_follows()
                    .child(
                        el().key("row0")
                            .role("button")
                            .size(120.0, 24.0)
                            .focusable(true)
                            .focus_selected(s.row == 0)
                            .on_press(|s: &mut State| s.row = 0),
                    )
                    .child(
                        el().key("row1")
                            .role("button")
                            .size(120.0, 24.0)
                            .focusable(true)
                            .focus_selected(s.row == 1)
                            .on_press(|s: &mut State| s.row = 1),
                    )
                    .child(
                        el().key("list-overflow")
                            .role("button")
                            .size(120.0, 24.0)
                            .focusable(true)
                            .no_focus_follows()
                            .on_press(|s: &mut State| s.menu_opens += 1),
                    ),
            )
            .child(
                row().key("mixed-tabs")
                    .role("tablist")
                    .focus_group()
                    .child(
                        tab_el("auto-tab", "Auto", s.tab == 0)
                            .on_press(|s: &mut State| s.tab = 0),
                    )
                    .child(
                        tab_el("manual-tab", "Manual", s.tab == 1)
                            .no_focus_follows()
                            .on_press(|s: &mut State| {
                                s.tab = 1;
                                s.opted_out_tab_presses += 1;
                            }),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Source list with focus_follows(): row1 auto-selects, list-overflow opts out via no_focus_follows().
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("row1"));
    assert_eq!(rt.state.row, 1);

    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("list-overflow"));
    assert_eq!(rt.state.menu_opens, 0, "per-item no_focus_follows skips focus_follows auto-press");

    // An unrelated commit must not let sync_follows yank focus off the opted-out stop.
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("list-overflow"),
        "sync_follows must leave focus on a per-item opted-out stop"
    );

    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.menu_opens, 1);

    // Default tablist with one per-item opted-out tab: arrow focuses without pressing; Enter activates.
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("auto-tab"));
    press(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("manual-tab"));
    assert_eq!(rt.state.opted_out_tab_presses, 0);
    assert_eq!(rt.state.tab, 0);

    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.opted_out_tab_presses, 1);
    assert_eq!(rt.state.tab, 1);
}

#[test]
fn sync_follows_does_not_pull_focus_onto_opted_out_selected_item() {
    #[derive(Default)]
    struct State {
        selected: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 120.0).child(
            col().key("source-list")
                .role("list")
                .focus_group()
                .focus_follows()
                .child(
                    el().key("row0")
                        .role("button")
                        .size(120.0, 24.0)
                        .focusable(true)
                        .focus_selected(s.selected == 0)
                        .on_press(|s: &mut State| s.selected = 0),
                )
                .child(
                    el().key("row1")
                        .role("button")
                        .size(120.0, 24.0)
                        .focusable(true)
                        .focus_selected(s.selected == 1)
                        .on_press(|s: &mut State| s.selected = 1),
                )
                .child(
                    el().key("opted-out")
                        .role("button")
                        .size(120.0, 24.0)
                        .focusable(true)
                        .focus_selected(s.selected == 2)
                        .no_focus_follows()
                        .on_press(|s: &mut State| s.selected = 2),
                ),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));

    // Programmatically selecting a normal sibling moves focus to it.
    rt.update(|s, _| s.selected = 1);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row1"));

    // Programmatically selecting an opted-out item must not pull focus onto it.
    rt.update(|s, _| s.selected = 2);
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("row1"),
        "sync_follows must not pull focus onto a destination with no_focus_follows()"
    );

    // Selecting a normal sibling afterward still syncs focus as expected.
    rt.update(|s, _| s.selected = 0);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));
}

#[test]
fn focus_follows_override_order_and_size_invariants() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 120, "Node must remain <= 120 bytes");
    }
    assert!(
        std::mem::size_of::<El>() <= 160 && std::mem::size_of::<Node>() <= 120,
        "El ({}) and Node ({}) must stay within 64-bit size budgets",
        std::mem::size_of::<El>(),
        std::mem::size_of::<Node>(),
    );

    let bare = el();
    assert!(bare.cold.focus.is_empty(), "bare El must keep FocusSpec unallocated");
    assert_eq!(bare.cold.focus.follows, crate::el::FocusFollows::Default);

    let manual = el().focus_follows().no_focus_follows();
    assert_eq!(manual.cold.focus.follows, crate::el::FocusFollows::Never);

    let restored = el().no_focus_follows().focus_follows();
    assert_eq!(restored.cold.focus.follows, crate::el::FocusFollows::Always);

    // Toggling no_focus_follows dynamically invalidates the retained node epoch.
    fn view(manual: &bool, _: &mut Cx<bool>) -> El {
        let mut list = row().key("tabs").role("tablist").focus_group();
        if *manual {
            list = list.no_focus_follows();
        }
        col().size(200.0, 60.0).child(list.child(tab_el("t0", "Zero", true)))
    }

    let mut rt = Runtime::new(false, view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let epoch_of = |rt: &Runtime<bool>| -> u32 {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("tabs"))
            .map(|n| n.epoch)
            .expect("tabs node")
    };
    let ep0 = epoch_of(&rt);
    rt.update(|manual, _| *manual = true);
    rt.frame(0.0);
    assert_ne!(ep0, epoch_of(&rt), "toggling no_focus_follows must invalidate retained epoch");
}