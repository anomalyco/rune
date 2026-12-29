use crate::{
    Color, Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, ScrollSpec,
    col, el,
};

const FRAME: f64 = 1.0 / 60.0;

#[derive(Default)]
struct ShiftState {
    shift_top: f32,
    rows: usize,
    scrollable: bool,
}

fn list_view(s: &ShiftState, _: &mut Cx<ShiftState>) -> El {
    let items = (0..s.rows).map(|i| {
        el().key(format!("row-{i}"))
            .label(format!("Row {i}"))
            .role("option")
            .w_full()
            .h(30.0)
            .focusable(true)
            .focus_highlight(Color::WHITE.alpha(0.3))
            .on_press(|_: &mut ShiftState| {})
    });
    let list = col()
        .key("list")
        .role("listbox")
        .focus_group()
        .w_full()
        .children(items);
    if s.scrollable {
        col().key("root").size(200.0, 90.0).child(
            col()
                .key("scroll")
                .size(200.0, 90.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    } else {
        let mut root = col().key("root").size(200.0, 200.0);
        if s.shift_top > 0.0 {
            root = root.child(el().key("spacer").w_full().h(s.shift_top));
        }
        root.child(list)
    }
}

fn focus_key(rt: &Runtime<ShiftState>) -> Option<String> {
    rt.kbd.focus.path().and_then(|p| p.rsplit('/').next()).map(str::to_owned)
}

fn settle(rt: &mut Runtime<ShiftState>, frames: usize) {
    for _ in 0..frames {
        rt.frame(FRAME);
    }
}

#[test]
fn layout_shift_under_stationary_pointer_after_key_does_not_steal_focus_until_move() {
    let mut rt = Runtime::new(
        ShiftState { shift_top: 0.0, rows: 5, scrollable: false },
        list_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park the pointer over row-1 (y in 30..60).
    rt.pointer_move(40.0, 45.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-1"));
    assert!(rt.kbd.focus.hovered());

    // Navigate down with the keyboard to row-2.
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-2"));
    assert!(!rt.kbd.focus.hovered());

    // Shift layout down by 30px so row-0 now sits beneath the stationary pointer at (40, 45).
    rt.update(|s, _| s.shift_top = 30.0);
    settle(&mut rt, 4);
    assert_eq!(
        focus_key(&rt).as_deref(),
        Some("row-2"),
        "stationary pointer must not steal focus_highlight when layout shifts after a key"
    );
    assert!(!rt.kbd.focus.hovered());

    // A second key press keeps the deferred hover-focus update intact.
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-3"));

    // A redundant pointer_move at the exact same coordinates is not real movement.
    rt.pointer_move(40.0, 45.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-3"));

    // Moving the pointer even 1px within the same newly-underneath row-0 transfers focus to row-0.
    rt.pointer_move(41.0, 45.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-0"));
    assert!(rt.kbd.focus.hovered());
}

#[test]
fn keyboard_scroll_and_repeat_key_under_stationary_pointer_keep_focus() {
    let mut rt = Runtime::new(
        ShiftState { shift_top: 0.0, rows: 10, scrollable: true },
        list_view,
        (200.0, 90.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park the pointer over the top visible slot (row-0, y in 0..30).
    rt.pointer_move(40.0, 15.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-0"));

    // Step down past the 90px viewport using key + repeat_key so rows scroll beneath (40, 15).
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    settle(&mut rt, 2);
    for _ in 0..4 {
        rt.repeat_key(KeyEvent { key: Key::Down, mods: Mods::default() });
        settle(&mut rt, 3);
    }
    rt.settle_all();
    settle(&mut rt, 3);
    assert_eq!(
        focus_key(&rt).as_deref(),
        Some("row-5"),
        "rows scrolling under a stationary pointer must not steal focus during keyboard navigation"
    );
    assert!(!rt.kbd.focus.hovered());

    // Once the pointer actually moves inside the top slot, focus moves to whichever row sits there.
    let hovered_key = rt
        .pointer
        .hovered
        .as_deref()
        .and_then(|p| p.rsplit('/').next())
        .map(str::to_owned);
    assert_ne!(hovered_key.as_deref(), Some("row-0"));
    assert_ne!(hovered_key.as_deref(), Some("row-5"));
    rt.pointer_move(42.0, 15.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt), hovered_key);
    assert!(rt.kbd.focus.hovered());
}

#[test]
fn physical_key_suppresses_stationary_hover_focus_but_bare_modifier_does_not() {
    let mut rt = Runtime::new(
        ShiftState { shift_top: 0.0, rows: 4, scrollable: false },
        list_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.pointer_move(40.0, 45.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-1"));

    // A bare modifier press is not keyboard navigation, so layout shift still updates hover focus.
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::ShiftLeft,
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    });
    rt.update(|s, _| s.shift_top = 30.0);
    settle(&mut rt, 3);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-0"));

    // A real physical ArrowDown (as dispatched by desktop hosts) suppresses stationary hover focus.
    rt.physical_key_input(
        PhysicalInput::Key {
            key: PhysicalKeyCode::ArrowDown,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        KeyEvent { key: Key::Down, mods: Mods::default() },
        None,
    );
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-1"));

    rt.physical_key_input(
        PhysicalInput::Key {
            key: PhysicalKeyCode::ArrowDown,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        KeyEvent { key: Key::Down, mods: Mods::default() },
        None,
    );
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-2"));

    // Shift layout back so row-1 moves under the stationary pointer at (40, 45).
    rt.update(|s, _| s.shift_top = 0.0);
    settle(&mut rt, 3);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-2"));

    // Moving the pointer releases suppression and focuses row-1.
    rt.pointer_move(41.0, 45.0);
    settle(&mut rt, 2);
    assert_eq!(focus_key(&rt).as_deref(), Some("row-1"));
}
