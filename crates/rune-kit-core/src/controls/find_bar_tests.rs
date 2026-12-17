use std::path::PathBuf;

use rune::{
    ClipboardContent, Color, Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, Tx, col, text,
};

use super::{FindBar, FindBarAppearance, format_status};
use crate::{Button, ControlSize, IconButton, IconButtonVariant, Kit, search::Fold};

fn key_ev(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn shift_key(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element with key {key:?}"))
}

fn find_el_path<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
}

fn click_el<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

#[test]
fn status_formatting_rules() {
    assert_eq!(format_status("abc", None, None), None);
    assert_eq!(format_status("", Some((None, 0)), None), None);
    assert_eq!(format_status("", Some((Some(0), 5)), None), None);
    assert_eq!(format_status(" ", Some((None, 0)), None), Some(("No matches".into(), true)));
    assert_eq!(format_status("rust", Some((None, 0)), None), Some(("No matches".into(), true)));
    assert_eq!(format_status("rust", Some((Some(2), 12)), None), Some(("3 of 12".into(), false)));
    assert_eq!(format_status("rust", Some((Some(99), 12)), None), Some(("12 of 12".into(), false)));
    assert_eq!(format_status("rust", Some((None, 12)), None), Some(("0 of 12".into(), false)));
    assert_eq!(
        format_status("", Some((None, 0)), Some("100+")),
        Some(("100+".into(), false)),
        "explicit status_text renders even when query is empty and never triggers danger tint"
    );
    assert_eq!(
        format_status("rust", Some((Some(0), 5)), Some("")),
        None,
        "empty status_text explicitly hides the readout"
    );
}

#[test]
fn a11y_roles_labels_status_and_options_slot() {
    struct S {
        query: TextEdit,
        active: Option<usize>,
        total: usize,
        case_sensitive: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let toggle = IconButton::new(k.glyph.check_small)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .label("Match case")
            .pressed(s.case_sensitive)
            .on_press(|s: &mut S| s.case_sensitive = !s.case_sensitive)
            .build(&k)
            .key("match-case");

        col()
            .padding(12.0)
            .gap(12.0)
            .child(
                FindBar::new(&s.query)
                    .label("Find in transcript")
                    .input_label("Transcript query")
                    .placeholder("Find…")
                    .matches(s.active, s.total)
                    .previous_shortcut("shift+enter")
                    .next_shortcut("enter")
                    .close_shortcut("escape")
                    .option(toggle)
                    .on_edit(|s: &mut S| &mut s.query)
                    .build(&k)
                    .key("find"),
            )
            .child(
                FindBar::new(&s.query)
                    .matches(s.active, s.total)
                    .previous_label("Older match")
                    .next_label("Newer match")
                    .close_label("Dismiss find")
                    .build(&k)
                    .key("custom"),
            )
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::new("needle"), active: Some(2), total: 12, case_sensitive: false },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let find = find_a11y(&tree, "find").expect("find landmark");
    assert_eq!(find["role"], "search");
    assert_eq!(find["name"], "Find in transcript");
    let input = find_a11y(find, "input").expect("inner input");
    assert_eq!(input["role"], "text-input");
    assert_eq!(input["name"], "Transcript query");
    let status = find_a11y(find, "status").expect("status node");
    assert_eq!(status["role"], "status");
    assert_eq!(status["name"], "3 of 12");
    assert!(has_state(status, "live-polite"));
    let prev = find_a11y(find, "prev").expect("prev button");
    let next = find_a11y(find, "next").expect("next button");
    let close = find_a11y(find, "close").expect("close button");
    assert_eq!((prev["role"].as_str(), prev["name"].as_str()), (Some("button"), Some("Previous match")));
    assert_eq!((next["role"].as_str(), next["name"].as_str()), (Some("button"), Some("Next match")));
    assert_eq!((close["role"].as_str(), close["name"].as_str()), (Some("button"), Some("Close")));
    assert!(!has_state(prev, "disabled") && !has_state(next, "disabled"));
    let mc = find_a11y(find, "match-case").expect("option toggle");
    assert_eq!((mc["role"].as_str(), mc["name"].as_str()), (Some("button"), Some("Match case")));

    let custom = find_a11y(&tree, "custom").expect("custom bar");
    assert_eq!(custom["name"], "Search");
    assert_eq!(find_a11y(custom, "prev").unwrap()["name"], "Older match");
    assert_eq!(find_a11y(custom, "next").unwrap()["name"], "Newer match");
    assert_eq!(find_a11y(custom, "close").unwrap()["name"], "Dismiss find");

    // Option toggle click works.
    click_el(&mut rt, "match-case");
    assert!(rt.state.case_sensitive);

    // Zero matches disables prev/next and shows "No matches".
    rt.update(|s, _| {
        s.active = None;
        s.total = 0;
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let find = find_a11y(&tree, "find").unwrap();
    assert_eq!(find_a11y(find, "status").unwrap()["name"], "No matches");
    assert!(has_state(find_a11y(find, "prev").unwrap(), "disabled"));
    assert!(has_state(find_a11y(find, "next").unwrap(), "disabled"));
    assert!(!has_state(find_a11y(find, "close").unwrap(), "disabled"));

    // Empty query hides the status readout.
    rt.update(|s, _| s.query.replace_text(""));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let find = find_a11y(&tree, "find").unwrap();
    assert!(find_a11y(find, "status").is_none());
}

#[test]
fn enter_shift_enter_step_and_swallow_matching_key_up() {
    struct S {
        query: TextEdit,
        steps: Vec<bool>,
        bar_ups: Vec<Key>,
        pane_ups: Vec<Key>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("pane")
            .padding(12.0)
            .on_key_up(|s: &mut S, ev, _| {
                s.pane_ups.push(ev.key.clone());
                true
            })
            .child(
                FindBar::new(&s.query)
                    .matches(Some(0), 4)
                    .on_edit(|s: &mut S| &mut s.query)
                    .on_step(|s: &mut S, forward, _| s.steps.push(forward))
                    .on_key_up(|s: &mut S, ev, _| {
                        s.bar_ups.push(ev.key.clone());
                        false
                    })
                    .build(&k)
                    .key("find"),
            )
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::new("a"), steps: Vec::new(), bar_ups: Vec::new(), pane_ups: Vec::new() },
        view,
        (500.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("find", false));
    rt.frame(0.0);

    // Enter steps forward and swallows its key-up before reaching the pane.
    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Enter));
    rt.frame(0.0);

    // Shift+Enter steps backward; releasing Shift before Enter still swallows Enter key-up.
    rt.key(shift_key(Key::Enter));
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Enter));
    rt.frame(0.0);

    // Held Enter repeats stepping.
    rt.repeat_key(key_ev(Key::Enter));
    rt.frame(0.0);

    // Cmd/Ctrl/Alt+Enter do not trigger on_step.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods { cmd: true, ..Mods::default() } });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods { ctrl: true, ..Mods::default() } });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(0.0);

    // Unrelated key-up passes through to pane when bar hook returns false.
    let _queued = rt.key_up(key_ev(Key::Text("a".into())));
    rt.frame(0.0);

    assert_eq!(rt.state.steps, vec![true, false, true]);
    assert_eq!(rt.state.bar_ups, vec![Key::Enter, Key::Enter, Key::Text("a".into())]);
    assert_eq!(rt.state.pane_ups, vec![Key::Text("a".into())]);
}

#[test]
fn on_enter_consume_vs_propagate_and_matching_key_up() {
    struct S {
        query: TextEdit,
        has_match: bool,
        enter_calls: Vec<bool>,
        step_calls: Vec<bool>,
        layer_enters: usize,
        pane_up_enters: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("viewer")
            .padding(12.0)
            .key_layer(|s: &mut S, ev, _| {
                if ev.key == Key::Enter {
                    s.layer_enters += 1;
                    return true;
                }
                false
            })
            .on_key_up(|s: &mut S, ev, _| {
                if ev.key == Key::Enter {
                    s.pane_up_enters += 1;
                    return true;
                }
                false
            })
            .child(
                FindBar::new(&s.query)
                    .matches(s.has_match.then_some(0), usize::from(s.has_match))
                    .on_edit(|s: &mut S| &mut s.query)
                    .on_step(|s: &mut S, forward, _| s.step_calls.push(forward))
                    .on_enter(|s: &mut S, forward, _| {
                        s.enter_calls.push(forward);
                        s.has_match
                    })
                    .build(&k)
                    .key("find"),
            )
    }

    let mut rt = Runtime::new(
        S {
            query: TextEdit::new("x"),
            has_match: true,
            enter_calls: Vec::new(),
            step_calls: Vec::new(),
            layer_enters: 0,
            pane_up_enters: 0,
        },
        view,
        (500.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("find", false));
    rt.frame(0.0);

    // Match present: on_enter consumes Enter and swallows key-up.
    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.enter_calls, vec![true]);
    assert_eq!(rt.state.layer_enters, 0);
    assert_eq!(rt.state.pane_up_enters, 0);

    // Clicking Next button still invokes on_step.
    click_el(&mut rt, "next");
    assert_eq!(rt.state.step_calls, vec![true]);

    // No match: on_enter returns false, so Enter down AND Enter key-up propagate.
    rt.update(|s, _| s.has_match = false);
    rt.frame(0.0);
    rt.key(shift_key(Key::Enter));
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.enter_calls, vec![true, false]);
    assert_eq!(rt.state.layer_enters, 1);
    assert_eq!(rt.state.pane_up_enters, 1);
}

#[test]
fn escape_closes_non_modally_and_button_enter_stays_on_button() {
    struct S {
        query: TextEdit,
        closes: usize,
        steps: Vec<bool>,
        pane_clicks: usize,
        pane_up_escapes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("pane")
            .padding(12.0)
            .gap(8.0)
            .on_key_up(|s: &mut S, ev, _| {
                if ev.key == Key::Escape {
                    s.pane_up_escapes += 1;
                    return true;
                }
                false
            })
            .child(
                FindBar::new(&s.query)
                    .matches(Some(0), 3)
                    .on_edit(|s: &mut S| &mut s.query)
                    .on_step(|s: &mut S, f, _| s.steps.push(f))
                    .on_close(|s: &mut S, tx| {
                        s.closes += 1;
                        tx.focus("pane-btn", false);
                    })
                    .build(&k)
                    .key("find"),
            )
            .child(
                Button::new("Pane action")
                    .on_press(|s: &mut S| s.pane_clicks += 1)
                    .build(&k)
                    .key("pane-btn"),
            )
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::new("hi"), closes: 0, steps: Vec::new(), pane_clicks: 0, pane_up_escapes: 0 },
        view,
        (500.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Non-modal: pane button stays clickable while FindBar is mounted.
    click_el(&mut rt, "pane-btn");
    assert_eq!(rt.state.pane_clicks, 1);

    // Escape in input closes once (repeats ignored), restores focus via on_close, swallows key-up.
    rt.update(|_, tx| tx.focus("find", false));
    rt.frame(0.0);
    rt.key(key_ev(Key::Escape));
    rt.repeat_key(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.closes, 1);
    assert!(find_el(&rt, "pane-btn").focused);
    let _queued = rt.key_up(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.pane_up_escapes, 0, "matching Escape key-up must not leak to pane");

    // Escape from a focused child button inside FindBar also calls on_close.
    rt.update(|_, tx| tx.focus("next", true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Escape));
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.closes, 2);
    assert_eq!(rt.state.pane_up_escapes, 0);

    // Enter on the focused Close button activates Close instead of stepping.
    rt.update(|_, tx| tx.focus("close", true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.closes, 3);
    assert!(rt.state.steps.is_empty());

    // When nothing is focused (at rest), unrelated Escape key-up is NOT swallowed by FindBar.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.pane_up_escapes, 1);
}

#[test]
fn ime_preedit_skips_enter_and_escape() {
    struct S {
        query: TextEdit,
        steps: usize,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        FindBar::new(&s.query)
            .matches(Some(0), 2)
            .on_edit(|s: &mut S| &mut s.query)
            .on_step(|s: &mut S, _, _| s.steps += 1)
            .on_close(|s: &mut S, _| s.closes += 1)
            .build(&k)
            .key("find")
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::default(), steps: 0, closes: 0 },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("find", false));
    rt.frame(0.0);

    rt.ime(Ime::Preedit("かな".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter));
    rt.key(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!((rt.state.steps, rt.state.closes), (0, 0));

    rt.ime(Ime::Commit("仮名".into()));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.steps, 1);
    assert_eq!(rt.state.query.text, "仮名");
}

#[test]
fn input_hooks_on_change_on_key_and_on_input_paste() {
    struct S {
        query: TextEdit,
        changes: usize,
        intercepted_f3: usize,
        rejected_file_pastes: usize,
        steps: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        FindBar::new(&s.query)
            .input_key("custom-query")
            .on_edit(|s: &mut S| &mut s.query)
            .on_change(|s: &mut S, _| s.changes += 1)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Function(3) {
                    s.intercepted_f3 += 1;
                    return true;
                }
                false
            })
            .on_input_paste(|s: &mut S, content, _| {
                if !content.files().is_empty() {
                    s.rejected_file_pastes += 1;
                    return true;
                }
                false
            })
            .on_step(|s: &mut S, _, _| s.steps += 1)
            .build(&k)
            .key("find")
    }

    let mut rt = Runtime::new(
        S {
            query: TextEdit::default(),
            changes: 0,
            intercepted_f3: 0,
            rejected_file_pastes: 0,
            steps: 0,
        },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("custom-query", false));
    rt.frame(0.0);

    rt.key(key_ev(Key::Text("r".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.query.text, "r");
    assert_eq!(rt.state.changes, 1);

    rt.key(key_ev(Key::Function(3)));
    rt.frame(0.0);
    assert_eq!(rt.state.intercepted_f3, 1);

    rt.paste_content(ClipboardContent::new("ignored").with_files([PathBuf::from("photo.png")]));
    rt.frame(0.0);
    assert_eq!(rt.state.rejected_file_pastes, 1);
    assert_eq!(rt.state.query.text, "r");

    rt.paste("ust");
    rt.frame(0.0);
    assert_eq!(rt.state.query.text, "rust");
    assert_eq!(rt.state.changes, 2);
}

#[test]
fn prev_and_next_buttons_keep_text_selection_and_input_focus() {
    struct S {
        query: TextEdit,
        steps: Vec<bool>,
        closed: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(16.0)
            .child(
                FindBar::new(&s.query)
                    .matches(Some(1), 5)
                    .on_edit(|s: &mut S| &mut s.query)
                    .on_step(|s: &mut S, forward, _| s.steps.push(forward))
                    .on_close(|s: &mut S, _| s.closed = true)
                    .build(&k)
                    .key("find"),
            )
            .child(
                text("Hello selectable transcript text")
                    .key("doc")
                    .font(k.ty.body)
                    .color(k.c.text_base)
                    .selectable(true),
            )
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::new("text"), steps: Vec::new(), closed: false },
        view,
        (520.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Drag across the selectable text to establish a selection.
    let doc = find_el(&rt, "doc").rect;
    let y = doc[1] + doc[3] * 0.5;
    rt.pointer_move(doc[0] + 2.0, y);
    rt.pointer_down(doc[0] + 2.0, y);
    rt.pointer_move(doc[0] + 120.0, y);
    rt.pointer_up(doc[0] + 120.0, y);
    rt.frame(0.0);
    let selected_before = rt.selected_text().expect("active text selection");
    assert!(!selected_before.is_empty());

    // Pressing Prev and Next keeps the active static text selection intact.
    click_el(&mut rt, "next");
    click_el(&mut rt, "prev");
    assert_eq!(rt.state.steps, vec![true, false]);
    assert_eq!(rt.selected_text().as_deref(), Some(selected_before.as_str()));

    // Focusing the search input replaces static selection; pressing Prev and Next keeps it focused.
    rt.update(|_, tx| tx.focus("find", false));
    rt.frame(0.0);
    assert!(find_el_path(&rt, "/input").focused);

    click_el(&mut rt, "next");
    click_el(&mut rt, "prev");
    assert_eq!(rt.state.steps, vec![true, false, true, false]);
    assert!(find_el_path(&rt, "/input").focused, "Prev/Next keep query input focused");

    click_el(&mut rt, "close");
    assert!(rt.state.closed);
}

#[test]
fn appearance_floating_inline_forced_colors_and_disabled() {
    struct S {
        query: TextEdit,
        forced: Option<Color>,
        steps: usize,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.forced = s.forced;
        col()
            .w(560.0)
            .gap(12.0)
            .child(
                FindBar::new(&s.query)
                    .appearance(FindBarAppearance::Floating)
                    .matches(Some(0), 2)
                    .build(&k)
                    .key("floating"),
            )
            .child(
                FindBar::new(&s.query)
                    .appearance(FindBarAppearance::Inline)
                    .matches(None, 0)
                    .build(&k)
                    .key("inline"),
            )
            .child(
                FindBar::new(&s.query)
                    .width(Some(420.0))
                    .show_search_icon(false)
                    .matches(Some(0), 2)
                    .disabled(true)
                    .on_edit(|s: &mut S| &mut s.query)
                    .on_step(|s: &mut S, _, _| s.steps += 1)
                    .on_close(|s: &mut S, _| s.closes += 1)
                    .build(&k)
                    .key("disabled"),
            )
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::new("q"), forced: None, steps: 0, closes: 0 },
        view,
        (560.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let floating = find_el(&rt, "floating");
    let inline = find_el(&rt, "inline");
    let disabled = find_el(&rt, "disabled");
    assert!((floating.rect[2] - 340.0).abs() < 0.5);
    assert!(floating.radius > 0.0);
    assert!((inline.rect[2] - 560.0).abs() < 0.5);
    assert_eq!(inline.radius, 0.0);
    assert!((disabled.rect[2] - 420.0).abs() < 0.5);

    // Disabled bar ignores clicks on next and close and marks controls disabled in a11y.
    let tree = rt.accessibility_json();
    let dis_node = find_a11y(&tree, "disabled").unwrap();
    assert!(has_state(find_a11y(dis_node, "input").unwrap(), "disabled"));
    assert!(has_state(find_a11y(dis_node, "prev").unwrap(), "disabled"));
    assert!(has_state(find_a11y(dis_node, "next").unwrap(), "disabled"));
    assert!(has_state(find_a11y(dis_node, "close").unwrap(), "disabled"));
    let next_r = find_el_path(&rt, "disabled/next").rect;
    rt.pointer_down(next_r[0] + next_r[2] * 0.5, next_r[1] + next_r[3] * 0.5);
    rt.pointer_up(next_r[0] + next_r[2] * 0.5, next_r[1] + next_r[3] * 0.5);
    let close_r = find_el_path(&rt, "disabled/close").rect;
    rt.pointer_down(close_r[0] + close_r[2] * 0.5, close_r[1] + close_r[3] * 0.5);
    rt.pointer_up(close_r[0] + close_r[2] * 0.5, close_r[1] + close_r[3] * 0.5);
    rt.frame(0.0);
    assert_eq!((rt.state.steps, rt.state.closes), (0, 0));

    // Forced-colors mode builds and borders cleanly.
    let highlight = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
    rt.update(move |s, _| s.forced = Some(highlight));
    rt.frame(0.0);
    assert!(find_el(&rt, "floating").border_color.is_some());
    assert!(find_el(&rt, "inline").border_color.is_some());
}

#[test]
fn pairs_with_search_fold() {
    const DOC: &str = "Xin chào Việt Nam, viet coffee, VIET tea";

    struct S {
        query: TextEdit,
        total: usize,
        active: Option<usize>,
    }

    fn recompute(s: &mut S) {
        let hits = Fold::default().find(DOC, &s.query.text);
        s.total = hits.len();
        s.active = (s.total > 0).then_some(0);
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        FindBar::new(&s.query)
            .matches(s.active, s.total)
            .on_edit(|s: &mut S| &mut s.query)
            .on_change(|s: &mut S, _| recompute(s))
            .on_step(|s: &mut S, forward, _| {
                if s.total == 0 {
                    return;
                }
                let cur = s.active.unwrap_or(0);
                s.active = Some(if forward {
                    (cur + 1) % s.total
                } else {
                    (cur + s.total - 1) % s.total
                });
            })
            .build(&k)
            .key("find")
    }

    let mut rt = Runtime::new(
        S { query: TextEdit::default(), total: 0, active: None },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("find", false));
    rt.frame(0.0);

    for ch in "viet".chars() {
        rt.key(key_ev(Key::Text(ch.to_string())));
        rt.frame(0.0);
    }
    assert_eq!((rt.state.active, rt.state.total), (Some(0), 3));
    assert_eq!(find_a11y(&rt.accessibility_json(), "status").unwrap()["name"], "1 of 3");

    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "status").unwrap()["name"], "2 of 3");

    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "status").unwrap()["name"], "3 of 3");

    rt.key(shift_key(Key::Enter));
    rt.frame(0.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "status").unwrap()["name"], "2 of 3");
}

#[test]
fn input_trailing_placement_and_clear_button_flow() {
    struct S {
        query: TextEdit,
        active: Option<usize>,
        total: usize,
        clears: usize,
        closes: usize,
        case_sensitive: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let toggle = IconButton::new(k.glyph.check_small)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .label("Match case")
            .pressed(s.case_sensitive)
            .on_press(|s: &mut S| s.case_sensitive = !s.case_sensitive)
            .build(&k)
            .key("match-case");
        let mut bar = FindBar::new(&s.query)
            .width(Some(480.0))
            .input_key("search-query")
            .matches(s.active, s.total)
            .option(toggle)
            .on_edit(|s: &mut S| &mut s.query)
            .on_change(|s: &mut S, _| {
                s.total = usize::from(!s.query.text.is_empty());
                s.active = (s.total > 0).then_some(0);
            })
            .on_close(|s: &mut S, _| s.closes += 1);
        if !s.query.text.is_empty() {
            bar = bar.input_trailing(
                IconButton::new(k.glyph.clear)
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Regular)
                    .label("Clear search")
                    .on_press(|s: &mut S, tx: &mut Tx| {
                        s.clears += 1;
                        s.query.replace_text("");
                        s.active = None;
                        s.total = 0;
                        tx.focus("search-query", false);
                    })
                    .build(&k)
                    .key("clear"),
            );
        }
        col().padding(12.0).child(bar.build(&k).key("find"))
    }

    let mut rt = Runtime::new(
        S {
            query: TextEdit::new("rust"),
            active: Some(1),
            total: 4,
            clears: 0,
            closes: 0,
            case_sensitive: false,
        },
        view,
        (560.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let input = find_el_path(&rt, "find/search-query/value/input").rect;
    let trailing = find_el_path(&rt, "find/search-query/trailing").rect;
    let clear = find_el_path(&rt, "find/search-query/trailing/clear").rect;
    let options = find_el_path(&rt, "find/options").rect;
    let status = find_el_path(&rt, "find/status").rect;
    let divider = find_el_path(&rt, "find/divider").rect;
    let prev = find_el_path(&rt, "find/prev").rect;
    let next = find_el_path(&rt, "find/next").rect;
    let close = find_el_path(&rt, "find/close").rect;

    assert!(clear[2] > 0.0 && clear[3] > 0.0);
    assert!(clear[0] >= trailing[0] - 0.5 && clear[0] + clear[2] <= trailing[0] + trailing[2] + 0.5);
    assert!(input[0] + input[2] < trailing[0], "trailing slot sits right of query input");
    assert!(trailing[0] + trailing[2] < options[0], "trailing slot sits left of options");
    assert!(options[0] + options[2] < status[0], "options sits left of status");
    assert!(status[0] + status[2] < divider[0], "status sits left of divider");
    assert!(divider[0] + divider[2] < prev[0], "divider sits left of prev");
    assert!(prev[0] + prev[2] < next[0], "prev sits left of next");
    assert!(next[0] + next[2] < close[0], "next sits left of close");
    assert_eq!(find_a11y(&rt.accessibility_json(), "status").unwrap()["name"], "2 of 4");

    // Clicking Clear empties the query once, hides match status, keeps bar open, and refocuses input.
    click_el(&mut rt, "clear");
    assert_eq!(rt.state.clears, 1);
    assert!(rt.state.query.text.is_empty());
    assert_eq!(rt.state.closes, 0);
    assert!(find_a11y(&rt.accessibility_json(), "status").is_none());
    assert!(find_el_path(&rt, "find/search-query/value/input").focused);

    // Direct typing immediately enters text into the refocused query input.
    rt.key(key_ev(Key::Text("a".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.query.text, "a");
    assert_eq!(find_a11y(&rt.accessibility_json(), "status").unwrap()["name"], "1 of 1");
}

#[test]
fn input_trailing_keyboard_routing_and_disabled_state() {
    struct S {
        query: TextEdit,
        disabled: bool,
        clears: usize,
        steps: usize,
        closes: usize,
        pane_up_escapes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let clear = IconButton::new(k.glyph.clear)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Regular)
            .label("Clear search")
            .press_on_return(true)
            .on_press(|s: &mut S| s.clears += 1)
            .build(&k)
            .key("clear");
        col()
            .key("pane")
            .padding(12.0)
            .on_key_up(|s: &mut S, ev, _| {
                if ev.key == Key::Escape {
                    s.pane_up_escapes += 1;
                    return true;
                }
                false
            })
            .child(
                FindBar::new(&s.query)
                    .width(Some(420.0))
                    .matches(Some(0), 3)
                    .disabled(s.disabled)
                    .input_trailing(clear)
                    .on_edit(|s: &mut S| &mut s.query)
                    .on_step(|s: &mut S, _, _| s.steps += 1)
                    .on_close(|s: &mut S, _| s.closes += 1)
                    .build(&k)
                    .key("find"),
            )
    }

    let mut rt = Runtime::new(
        S {
            query: TextEdit::new("rust"),
            disabled: false,
            clears: 0,
            steps: 0,
            closes: 0,
            pane_up_escapes: 0,
        },
        view,
        (500.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Enter on focused input_trailing activates it instead of invoking on_step.
    rt.update(|_, tx| tx.focus("clear", true));
    rt.frame(0.0);
    assert!(find_el_path(&rt, "find/query/trailing/clear").focused);
    rt.key(key_ev(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.clears, 1);
    assert_eq!(rt.state.steps, 0);

    // Bare Escape while input_trailing is focused closes the bar once and swallows key-up.
    rt.key(key_ev(Key::Escape));
    rt.repeat_key(key_ev(Key::Escape));
    rt.frame(0.0);
    let _queued = rt.key_up(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.pane_up_escapes, 0);

    // Disabling FindBar marks input_trailing disabled and blocks focus, pointer, and keyboard.
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let find = find_a11y(&tree, "find").unwrap();
    assert!(has_state(find_a11y(find, "clear").unwrap(), "disabled"));
    assert!(!find_el_path(&rt, "find/query/trailing/clear").focused);

    rt.update(|_, tx| tx.focus("clear", true));
    rt.frame(0.0);
    assert!(!find_el_path(&rt, "find/query/trailing/clear").focused);

    click_el(&mut rt, "clear");
    rt.key(key_ev(Key::Enter));
    rt.key(key_ev(Key::Text(" ".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.clears, 1);
}
