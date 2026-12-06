#![cfg_attr(target_os = "windows", allow(unsafe_code))]

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{run_wake_guarded, timeout_budget};

#[test]
fn run_wake_guarded_runs_normal_wake_and_contains_panics() {
    let calls = AtomicUsize::new(0);
    let ok_wake = || {
        calls.fetch_add(1, Ordering::SeqCst);
    };
    assert!(run_wake_guarded(&ok_wake));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let str_panic = || panic!("slot wake boom");
    assert!(!run_wake_guarded(&str_panic));

    let string_panic = || panic!("{}", String::from("owned slot wake boom"));
    assert!(!run_wake_guarded(&string_panic));

    let any_panic = || std::panic::panic_any(99u32);
    assert!(!run_wake_guarded(&any_panic));
}

#[test]
fn timeout_budget_doubles_exponentially_and_saturates_safely() {
    assert_eq!(timeout_budget(0), 50);
    assert_eq!(timeout_budget(1), 100);
    assert_eq!(timeout_budget(2), 200);
    assert_eq!(timeout_budget(3), 400);
    assert_eq!(timeout_budget(27), u32::MAX);
    assert_eq!(timeout_budget(32), u32::MAX);
    assert_eq!(timeout_budget(u32::MAX), u32::MAX);
}

#[cfg(target_os = "windows")]
mod win32 {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateSemaphoreW, GetCurrentProcess, ReleaseSemaphore};

    use super::super::{CameBack, Slot, Take, WAIT_SIGNALLED, WAIT_TIMED_OUT, WaitContext, came, timeout_budget};

    struct Event(HANDLE);

    impl Event {
        fn new(signalled: bool) -> Self {
            // SAFETY: anonymous manual-reset event owned by this guard.
            let handle = unsafe { CreateEventW(std::ptr::null(), 1, i32::from(signalled), std::ptr::null()) };
            assert!(!handle.is_null());
            Self(handle)
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: closes the handle created in `Event::new`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    struct Semaphore(HANDLE);

    impl Semaphore {
        fn new(initial: i32, max: i32) -> Self {
            // SAFETY: anonymous semaphore owned by this guard.
            let handle = unsafe { CreateSemaphoreW(std::ptr::null(), initial, max, std::ptr::null()) };
            assert!(!handle.is_null());
            Self(handle)
        }

        fn duplicate(&self) -> Self {
            let mut copy: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicates a live semaphore handle into this process, modelling DXGI's
            // `GetFrameLatencyWaitableObject` returning a new handle to the same kernel semaphore
            // after `ResizeBuffers`.
            let ok = unsafe { DuplicateHandle(GetCurrentProcess(), self.0, GetCurrentProcess(), &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) };
            assert_ne!(ok, 0);
            Self(copy)
        }

        fn release(&self, count: i32) {
            // SAFETY: releases `count` units on the live semaphore.
            let ok = unsafe { ReleaseSemaphore(self.0, count, std::ptr::null_mut()) };
            assert_ne!(ok, 0);
        }
    }

    impl Drop for Semaphore {
        fn drop(&mut self) {
            // SAFETY: closes the handle created in `Semaphore::new` or `Semaphore::duplicate`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn run_timeout_wait(slot: &mut Slot, handle: HANDLE, timeout_ms: u32) -> CameBack {
        let (tx, rx) = mpsc::channel();
        assert_eq!(slot.take_with_timeout(Some(handle), timeout_ms, move || { tx.send(()).ok(); }), Take::Later);
        assert!(slot.waiting());
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "registered wait must wake on timeout");
        let outcome = slot.came_back();
        assert!(!slot.waiting());
        outcome
    }

    #[test]
    fn came_contains_panicking_wake_closure_without_unwinding() {
        for (timed_out, expected) in [(false, WAIT_SIGNALLED), (true, WAIT_TIMED_OUT)] {
            let ptr = Box::into_raw(Box::new(WaitContext::new(Box::new(|| panic!("thread-pool wake panic")))));
            // SAFETY: `ptr` points to a live `Box<WaitContext>`, matching `Wait::register`.
            unsafe {
                came(ptr.cast(), timed_out);
                let ctx = Box::from_raw(ptr);
                assert_eq!(ctx.outcome.load(Ordering::Acquire), expected);
            }
        }

        let sem = Semaphore::new(0, 64);
        let (tx, rx) = mpsc::channel();
        let mut slot = Slot::default();
        slot.presented();
        assert_eq!(
            slot.take(Some(sem.0), move || {
                tx.send(()).ok();
                panic!("panicking thread-pool wake");
            }),
            Take::Later,
        );
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        slot.reset();
        assert!(!slot.waiting());
    }

    #[test]
    fn slot_keeps_waiting_and_owed_across_resize_reconfigure() {
        let sem = Semaphore::new(0, 64);
        let resized_handle = sem.duplicate();
        let (tx, rx) = mpsc::channel();
        let mut slot = Slot::default();

        // A frame was presented and the swap chain is full: take registers a wait.
        slot.presented();
        assert_eq!(slot.take(Some(sem.0), move || { tx.send(()).ok(); }), Take::Later);
        assert!(slot.waiting());

        // A resize calls `ResizeBuffers` on the same swap chain: `reconfigured(true)` keeps the
        // wait, and a new handle to the same kernel semaphore must not cancel it.
        slot.reconfigured(true);
        assert!(slot.waiting());
        assert_eq!(
            slot.take(Some(resized_handle.0), || {}),
            Take::Later,
            "an in-place ResizeBuffers reconfigure must keep waiting on the same swap chain"
        );
        assert!(slot.waiting());

        // When the swap chain retires the frame, the registered wait still fires.
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "the wait on the duplicated semaphore must still wake");
        assert_eq!(slot.came_back(), CameBack::Ready);
        assert!(!slot.waiting());
        assert_eq!(slot.take(Some(resized_handle.0), || {}), Take::Draw);

        // Owed across a ResizeBuffers reconfigure must still wait while the semaphore is unsignalled.
        slot.presented();
        slot.reconfigured(true);
        assert_eq!(
            slot.take(Some(resized_handle.0), || {}),
            Take::Later,
            "an owed frame must still wait after an in-place ResizeBuffers reconfigure"
        );
        assert!(slot.waiting());
    }

    #[test]
    fn slot_drains_surplus_semaphore_counts_on_owed_take() {
        let sem = Semaphore::new(5, 64);
        let mut slot = Slot::default();

        // Surplus semaphore counts (e.g. left after a reset or a fallback probe) are drained when
        // `Slot::Owed` polls a signalled object, so later frames wait for the compositor again.
        slot.presented();
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
        slot.presented();
        assert_eq!(
            slot.take(Some(sem.0), || {}),
            Take::Later,
            "surplus semaphore counts must be drained so the next frame waits for the compositor"
        );
        assert!(slot.waiting());

        // The drain loop is bounded, so a manual-reset event that stays signalled terminates cleanly.
        let manual = Event::new(true);
        slot.reset();
        slot.presented();
        assert_eq!(slot.take(Some(manual.0), || {}), Take::Draw);
    }

    #[test]
    fn slot_clears_state_on_explicit_reset_failed_reconfigure_or_lost_waitable() {
        let unsignalled = Event::new(false);
        let mut slot = Slot::default();

        // Explicit reset (swap-chain replacement or drop) clears Waiting immediately.
        slot.presented();
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Later);
        assert!(slot.waiting());
        slot.reset();
        assert!(!slot.waiting());
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Draw);

        // Failed configure drops DX12's swap chain and clears both Waiting and Owed.
        slot.presented();
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Later);
        slot.reconfigured(false);
        assert!(!slot.waiting());
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Draw);

        slot.presented();
        slot.reconfigured(false);
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Draw);

        // Losing the waitable handle clears a stale wait immediately.
        slot.presented();
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Later);
        assert_eq!(slot.take(None, || {}), Take::Draw, "losing the waitable handle must clear the stale wait");
        assert!(!slot.waiting());
    }

    #[test]
    fn slot_draws_immediately_when_signalled_or_after_wait_completes() {
        let signalled = Event::new(true);
        let sem = Semaphore::new(0, 64);
        let (tx, rx) = mpsc::channel();
        let mut slot = Slot::default();

        slot.presented();
        assert_eq!(slot.take(Some(signalled.0), || {}), Take::Draw);

        slot.presented();
        assert_eq!(slot.take(Some(sem.0), move || { tx.send(()).ok(); }), Take::Later);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(slot.came_back(), CameBack::Ready);
        assert!(!slot.waiting());
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
    }

    #[test]
    fn slot_ignores_stale_wake_while_wait_is_still_pending() {
        let unsignalled = Event::new(false);
        let mut slot = Slot::default();

        slot.presented();
        assert_eq!(slot.take_with_timeout(Some(unsignalled.0), 5_000, || {}), Take::Later);
        assert!(slot.waiting());
        // A stale `FrameSlot` event arriving before the current wait completes must not cancel it.
        assert_eq!(slot.came_back(), CameBack::Stale);
        assert!(slot.waiting());
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Later);
        slot.reset();
        assert!(!slot.waiting());
    }

    #[test]
    fn slot_timeout_preserves_backpressure_instead_of_drawing() {
        let sem = Semaphore::new(0, 64);
        let (tx, rx) = mpsc::channel();
        let mut slot = Slot::default();

        // Present a frame on a full (unsignalled) swap chain using the real default `WAIT_MS`.
        slot.presented();
        assert_eq!(slot.take(Some(sem.0), move || { tx.send(()).ok(); }), Take::Later);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "default wait must time out and wake");

        // A single timeout means the GPU/compositor is still busy: do NOT mark the slot Free.
        assert_eq!(slot.came_back(), CameBack::TimedOut);
        assert!(!slot.waiting());
        assert_eq!(
            slot.take(Some(sem.0), || {}),
            Take::Later,
            "a timed-out wait on an unsignalled swap chain must keep waiting instead of drawing"
        );
        assert!(slot.waiting());
        slot.reset();
    }

    #[test]
    fn slot_recovers_immediately_on_signal_drop_or_replacement_after_timeouts() {
        let sem = Semaphore::new(0, 64);
        let mut slot = Slot::default();
        slot.presented();

        for _ in 0..3 {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }

        // Dropping the waitable handle after timeouts recovers immediately on the next gate check.
        assert_eq!(slot.take(None, || {}), Take::Draw);

        // Replacing the swap chain with a freshly signalled semaphore also recovers immediately.
        slot.presented();
        assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        let replacement = Semaphore::new(1, 64);
        assert_eq!(slot.take(Some(replacement.0), || {}), Take::Draw);

        // Signalling the original semaphore after several timeouts wakes as Ready and draws.
        slot.presented();
        for _ in 0..3 {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }
        let (tx, rx) = mpsc::channel();
        assert_eq!(slot.take_with_timeout(Some(sem.0), 5_000, move || { tx.send(()).ok(); }), Take::Later);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(slot.came_back(), CameBack::Ready);
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
    }

    #[test]
    fn slot_backs_off_unconfirmed_probes_exponentially_and_resets_on_signal() {
        let sem = Semaphore::new(0, 64);
        let mut slot = Slot::default();
        slot.presented();

        // First probe arrives only after `timeout_budget(0)` consecutive timeouts.
        for _ in 0..(timeout_budget(0) - 1) {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }
        assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::Probe);
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);

        // Presenting the unconfirmed probe doubles the next budget (`timeout_budget(1)`).
        slot.presented();
        for _ in 0..(timeout_budget(1) - 1) {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }
        assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::Probe);
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);

        // Once the semaphore signals, the backoff resets back to `timeout_budget(0)`.
        slot.presented();
        sem.release(1);
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);

        slot.presented();
        for _ in 0..(timeout_budget(0) - 1) {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }
        assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::Probe);
        slot.reset();
    }

    #[test]
    fn slot_clears_owed_state_on_invalid_waitable_handle() {
        let mut slot = Slot::default();
        slot.presented();
        assert_eq!(slot.take(Some(std::ptr::null_mut()), || {}), Take::Draw);
        assert!(!slot.waiting());
    }

    #[test]
    fn came_back_policy_drains_input_only_on_timeout_and_skips_stale_redraw() {
        assert!(CameBack::Ready.should_redraw());
        assert!(!CameBack::Ready.should_drain_input());

        assert!(CameBack::TimedOut.should_redraw());
        assert!(CameBack::TimedOut.should_drain_input());

        assert!(CameBack::Probe.should_redraw());
        assert!(!CameBack::Probe.should_drain_input());

        assert!(!CameBack::Stale.should_redraw());
        assert!(!CameBack::Stale.should_drain_input());
    }

    /// Regression test for anomalyco/rune#4114: when a heavy/WARP modal-menu frame keeps the DXGI
    /// swap-chain waitable semaphore unsignalled past `WAIT_MS`, `CameBack::TimedOut` must keep
    /// swap-chain backpressure (`Take::Later`) while draining queued user input (e.g. `Escape`
    /// closing the modal menu) via `step_immediate_input_core` so AccessKit/UIA drops the closed
    /// menu and moves focus back to the trigger without queueing an extra GPU frame.
    #[test]
    fn slot_timeout_drains_modal_escape_and_updates_a11y_while_preserving_backpressure() {
        use std::collections::HashMap;

        use accesskit::{Node as AkNode, NodeId as AkId, Role};

        use crate::a11y::{AccessibilityLink, throttle};
        use crate::frame::clock::FrameClock;
        use crate::window::step_immediate_input_core;
        use crate::{
            Align, Cx, El, Env, Key, KeyEvent, Modifier, Mods, PhysicalInput,
            PhysicalKeyCode as Code, Runtime, Side, Tx, col, row, text,
        };

        #[derive(Default)]
        struct MenuState {
            open: bool,
            escapes: u32,
        }

        fn close_menu(s: &mut MenuState) {
            s.open = false;
        }

        fn menu_key(s: &mut MenuState, ev: &KeyEvent, tx: &mut Tx) -> bool {
            if ev.key == Key::Escape {
                s.open = false;
                s.escapes += 1;
                tx.focus("menubar-title-view", true);
                return true;
            }
            false
        }

        fn view(s: &MenuState, _: &mut Cx<MenuState>) -> El {
            let mut root = col()
                .key("window")
                .size(640.0, 480.0)
                .child(
                    row()
                        .key("menubar")
                        .role("menubar")
                        .label("Menu bar")
                        .child(
                            row()
                                .key("menubar-title-view")
                                .role("menuitem")
                                .label("View")
                                .focusable(true)
                                .size(60.0, 28.0)
                                .child(text("View")),
                        ),
                )
                .child(
                    row()
                        .key("bg-action")
                        .role("button")
                        .label("Refresh")
                        .focusable(true)
                        .size(80.0, 28.0)
                        .child(text("Refresh")),
                );
            if s.open {
                root = root.child(
                    col()
                        .key("menubar-menu")
                        .role("menu")
                        .label("View")
                        .size(200.0, 120.0)
                        .anchored("menubar-title-view", Side::Bottom, Align::Start, 2.0)
                        .modal(true, close_menu)
                        .on_key_preview(menu_key)
                        .child(
                            row()
                                .key("menubar-item-first")
                                .role("menuitem")
                                .label("Hide Device List")
                                .focusable(true)
                                .autofocus()
                                .size(180.0, 28.0)
                                .child(text("Hide Device List")),
                        )
                        .child(
                            row()
                                .key("menubar-item-full-screen")
                                .role("menuitem")
                                .label("Full Screen")
                                .focusable(true)
                                .size(180.0, 28.0)
                                .child(text("Full Screen")),
                        ),
                );
            }
            root
        }

        fn apply_update(nodes: &mut HashMap<AkId, AkNode>, root: &mut AkId, update: &accesskit::TreeUpdate) {
            if let Some(info) = &update.tree {
                *root = info.root;
                nodes.clear();
            }
            for (id, node) in &update.nodes {
                nodes.insert(*id, node.clone());
            }
        }

        fn reachable<'a>(nodes: &'a HashMap<AkId, AkNode>, root: AkId) -> Vec<(AkId, &'a AkNode)> {
            let mut out = Vec::new();
            let mut stack = vec![root];
            while let Some(id) = stack.pop() {
                let Some(node) = nodes.get(&id) else { continue };
                out.push((id, node));
                for &child in node.children().iter().rev() {
                    stack.push(child);
                }
            }
            out
        }

        let mut rt = Runtime::new(MenuState::default(), view, (640.0, 480.0), Env::default());
        rt.on_key = Some(|s, ev, _| {
            if ev.mods.alt && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("v")) {
                s.open = true;
                return true;
            }
            false
        });
        let mut link = AccessibilityLink::new();
        let mut pacer = throttle::State::default();
        let now = crate::time::now();
        let mut clock = FrameClock::new(now);
        let mut mirror: HashMap<AkId, AkNode> = HashMap::new();
        let mut root_id = AkId(1);

        // Initial launch frame + UIA activation.
        rt.frame(0.0);
        link.activate();
        let init = link.service(&mut rt, "simee").expect("initial full a11y tree");
        apply_update(&mut mirror, &mut root_id, &init);
        assert!(reachable(&mirror, root_id).iter().any(|(_, n)| n.author_id() == Some("bg-action")));

        // Alt+V opens the modal View menu in one batched SendInput sequence, then presents.
        let send = |rt: &mut Runtime<MenuState>, code: Code, mods: Mods, pressed: bool, key: Key| {
            rt.physical_input(PhysicalInput::Modifiers(mods));
            let ev = PhysicalInput::Key {
                key: code,
                mods,
                pressed,
                repeat: false,
                text: None,
                consumed_mods: Mods::default(),
            };
            rt.physical_key_input(ev, KeyEvent { key, mods }, None);
        };
        let alt = Mods { alt: true, ..Mods::default() };
        let none = Mods::default();
        send(&mut rt, Code::AltLeft, alt, true, Key::Modifier { modifier: Modifier::AltLeft, pressed: true });
        send(&mut rt, Code::KeyV, alt, true, Key::Text("v".into()));
        send(&mut rt, Code::KeyV, alt, false, Key::Text("v".into()));
        send(&mut rt, Code::AltLeft, none, false, Key::Modifier { modifier: Modifier::AltLeft, pressed: false });
        rt.frame(1.0 / 60.0);
        let opened = link.update_paced(rt.core_mut(), &mut pacer, now).expect("menu open update");
        apply_update(&mut mirror, &mut root_id, &opened);
        let open_nodes = reachable(&mirror, root_id);
        assert!(open_nodes.iter().any(|(_, n)| n.role() == Role::Menu && n.label() == Some("View")));
        assert!(!open_nodes.iter().any(|(_, n)| n.author_id() == Some("bg-action")), "modal hides background");
        assert_eq!(mirror.get(&opened.focus).and_then(AkNode::author_id), Some("menubar-item-first"));

        // Simulate a slow WARP / saturated-GPU frame keeping the DXGI waitable semaphore unsignalled.
        let sem = Semaphore::new(0, 64);
        let mut slot = Slot::default();
        slot.presented();

        // Escape arrives while the swap chain is still full.
        send(&mut rt, Code::Escape, none, true, Key::Escape);
        send(&mut rt, Code::Escape, none, false, Key::Escape);
        assert!(rt.has_input_waiting());

        // Timeout wake fires (`CameBack::TimedOut`): drain input with zero GPU draw.
        let outcome = run_timeout_wait(&mut slot, sem.0, 0);
        assert_eq!(outcome, CameBack::TimedOut);
        assert!(outcome.should_drain_input());
        assert!(outcome.should_redraw());
        let drained = {
            let (core, mut app) = rt.split_mut();
            step_immediate_input_core(outcome.should_drain_input(), core, &mut app, &mut clock, now, false)
        };
        assert!(drained, "queued Escape must drain on slot wait timeout");
        assert!(!rt.state.open, "Escape closed the modal menu");
        assert_eq!(rt.state.escapes, 1);
        assert!(!rt.has_input_waiting());

        // AccessKit / UIA immediately drops the closed modal menu and focuses the menu title.
        let closed = link
            .update_paced(rt.core_mut(), &mut pacer, now + Duration::from_millis(100))
            .expect("menu close a11y update must flush on timeout turn");
        apply_update(&mut mirror, &mut root_id, &closed);
        let closed_nodes = reachable(&mirror, root_id);
        assert!(!closed_nodes.iter().any(|(_, n)| n.role() == Role::Menu), "Menu must be gone from UIA");
        assert!(closed_nodes.iter().any(|(_, n)| n.author_id() == Some("bg-action")), "background restored");
        assert_eq!(
            mirror.get(&closed.focus).and_then(AkNode::author_id),
            Some("menubar-title-view"),
            "focus returns to View menu title",
        );

        // A follow-up timeout with NO queued input is an O(1) no-op and keeps GPU backpressure (#3318).
        let second = run_timeout_wait(&mut slot, sem.0, 0);
        assert_eq!(second, CameBack::TimedOut);
        let drained_idle = {
            let (core, mut app) = rt.split_mut();
            step_immediate_input_core(second.should_drain_input(), core, &mut app, &mut clock, now, false)
        };
        assert!(!drained_idle, "idle/animation-only frames must not rebuild on slot timeout");
        assert_eq!(slot.take_with_timeout(Some(sem.0), 5_000, || {}), Take::Later, "GPU backpressure stays active");

        // Once the GPU finally signals the semaphore, drawing resumes and Escape is not re-delivered.
        sem.release(1);
        slot.reset();
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.escapes, 1, "Escape must not fire twice when the GPU frame eventually draws");
    }

    #[test]
    fn turn_ends_paint_now_syncs_accessibility_in_the_same_turn() {
        let src = include_str!("../host/any_host.rs");
        let start = src.find("RedrawEffect::PaintNow => {").expect("PaintNow arm in turn_ends_in_turn");
        let arm = &src[start..start + 260];
        let paint_at = arm.find("self.paint(event_loop);").expect("PaintNow calls self.paint");
        let a11y_at = arm.find("self.a11y_turn();").expect("PaintNow must sync accessibility after painting");
        assert!(a11y_at > paint_at, "a11y_turn must run after self.paint in PaintNow");
    }
}
