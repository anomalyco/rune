//! Regression tests ensuring built-in keyboard scrolling does not rebuild the app view.
use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{
    Cx, Direction, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, ScrollPos,
    ScrollSource, ScrollSpec, TextEdit, TextStyle, col, el, row, text, text_input,
};

struct PlainState {
    builds: Cell<usize>,
    offsets: Rc<RefCell<Vec<(f32, ScrollSource)>>>,
    count: usize,
}

fn plain_view(s: &PlainState, _: &mut Cx<PlainState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let offsets = s.offsets.clone();
    col()
        .key("scroll")
        .focusable(true)
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |pos: ScrollPos| {
            offsets.borrow_mut().push((pos.offset[1], pos.source));
        })
        .child(el().key("content").w_full().h(10000.0).min_h(10000.0))
        .child(text(s.count.to_string()).key("count"))
}

fn scroll_offset<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.iter_nodes().find(|n| n.named(key)).expect("scroll node").id;
    rt.scroll.scrolls[&id].offset
}

fn content_top<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("content element").rect[1]
}

fn key_ev(key: Key, shift: bool) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift, ..Mods::default() } }
}

fn phys_key(code: PhysicalKeyCode, key: Key, shift: bool) -> (PhysicalInput, Option<KeyEvent>) {
    let mods = Mods { shift, ..Mods::default() };
    (
        PhysicalInput::Key { key: code, mods, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
        Some(KeyEvent { key, mods }),
    )
}

#[test]
fn keyboard_scroll_does_not_rebuild_view_or_warn() {
    crate::tooling::perf_warn::take_log();
    for use_physical in [false, true] {
        let offsets = Rc::new(RefCell::new(Vec::new()));
        let mut rt = Runtime::new(
            PlainState { builds: Cell::new(0), offsets: offsets.clone(), count: 0 },
            plain_view,
            (400.0, 300.0),
            Env::default(),
        );
        rt.frame(0.016);
        rt.update(|_, tx| tx.focus("scroll", false));
        rt.frame(0.016);

        let builds_before = rt.state.builds.get();
        let commits_before = rt.stats.commits;
        let live_skips_before = rt.live_only_events();
        offsets.borrow_mut().clear();

        // Advance past the 0.25s debug live-only check window to ensure built-in scrolling
        // never triggers periodic live-only check commits or warnings either.
        let sequence = [
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::ArrowUp, Key::Up, false),
            (PhysicalKeyCode::Space, Key::Text(" ".into()), false),
            (PhysicalKeyCode::Space, Key::Text(" ".into()), true),
            (PhysicalKeyCode::PageDown, Key::PageDown, false),
            (PhysicalKeyCode::PageDown, Key::PageDown, false),
            (PhysicalKeyCode::PageUp, Key::PageUp, false),
            (PhysicalKeyCode::End, Key::End, false),
            // At bottom edge: still consumed, still zero view rebuilds.
            (PhysicalKeyCode::ArrowDown, Key::Down, false),
            (PhysicalKeyCode::Home, Key::Home, false),
            // At top edge: still consumed, still zero view rebuilds.
            (PhysicalKeyCode::ArrowUp, Key::Up, false),
            (PhysicalKeyCode::PageDown, Key::PageDown, false),
        ];

        for (code, key, shift) in sequence {
            rt.core_mut().take_key_consumed();
            if use_physical {
                let (ev, fallback) = phys_key(code, key, shift);
                rt.physical_with_fallback(ev, fallback);
            } else {
                rt.key(key_ev(key, shift));
            }
            rt.frame(0.02);
            assert!(
                rt.core_mut().take_key_consumed(),
                "built-in scroll key {code:?} (physical={use_physical}) must report consumed"
            );
        }

        assert!(
            scroll_offset(&rt, "scroll") > 200.0,
            "final PageDown must have scrolled the viewport (physical={use_physical}), got {}",
            scroll_offset(&rt, "scroll")
        );
        assert!(
            content_top(&rt, "content") < -200.0,
            "painted content rect must follow scroll offset without view rebuild (physical={use_physical}), got {}",
            content_top(&rt, "content")
        );
        assert_eq!(
            rt.state.builds.get() - builds_before,
            0,
            "built-in keyboard scroll must not rebuild app view (physical={use_physical})"
        );
        assert_eq!(
            rt.stats.commits - commits_before,
            0,
            "built-in keyboard scroll must not run commits on plain view (physical={use_physical})"
        );
        assert_eq!(
            rt.live_only_events() - live_skips_before,
            0,
            "built-in keyboard scroll must not count as user Tx::live_only (physical={use_physical})"
        );
        assert!(
            rt.live_only_warnings().is_empty(),
            "built-in keyboard scroll must not emit live_only warnings: {:?}",
            rt.live_only_warnings()
        );
        assert!(
            offsets.borrow().iter().any(|&(y, src)| y > 200.0 && src == ScrollSource::Direct),
            "on_scroll_offset must fire with ScrollSource::Direct (physical={use_physical}): {:?}",
            offsets.borrow()
        );
    }

    let scroll_warns: Vec<_> = crate::tooling::perf_warn::take_log()
        .into_iter()
        .filter(|l| l.contains("of a scroll"))
        .collect();
    assert!(
        scroll_warns.is_empty(),
        "built-in keyboard scroll must not trip scroll-commit perf warning: {scroll_warns:?}"
    );
}

struct VirtualState {
    builds: Cell<usize>,
    offsets: Rc<RefCell<Vec<(f32, ScrollSource)>>>,
}

fn virtual_view(s: &VirtualState, _: &mut Cx<VirtualState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let offsets = s.offsets.clone();
    col()
        .key("scroll")
        .focusable(true)
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |pos: ScrollPos| {
            offsets.borrow_mut().push((pos.offset[1], pos.source));
        })
        .child(col().key("rows").w_full().growth(crate::GrowthSpec::default()).virtual_rows(
            500,
            40.0,
            |_: &VirtualState, i| std::borrow::Cow::Owned(format!("r{i}")),
            |_: &VirtualState, i| el().w_full().h(40.0).child(text(format!("row {i}"))),
        ))
}

#[test]
fn keyboard_scroll_on_virtual_rows_remounts_without_rebuilding_view() {
    let offsets = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        VirtualState { builds: Cell::new(0), offsets: offsets.clone() },
        virtual_view,
        (400.0, 300.0),
        Env::default(),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("scroll", false));
    rt.frame(0.016);

    let builds_before = rt.state.builds.get();
    offsets.borrow_mut().clear();

    // Jump straight to the end via End, then page up a few times, then arrow down, then Home.
    for key in [Key::End, Key::PageUp, Key::PageUp, Key::Down, Key::Down] {
        rt.key(key_ev(key, false));
        rt.frame(0.016);
    }
    let deep_offset = scroll_offset(&rt, "scroll");
    assert!(deep_offset > 15000.0, "End + PageUp must reach deep into virtual list, got {deep_offset}");
    assert!(
        rt.tree.find_slot(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r4"))).is_some(),
        "virtual rows near the bottom must mount on keyboard scroll"
    );

    rt.key(key_ev(Key::Home, false));
    rt.frame(0.016);
    assert_eq!(scroll_offset(&rt, "scroll"), 0.0, "Home must scroll back to top");
    assert!(
        rt.tree.find_slot(|n| n.key.as_deref() == Some("r0")).is_some(),
        "top virtual row must remount after Home"
    );
    assert_eq!(
        rt.state.builds.get() - builds_before,
        0,
        "keyboard scrolling a virtual list must remount rows without rebuilding the app view"
    );
    assert!(
        offsets.borrow().iter().any(|&(y, src)| y > 15000.0 && src == ScrollSource::Direct),
        "on_scroll_offset must fire during virtual keyboard scroll: {:?}",
        offsets.borrow()
    );
}

#[test]
fn keyboard_scroll_respects_user_on_key_handlers() {
    fn view(s: &PlainState, _: &mut Cx<PlainState>) -> El {
        s.builds.set(s.builds.get() + 1);
        col()
            .key("scroll")
            .focusable(true)
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .on_key(|s: &mut PlainState, ev, _| {
                if ev.key == Key::Text("x".into()) {
                    s.count += 1;
                    return true;
                }
                false
            })
            .child(el().w_full().h(5000.0).min_h(5000.0))
            .child(text(s.count.to_string()).key("count"))
    }
    let mut rt = Runtime::new(
        PlainState { builds: Cell::new(0), offsets: Rc::new(RefCell::new(Vec::new())), count: 0 },
        view,
        (400.0, 300.0),
        Env::default(),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("scroll", false));
    rt.frame(0.016);

    let builds_before = rt.state.builds.get();
    // Declined by on_key -> falls through to built-in keyboard scroll -> zero view rebuilds.
    rt.key(key_ev(Key::Down, false));
    rt.frame(0.016);
    assert_eq!(scroll_offset(&rt, "scroll"), 40.0);
    assert_eq!(rt.state.builds.get() - builds_before, 0);

    // Handled by on_key -> mutates state -> rebuilds view as expected.
    rt.key(key_ev(Key::Text("x".into()), false));
    rt.frame(0.016);
    assert_eq!(rt.state.count, 1);
    assert_eq!(rt.state.builds.get() - builds_before, 1);
}

#[test]
fn physical_keyboard_scroll_does_not_trigger_unhandled_fallback() {
    let mut rt = Runtime::new(
        PlainState { builds: Cell::new(0), offsets: Rc::new(RefCell::new(Vec::new())), count: 0 },
        plain_view,
        (400.0, 300.0),
        Env::default(),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("scroll", false));
    rt.frame(0.016);

    let builds_before = rt.state.builds.get();
    let (ev, fallback) = phys_key(PhysicalKeyCode::PageDown, Key::PageDown, false);
    rt.core_mut().take_key_consumed();
    let app_close_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = app_close_ran.clone();
    rt.physical_then(
        ev,
        fallback,
        None,
        Some(physical_dispatch::Unhandled::Menu(std::sync::Arc::new(move || {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }))),
    );
    rt.frame(0.016);
    assert!(rt.core_mut().take_key_consumed(), "physical PageDown scroll must report consumed");
    assert!(!app_close_ran.load(std::sync::atomic::Ordering::SeqCst), "unhandled fallback must not run when built-in scroll consumed the key");
    assert!(scroll_offset(&rt, "scroll") > 200.0, "physical PageDown must scroll");
    assert_eq!(rt.state.builds.get() - builds_before, 0, "physical PageDown scroll must not rebuild view");
}

fn scroll_x_offset<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.iter_nodes().find(|n| n.named(key)).expect("scroll node").id;
    rt.scroll.scrolls[&id].x.offset
}

fn content_left<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("content element").rect[0]
}

fn focused_element_key<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn keyboard_horizontal_scroll_x_moves_without_rebuilding_view() {
    crate::tooling::perf_warn::take_log();
    fn view(s: &PlainState, _: &mut Cx<PlainState>) -> El {
        s.builds.set(s.builds.get() + 1);
        let offsets = s.offsets.clone();
        row()
            .key("wide")
            .focusable(true)
            .size(300.0, 120.0)
            .scroll_x()
            .on_scroll_offset(move |pos: ScrollPos| {
                offsets.borrow_mut().push((pos.offset[0], pos.source));
            })
            .child(el().key("content").size(1200.0, 120.0).min_w(1200.0))
    }

    for use_physical in [false, true] {
        let offsets = Rc::new(RefCell::new(Vec::new()));
        let mut rt = Runtime::new(
            PlainState { builds: Cell::new(0), offsets: offsets.clone(), count: 0 },
            view,
            (300.0, 120.0),
            Env::default(),
        );
        rt.frame(0.016);
        rt.update(|_, tx| tx.focus("wide", false));
        rt.frame(0.016);

        let builds_before = rt.state.builds.get();
        let commits_before = rt.stats.commits;
        let live_skips_before = rt.live_only_events();
        offsets.borrow_mut().clear();

        let send = |rt: &mut Runtime<PlainState>, code: PhysicalKeyCode, key: Key, mods: Mods| {
            rt.core_mut().take_key_consumed();
            if use_physical {
                let ev = PhysicalInput::Key {
                    key: code,
                    mods,
                    pressed: true,
                    repeat: false,
                    text: None,
                    consumed_mods: Default::default(),
                };
                rt.physical_with_fallback(ev, Some(KeyEvent { key, mods }));
            } else {
                rt.key(KeyEvent { key, mods });
            }
            rt.frame(0.02);
            rt.core_mut().take_key_consumed()
        };

        let plain = Mods::default();
        // Line steps, page steps, Home/End, and clamped edge consumption.
        let steps = [
            (PhysicalKeyCode::ArrowRight, Key::Right, 40.0),
            (PhysicalKeyCode::ArrowRight, Key::Right, 80.0),
            (PhysicalKeyCode::ArrowLeft, Key::Left, 40.0),
            (PhysicalKeyCode::PageDown, Key::PageDown, 310.0),
            (PhysicalKeyCode::PageUp, Key::PageUp, 40.0),
            (PhysicalKeyCode::End, Key::End, 900.0),
            // At right edge: clamped and still consumed.
            (PhysicalKeyCode::ArrowRight, Key::Right, 900.0),
            (PhysicalKeyCode::Home, Key::Home, 0.0),
            // At left edge: clamped and still consumed.
            (PhysicalKeyCode::ArrowLeft, Key::Left, 0.0),
            (PhysicalKeyCode::PageDown, Key::PageDown, 270.0),
        ];
        for (code, key, expected_x) in steps {
            let consumed = send(&mut rt, code, key, plain);
            assert!(consumed, "horizontal scroll key {code:?} (physical={use_physical}) must be consumed");
            assert!(
                (scroll_x_offset(&rt, "wide") - expected_x).abs() < 1e-4,
                "after {code:?} (physical={use_physical}), expected x={expected_x}, got {}",
                scroll_x_offset(&rt, "wide")
            );
        }

        // Unrelated vertical or modified keys do not scroll x.
        assert!(!send(&mut rt, PhysicalKeyCode::ArrowDown, Key::Down, plain));
        assert!(!send(&mut rt, PhysicalKeyCode::ArrowUp, Key::Up, plain));
        assert!(!send(&mut rt, PhysicalKeyCode::ArrowRight, Key::Right, Mods { shift: true, ..plain }));
        assert!(!send(&mut rt, PhysicalKeyCode::ArrowRight, Key::Right, Mods { ctrl: true, ..plain }));
        assert!((scroll_x_offset(&rt, "wide") - 270.0).abs() < 1e-4);

        assert!(
            content_left(&rt, "content") < -200.0,
            "painted content rect must follow horizontal scroll offset (physical={use_physical}), got {}",
            content_left(&rt, "content")
        );
        assert_eq!(rt.state.builds.get() - builds_before, 0, "horizontal keyboard scroll must not rebuild view");
        assert_eq!(rt.stats.commits - commits_before, 0, "horizontal keyboard scroll must not run commits");
        assert_eq!(rt.live_only_events() - live_skips_before, 0);
        assert!(rt.live_only_warnings().is_empty());
        assert!(
            offsets.borrow().iter().any(|&(x, src)| x > 200.0 && src == ScrollSource::Direct),
            "on_scroll_offset must fire with ScrollSource::Direct (physical={use_physical}): {:?}",
            offsets.borrow()
        );
    }

    let scroll_warns: Vec<_> = crate::tooling::perf_warn::take_log()
        .into_iter()
        .filter(|l| l.contains("of a scroll"))
        .collect();
    assert!(scroll_warns.is_empty(), "horizontal keyboard scroll must not trip scroll-commit warnings: {scroll_warns:?}");
}

#[test]
fn keyboard_horizontal_scroll_x_rtl_follows_visual_arrows_and_logical_home_end() {
    fn view(s: &PlainState, _: &mut Cx<PlainState>) -> El {
        s.builds.set(s.builds.get() + 1);
        col()
            .key("wide")
            .focusable(true)
            .dir(Direction::Rtl)
            .size(300.0, 120.0)
            .scroll_x()
            .child(el().key("content").size(1200.0, 120.0).min_w(1200.0))
    }

    let mut rt = Runtime::new(
        PlainState { builds: Cell::new(0), offsets: Rc::new(RefCell::new(Vec::new())), count: 0 },
        view,
        (300.0, 120.0),
        Env::default(),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("wide", false));
    rt.frame(0.016);
    let builds_before = rt.state.builds.get();

    // RTL starts at right edge (offset 0): Left reveals content to the left, Right returns toward start.
    for (key, expected_x) in [
        (Key::Left, 40.0),
        (Key::Right, 0.0),
        (Key::Right, 0.0),
        (Key::PageDown, 270.0),
        (Key::PageUp, 0.0),
        (Key::End, 900.0),
        (Key::Left, 900.0),
        (Key::Home, 0.0),
    ] {
        rt.core_mut().take_key_consumed();
        rt.key(key_ev(key.clone(), false));
        rt.frame(0.016);
        assert!(rt.core_mut().take_key_consumed(), "RTL scroll key {key:?} must be consumed");
        assert!(
            (scroll_x_offset(&rt, "wide") - expected_x).abs() < 1e-4,
            "RTL after {key:?}: expected x={expected_x}, got {}",
            scroll_x_offset(&rt, "wide")
        );
    }
    assert_eq!(rt.state.builds.get() - builds_before, 0, "RTL horizontal keyboard scroll must not rebuild view");
}

#[test]
fn keyboard_scroll_xy_moves_both_axes_and_scroll_y_ignores_left_right() {
    struct AxisCase {
        scroll_xy_mode: bool,
        content_w: f32,
        content_h: f32,
        builds: Cell<usize>,
    }
    fn view(s: &AxisCase, _: &mut Cx<AxisCase>) -> El {
        s.builds.set(s.builds.get() + 1);
        let vp = col().key("vp").focusable(true).size(300.0, 200.0);
        let vp = if s.scroll_xy_mode {
            vp.scroll_xy()
        } else {
            vp.scroll(ScrollSpec { stick_bottom: false })
        };
        vp.child(el().size(s.content_w, s.content_h).min_w(s.content_w).min_h(s.content_h))
    }

    // 1. scroll_xy overflowing on both axes: arrows scroll their own axis; Page/Home/End scroll y.
    let mut rt = Runtime::new(
        AxisCase { scroll_xy_mode: true, content_w: 1200.0, content_h: 1000.0, builds: Cell::new(0) },
        view,
        (300.0, 200.0),
        Env::default(),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("vp", false));
    rt.frame(0.016);
    let builds_before = rt.state.builds.get();

    for (key, want_x, want_y) in [
        (Key::Right, 40.0, 0.0),
        (Key::Down, 40.0, 40.0),
        (Key::Left, 0.0, 40.0),
        (Key::Up, 0.0, 0.0),
        (Key::PageDown, 0.0, 180.0),
        (Key::End, 0.0, 800.0),
        (Key::Home, 0.0, 0.0),
    ] {
        rt.key(key_ev(key.clone(), false));
        rt.frame(0.016);
        assert!(
            (scroll_x_offset(&rt, "vp") - want_x).abs() < 1e-4 && (scroll_offset(&rt, "vp") - want_y).abs() < 1e-4,
            "scroll_xy both axes after {key:?}: want ({want_x}, {want_y}), got ({}, {})",
            scroll_x_offset(&rt, "vp"),
            scroll_offset(&rt, "vp")
        );
    }
    assert_eq!(rt.state.builds.get() - builds_before, 0);

    // 2. scroll_xy overflowing only horizontally: Page/Home/End act on x; Down is ignored.
    let mut rt_x_only = Runtime::new(
        AxisCase { scroll_xy_mode: true, content_w: 1200.0, content_h: 100.0, builds: Cell::new(0) },
        view,
        (300.0, 200.0),
        Env::default(),
    );
    rt_x_only.frame(0.016);
    rt_x_only.update(|_, tx| tx.focus("vp", false));
    rt_x_only.frame(0.016);
    for (key, want_x) in [(Key::Right, 40.0), (Key::PageDown, 310.0), (Key::End, 900.0), (Key::Home, 0.0)] {
        rt_x_only.key(key_ev(key, false));
        rt_x_only.frame(0.016);
        assert!((scroll_x_offset(&rt_x_only, "vp") - want_x).abs() < 1e-4);
    }
    rt_x_only.core_mut().take_key_consumed();
    rt_x_only.key(key_ev(Key::Down, false));
    rt_x_only.frame(0.016);
    assert!(!rt_x_only.core_mut().take_key_consumed());

    // 3. scroll_y unchanged: Left and Right are ignored; Down scrolls vertically.
    let mut rt_y = Runtime::new(
        AxisCase { scroll_xy_mode: false, content_w: 300.0, content_h: 1000.0, builds: Cell::new(0) },
        view,
        (300.0, 200.0),
        Env::default(),
    );
    rt_y.frame(0.016);
    rt_y.update(|_, tx| tx.focus("vp", false));
    rt_y.frame(0.016);
    for key in [Key::Left, Key::Right] {
        rt_y.core_mut().take_key_consumed();
        rt_y.key(key_ev(key, false));
        rt_y.frame(0.016);
        assert!(!rt_y.core_mut().take_key_consumed(), "scroll_y must ignore Left/Right");
    }
    rt_y.key(key_ev(Key::Down, false));
    rt_y.frame(0.016);
    assert_eq!(scroll_offset(&rt_y, "vp"), 40.0);
    assert_eq!(scroll_x_offset(&rt_y, "vp"), 0.0);
}

#[test]
fn keyboard_horizontal_scroll_preserves_child_text_input_and_on_key_precedence() {
    struct State {
        edit: TextEdit,
        intercept_right: bool,
        custom_right: usize,
        builds: Cell<usize>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.builds.set(s.builds.get() + 1);
        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(200.0, 40.0)
            .on_edit(|s: &mut State| &mut s.edit);
        row()
            .key("wide")
            .focusable(true)
            .size(300.0, 80.0)
            .scroll_x()
            .on_key(|s: &mut State, ev, _| {
                if s.intercept_right && ev.key == Key::Right {
                    s.custom_right += 1;
                    return true;
                }
                false
            })
            .child(
                row()
                    .w(1200.0)
                    .min_w(1200.0)
                    .h(80.0)
                    .child(field)
                    .child(el().size(1000.0, 40.0)),
            )
    }

    let mut edit = TextEdit::new("hello");
    edit.set_caret(3);
    let mut rt = Runtime::new(
        State { edit, intercept_right: false, custom_right: 0, builds: Cell::new(0) },
        view,
        (300.0, 80.0),
        Env::default(),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.016);

    // Focused text input keeps Left, Right, Home, and End (and ancestor scroll_x does not take PageDown).
    for (key, want_caret) in [
        (Key::Left, (2, 2)),
        (Key::Right, (3, 3)),
        (Key::Home, (0, 0)),
        (Key::End, (5, 5)),
    ] {
        rt.key(key_ev(key.clone(), false));
        rt.frame(0.016);
        assert_eq!(rt.state.edit.range(), want_caret, "child text input must handle {key:?}");
        assert_eq!(scroll_x_offset(&rt, "wide"), 0.0, "child text input {key:?} must not scroll ancestor scroll_x");
    }

    rt.key(key_ev(Key::PageDown, false));
    rt.frame(0.016);
    assert_eq!(scroll_x_offset(&rt, "wide"), 0.0, "PageDown in child input must not scroll ancestor scroll_x");

    // Focused scroll_x itself: custom on_key intercepts Right, declined End/Left scroll x without rebuilds.
    rt.update(|s, tx| {
        s.intercept_right = true;
        tx.focus("wide", false);
    });
    rt.frame(0.016);
    rt.key(key_ev(Key::Right, false));
    rt.frame(0.016);
    assert_eq!(rt.state.custom_right, 1);
    assert_eq!(scroll_x_offset(&rt, "wide"), 0.0, "consumed on_key must prevent built-in horizontal scroll");

    let builds_before = rt.state.builds.get();
    rt.key(key_ev(Key::End, false));
    rt.frame(0.016);
    assert!((scroll_x_offset(&rt, "wide") - 900.0).abs() < 1e-4);
    rt.key(key_ev(Key::Left, false));
    rt.frame(0.016);
    assert!((scroll_x_offset(&rt, "wide") - 860.0).abs() < 1e-4);
    assert_eq!(rt.state.builds.get() - builds_before, 0);
}

#[test]
fn keyboard_horizontal_scroll_in_directional_focus_and_outer_vertical_scroll() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .directional_focus()
            .child(
                row()
                    .key("wide")
                    .focusable(true)
                    .size(300.0, 80.0)
                    .min_h(80.0)
                    .scroll_x()
                    .child(el().size(1200.0, 80.0).min_w(1200.0)),
            )
            .child(el().key("below").focusable(true).size(300.0, 80.0).min_h(80.0))
            .child(el().size(300.0, 1000.0).min_h(1000.0))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::default());
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("wide", false));
    rt.frame(0.016);

    // Focused scroll_x keeps Right and End on x rather than yielding to directional focus or outer scroll_y.
    rt.key(key_ev(Key::Right, false));
    rt.frame(0.016);
    assert_eq!(focused_element_key(&rt).as_deref(), Some("wide"));
    assert!((scroll_x_offset(&rt, "wide") - 40.0).abs() < 1e-4);

    rt.key(key_ev(Key::End, false));
    rt.frame(0.016);
    assert!((scroll_x_offset(&rt, "wide") - 900.0).abs() < 1e-4);
    assert_eq!(scroll_offset(&rt, "outer"), 0.0);

    // Down is not owned by x-only scroll_x, so directional focus moves to the sibling below.
    rt.key(key_ev(Key::Down, false));
    rt.frame(0.016);
    assert_eq!(focused_element_key(&rt).as_deref(), Some("below"));

    // Once focus leaves scroll_x, PageDown scrolls the enclosing vertical viewport.
    rt.key(key_ev(Key::PageDown, false));
    rt.frame(0.016);
    assert!(scroll_offset(&rt, "outer") > 100.0);
    assert!((scroll_x_offset(&rt, "wide") - 900.0).abs() < 1e-4);
}

#[test]
fn keyboard_page_to_sanitizes_non_finite_page_offset_bounds_and_target() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_xy()
            .child(el().size(800.0, 800.0).min_w(800.0).min_h(800.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let idx = rt.tree.find_slot(|n| n.named("vp")).expect("vp");
    let id = rt.tree.node(idx).id;
    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.offset = 50.0;
    st.x.offset = 40.0;

    let orig_local = rt.node_local(idx);
    let mut cur_r = orig_local;
    for bad_dim in [-20.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        cur_r.h = bad_dim;
        { let c = rt.core_mut(); let mut ov = std::mem::take(&mut c.tree.local_overrides); crate::runtime::types::set_local_override(&mut ov, c.tree.node_mut(idx), cur_r); c.tree.local_overrides = ov; }
        assert!(rt.core_mut().page_to(idx, |cur, _, page| { assert_eq!(page, 0.0); cur + page }));
        assert_eq!(scroll_offset(&rt, "vp"), 50.0);
        cur_r.w = bad_dim;
        { let c = rt.core_mut(); let mut ov = std::mem::take(&mut c.tree.local_overrides); crate::runtime::types::set_local_override(&mut ov, c.tree.node_mut(idx), cur_r); c.tree.local_overrides = ov; }
        assert!(rt.core_mut().page_to_x(idx, true, |cur, _, page| { assert_eq!(page, 0.0); cur + page }));
        assert_eq!(scroll_x_offset(&rt, "vp"), 40.0);
    }
    { let c = rt.core_mut(); let mut ov = std::mem::take(&mut c.tree.local_overrides); crate::runtime::types::set_local_override(&mut ov, c.tree.node_mut(idx), crate::runtime::MRect::new(orig_local.x, orig_local.y, 200.0, 200.0)); c.tree.local_overrides = ov; }

    for bad_to in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(rt.core_mut().page_to(idx, |_, _, _| bad_to));
        assert_eq!(scroll_offset(&rt, "vp"), 50.0);
        assert!(rt.core_mut().page_to_x(idx, true, |_, _, _| bad_to));
        assert_eq!(scroll_x_offset(&rt, "vp"), 40.0);
    }

    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.offset = f64::NAN;
    st.x.offset = f64::INFINITY;
    assert!(rt.core_mut().page_to(idx, |cur, _, _| cur + 25.0));
    assert!(rt.core_mut().page_to_x(idx, true, |cur, _, _| cur + 15.0));
    assert_eq!((scroll_offset(&rt, "vp"), scroll_x_offset(&rt, "vp")), (25.0, 15.0));

    for bad_max in [-10.0, f64::NAN, f64::INFINITY] {
        let st = rt.scroll.scrolls.get_mut(&id).expect("state");
        st.max = bad_max;
        st.x.max = bad_max;
        st.offset = f64::NAN;
        st.x.offset = 30.0;
        assert!(rt.core_mut().page_to(idx, |cur, _, _| cur + 25.0));
        assert!(rt.core_mut().page_to_x(idx, true, |cur, _, _| cur + 25.0));
        assert_eq!((scroll_offset(&rt, "vp"), scroll_x_offset(&rt, "vp")), (0.0, 0.0));
    }
}
