//! Toast & ToastRegion: defaults, custom children slot, wrap_title, width, pin/gap, hover and focus-within callbacks.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Runtime, Tx, col, el, text};
use rune_kit::{Button, Kit, Progress, Toast, ToastRegion, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element `{key}` not found"))
        .target
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Default::default() });
    settle(rt);
}

#[test]
fn toast_and_region_defaults_stay_unchanged() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let long_title =
            "A deliberately long toast title that must stay on a single truncated line by default";
        let t1 = Toast::new("first", long_title).closable().build(&k);
        let t2 = Toast::new("second", "Second").build(&k);
        root(col(), [ToastRegion::new().toast(t1).toast(t2).build(&k)])
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    let first = find_rect(&rt, "first");
    let second = find_rect(&rt, "second");
    let title = find_rect(&rt, "title");
    let region = find_rect(&rt, "toast-region");

    assert!((first[2] - 320.0).abs() < 0.5, "default Toast width is 320 pt, got {}", first[2]);
    assert!(
        (title[3] - 20.0).abs() < 0.5,
        "default truncated title stays one 20 pt line, got {}",
        title[3]
    );
    assert!(
        ((region[0] + region[2]) - (800.0 - 32.0)).abs() < 0.5,
        "default right inset is 32 pt: region={region:?}"
    );
    assert!(
        ((region[1] + region[3]) - (600.0 - 48.0)).abs() < 0.5,
        "default bottom inset is 48 pt: region={region:?}"
    );
    let gap = second[1] - (first[1] + first[3]);
    assert!((gap - 12.0).abs() < 0.5, "default ToastRegion gap is 12 pt, got {gap}");
}

#[test]
fn toast_width_wrap_title_and_custom_children_layout() {
    struct State {
        width: f32,
        wrap: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let long_title =
            "Background export encountered three validation warnings across multiple workspace files";
        let toast = Toast::new("job", long_title)
            .width(s.width)
            .wrap_title(s.wrap)
            .description("Inspect details before retrying.")
            .child(Progress::new(Some(0.6)).build(&k).key("progress-bar"))
            .child(text("Details: line 42").key("details-line"))
            .action(&k, "Retry", true, |_: &mut State, _: &mut Tx| {})
            .closable()
            .build(&k);
        root(col(), [ToastRegion::new().toast(toast).build(&k)])
    }

    let mut rt = Runtime::new(State { width: 420.0, wrap: true }, view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    let card = find_rect(&rt, "job");
    let top = find_rect(&rt, "top");
    let title = find_rect(&rt, "title");
    let close = find_rect(&rt, "close");
    let progress = find_rect(&rt, "progress-bar");
    let details = find_rect(&rt, "details-line");
    let actions = find_rect(&rt, "actions");

    assert!((card[2] - 420.0).abs() < 0.5, "custom width is 420 pt, got {}", card[2]);
    assert!(title[3] > 24.0, "wrapped title should span multiple lines, got height {}", title[3]);
    assert!(
        title[0] + title[2] <= close[0] + 0.5,
        "wrapped title must not run under close button: title={title:?} close={close:?}"
    );
    assert!(
        top[1] + top[3] <= progress[1] + 0.5,
        "custom child sits below header row: top={top:?} progress={progress:?}"
    );
    assert!(
        progress[1] + progress[3] <= details[1] + 0.5,
        "second custom child follows first: progress={progress:?} details={details:?}"
    );
    assert!(
        details[1] + details[3] <= actions[1] + 0.5,
        "custom children sit above actions row: details={details:?} actions={actions:?}"
    );

    // Non-finite width is ignored (keeps default 320); negative clamps to 0 (padding floor 24 pt).
    rt.update(|s, _| s.width = f32::NAN);
    settle(&mut rt);
    assert!((find_rect(&rt, "job")[2] - 320.0).abs() < 0.5);

    rt.update(|s, _| s.width = 0.0);
    settle(&mut rt);
    let zero_w = find_rect(&rt, "job")[2];
    rt.update(|s, _| s.width = -40.0);
    settle(&mut rt);
    assert!((find_rect(&rt, "job")[2] - zero_w).abs() < 0.5, "negative width clamps to 0.0");
}

#[test]
fn toast_region_pin_and_gap_override_defaults() {
    struct State {
        pin: [Option<f32>; 4],
        gap: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let [l, t, r, b] = s.pin;
        let region = ToastRegion::new()
            .pin(l, t, r, b)
            .gap(s.gap)
            .toast(Toast::new("a", "First").build(&k))
            .toast(Toast::new("b", "Second").build(&k))
            .build(&k);
        root(col(), [region])
    }

    // Top-left pin with 24 pt gap.
    let mut rt = Runtime::new(
        State { pin: [Some(16.0), Some(20.0), None, None], gap: 24.0 },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let region = find_rect(&rt, "toast-region");
    let a = find_rect(&rt, "a");
    let b = find_rect(&rt, "b");
    assert!((region[0] - 16.0).abs() < 0.5, "left pin 16 pt: {region:?}");
    assert!((region[1] - 20.0).abs() < 0.5, "top pin 20 pt: {region:?}");
    assert!(((b[1] - (a[1] + a[3])) - 24.0).abs() < 0.5, "gap 24 pt: a={a:?} b={b:?}");

    // Bottom-right custom inset with negative gap clamped to 0.
    rt.update(|s, _| {
        s.pin = [None, None, Some(12.0), Some(18.0)];
        s.gap = -8.0;
    });
    settle(&mut rt);

    let region = find_rect(&rt, "toast-region");
    let a = find_rect(&rt, "a");
    let b = find_rect(&rt, "b");
    assert!(((region[0] + region[2]) - (800.0 - 12.0)).abs() < 0.5, "right pin 12 pt: {region:?}");
    assert!(((region[1] + region[3]) - (600.0 - 18.0)).abs() < 0.5, "bottom pin 18 pt: {region:?}");
    assert!((b[1] - (a[1] + a[3])).abs() < 0.5, "negative gap clamps to 0: a={a:?} b={b:?}");
}

#[test]
fn toast_hover_and_focus_within_callbacks_track_pointer_and_keyboard() {
    #[derive(Default)]
    struct State {
        hover_log: Vec<bool>,
        focus_log: Vec<bool>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let outside = Button::new("Outside").build(&k).key("outside");
        let toast = Toast::new("job", "Building")
            .child(Button::new("Details").build(&k).key("details"))
            .action(&k, "Cancel", false, |_: &mut State, _: &mut Tx| {})
            .closable()
            .on_hover_change(|s: &mut State, over, _| s.hover_log.push(over))
            .on_focus_within_change(|s: &mut State, within, _| s.focus_log.push(within))
            .build(&k);
        root(col().padding(20.0).child(outside), [ToastRegion::new().toast(toast).build(&k)])
    }

    let mut rt = Runtime::new(State::default(), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Initial unfocused / unhovered mount emits nothing.
    assert!(rt.state.hover_log.is_empty());
    assert!(rt.state.focus_log.is_empty());

    let card = find_rect(&rt, "job");
    let close = find_rect(&rt, "close");

    // Hover toast surface -> true; move onto close button inside toast -> stays inside; leave -> false.
    rt.pointer_move(card[0] + 10.0, card[1] + 10.0);
    settle(&mut rt);
    assert_eq!(rt.state.hover_log, vec![true]);

    rt.pointer_move(close[0] + close[2] * 0.5, close[1] + close[3] * 0.5);
    settle(&mut rt);
    assert_eq!(rt.state.hover_log, vec![true], "moving onto descendant does not leave toast");

    rt.pointer_move(10.0, 10.0);
    settle(&mut rt);
    assert_eq!(rt.state.hover_log, vec![true, false]);

    // Tab: outside -> close (true) -> details (silent) -> Cancel (silent) -> outside (false).
    tab(&mut rt); // focuses "outside"
    assert!(rt.state.focus_log.is_empty());

    tab(&mut rt); // focuses "close" inside toast
    assert_eq!(rt.state.focus_log, vec![true]);

    tab(&mut rt); // focuses "details" inside toast
    tab(&mut rt); // focuses "Cancel" inside toast
    assert_eq!(rt.state.focus_log, vec![true], "moving focus among toast descendants stays silent");

    tab(&mut rt); // wraps back to "outside"
    assert_eq!(rt.state.focus_log, vec![true, false]);
}

#[test]
fn toast_state_independent_hover_and_focus_within_callbacks_fire() {
    struct Logs {
        hover: Rc<RefCell<Vec<bool>>>,
        focus: Rc<RefCell<Vec<bool>>>,
    }
    fn view(s: &Logs, _: &mut Cx<Logs>) -> El {
        let k = Kit::neutral(true);
        let h = Rc::clone(&s.hover);
        let f = Rc::clone(&s.focus);
        let outside = el().key("outside").size(40.0, 20.0).focusable(true);
        let toast = Toast::new("any", "Synced")
            .closable()
            .on_hover_change_any(move |over, _| h.borrow_mut().push(over))
            .on_focus_within_change_any(move |within, _| f.borrow_mut().push(within))
            .build(&k);
        root(col().padding(20.0).child(outside), [ToastRegion::new().toast(toast).build(&k)])
    }

    let hover = Rc::new(RefCell::new(Vec::new()));
    let focus = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        Logs { hover: Rc::clone(&hover), focus: Rc::clone(&focus) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let card = find_rect(&rt, "any");
    rt.pointer_move(card[0] + 10.0, card[1] + 10.0);
    settle(&mut rt);
    rt.pointer_move(5.0, 5.0);
    settle(&mut rt);
    assert_eq!(*hover.borrow(), vec![true, false]);

    tab(&mut rt); // outside
    tab(&mut rt); // close inside toast
    tab(&mut rt); // back to outside
    assert_eq!(*focus.borrow(), vec![true, false]);
}
