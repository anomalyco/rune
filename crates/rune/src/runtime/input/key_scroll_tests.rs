//! Regression tests ensuring built-in keyboard scrolling does not rebuild the app view.
use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, ScrollPos, ScrollSource,
    ScrollSpec, col, el, text,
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
    let id = rt.tree.nodes.iter().find(|n| n.named(key)).expect("scroll node").id;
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
        rt.tree.nodes.iter().any(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r4"))),
        "virtual rows near the bottom must mount on keyboard scroll"
    );

    rt.key(key_ev(Key::Home, false));
    rt.frame(0.016);
    assert_eq!(scroll_offset(&rt, "scroll"), 0.0, "Home must scroll back to top");
    assert!(
        rt.tree.nodes.iter().any(|n| n.key.as_deref() == Some("r0")),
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