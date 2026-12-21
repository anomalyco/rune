use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};
use rune::rune_json::Value;

use super::*;
use crate::root;

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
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

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

struct FocusApp {
    options: Vec<SelectOption>,
    current: Option<String>,
    highlighted: Option<String>,
    open: bool,
    split: bool,
    chooses: Vec<String>,
}

impl FocusApp {
    fn new(current: Option<&str>, highlighted: Option<&str>, split: bool) -> Self {
        Self {
            options: vec![
                SelectOption::new("apple", "Apple"),
                SelectOption::new("banana", "Banana").disabled(true),
                SelectOption::new("cherry", "Cherry"),
                SelectOption::new("plum", "Plum"),
            ],
            current: current.map(str::to_owned),
            highlighted: highlighted.map(str::to_owned),
            open: true,
            split,
            chooses: Vec::new(),
        }
    }
}

fn build_select(s: &FocusApp) -> Select {
    Select::new("fruit")
        .label("Fruit")
        .options(&s.options)
        .current(s.current.as_deref())
        .highlighted(s.highlighted.as_deref())
        .open(s.open)
        .trigger(row().size(140.0, 28.0))
        .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()))
        .on_close_tx(|a: &mut FocusApp, _| a.open = false)
        .on_choose(|a: &mut FocusApp, id, _| {
            a.current = Some(id.to_owned());
            a.chooses.push(id.to_owned());
            a.open = false;
        })
}

fn focus_view(s: &FocusApp, _: &mut Cx<FocusApp>) -> El {
    let mut layer = Vec::new();
    let trigger = if s.split {
        let t = build_select(s).build_trigger();
        build_select(s).build_overlay(&mut layer);
        t
    } else {
        build_select(s).build(&mut layer)
    };
    root(col().w_full().h_full().child(trigger), layer)
}

#[test]
fn select_modal_focus_honors_highlighted_and_preserves_aria_selected() {
    for split in [false, true] {
        // current=apple, highlighted=cherry -> focus lands on cherry, Enter chooses cherry,
        // while apple keeps aria-selected before choosing.
        let mut rt = Runtime::new(
            FocusApp::new(Some("apple"), Some("cherry"), split),
            focus_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("fruit-option-cherry"), "split={split}");
        press(&mut rt, Key::Tab);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("fruit-option-cherry"),
            "split={split}: Tab must stay trapped in modal listbox",
        );
        let tree = rt.accessibility_json();
        let apple = find_a11y(&tree, "fruit-option-apple").expect("apple");
        let cherry = find_a11y(&tree, "fruit-option-cherry").expect("cherry");
        assert!(has_state(apple, "selected"), "split={split}: apple stays selected: {apple}");
        assert!(has_state(cherry, "unselected"), "split={split}: cherry stays unselected: {cherry}");
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.chooses, ["cherry"], "split={split}");
        assert!(!rt.state.open, "split={split}");

        // current=None, highlighted=cherry -> focus lands on cherry, Space chooses cherry.
        let mut rt_none = Runtime::new(
            FocusApp::new(None, Some("cherry"), split),
            focus_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_none.frame(0.0);
        assert_eq!(focused_key(&rt_none).as_deref(), Some("fruit-option-cherry"), "split={split}");
        press(&mut rt_none, Key::Text(" ".into()));
        assert_eq!(rt_none.state.chooses, ["cherry"], "split={split}");
        assert!(!rt_none.state.open, "split={split}");

        // Disabled highlighted (banana) falls back to current (apple).
        let mut rt_dis = Runtime::new(
            FocusApp::new(Some("apple"), Some("banana"), split),
            focus_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_dis.frame(0.0);
        assert_eq!(focused_key(&rt_dis).as_deref(), Some("fruit-option-apple"), "split={split}");
        press(&mut rt_dis, Key::Escape);
        assert!(!rt_dis.state.open, "split={split}: Escape dismisses modal listbox");
    }
}

fn send_physical_key<S: 'static>(
    rt: &mut Runtime<S>,
    code: rune::PhysicalKeyCode,
    key: Key,
    repeat: bool,
) {
    let mods = Mods::default();
    rt.physical_key_input(
        rune::PhysicalInput::Key {
            key: code,
            mods,
            pressed: true,
            repeat,
            text: None,
            consumed_mods: Mods::default(),
        },
        KeyEvent { key, mods },
        None,
    );
    rt.frame(1.0 / 60.0);
}

#[test]
fn aria_listbox_aria_option_and_emit_position_in_set() {
    use rune::Orientation;
    use crate::{Listbox, aria_listbox, aria_option};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let manual = aria_listbox(
            col().key("manual-list"),
            Some("Manual"),
            Some(Orientation::Vertical),
            true,
            Some("opt-with-pos"),
        )
        .child(
            aria_option(row().key("opt-no-pos").size(100.0, 24.0), Some("No Pos"), false, false, false, None),
        )
        .child(
            aria_option(
                row().key("opt-with-pos").size(100.0, 24.0),
                Some("With Pos"),
                true,
                true,
                false,
                Some((2, 5)),
            ),
        );

        let built_no_pos = Listbox::new("lb-nopos")
            .label("Filtered")
            .emit_position_in_set(false)
            .item(ListboxItem::new("a", "Alpha").visual(row().size(100.0, 24.0)))
            .item(ListboxItem::new("b", "Beta").visual(row().size(100.0, 24.0)))
            .build();

        let standalone = col()
            .child(
                ListboxItem::new("s1", "Standalone One")
                    .selected(true)
                    .visual(row().size(100.0, 24.0))
                    .build_option(None, false)
                    .key("standalone-no-pos"),
            )
            .child(
                ListboxItem::new("s2", "Standalone Two")
                    .selected(true)
                    .visual(row().size(100.0, 24.0))
                    .build_option_selected(None, true)
                    .key("standalone-selected"),
            );

        col().w_full().h_full().child(manual).child(built_no_pos).child(standalone)
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    let manual = find_a11y(&tree, "manual-list").expect("manual-list");
    assert_eq!(manual["role"], "list-box");
    assert_eq!(manual["name"], "Manual");
    assert_eq!(manual["orientation"], "vertical");
    assert_eq!(manual["setSize"], 5);

    let no_pos = find_a11y(&tree, "opt-no-pos").expect("opt-no-pos");
    assert_eq!(no_pos["role"], "list-box-option");
    assert!(no_pos["position"].is_null(), "pos_in_set=None must omit position: {no_pos}");
    assert!(no_pos["setSize"].is_null(), "pos_in_set=None must omit setSize: {no_pos}");

    let with_pos = find_a11y(&tree, "opt-with-pos").expect("opt-with-pos");
    assert_eq!(with_pos["role"], "list-box-option");
    assert_eq!(with_pos["position"], 2);
    assert!(has_state(with_pos, "selected"));

    let lb_nopos = find_a11y(&tree, "lb-nopos").expect("lb-nopos");
    assert_eq!(lb_nopos["role"], "list-box");
    assert!(lb_nopos["setSize"].is_null(), "emit_position_in_set(false) must omit setSize: {lb_nopos}");
    let lb_a = find_a11y(&tree, "lb-nopos-item-a").expect("lb-nopos-item-a");
    assert!(lb_a["position"].is_null(), "emit_position_in_set(false) must omit position: {lb_a}");
    assert!(lb_a["setSize"].is_null(), "emit_position_in_set(false) must omit setSize: {lb_a}");

    let s1 = find_a11y(&tree, "standalone-no-pos").expect("standalone-no-pos");
    assert_eq!(s1["role"], "list-box-option");
    assert!(s1["position"].is_null());

    let s2 = find_a11y(&tree, "standalone-selected").expect("standalone-selected");
    assert_eq!(s2["role"], "list-box-option");
    assert!(s2["position"].is_null());
    assert!(has_state(s2, "selected"));
}

#[test]
fn listbox_item_aria_disabled_stays_roving_focusable_but_blocks_activate_and_press() {
    use crate::Listbox;

    #[derive(Default)]
    struct App {
        chosen: Vec<String>,
        active: Option<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w_full().h_full().child(
            Listbox::new("opts")
                .label("Choices")
                .active(s.active)
                .item(ListboxItem::new("a", "Alpha").visual(row().size(120.0, 24.0)))
                .item(
                    ListboxItem::new("b", "Beta")
                        .aria_disabled(true)
                        .visual(row().size(120.0, 24.0)),
                )
                .item(ListboxItem::new("c", "Gamma").disabled(true).visual(row().size(120.0, 24.0)))
                .item(ListboxItem::new("d", "Delta").visual(row().size(120.0, 24.0)))
                .on_active(|a: &mut App, idx| a.active = Some(idx))
                .on_choose(|a: &mut App, _, id| a.chosen.push(id.to_owned()))
                .build(),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus first item and arrow Down onto the aria_disabled item "b".
    rt.update(|_, tx| tx.focus("opts-item-a", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("opts-item-a"));

    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("opts-item-b"));

    let tree = rt.accessibility_json();
    let beta = find_a11y(&tree, "opts-item-b").expect("beta");
    assert!(has_state(beta, "disabled"), "aria_disabled item must report disabled state: {beta}");

    // Enter, Space, and pointer click on aria_disabled item must NOT invoke on_choose.
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Text(" ".into()));
    let (bx, by) = rt.find("opts-item-b").expect("opts-item-b");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert!(rt.state.chosen.is_empty(), "aria_disabled item must block activation: {:?}", rt.state.chosen);

    // Next Down skips hard-disabled "c" and lands on "d", which activates normally.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("opts-item-d"));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen, ["d"]);
}

#[test]
fn select_key_repeat_press_on_return_autofocus_and_emit_position_in_set() {
    use rune::PhysicalKeyCode;

    struct App {
        state: SelectState,
        current: Option<String>,
        chooses: Vec<String>,
        toggles: usize,
        key_repeat: bool,
        press_on_return: bool,
        autofocus: bool,
        popup_autofocus: bool,
        emit_pos: bool,
        web_focus: bool,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let opts = [
            SelectOption::new("a", "Alpha"),
            SelectOption::new("b", "Beta"),
            SelectOption::new("c", "Gamma"),
        ];
        let mut layer = Vec::new();
        let trigger = Select::new("pick")
            .label("Pick")
            .options(&opts)
            .current(s.current.as_deref())
            .open_state(&s.state, |a: &mut App| &mut a.state)
            .step_closed(true)
            .key_repeat(s.key_repeat)
            .press_on_return(s.press_on_return)
            .autofocus(s.autofocus)
            .popup_autofocus(s.popup_autofocus)
            .emit_position_in_set(s.emit_pos)
            .trigger(row().size(140.0, 28.0))
            .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()))
            .on_toggle(|a: &mut App| a.toggles += 1)
            .on_choose(|a: &mut App, id, _| {
                a.current = Some(id.to_owned());
                a.chooses.push(id.to_owned());
            })
            .build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    // 1. autofocus(true) + press_on_return(true) + key_repeat(false) + popup_autofocus(true) + emit_position_in_set(false).
    let mut rt = Runtime::new(
        App {
            state: SelectState::new(),
            current: Some("b".into()),
            chooses: Vec::new(),
            toggles: 0,
            key_repeat: false,
            press_on_return: true,
            autofocus: true,
            popup_autofocus: true,
            emit_pos: false,
            web_focus: true,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Repeated Down while closed is blocked when key_repeat(false).
    rt.update(|_, tx| tx.focus("pick-trigger", true));
    rt.frame(0.0);
    send_physical_key(&mut rt, PhysicalKeyCode::ArrowDown, Key::Down, true);
    assert_eq!(rt.state.current.as_deref(), Some("b"), "key_repeat(false) must block step_closed repeat");

    // Non-repeat Enter opens the trigger via press_on_return(true); popup_autofocus focuses "b" even under web_focus!
    send_physical_key(&mut rt, PhysicalKeyCode::Enter, Key::Enter, false);
    assert!(rt.state.state.is_open(), "press_on_return(true) must open trigger on Enter");
    assert_eq!(focused_key(&rt).as_deref(), Some("pick-option-b"), "popup_autofocus must focus active option under web_focus");

    let tree = rt.accessibility_json();
    let popup = find_a11y(&tree, "pick-content").expect("pick-content");
    assert!(popup["setSize"].is_null(), "emit_position_in_set(false) must omit setSize: {popup}");
    let opt_b = find_a11y(&tree, "pick-option-b").expect("pick-option-b");
    assert!(opt_b["position"].is_null(), "emit_position_in_set(false) must omit position: {opt_b}");
    assert!(opt_b["setSize"].is_null(), "emit_position_in_set(false) must omit setSize: {opt_b}");

    // Held Enter repeat must NOT immediately pick the newly focused option!
    send_physical_key(&mut rt, PhysicalKeyCode::Enter, Key::Enter, true);
    assert!(rt.state.state.is_open(), "repeated Enter must not close/pick option");
    assert!(rt.state.chooses.is_empty());

    // Distinct non-repeat Enter chooses "b" and closes.
    send_physical_key(&mut rt, PhysicalKeyCode::Enter, Key::Enter, false);
    assert_eq!(rt.state.chooses, ["b"]);
    assert!(!rt.state.state.is_open());

    // 2. Default press_on_return(false) ignores Enter on trigger without web_focus/Cx::press_on_return.
    let mut rt_no_ret = Runtime::new(
        App {
            state: SelectState::new(),
            current: Some("a".into()),
            chooses: Vec::new(),
            toggles: 0,
            key_repeat: true,
            press_on_return: false,
            autofocus: false,
            popup_autofocus: false,
            emit_pos: true,
            web_focus: false,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_no_ret.frame(0.0);
    rt_no_ret.update(|_, tx| tx.focus("pick-trigger", true));
    rt_no_ret.frame(0.0);
    send_physical_key(&mut rt_no_ret, PhysicalKeyCode::Enter, Key::Enter, false);
    assert!(!rt_no_ret.state.state.is_open(), "press_on_return(false) must ignore Enter on trigger");
    // Default key_repeat(true) allows repeated Down in step_closed.
    send_physical_key(&mut rt_no_ret, PhysicalKeyCode::ArrowDown, Key::Down, true);
    assert_eq!(rt_no_ret.state.current.as_deref(), Some("b"));
}
#[test]
fn select_step_closed_restores_focus_ring_only_when_value_changes() {
    struct App {
        current: Option<String>,
        blur_on_choose: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let opts = [SelectOption::new("a", "Alpha"), SelectOption::new("b", "Beta")];
        let mut layer = Vec::new();
        let trigger = Select::new("pick")
            .label("Pick")
            .options(&opts)
            .current(s.current.as_deref())
            .step_closed(true)
            .trigger(row().size(140.0, 28.0))
            .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()))
            .on_choose(|a: &mut App, id, tx| {
                a.current = Some(id.to_owned());
                if a.blur_on_choose { tx.blur(); }
            })
            .build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }
    let click_trigger = |rt: &mut Runtime<App>| {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pick-trigger")).unwrap().rect;
        rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.frame(1.0 / 60.0);
    };
    let has_ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let mut rt = Runtime::new(App { current: Some("a".into()), blur_on_choose: false }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click_trigger(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("pick-trigger"));
    assert!(!has_ring(&rt));
    // Clamped at start: value does not change, focus ring stays hidden.
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.current.as_deref(), Some("a"));
    assert!(!has_ring(&rt));
    // Steps to "b": focus ring appears.
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.current.as_deref(), Some("b"));
    assert!(has_ring(&rt));
    // Re-click clears ring; clamped at end keeps ring hidden.
    click_trigger(&mut rt);
    assert!(!has_ring(&rt));
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.current.as_deref(), Some("b"));
    assert!(!has_ring(&rt));
    // Explicit tx.blur() in on_choose must not be overridden by self-focus.
    rt.state.blur_on_choose = true;
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.current.as_deref(), Some("a"));
    assert_eq!(focused_key(&rt), None);
}