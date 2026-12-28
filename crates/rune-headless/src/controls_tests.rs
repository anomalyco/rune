use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, el, text, text_input};

use super::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn text_key(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn checkbox_press_on_return_defaults_false_and_respects_disabled() {
    #[derive(Default)]
    struct App {
        default_hits: usize,
        enter_hits: usize,
        disabled_hits: usize,
        aria_hits: usize,
        bubbled_enters: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(4.0)
            .child(
                Checkbox::new(false, el().key("cb-default").size(60.0, 20.0))
                    .label("Default")
                    .on_toggle(|s: &mut App| s.default_hits += 1)
                    .build(),
            )
            .child(
                Checkbox::new(false, el().key("cb-enter").size(60.0, 20.0))
                    .label("Enter")
                    .press_on_return(true)
                    .on_toggle(|s: &mut App| s.enter_hits += 1)
                    .build(),
            )
            .child(
                Checkbox::new(false, el().key("cb-dis").size(60.0, 20.0))
                    .label("Disabled")
                    .press_on_return(true)
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_hits += 1)
                    .build(),
            )
            .child(
                col()
                    .on_key(|s: &mut App, ev, _| {
                        if ev.key == Key::Enter {
                            s.bubbled_enters += 1;
                            true
                        } else {
                            false
                        }
                    })
                    .child(
                        Checkbox::new(false, el().key("cb-aria").size(60.0, 20.0))
                            .label("Aria disabled")
                            .press_on_return(true)
                            .aria_disabled(true)
                            .on_toggle(|s: &mut App| s.aria_hits += 1)
                            .build(),
                    ),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Default checkbox: Enter does not toggle; Space toggles.
    rt.update(|_, tx| tx.focus("cb-default", true));
    settle(&mut rt);
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.default_hits, 0);
    rt.key(text_key(" "));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.default_hits, 1);

    // Opt-in press_on_return(true): both Enter and Space toggle.
    rt.update(|_, tx| tx.focus("cb-enter", true));
    settle(&mut rt);
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.enter_hits, 1);
    rt.key(text_key(" "));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.enter_hits, 2);

    // aria_disabled(true) with press_on_return(true): stays focusable, swallows Enter, drops handler.
    let bubbled_before = rt.state.bubbled_enters;
    rt.update(|_, tx| tx.focus("cb-aria", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("cb-aria"));
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.aria_hits, 0);
    assert_eq!(rt.state.bubbled_enters, bubbled_before);

    // Hard disabled(true) with press_on_return(true): not focusable and never fires.
    rt.update(|_, tx| tx.focus("cb-dis", true));
    settle(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("cb-dis"));
    click(&mut rt, "cb-dis");
    assert_eq!(rt.state.disabled_hits, 0);
}

#[test]
fn button_focusable_and_preserve_focus_on_press() {
    struct App {
        field: TextEdit,
        chrome_hits: usize,
        keep_hits: usize,
        keep_unfocusable_hits: usize,
        normal_hits: usize,
        content_keep_hits: usize,
        override_false_hits: usize,
        disabled_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(4.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("field")
                    .size(160.0, 24.0)
                    .on_edit(|a: &mut App| &mut a.field),
            )
            .child(
                Button::new(el().key("chrome").size(80.0, 24.0).child(text("Close")))
                    .label("Close")
                    .focusable(false)
                    .on_press(|a: &mut App| a.chrome_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("aria-chrome").size(80.0, 24.0).child(text("Zoom")))
                    .label("Zoom")
                    .focusable(false)
                    .aria_disabled(true)
                    .on_press(|a: &mut App| a.disabled_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("keep").size(80.0, 24.0).child(text("Chip")))
                    .label("Chip")
                    .preserve_focus_on_press(true)
                    .on_press(|a: &mut App| a.keep_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("keep-nf").size(80.0, 24.0).child(text("Cue")))
                    .label("Cue")
                    .focusable(false)
                    .preserve_focus_on_press(true)
                    .on_press(|a: &mut App| a.keep_unfocusable_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("content-keep").size(80.0, 24.0).preserve_focus_on_press(true))
                    .label("Content keep")
                    .on_press(|a: &mut App| a.content_keep_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("override-false").size(80.0, 24.0).preserve_focus_on_press(true))
                    .label("Override false")
                    .preserve_focus_on_press(false)
                    .on_press(|a: &mut App| a.override_false_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("normal").size(80.0, 24.0).child(text("OK")))
                    .label("OK")
                    .on_press(|a: &mut App| a.normal_hits += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("dis").size(80.0, 24.0).hit().child(text("Off")))
                    .label("Off")
                    .focusable(true)
                    .disabled(true)
                    .preserve_focus_on_press(true)
                    .on_press(|a: &mut App| a.disabled_hits += 1)
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App {
            field: TextEdit::new("hi"),
            chrome_hits: 0,
            keep_hits: 0,
            keep_unfocusable_hits: 0,
            normal_hits: 0,
            content_keep_hits: 0,
            override_false_hits: 0,
            disabled_hits: 0,
        },
        view,
        (220.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // focusable(false) buttons (including aria_disabled) and hard-disabled buttons refuse focus.
    for k in ["chrome", "aria-chrome", "keep-nf", "dis"] {
        rt.update(|_, tx| tx.focus(k, true));
        settle(&mut rt);
        assert_ne!(focused_key(&rt).as_deref(), Some(k), "{k} must not receive focus");
    }

    // Tab from the field skips focusable(false) buttons and lands on "keep".
    click(&mut rt, "field");
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    rt.key(key(Key::Tab));
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("keep"));

    // Clicking preserve_focus_on_press(true) buttons fires on_press while keeping field focus.
    click(&mut rt, "field");
    assert!(rt.state.field.focused);
    click(&mut rt, "keep");
    assert_eq!(rt.state.keep_hits, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.field.focused);

    click(&mut rt, "keep-nf");
    assert_eq!(rt.state.keep_unfocusable_hits, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Disabled button with preserve_focus_on_press(true) keeps field focus and drops handler.
    click(&mut rt, "dis");
    assert_eq!(rt.state.disabled_hits, 0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Omitting preserve_focus_on_press preserves a flag already set on content; false overrides it.
    click(&mut rt, "content-keep");
    assert_eq!(rt.state.content_keep_hits, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    click(&mut rt, "override-false");
    assert_eq!(rt.state.override_false_hits, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("override-false"));

    // focusable(false) chrome button still responds to pointer clicks without taking focus.
    click(&mut rt, "chrome");
    assert_eq!(rt.state.chrome_hits, 1);
    assert_ne!(focused_key(&rt).as_deref(), Some("chrome"));

    // Default button still takes focus on click.
    click(&mut rt, "field");
    click(&mut rt, "normal");
    assert_eq!(rt.state.normal_hits, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("normal"));
}
