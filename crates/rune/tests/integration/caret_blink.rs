use rune::{Color, Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text_input};

const CARET_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };

struct FieldState {
    edit: TextEdit,
    other: TextEdit,
    blink: bool,
    reduced: bool,
    cached: bool,
}

impl FieldState {
    fn focused(text: &str) -> Self {
        let mut edit = TextEdit::new(text);
        edit.focused = true;
        Self { edit, other: TextEdit::new("second"), blink: true, reduced: false, cached: false }
    }
}

fn view(s: &FieldState, cx: &mut Cx<FieldState>) -> El {
    if s.reduced {
        cx.reduced_motion(true);
    }
    let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
        .key("field")
        .label("field")
        .size(200.0, 40.0)
        .caret(CARET_COLOR, SEL_COLOR)
        .caret_blink(s.blink)
        .on_edit(|s: &mut FieldState| &mut s.edit);
    if s.cached {
        field = col().key("cached").size(200.0, 40.0).cache().child(field);
    }
    col()
        .key("root")
        .size(240.0, 120.0)
        .child(field)
        .child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .key("other")
                .label("other")
                .size(200.0, 40.0)
                .caret(CARET_COLOR, SEL_COLOR)
                .on_edit(|s: &mut FieldState| &mut s.other),
        )
}

fn caret_quads(rt: &Runtime<FieldState>) -> usize {
    let want = [CARET_COLOR.r, CARET_COLOR.g, CARET_COLOR.b, CARET_COLOR.a];
    rt.instances
        .iter()
        .filter(|q| q.params[1] == 0.0 && q.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02))
        .count()
}

#[test]
fn focused_field_caret_blinks_render_side_without_view_commits() {
    let mut rt = Runtime::new(FieldState::focused("hello"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);

    let commits_at_focus = rt.stats.commits;
    assert_eq!(caret_quads(&rt), 1, "caret must be visible at t = 0 on focus");
    assert!((rt.wake_deadline().expect("first blink wake armed") - 0.5).abs() < 1e-6);
    assert!(!rt.animating, "blinking caret uses discrete wakes, not continuous animation");

    // Still visible just before on_period ends.
    rt.frame(0.49);
    assert_eq!(caret_quads(&rt), 1);
    assert_eq!(rt.stats.commits, commits_at_focus);

    // Toggles hidden at on_period = 0.5 s without re-running the view.
    rt.frame(0.01);
    assert_eq!(caret_quads(&rt), 0, "caret must hide at t = 0.5");
    assert!((rt.wake_deadline().expect("next blink wake armed") - 1.0).abs() < 1e-6);
    assert_eq!(rt.stats.commits, commits_at_focus, "blink toggle must not re-run the view");
    assert!(rt.ime_area.is_some(), "IME area stays available while caret is in hidden blink phase");
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("field") && e.caret.is_some()),
        "ElementInfo::caret stays reported while hidden"
    );

    // Toggles visible again at on_period + off_period = 1.0 s.
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1, "caret must reappear at t = 1.0");
    assert!((rt.wake_deadline().expect("next wake armed") - 1.5).abs() < 1e-6);
    assert_eq!(rt.stats.commits, commits_at_focus, "blink cycle must not re-run the view");
}

#[test]
fn typing_caret_move_and_ime_keep_caret_visible_and_restart_cycle() {
    let mut rt = Runtime::new(FieldState::focused("hello"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.set_system_caret_blink(Some((0.53, 0.53)));
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);

    // Advance into hidden phase (t = 0.6).
    rt.frame(0.6);
    assert_eq!(caret_quads(&rt), 0);

    // Typing resets phase to visible for a full on_period (0.53 s -> due 1.13).
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1, "typing must immediately show the caret");
    assert!((rt.wake_deadline().expect("wake armed") - 1.13).abs() < 1e-6);

    // Move caret during hidden phase: immediately visible again for full on_period.
    rt.frame(0.6);
    assert_eq!(caret_quads(&rt), 0);
    rt.key(KeyEvent::from(Key::Left));
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1, "caret move must immediately show the caret");
    assert!((rt.wake_deadline().expect("wake armed") - (rt.clock + 0.53)).abs() < 1e-6);

    // IME preedit holds caret solid with zero blink wakes.
    rt.ime(Ime::Preedit("nihon".into(), Some((0, 5)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1, "caret stays visible during IME composition");
    assert_eq!(rt.wake_deadline(), None, "no blink wake while IME composing");

    // Committing IME resumes blinking from visible.
    rt.ime(Ime::Commit("日本".into()));
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);
    assert!((rt.wake_deadline().expect("wake resumed") - (rt.clock + 0.53)).abs() < 1e-6);
}

#[test]
fn unfocused_headless_selection_os_off_and_opt_out_schedule_zero_wakes() {
    // 1. Headless runtime (no window_focus call): solid caret, zero wakes.
    let mut headless = Runtime::new(FieldState::focused("hello"), view, (240.0, 120.0), Env::new(true, 1.0));
    headless.frame(0.0);
    assert_eq!(caret_quads(&headless), 1);
    assert_eq!(headless.wake_deadline(), None, "headless run stays deterministic with zero wakes");
    headless.frame(0.5);
    assert_eq!(caret_quads(&headless), 1);
    assert_eq!(headless.wake_deadline(), None);

    // 2. Unfocused field in a focused window: zero carets, zero wakes.
    let mut unfocused_field = FieldState::focused("hello");
    unfocused_field.edit.focused = false;
    let mut rt = Runtime::new(unfocused_field, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 0);
    assert_eq!(rt.wake_deadline(), None, "unfocused field schedules zero wakes");

    // 3. Window blur hides caret and cancels wakes; refocus shows caret and restarts cycle.
    let mut rt = Runtime::new(FieldState::focused("hello"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(rt.wake_deadline().is_some());
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 0);
    assert_eq!(rt.wake_deadline(), None, "blurred window schedules zero wakes");
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);
    assert!(rt.wake_deadline().is_some());

    // 4. Non-empty selection hides caret and schedules zero wakes.
    rt.key(KeyEvent { key: Key::Left, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 0);
    assert_eq!(rt.wake_deadline(), None, "range selection schedules zero wakes");
    rt.key(KeyEvent::from(Key::Right));
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);
    assert!(rt.wake_deadline().is_some());

    // 5. OS blink disabled (e.g. Windows INFINITE / Linux cursor-blink=false / macOS non-blinking)
    //    keeps caret solid.
    rt.set_system_caret_blink(None);
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1);
    assert_eq!(rt.wake_deadline(), None, "OS blink disabled schedules zero wakes");
    rt.set_system_caret_blink(Some((0.5, 0.5)));
    rt.frame(0.0);
    assert!(rt.wake_deadline().is_some());

    // 6. El::caret_blink(false) opt-out keeps caret solid with zero wakes.
    rt.update(|s, _| s.blink = false);
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1);
    assert_eq!(rt.wake_deadline(), None, "El::caret_blink(false) schedules zero wakes");
}

#[test]
fn hard_caret_blink_follows_system_setting_under_reduced_motion() {
    let mut rt = Runtime::new(FieldState::focused("hello"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.set_system_caret_blink(Some((0.5, 0.5)));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    let commits = rt.stats.commits;
    assert_eq!(caret_quads(&rt), 1);
    assert!(rt.wake_deadline().is_some(), "hard blink stays armed under system reduced motion");

    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 0, "hard blink hides caret under system reduced motion");
    assert!(rt.wake_deadline().is_some());
    assert_eq!(rt.stats.commits, commits, "hard blink under reduced motion stays render-side");

    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1, "hard blink reappears under system reduced motion");
    assert_eq!(rt.stats.commits, commits);

    // Disabling the OS cursor-blink setting still keeps the caret solid with zero wakes.
    rt.set_system_caret_blink(None);
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1);
    assert_eq!(rt.wake_deadline(), None, "OS blink disabled wins under reduced motion");

    // View-level cx.reduced_motion(true) also leaves hard blinking to the system setting.
    rt.set_system_reduced_motion(false);
    rt.set_system_caret_blink(Some((0.5, 0.5)));
    rt.update(|s, _| s.reduced = true);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 0, "hard blink hides caret under cx.reduced_motion(true)");
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1, "hard blink reappears under cx.reduced_motion(true)");

    // Element-level opt-out still keeps the caret solid with zero wakes.
    rt.update(|s, _| s.blink = false);
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1);
    assert_eq!(rt.wake_deadline(), None, "El::caret_blink(false) wins under reduced motion");
}

#[test]
fn idle_cutoff_rests_solid_with_zero_wakes_and_resumes_on_typing() {
    let mut rt = Runtime::new(FieldState::focused("hello"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);

    // Advance past the 60 s idle cutoff.
    rt.frame(60.0);
    assert_eq!(caret_quads(&rt), 1, "caret rests solid after idle cutoff");
    assert_eq!(rt.wake_deadline(), None, "no wakes after 60 s idle cutoff");

    // Typing resumes blinking.
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);
    assert!(rt.wake_deadline().is_some(), "typing resumes blink wakes");
}

#[test]
fn cached_subtree_focused_field_still_blinks() {
    let mut state = FieldState::focused("cached");
    state.cached = true;
    let mut rt = Runtime::new(state, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!(caret_quads(&rt), 1);
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 0, "focused field inside El::cache() must still blink off");
    rt.frame(0.5);
    assert_eq!(caret_quads(&rt), 1, "focused field inside El::cache() must still blink back on");
}
