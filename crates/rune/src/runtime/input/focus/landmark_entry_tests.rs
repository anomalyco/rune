//! Tests for [`El::landmark_entry`]: preferred initial focus target for `F6` / `Shift+F6`
//! landmark cycling, priority over first Tab stop, fallback when disabled/inert/hidden/removed,
//! roving [`El::focus_group`] support, and nested-landmark isolation.

use crate::edit::TextEdit;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, col, el, text_input};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn f6<S: 'static>(rt: &mut Runtime<S>) {
    send_key(rt, Key::Function(6), Mods::default());
}

fn shift_f6<S: 'static>(rt: &mut Runtime<S>) {
    send_key(rt, Key::Function(6), Mods { shift: true, ..Mods::default() });
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    send_key(rt, Key::Tab, Mods { shift: true, ..Mods::default() });
}

fn btn(key: &'static str) -> El {
    el().key(key).role("button").label(key).size(80.0, 24.0).focusable(true)
}

#[test]
fn f6_enters_designated_landmark_entry_first_then_remembers_last_focused() {
    #[derive(Default)]
    struct State {
        composer: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0)
            .child(
                col().key("nav").role("navigation").size(300.0, 90.0)
                    .child(btn("nav-top"))
                    .child(btn("nav-primary").landmark_entry()),
            )
            .child(
                col().key("main").role("main").size(300.0, 120.0)
                    .child(btn("toolbar-btn"))
                    .child(
                        text_input(&s.composer, TextStyle::new(14.0, 400.0))
                            .key("composer")
                            .size(220.0, 28.0)
                            .on_edit(|s: &mut State| &mut s.composer)
                            .landmark_entry(),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // First F6 visit into navigation lands on its designated entry control, skipping nav-top.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-primary"));

    // First F6 visit into main lands on the bottom composer input, skipping toolbar-btn.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    assert!(rt.state.composer.focused, "composer TextEdit must become focused on F6 entry");

    // Move focus to toolbar-btn inside main so main remembers toolbar-btn.
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("toolbar-btn"));

    // Cycle out to navigation and back to main: last-focused control wins over landmark_entry.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-primary"));

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("toolbar-btn"));

    // Shift+F6 returns to navigation's remembered control as well.
    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-primary"));
}

#[test]
fn shift_f6_from_unfocused_enters_last_landmark_on_designated_entry() {
    #[derive(Default)]
    struct State {
        composer: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0)
            .child(
                col().key("nav").role("navigation").size(300.0, 80.0)
                    .child(btn("nav-a")),
            )
            .child(
                col().key("main").role("main").size(300.0, 120.0)
                    .child(btn("toolbar-btn"))
                    .child(
                        text_input(&s.composer, TextStyle::new(14.0, 400.0))
                            .key("composer")
                            .size(220.0, 28.0)
                            .on_edit(|s: &mut State| &mut s.composer)
                            .landmark_entry(),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-a"));
}

#[test]
fn landmark_entry_disabled_inert_hidden_or_removed_falls_back_to_first_tab_stop() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EntryMode {
        Enabled,
        Disabled,
        Inert,
        Hidden,
        Invisible,
        Removed,
    }

    struct State {
        composer: TextEdit,
        entry_mode: EntryMode,
        toolbar_disabled: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut main = col().key("main").role("main").size(300.0, 140.0)
            .child(btn("toolbar-1").disabled(s.toolbar_disabled))
            .child(btn("toolbar-2"));
        if s.entry_mode != EntryMode::Removed {
            let mut input = text_input(&s.composer, TextStyle::new(14.0, 400.0))
                .key("composer")
                .size(220.0, 28.0)
                .on_edit(|s: &mut State| &mut s.composer)
                .landmark_entry();
            input = match s.entry_mode {
                EntryMode::Enabled => input,
                EntryMode::Disabled => input.disabled(true),
                EntryMode::Inert => input.inert(),
                EntryMode::Hidden => input.hidden(true),
                EntryMode::Invisible => input.opacity(0.0),
                EntryMode::Removed => input,
            };
            main = main.child(input);
        }
        col().size(320.0, 260.0)
            .child(col().key("nav").role("navigation").size(300.0, 80.0).child(btn("nav-btn")))
            .child(main)
    }

    // 1. Disabled, inert, hidden, and zero-opacity entry controls all fall back to first Tab stop.
    for mode in [EntryMode::Disabled, EntryMode::Inert, EntryMode::Hidden, EntryMode::Invisible] {
        let mut rt = Runtime::new(
            State { composer: TextEdit::default(), entry_mode: mode, toolbar_disabled: false },
            view,
            (320.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        shift_f6(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("toolbar-1"));
    }

    // 2. When remembered control (toolbar-1) becomes disabled, F6 falls back to live landmark_entry
    //    (composer) before falling back to toolbar-2.
    let mut rt = Runtime::new(
        State { composer: TextEdit::default(), entry_mode: EntryMode::Enabled, toolbar_disabled: false },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    rt.update(|_, tx| tx.focus("toolbar-1", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("toolbar-1"));

    // Leave main to nav, disable remembered toolbar-1, return to main: composer (priority 2) wins.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));
    rt.update(|s, _| s.toolbar_disabled = true);
    rt.frame(0.0);
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Leave main to nav, remove composer (both remembered and landmark_entry): falls back to toolbar-2.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));
    rt.update(|s, _| s.entry_mode = EntryMode::Removed);
    rt.frame(0.0);
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("toolbar-2"));
}

#[test]
fn landmark_entry_on_focus_group_enters_selected_row_and_remembers_roved_row() {
    #[derive(Default)]
    struct State {
        row2_disabled: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 260.0)
            .child(
                col().key("nav").role("navigation").size(300.0, 140.0)
                    .child(btn("filter-btn"))
                    .child(
                        col().key("list").role("list").size(260.0, 96.0)
                            .focus_group()
                            .landmark_entry()
                            .child(btn("row-0"))
                            .child(btn("row-1").focus_selected(true))
                            .child(btn("row-2").disabled(s.row2_disabled)),
                    ),
            )
            .child(
                col().key("main").role("main").size(300.0, 80.0)
                    .child(btn("main-btn")),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // First F6 into navigation lands on the focus_group's selected row, skipping filter-btn.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-1"));

    // Arrow down inside the focus_group to row-2, leave to main, then return: remembers row-2.
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("row-2"));

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-btn"));

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-2"));

    // Disable remembered row-2 while in main: returning lands on selected row-1 via landmark_entry.
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-btn"));
    rt.update(|s, _| s.row2_disabled = true);
    rt.frame(0.0);
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("row-1"));
}

#[test]
fn nested_landmark_entry_does_not_claim_enclosing_landmark() {
    #[derive(Default)]
    struct State {
        main_has_entry: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut main_bottom = btn("main-bottom");
        if s.main_has_entry {
            main_bottom = main_bottom.landmark_entry();
        }
        col().size(320.0, 240.0).child(
            col().key("main").role("main").size(300.0, 200.0)
                .child(btn("main-top"))
                .child(
                    col().key("search").role("search").size(260.0, 80.0)
                        .child(btn("search-clear"))
                        .child(btn("search-input").landmark_entry()),
                )
                .child(main_bottom),
        )
    }

    // Without its own landmark_entry, main uses main-top and does not steal search-input.
    let mut rt = Runtime::new(State { main_has_entry: false }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-top"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-top"));

    // With main-bottom marked landmark_entry, main enters on main-bottom while search enters on search-input.
    let mut rt = Runtime::new(State { main_has_entry: true }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-bottom"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
}

#[test]
fn nested_landmark_before_outer_tab_stop_falls_back_to_outer_own_button() {
    struct State {
        outer_has_own_button: bool,
        outer_has_disabled_entry: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut main = col().key("main").role("main").size(300.0, 200.0)
            .child(
                col().key("search").role("search").size(260.0, 80.0)
                    .child(btn("search-clear"))
                    .child(btn("search-input").landmark_entry()),
            );
        if s.outer_has_own_button {
            main = main.child(btn("main-btn"));
        }
        if s.outer_has_disabled_entry {
            main = main.child(btn("main-entry").disabled(true).landmark_entry());
        }
        col().size(320.0, 240.0).child(main)
    }

    // 1. Nested search landmark appears before outer main's own button: F6 into main lands on
    //    main-btn (nearest-landmark ownership), not on search's Tab stop.
    let mut rt = Runtime::new(
        State { outer_has_own_button: true, outer_has_disabled_entry: false },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-btn"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-btn"));

    // Shift+F6 from unfocused enters nested search first, then outer main's own button.
    let mut rt = Runtime::new(
        State { outer_has_own_button: true, outer_has_disabled_entry: false },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-btn"));

    // 2. When outer's own landmark_entry is disabled, fallback still picks outer's own button.
    let mut rt = Runtime::new(
        State { outer_has_own_button: true, outer_has_disabled_entry: true },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("main-btn"));

    // 3. When outer has no owned focusables or entry controls of its own, F6 skips the wrapper
    //    landmark and enters the nested search landmark via its designated entry (never landing on
    //    search-clear).
    let mut rt = Runtime::new(
        State { outer_has_own_button: false, outer_has_disabled_entry: false },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
}

#[test]
fn wrapper_landmark_with_no_owned_controls_is_skipped_by_f6() {
    struct State {
        search_has_entry: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut search_input = btn("search-input");
        if s.search_has_entry {
            search_input = search_input.landmark_entry();
        }
        col().size(320.0, 320.0)
            .child(
                col().key("nav").role("navigation").size(300.0, 60.0)
                    .child(btn("nav-btn")),
            )
            .child(
                // Wrapper main landmark owns zero controls; only its nested search landmark does.
                col().key("main").role("main").size(300.0, 140.0).child(
                    col().key("search").role("search").size(260.0, 80.0)
                        .child(btn("search-clear"))
                        .child(search_input),
                ),
            )
            .child(
                col().key("aside").role("complementary").size(300.0, 60.0)
                    .child(btn("aside-btn")),
            )
    }

    // 1. With search-input designated as landmark_entry: F6 advances cleanly nav -> search-input
    //    -> aside -> nav in both directions without ever landing on search-clear.
    let mut rt = Runtime::new(
        State { search_has_entry: true },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("aside-btn"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));

    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("aside-btn"));
    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-input"));
    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));

    // 2. Without landmark_entry on search: F6 visits search-clear once per cycle in both
    //    directions instead of selecting search-clear twice for outer main + inner search.
    let mut rt = Runtime::new(
        State { search_has_entry: false },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-clear"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("aside-btn"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));

    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("aside-btn"));
    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("search-clear"));
    shift_f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("nav-btn"));
}

#[test]
fn landmark_entry_preserves_hot_sizes_updates_keep_epoch_and_respects_modal() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<super::Node>(), 144);
    }
    assert!(el().cold.focus.is_empty());

    #[derive(Default)]
    struct State {
        mark_second: bool,
        modal_open: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut second = btn("second");
        if s.mark_second {
            second = second.landmark_entry();
        }
        let mut root = col().size(320.0, 240.0)
            .child(
                col().key("main").role("main").size(300.0, 120.0)
                    .child(btn("first"))
                    .child(second),
            );
        if s.modal_open {
            root = root.child(
                col().key("dlg").role("dialog").label("Dialog").size(220.0, 100.0)
                    .modal_trap()
                    .child(btn("dlg-first"))
                    .child(btn("dlg-entry").landmark_entry()),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let epoch_of = |rt: &Runtime<State>, key: &str| -> u32 {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .map(|n| n.epoch)
            .unwrap_or_else(|| panic!("missing node '{key}'"))
    };

    let ep0 = epoch_of(&rt, "second");
    rt.update(|s, _| s.mark_second = true);
    rt.frame(0.0);
    let ep1 = epoch_of(&rt, "second");
    assert_ne!(ep0, ep1, "enabling landmark_entry must invalidate retained node epoch");

    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));

    // landmark_entry does not hijack modal initial focus (unlike autofocus), and F6 stays a no-op
    // inside a modal.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-first"));
    f6(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-first"));
}
