//! Tests for per-window system shortcut inhibition (`App::inhibit_shortcuts`,
//! `WindowSpec::inhibit_shortcuts`, `SharedWindowSpec::inhibit_shortcuts`,
//! `Tx::set_inhibit_shortcuts`, `WindowHandle::set_inhibit_shortcuts`,
//! `Cx::shortcuts_inhibit_status`, and the `rune::machine` lifecycle controller).

use std::cell::Cell;
use std::rc::Rc;

use super::ShortcutsInhibitStatus;
use super::machine::{Effect, Event, State, step};
use super::macos::{
    CG_FLAG_ALTERNATE, CG_FLAG_COMMAND, CG_FLAG_CONTROL, CG_FLAG_SHIFT, KC_3, KC_4, KC_5,
    KC_DOWN, KC_GRAVE, KC_H, KC_LEFT, KC_M, KC_Q, KC_RIGHT, KC_SPACE, KC_TAB, KC_UP, MacKeyKind,
    cg_flags_to_mods, classify_macos_shortcut,
};
use super::win32::{
    KeyKind, VK_ESCAPE_CODE, VK_LWIN_CODE, VK_RWIN_CODE, VK_TAB_CODE, classify_win32_key,
};
use crate::window::WakeEvent;
use crate::{
    App, AppSpec, Cx, El, Env, Modifier, Mods, PhysicalKeyCode, Runtime, SharedWindowSpec, Tx,
    WindowHandle, WindowSpec, col, el, memo, region, text,
};

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

#[test]
fn machine_default_false_never_acquires_under_any_focus_or_visibility_sequence() {
    let mut s = State::default();
    assert!(!s.requested());
    assert!(!s.should_hold());
    assert!(!s.is_held());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);

    for ev in [
        Event::SetVisible(true),
        Event::SetFocused(true),
        Event::SetMinimized(false),
        Event::SetFocused(false),
        Event::SetFocused(true),
        Event::SetMinimized(true),
        Event::SetMinimized(false),
        Event::SetVisible(false),
        Event::Close,
        Event::Drop,
    ] {
        assert!(collect(&mut s, ev).is_empty(), "default false must never emit effects on {ev:?}");
        assert!(!s.is_held());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
    }
}

#[test]
fn machine_requires_all_of_requested_focused_visible_and_not_minimized() {
    // Exhaustively test every combination of (requested, focused, visible, minimized).
    for requested in [false, true] {
        for focused in [false, true] {
            for visible in [false, true] {
                for minimized in [false, true] {
                    let mut s = State::new(requested);
                    let mut acquired = 0usize;
                    let mut released = 0usize;
                    for ev in [
                        Event::SetVisible(visible),
                        Event::SetMinimized(minimized),
                        Event::SetFocused(focused),
                    ] {
                        for ef in collect(&mut s, ev) {
                            match ef {
                                Effect::Acquire => acquired += 1,
                                Effect::Release => released += 1,
                            }
                        }
                    }
                    let expected = requested && focused && visible && !minimized;
                    assert_eq!(s.should_hold(), expected);
                    assert_eq!(s.is_held(), expected);
                    assert_eq!(acquired, usize::from(expected));
                    assert_eq!(released, 0);
                }
            }
        }
    }
}

#[test]
fn machine_releases_immediately_on_blur_hide_minimize_close_drop_and_disable() {
    let setup_active = || {
        let mut s = State::new(true);
        assert!(collect(&mut s, Event::SetVisible(true)).is_empty());
        assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);
        assert!(collect(
            &mut s,
            Event::AcquireOutcome { held: true, status: ShortcutsInhibitStatus::Active },
        )
        .is_empty());
        assert!(s.is_held());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Active);
        s
    };

    // 1. Blur releases immediately and resets status to Inactive.
    {
        let mut s = setup_active();
        assert_eq!(collect(&mut s, Event::SetFocused(false)), vec![Effect::Release]);
        assert!(!s.is_held());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
        assert!(collect(&mut s, Event::SetFocused(false)).is_empty(), "duplicate blur is idempotent");
        // Refocusing re-acquires.
        assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);
    }

    // 2. Hide releases immediately and remembers requested for next show.
    {
        let mut s = setup_active();
        assert_eq!(collect(&mut s, Event::SetVisible(false)), vec![Effect::Release]);
        assert!(!s.is_held());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
        assert_eq!(collect(&mut s, Event::SetVisible(true)), vec![Effect::Acquire]);
    }

    // 3. Minimize releases immediately and restores on unminimize while still focused+visible.
    {
        let mut s = setup_active();
        assert_eq!(collect(&mut s, Event::SetMinimized(true)), vec![Effect::Release]);
        assert!(!s.is_held());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
        assert_eq!(collect(&mut s, Event::SetMinimized(false)), vec![Effect::Acquire]);
    }

    // 4. Close releases immediately and clears focus + visibility.
    {
        let mut s = setup_active();
        assert_eq!(collect(&mut s, Event::Close), vec![Effect::Release]);
        assert!(!s.is_held());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
        assert!(collect(&mut s, Event::Close).is_empty(), "second close is a no-op");
    }

    // 5. Drop releases immediately.
    {
        let mut s = setup_active();
        assert_eq!(collect(&mut s, Event::Drop), vec![Effect::Release]);
        assert!(!s.is_held());
        assert!(!s.requested());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
    }

    // 6. set_inhibit_shortcuts(false) releases immediately.
    {
        let mut s = setup_active();
        assert_eq!(collect(&mut s, Event::SetRequested(false)), vec![Effect::Release]);
        assert!(!s.is_held());
        assert!(!s.requested());
        assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
        assert_eq!(collect(&mut s, Event::SetRequested(true)), vec![Effect::Acquire]);
    }
}

#[test]
fn machine_handles_permission_required_unsupported_and_wayland_async_status() {
    // macOS PermissionRequired settles without retry spam until blur + refocus.
    let mut s = State::new(true);
    assert!(collect(&mut s, Event::SetVisible(true)).is_empty());
    assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);
    assert!(collect(
        &mut s,
        Event::AcquireOutcome {
            held: false,
            status: ShortcutsInhibitStatus::PermissionRequired,
        },
    )
    .is_empty());
    assert!(!s.is_held());
    assert_eq!(s.status(), ShortcutsInhibitStatus::PermissionRequired);
    // Redundant events while still focused/visible do not spam retries.
    assert!(collect(&mut s, Event::SetVisible(true)).is_empty());
    assert!(collect(&mut s, Event::SetFocused(true)).is_empty());
    assert!(collect(&mut s, Event::SetRequested(true)).is_empty());
    // Blur clears status; refocus re-attempts once user returns from System Settings.
    assert!(collect(&mut s, Event::SetFocused(false)).is_empty());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
    assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);

    // Unsupported settles cleanly too.
    let mut u = State::new(true);
    assert!(collect(&mut u, Event::SetVisible(true)).is_empty());
    assert_eq!(collect(&mut u, Event::SetFocused(true)), vec![Effect::Acquire]);
    assert!(collect(
        &mut u,
        Event::AcquireOutcome { held: false, status: ShortcutsInhibitStatus::Unsupported },
    )
    .is_empty());
    assert!(!u.is_held());
    assert_eq!(u.status(), ShortcutsInhibitStatus::Unsupported);
    // Disabling resets status to Inactive.
    assert!(collect(&mut u, Event::SetRequested(false)).is_empty());
    assert_eq!(u.status(), ShortcutsInhibitStatus::Inactive);

    // Wayland: inhibitor created (held = true, status = Inactive) then compositor emits Active/Inactive.
    let mut w = State::new(true);
    assert!(collect(&mut w, Event::SetVisible(true)).is_empty());
    assert_eq!(collect(&mut w, Event::SetFocused(true)), vec![Effect::Acquire]);
    assert!(collect(
        &mut w,
        Event::AcquireOutcome { held: true, status: ShortcutsInhibitStatus::Inactive },
    )
    .is_empty());
    assert!(w.is_held());
    assert_eq!(w.status(), ShortcutsInhibitStatus::Inactive);
    assert!(collect(&mut w, Event::PlatformStatus(ShortcutsInhibitStatus::Active)).is_empty());
    assert_eq!(w.status(), ShortcutsInhibitStatus::Active);
    assert!(collect(&mut w, Event::PlatformStatus(ShortcutsInhibitStatus::Inactive)).is_empty());
    assert_eq!(w.status(), ShortcutsInhibitStatus::Inactive);
    // Blur releases; stale late PlatformStatus(Active) after release is ignored.
    assert_eq!(collect(&mut w, Event::SetFocused(false)), vec![Effect::Release]);
    assert!(collect(&mut w, Event::PlatformStatus(ShortcutsInhibitStatus::Active)).is_empty());
    assert_eq!(w.status(), ShortcutsInhibitStatus::Inactive);
}

#[test]
fn win32_classifier_intercepts_win_and_alt_system_chords_only() {
    let lwin = classify_win32_key(VK_LWIN_CODE, false).expect("VK_LWIN");
    assert_eq!(lwin.physical, PhysicalKeyCode::SuperLeft);
    assert_eq!(lwin.logical, None);
    assert_eq!(lwin.logical_modifier, Some(Modifier::SuperLeft));

    let rwin = classify_win32_key(VK_RWIN_CODE, false).expect("VK_RWIN");
    assert_eq!(rwin.physical, PhysicalKeyCode::SuperRight);
    assert_eq!(rwin.logical_modifier, Some(Modifier::SuperRight));

    let alt_tab = classify_win32_key(VK_TAB_CODE, true).expect("Alt+Tab");
    assert_eq!(alt_tab.physical, PhysicalKeyCode::Tab);
    assert_eq!(alt_tab.logical, Some(KeyKind::Tab));

    let alt_esc = classify_win32_key(VK_ESCAPE_CODE, true).expect("Alt+Esc");
    assert_eq!(alt_esc.physical, PhysicalKeyCode::Escape);
    assert_eq!(alt_esc.logical, Some(KeyKind::Escape));

    // Plain Tab, plain Escape, and ordinary letters pass through untouched.
    assert_eq!(classify_win32_key(VK_TAB_CODE, false), None);
    assert_eq!(classify_win32_key(VK_ESCAPE_CODE, false), None);
    assert_eq!(classify_win32_key(0x41, false), None);
    assert_eq!(classify_win32_key(0x41, true), None);
}

#[test]
fn macos_classifier_intercepts_system_shortcuts_and_passes_typing_through() {
    let cmd_tab = classify_macos_shortcut(KC_TAB, CG_FLAG_COMMAND).expect("Cmd+Tab");
    assert_eq!(cmd_tab.physical, PhysicalKeyCode::Tab);
    assert_eq!(cmd_tab.logical, MacKeyKind::Tab);

    let cmd_space = classify_macos_shortcut(KC_SPACE, CG_FLAG_COMMAND).expect("Cmd+Space");
    assert_eq!(cmd_space.physical, PhysicalKeyCode::Space);
    assert_eq!(cmd_space.logical, MacKeyKind::Space);

    assert_eq!(
        classify_macos_shortcut(KC_H, CG_FLAG_COMMAND | CG_FLAG_ALTERNATE).map(|i| i.logical),
        Some(MacKeyKind::Command('h'))
    );
    assert_eq!(
        classify_macos_shortcut(KC_Q, CG_FLAG_COMMAND).map(|i| i.logical),
        Some(MacKeyKind::Command('q'))
    );
    assert_eq!(
        classify_macos_shortcut(KC_M, CG_FLAG_COMMAND).map(|i| i.logical),
        Some(MacKeyKind::Command('m'))
    );
    assert_eq!(
        classify_macos_shortcut(KC_GRAVE, CG_FLAG_COMMAND).map(|i| i.logical),
        Some(MacKeyKind::Command('`'))
    );
    assert_eq!(
        classify_macos_shortcut(KC_3, CG_FLAG_COMMAND | CG_FLAG_SHIFT).map(|i| i.logical),
        Some(MacKeyKind::Command('3'))
    );
    assert_eq!(
        classify_macos_shortcut(KC_4, CG_FLAG_COMMAND | CG_FLAG_SHIFT).map(|i| i.logical),
        Some(MacKeyKind::Command('4'))
    );
    assert_eq!(
        classify_macos_shortcut(KC_5, CG_FLAG_COMMAND | CG_FLAG_SHIFT).map(|i| i.logical),
        Some(MacKeyKind::Command('5'))
    );
    assert_eq!(classify_macos_shortcut(KC_3, CG_FLAG_COMMAND), None);

    assert_eq!(
        classify_macos_shortcut(KC_LEFT, CG_FLAG_CONTROL).map(|i| i.logical),
        Some(MacKeyKind::Left)
    );
    assert_eq!(
        classify_macos_shortcut(KC_RIGHT, CG_FLAG_CONTROL).map(|i| i.logical),
        Some(MacKeyKind::Right)
    );
    assert_eq!(
        classify_macos_shortcut(KC_UP, CG_FLAG_CONTROL).map(|i| i.logical),
        Some(MacKeyKind::Up)
    );
    assert_eq!(
        classify_macos_shortcut(KC_DOWN, CG_FLAG_CONTROL).map(|i| i.logical),
        Some(MacKeyKind::Down)
    );

    // Ordinary typing passes through untouched.
    assert_eq!(classify_macos_shortcut(KC_TAB, 0), None);
    assert_eq!(classify_macos_shortcut(KC_SPACE, 0), None);
    assert_eq!(classify_macos_shortcut(KC_H, 0), None);

    let mods = cg_flags_to_mods(CG_FLAG_COMMAND | CG_FLAG_SHIFT);
    assert_eq!(
        mods,
        Mods { shift: true, cmd: true, alt: false, ctrl: false, logo: true }
    );
}

#[test]
fn builders_default_false_and_toggle_cleanly() {
    let app = App::new(AppSpec::new("VM", (640.0, 480.0), || (), |_, _| el()));
    assert!(!app.inhibit_shortcuts);
    let app = app.inhibit_shortcuts(true);
    assert!(app.inhibit_shortcuts);

    let win = WindowSpec::new("vm", AppSpec::new("VM", (640.0, 480.0), || (), |_, _| el()))
        .inhibit_shortcuts(true);
    assert!(win.app.inhibit_shortcuts);
    let win = win.inhibit_shortcuts(false);
    assert!(!win.app.inhibit_shortcuts);

    let shared = SharedWindowSpec::<()>::new("vm", "VM", (640.0, 480.0), |_, _| el());
    assert!(!shared.inhibit_shortcuts);
    let shared = shared.inhibit_shortcuts(true);
    assert!(shared.inhibit_shortcuts);
}

#[test]
fn tx_and_window_handle_latch_merge_and_respect_close() {
    let mut rt = Runtime::new((), |_, _| el(), (320.0, 240.0), Env::default());
    assert!(!rt.inhibits_shortcuts());
    assert_eq!(rt.shortcuts_inhibit_status(), ShortcutsInhibitStatus::Inactive);

    rt.update(|_, tx| {
        tx.set_inhibit_shortcuts(true);
        tx.set_inhibit_shortcuts(false);
        tx.set_inhibit_shortcuts(true);
    });
    assert!(rt.inhibits_shortcuts());
    assert_eq!(rt.core_mut().host.window_inhibit_shortcuts.take(), Some(true));
    assert_eq!(rt.core().host.window_inhibit_shortcuts, None);

    let mut base = Tx::default();
    base.set_inhibit_shortcuts(true);
    let mut next = Tx::default();
    next.set_inhibit_shortcuts(false);
    crate::runtime::action::merge(&mut base, next);
    assert_eq!(base.cold().and_then(|c| c.inhibit_shortcuts), Some(false));

    let handle = WindowHandle::new("vm");
    assert!(!handle.inhibits_shortcuts());
    handle.set_inhibit_shortcuts(true);
    assert!(handle.inhibits_shortcuts());
    handle.set_inhibit_shortcuts(false);
    assert!(!handle.inhibits_shortcuts());
    handle.set_inhibit_shortcuts(true);
    assert!(handle.inhibits_shortcuts());

    let events = handle.take_headless();
    assert!(matches!(
        events.as_slice(),
        [
            WakeEvent::InhibitShortcuts(0, true),
            WakeEvent::InhibitShortcuts(0, false),
            WakeEvent::InhibitShortcuts(0, true),
        ]
    ));

    // Seed after explicit handle set does not clobber; fresh handle seed applies immediately.
    handle.seed_inhibit_shortcuts(false);
    assert!(handle.inhibits_shortcuts());
    let seeded = WindowHandle::new("seeded");
    seeded.seed_inhibit_shortcuts(true);
    assert!(seeded.inhibits_shortcuts());

    // Closed handle ignores subsequent set_inhibit_shortcuts calls.
    let closed = WindowHandle::new("closed");
    closed.mark_closed(None);
    closed.set_inhibit_shortcuts(true);
    assert!(!closed.inhibits_shortcuts());
}

#[test]
fn cx_shortcuts_inhibit_status_invalidates_only_reading_views_memos_and_regions() {
    // 1. View that NEVER reads cx.shortcuts_inhibit_status() must stay clean on status updates.
    struct UnreadState {
        views: Cell<u32>,
    }
    fn unread_view(s: &UnreadState, _cx: &mut Cx<UnreadState>) -> El {
        s.views.set(s.views.get() + 1);
        el().size(40.0, 20.0)
    }
    let mut unread_rt = Runtime::new(
        UnreadState { views: Cell::new(0) },
        unread_view,
        (120.0, 80.0),
        Env::default(),
    );
    unread_rt.frame(0.0);
    assert_eq!(unread_rt.state.views.get(), 1);
    assert!(!unread_rt.set_shortcuts_inhibit_status(ShortcutsInhibitStatus::Inactive));
    assert!(unread_rt.set_shortcuts_inhibit_status(ShortcutsInhibitStatus::Active));
    assert_eq!(unread_rt.shortcuts_inhibit_status(), ShortcutsInhibitStatus::Active);
    assert!(!unread_rt.needs_commit());
    unread_rt.frame(1.0 / 60.0);
    assert_eq!(
        unread_rt.state.views.get(),
        1,
        "view that never read cx.shortcuts_inhibit_status() must not rebuild"
    );

    // 2. Views, memos, and regions that DO read cx.shortcuts_inhibit_status() rebuild on change,
    //    while unrelated sibling memos stay cached.
    struct TrackedState {
        memo_builds: Rc<Cell<u32>>,
        static_memo_builds: Rc<Cell<u32>>,
        region_builds: Rc<Cell<u32>>,
    }
    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }
    fn tracked_view(s: &TrackedState, cx: &mut Cx<TrackedState>) -> El {
        let memo_builds = Rc::clone(&s.memo_builds);
        let static_memo_builds = Rc::clone(&s.static_memo_builds);
        let region_builds = Rc::clone(&s.region_builds);
        let m_status = memo("si-memo", 0u32, || {
            count_real_build(&memo_builds);
            let label = match cx.shortcuts_inhibit_status() {
                ShortcutsInhibitStatus::Inactive => "inactive",
                ShortcutsInhibitStatus::Active => "active",
                ShortcutsInhibitStatus::PermissionRequired => "permission",
                ShortcutsInhibitStatus::Unsupported => "unsupported",
                _ => "other",
            };
            text(label)
        });
        let m_static = memo("si-static", 0u32, || {
            count_real_build(&static_memo_builds);
            text("static")
        });
        let r_status = region("si-region", || {
            count_real_build(&region_builds);
            let key = match cx.shortcuts_inhibit_status() {
                ShortcutsInhibitStatus::Active => "r-active",
                ShortcutsInhibitStatus::PermissionRequired => "r-permission",
                ShortcutsInhibitStatus::Unsupported => "r-unsupported",
                ShortcutsInhibitStatus::Inactive => "r-inactive",
                _ => "r-other",
            };
            col().child(el().key(key).size(20.0, 20.0))
        });
        col().size(200.0, 100.0).child(m_status).child(m_static).child(r_status)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let static_memo_builds = Rc::new(Cell::new(0));
    let region_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        TrackedState {
            memo_builds: Rc::clone(&memo_builds),
            static_memo_builds: Rc::clone(&static_memo_builds),
            region_builds: Rc::clone(&region_builds),
        },
        tracked_view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!((memo_builds.get(), static_memo_builds.get(), region_builds.get()), (1, 1, 1));
    assert!(rt.find("r-inactive").is_some());

    // Duplicate status does not dirty.
    assert!(!rt.set_shortcuts_inhibit_status(ShortcutsInhibitStatus::Inactive));
    assert!(!rt.needs_commit());

    // Transition -> Active rebuilds reading memo & region, leaving static memo cached.
    assert!(rt.set_shortcuts_inhibit_status(ShortcutsInhibitStatus::Active));
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!((memo_builds.get(), static_memo_builds.get(), region_builds.get()), (2, 1, 2));
    assert!(rt.find("r-active").is_some());

    // Transition -> PermissionRequired rebuilds reading memo & region again.
    assert!(rt.set_shortcuts_inhibit_status(ShortcutsInhibitStatus::PermissionRequired));
    rt.frame(2.0 / 60.0);
    assert_eq!((memo_builds.get(), static_memo_builds.get(), region_builds.get()), (3, 1, 3));
    assert!(rt.find("r-permission").is_some());

    // Transition -> Unsupported rebuilds reading memo & region again.
    assert!(rt.set_shortcuts_inhibit_status(ShortcutsInhibitStatus::Unsupported));
    rt.frame(3.0 / 60.0);
    assert_eq!((memo_builds.get(), static_memo_builds.get(), region_builds.get()), (4, 1, 4));
    assert!(rt.find("r-unsupported").is_some());
}

#[test]
fn web_platform_event_parses_and_applies_shortcuts_inhibit_status() {
    use crate::platform::web_math::platform_events::{
        apply_shortcuts_inhibit, parse_shortcuts_inhibit_status,
    };

    assert_eq!(
        parse_shortcuts_inhibit_status(&rune_json::json!({ "status": "active" })),
        ShortcutsInhibitStatus::Active
    );
    assert_eq!(
        parse_shortcuts_inhibit_status(&rune_json::json!({ "status": "permission_required" })),
        ShortcutsInhibitStatus::PermissionRequired
    );
    assert_eq!(
        parse_shortcuts_inhibit_status(&rune_json::json!({ "status": "unsupported" })),
        ShortcutsInhibitStatus::Unsupported
    );
    assert_eq!(
        parse_shortcuts_inhibit_status(&rune_json::json!({ "status": "inactive" })),
        ShortcutsInhibitStatus::Inactive
    );

    let mut rt = Runtime::new((), |_, cx| {
        let _ = cx.shortcuts_inhibit_status();
        el()
    }, (100.0, 100.0), Env::default());
    rt.frame(0.0);
    assert!(apply_shortcuts_inhibit(rt.core_mut(), &rune_json::json!({ "status": "active" })));
    assert_eq!(rt.shortcuts_inhibit_status(), ShortcutsInhibitStatus::Active);
    assert!(!apply_shortcuts_inhibit(rt.core_mut(), &rune_json::json!({ "status": "active" })));
    assert!(apply_shortcuts_inhibit(rt.core_mut(), &rune_json::json!({ "status": "unsupported" })));
    assert_eq!(rt.shortcuts_inhibit_status(), ShortcutsInhibitStatus::Unsupported);
}

#[test]
fn machine_resumes_after_minimize_blur_and_focus_without_resize() {
    // Regression test for macOS restoration where `Focused(true)` arrives without a `Resized`
    // event after `Host::minimize` set `minimized = true`.
    let mut s = State::new(true);
    assert!(collect(&mut s, Event::SetVisible(true)).is_empty());
    assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);
    assert!(collect(
        &mut s,
        Event::AcquireOutcome { held: true, status: ShortcutsInhibitStatus::Active },
    )
    .is_empty());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Active);

    // Minimize releases immediately, followed by blur.
    assert_eq!(collect(&mut s, Event::SetMinimized(true)), vec![Effect::Release]);
    assert!(!s.is_held());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);
    assert!(collect(&mut s, Event::SetFocused(false)).is_empty());

    // Restoring on macOS clears minimized on focus gain before setting focused = true.
    assert!(collect(&mut s, Event::SetMinimized(false)).is_empty());
    assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);
    assert!(s.is_held());
}

#[test]
fn terminal_gpu_loss_and_disconnect_release_held_inhibition_immediately() {
    // Active hold must release immediately on Close (terminal GPU loss / Wayland disconnect)
    // and never re-acquire while visibility stays false.
    let mut s = State::new(true);
    assert!(collect(&mut s, Event::SetVisible(true)).is_empty());
    assert_eq!(collect(&mut s, Event::SetFocused(true)), vec![Effect::Acquire]);
    assert!(collect(
        &mut s,
        Event::AcquireOutcome { held: true, status: ShortcutsInhibitStatus::Active },
    )
    .is_empty());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Active);

    // Terminal GPU loss / Wayland connection death invokes Close -> immediate Release + Inactive.
    assert_eq!(collect(&mut s, Event::Close), vec![Effect::Release]);
    assert!(!s.is_held());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);

    // Subsequent toggle requests while latched/unshown must not re-acquire.
    assert!(collect(&mut s, Event::SetRequested(true)).is_empty());
    assert!(!s.is_held());
    assert_eq!(s.status(), ShortcutsInhibitStatus::Inactive);

    // Verify Host::enter_terminal_loss and events/window/mod.rs both release shortcuts_inhibit.
    let gpu_loss_src = include_str!("../../../../rune-host/src/window/host/gpu_loss.rs");
    assert!(
        gpu_loss_src.contains("self.release_shortcuts_inhibit();"),
        "enter_terminal_loss must release shortcut inhibition immediately"
    );
    let win_events_src = include_str!("../../../../rune-host/src/window/host/events/window/mod.rs");
    assert!(
        win_events_src.contains("self.release_shortcuts_inhibit();"),
        "latched GPU-loss window events must defensively release shortcut inhibition on blur/hide/0x0"
    );
}