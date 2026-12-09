//! `App::on_key_capture` and `Tx::text_focused`: a window-wide keymap hears each key before what
//! has focus, and what it leaves goes on as before.
use super::*;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, TextEdit, TextStyle, col, el, text_input};

#[derive(Default)]
struct Map {
    field: TextEdit,
    log: Vec<String>,
    modal: bool,
    dismissed: u32,
    /// The keymap leaves Escape too.
    pass_escape: bool,
}

fn view(s: &Map, _: &mut Cx<Map>) -> El {
    let field = text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 30.0).on_edit(|s: &mut Map| &mut s.field);
    let button = el().key("button").size(40.0, 20.0).focusable(true).on_key(|s: &mut Map, ev: &KeyEvent, _: &mut Tx| {
        s.log.push(format!("button {:?}", ev.key));
        false
    });
    let root = col().size(300.0, 200.0).child(field).child(button);
    if !s.modal {
        return root;
    }
    root.child(col().key("modal").size(100.0, 60.0).modal(false, |s: &mut Map| s.dismissed += 1).child(el().key("inside").size(20.0, 20.0).focusable(true)))
}

/// Escape and Cmd/Ctrl+P are the keymap's; it leaves the rest.
fn capture(s: &mut Map, ev: &KeyEvent, tx: &mut Tx) -> bool {
    s.log.push(format!("capture {:?} {}", ev.key, if tx.text_focused() { "in text" } else { "outside text" }));
    (ev.key == Key::Escape && !s.pass_escape) || ev.key == Key::Command('p')
}

fn runtime(modal: bool) -> Runtime<Map> {
    let mut rt = Runtime::new(Map { modal, ..Map::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.hooks.on_key_capture = Some(capture);
    rt.frame(0.0);
    rt
}

fn press(rt: &mut Runtime<Map>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn focused(rt: &Runtime<Map>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click(rt: &mut Runtime<Map>, key: &str) {
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn a_focused_field_types_what_the_keymap_leaves_and_keeps_focus_on_the_escape_it_takes() {
    let mut rt = runtime(false);
    click(&mut rt, "field");
    assert_eq!(focused(&rt).as_deref(), Some("field"));
    press(&mut rt, Key::Text("a".into()), Mods::default());
    press(&mut rt, Key::Command('p'), Mods { cmd: true, ..Mods::default() });
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.field.text, "a", "the left key typed; the taken chord didn't");
    assert_eq!(rt.state.log, ["capture Text(\"a\") in text", "capture Command('p') in text", "capture Escape in text"]);
    assert_eq!(focused(&rt).as_deref(), Some("field"), "the field never saw the Escape that would blur it");
}

#[test]
fn the_keymap_hears_a_key_before_a_focused_controls_handler_which_still_gets_what_it_leaves() {
    let mut rt = runtime(false);
    click(&mut rt, "button");
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.log, ["capture Down outside text", "button Down"]);
}

#[test]
fn the_keymap_hears_escape_inside_a_modal_before_the_modal_dismisses() {
    let mut rt = runtime(true);
    click(&mut rt, "inside");
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.dismissed, 0, "the keymap took it");
    rt.state.pass_escape = true;
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.dismissed, 1, "left, it dismisses the modal as before");
}

#[test]
fn on_escape_beats_unfocused_on_key_while_on_key_capture_still_wins() {
    #[derive(Default)]
    struct Surface {
        open: bool,
        capture_takes_escape: bool,
        log: Vec<&'static str>,
    }
    fn surface_view(s: &Surface, _: &mut Cx<Surface>) -> El {
        let mut root = col().size(200.0, 200.0).child(el().key("btn").size(40.0, 20.0).focusable(true));
        if s.open {
            root = root.child(
                col().key("surface").size(80.0, 40.0).on_escape(|s: &mut Surface, _: &mut Tx| {
                    s.log.push("on_escape");
                    s.open = false;
                }),
            );
        }
        root
    }
    let mut rt = Runtime::new(
        Surface { open: true, capture_takes_escape: true, log: Vec::new() },
        surface_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.hooks.on_key_capture = Some(|s, ev, _| {
        if ev.key == Key::Escape && s.capture_takes_escape {
            s.log.push("capture");
            return true;
        }
        false
    });
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Escape {
            s.log.push("on_key");
            return true;
        }
        false
    });
    rt.frame(0.0);
    assert!(!rt.has_focus());

    // on_key_capture still runs before El::on_escape.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.open);
    assert_eq!(rt.state.log, ["capture"]);

    // Once on_key_capture declines Escape, El::on_escape handles it before unfocused on_key
    // (including held-key repeats while open).
    rt.state.capture_takes_escape = false;
    rt.repeat_key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.open, "a held Escape repeat is swallowed without firing on_escape or on_key");
    assert_eq!(rt.state.log, ["capture"]);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.open, "El::on_escape closes the surface before unfocused on_key");
    assert_eq!(rt.state.log, ["capture", "on_escape"]);

    // With no open on_escape surface, Escape reaches unfocused on_key.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["capture", "on_escape", "on_key"]);
}

#[derive(Default)]
struct FocusProbe {
    edit: TextEdit,
    ro_edit: TextEdit,
    anc_ro_edit: TextEdit,
    aria_dis_edit: TextEdit,
    capture: Vec<bool>,
    on_key: Vec<bool>,
    on_mods: Vec<bool>,
    key_preview: Vec<bool>,
    btn_key: Vec<bool>,
    key_up: Vec<bool>,
    hover: Vec<bool>,
    pointer_move: Vec<bool>,
    wheel: Vec<bool>,
    secondary: Vec<bool>,
    drag: Vec<bool>,
    press: Vec<bool>,
    focus_changes: Vec<(&'static str, bool, bool)>,
    polls: Vec<bool>,
}

impl FocusProbe {
    fn clear_logs(&mut self) {
        self.capture.clear();
        self.on_key.clear();
        self.on_mods.clear();
        self.key_preview.clear();
        self.btn_key.clear();
        self.key_up.clear();
        self.hover.clear();
        self.pointer_move.clear();
        self.wheel.clear();
        self.secondary.clear();
        self.drag.clear();
        self.press.clear();
        self.focus_changes.clear();
        self.polls.clear();
    }
}

fn probe_view(s: &FocusProbe, _: &mut Cx<FocusProbe>) -> El {
    let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
        .single_line()
        .key("field")
        .size(200.0, 28.0)
        .on_edit(|s: &mut FocusProbe| &mut s.edit)
        .on_focus_change(|s: &mut FocusProbe, focused, tx| {
            s.focus_changes.push(("field", focused, tx.text_focused()));
        });
    let ro_field = text_input(&s.ro_edit, TextStyle::new(14.0, 400.0))
        .single_line()
        .read_only(true)
        .key("ro_field")
        .size(200.0, 28.0)
        .on_edit(|s: &mut FocusProbe| &mut s.ro_edit);
    let anc_ro = col()
        .key("ro_wrap")
        .read_only(true)
        .size(200.0, 28.0)
        .child(
            text_input(&s.anc_ro_edit, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("anc_ro_field")
                .size(200.0, 28.0)
                .on_edit(|s: &mut FocusProbe| &mut s.anc_ro_edit),
        );
    let aria_dis = text_input(&s.aria_dis_edit, TextStyle::new(14.0, 400.0))
        .single_line()
        .aria_disabled(true)
        .key("aria_dis_field")
        .size(200.0, 28.0)
        .on_edit(|s: &mut FocusProbe| &mut s.aria_dis_edit);
    let btn = el()
        .key("btn")
        .size(100.0, 28.0)
        .focusable(true)
        .on_press(|s: &mut FocusProbe, tx: &mut Tx| s.press.push(tx.text_focused()))
        .on_focus_change(|s: &mut FocusProbe, focused, tx| {
            s.focus_changes.push(("btn", focused, tx.text_focused()));
        })
        .on_key(|s: &mut FocusProbe, _, tx| {
            s.btn_key.push(tx.text_focused());
            false
        });
    let canvas_keep = el()
        .key("canvas_keep")
        .size(100.0, 28.0)
        .preserve_focus_on_press(true)
        .on_hover_change(|s: &mut FocusProbe, _, tx| s.hover.push(tx.text_focused()))
        .on_pointer_move_local(|s: &mut FocusProbe, _, tx| s.pointer_move.push(tx.text_focused()))
        .on_wheel(|s: &mut FocusProbe, _, tx| {
            s.wheel.push(tx.text_focused());
            true
        })
        .on_secondary_press(|s: &mut FocusProbe, _, tx| s.secondary.push(tx.text_focused()))
        .on_drag(|s: &mut FocusProbe, _, tx| s.drag.push(tx.text_focused()));
    let canvas_blur = el()
        .key("canvas_blur")
        .size(100.0, 28.0)
        .on_press(|s: &mut FocusProbe, tx: &mut Tx| s.press.push(tx.text_focused()));

    col()
        .key("root")
        .size(300.0, 260.0)
        .on_key_preview(|s: &mut FocusProbe, _, tx| {
            s.key_preview.push(tx.text_focused());
            false
        })
        .on_key_up(|s: &mut FocusProbe, _, tx| {
            s.key_up.push(tx.text_focused());
            true
        })
        .child(field)
        .child(ro_field)
        .child(anc_ro)
        .child(aria_dis)
        .child(btn)
        .child(canvas_keep)
        .child(canvas_blur)
}

fn probe_runtime() -> Runtime<FocusProbe> {
    let mut rt = Runtime::new(FocusProbe::default(), probe_view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.hooks.on_key_capture = Some(|s, _, tx| {
        s.capture.push(tx.text_focused());
        false
    });
    rt.on_key = Some(|s, _, tx| {
        s.on_key.push(tx.text_focused());
        false
    });
    rt.hooks.on_mods = Some(|s, _, tx| s.on_mods.push(tx.text_focused()));
    rt.poll = Some(|s, _, tx| {
        s.polls.push(tx.text_focused());
        false
    });
    rt.frame(0.0);
    rt.state.clear_logs();
    rt
}

fn probe_click(rt: &mut Runtime<FocusProbe>, key: &str) {
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn run_all_handlers(rt: &mut Runtime<FocusProbe>, expect: bool, label: &str) {
    use crate::{Modifier, PhysicalInput, PhysicalKeyCode};
    rt.state.clear_logs();

    // Unhandled function key reaches on_key_capture, on_key_preview (when focused), and window on_key.
    rt.key(KeyEvent { key: Key::Function(5), mods: Mods::default() });
    rt.frame(0.0);
    // Unhandled chord (Ctrl+W) also falls through an editable field to window on_key.
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('w'), mods: ctrl });
    rt.frame(0.0);
    // Lone modifier via direct Key::Modifier and via PhysicalInput::Key both reach window on_key.
    rt.key(KeyEvent { key: Key::Modifier { modifier: Modifier::ControlLeft, pressed: true }, mods: ctrl });
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::ControlLeft,
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    });
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::ControlLeft,
        mods: ctrl,
        pressed: false,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    });
    rt.frame(0.0);
    // Explicit key-up reaches on_key_up.
    rt.key_up(KeyEvent { key: Key::Function(5), mods: Mods::default() });
    rt.frame(0.0);
    // Modifier state change reaches App::on_modifiers.
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);

    // Pointer handlers over canvas_keep (preserve_focus_on_press keeps current focus intact).
    let (cx, cy) = rt.find("canvas_keep").unwrap();
    rt.pointer_leave();
    rt.frame(0.0);
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    rt.wheel_xy(cx, cy, 0.0, -12.0);
    rt.frame(0.0);
    rt.secondary_down(cx, cy);
    rt.secondary_up(cx, cy);
    rt.frame(0.0);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx + 6.0, cy);
    rt.pointer_up(cx + 6.0, cy);
    rt.frame(0.0);

    // Runtime::update reads the same Tx state.
    let mut update_seen = None;
    rt.update(|_, tx| update_seen = Some(tx.text_focused()));

    let s = &rt.state;
    assert!(!s.capture.is_empty() && s.capture.iter().all(|&v| v == expect), "{label}: capture = {:?}", s.capture);
    assert!(s.on_key.len() >= 4 && s.on_key.iter().all(|&v| v == expect), "{label}: on_key = {:?}", s.on_key);
    assert!(!s.on_mods.is_empty() && s.on_mods.iter().all(|&v| v == expect), "{label}: on_mods = {:?}", s.on_mods);
    assert!(!s.key_up.is_empty() && s.key_up.iter().all(|&v| v == expect), "{label}: key_up = {:?}", s.key_up);
    assert!(!s.hover.is_empty() && s.hover.iter().all(|&v| v == expect), "{label}: hover = {:?}", s.hover);
    assert!(!s.pointer_move.is_empty() && s.pointer_move.iter().all(|&v| v == expect), "{label}: pointer_move = {:?}", s.pointer_move);
    assert!(!s.wheel.is_empty() && s.wheel.iter().all(|&v| v == expect), "{label}: wheel = {:?}", s.wheel);
    assert!(!s.secondary.is_empty() && s.secondary.iter().all(|&v| v == expect), "{label}: secondary = {:?}", s.secondary);
    assert!(!s.drag.is_empty() && s.drag.iter().all(|&v| v == expect), "{label}: drag = {:?}", s.drag);
    assert!(!s.polls.is_empty() && s.polls.iter().all(|&v| v == expect), "{label}: polls = {:?}", s.polls);
    assert_eq!(update_seen, Some(expect), "{label}: update");
}

#[test]
fn text_focused_reports_in_key_modifier_pointer_poll_and_update_handlers() {
    use crate::{PhysicalInput, PhysicalKeyCode};
    let mut rt = probe_runtime();

    // 1. Unfocused: every handler sees false.
    assert_eq!(rt.focused_key(), None);
    run_all_handlers(&mut rt, false, "unfocused");

    // 2. Focused button: every handler (including El::on_key and El::on_key_preview) sees false.
    probe_click(&mut rt, "btn");
    assert_eq!(rt.focused_key().as_deref(), Some("btn"));
    run_all_handlers(&mut rt, false, "focused button");
    assert!(!rt.state.key_preview.is_empty() && rt.state.key_preview.iter().all(|&v| !v));
    assert!(!rt.state.btn_key.is_empty() && rt.state.btn_key.iter().all(|&v| !v));

    // 3. Focused editable text field: every handler sees true.
    probe_click(&mut rt, "field");
    assert_eq!(rt.focused_key().as_deref(), Some("field"));
    run_all_handlers(&mut rt, true, "focused editable field");
    assert!(!rt.state.key_preview.is_empty() && rt.state.key_preview.iter().all(|&v| v));

    // 4. Select All (Cmd+A on macOS/iOS, Ctrl+A elsewhere) inside the field followed by releasing
    //    the primary modifier: the field consumes Select All, and window on_key sees
    //    text_focused == true on both the modifier press and the trailing release so a lone-tap
    //    modifier handler ignores it.
    rt.state.edit.insert("hello");
    rt.state.clear_logs();
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    let primary_key = if mac { PhysicalKeyCode::SuperLeft } else { PhysicalKeyCode::ControlLeft };
    let primary = Mods { cmd: true, ctrl: !mac, logo: mac, ..Mods::default() };
    rt.physical_input(PhysicalInput::Key {
        key: primary_key,
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    });
    rt.frame(0.0);
    rt.physical_key_input(
        PhysicalInput::Key {
            key: PhysicalKeyCode::KeyA,
            mods: primary,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        KeyEvent { key: Key::Command('a'), mods: primary },
        Some('a'),
    );
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::Key {
        key: primary_key,
        mods: primary,
        pressed: false,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state.on_key,
        vec![true, true],
        "both primary modifier press and release after Select All see text_focused",
    );
}

#[test]
fn text_focused_is_false_for_read_only_and_aria_disabled_text_fields() {
    let mut rt = probe_runtime();

    for key in ["ro_field", "anc_ro_field", "aria_dis_field"] {
        probe_click(&mut rt, key);
        assert_eq!(rt.focused_key().as_deref(), Some(key), "{key} should hold focus");
        run_all_handlers(&mut rt, false, key);
    }
}

#[test]
fn text_focused_tracks_focus_and_blur_transitions() {
    let mut rt = probe_runtime();

    // Clicking the editable field notifies on_focus_change(true) with text_focused == true.
    probe_click(&mut rt, "field");
    assert_eq!(rt.state.focus_changes, vec![("field", true, true)]);

    // Escape blurs the field: on_key_capture sees the pre-key focus (true), while
    // on_focus_change(false) and subsequent handlers see false.
    rt.state.clear_logs();
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.focused_key(), None);
    assert_eq!(rt.state.capture, vec![true], "on_key_capture sees focus as Escape arrived");
    assert_eq!(rt.state.focus_changes, vec![("field", false, false)], "on_focus_change(false) sees post-blur false");
    run_all_handlers(&mut rt, false, "after Escape blur");

    // Clicking a plain canvas without preserve_focus_on_press blurs before on_press_tx runs.
    probe_click(&mut rt, "field");
    rt.state.clear_logs();
    probe_click(&mut rt, "canvas_blur");
    assert_eq!(rt.focused_key(), None);
    assert_eq!(rt.state.focus_changes, vec![("field", false, false)]);
    assert_eq!(rt.state.press, vec![false], "canvas on_press_tx runs after blur");

    // Moving focus from the field to a button notifies both with false and runs button press with false.
    probe_click(&mut rt, "field");
    rt.state.clear_logs();
    probe_click(&mut rt, "btn");
    assert_eq!(rt.focused_key().as_deref(), Some("btn"));
    assert_eq!(rt.state.focus_changes, vec![("field", false, false), ("btn", true, false)]);
    assert_eq!(rt.state.press, vec![false]);

    // Programmatic Tx::focus and Tx::blur update text_focused too.
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    let mut seen = None;
    rt.update(|_, tx| seen = Some(tx.text_focused()));
    assert_eq!(seen, Some(true));
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    rt.update(|_, tx| seen = Some(tx.text_focused()));
    assert_eq!(seen, Some(false));
}