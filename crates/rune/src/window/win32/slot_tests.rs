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

    use rune_win32::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use rune_win32::Win32::System::Threading::{CreateEventW, CreateSemaphoreW, GetCurrentProcess, ReleaseSemaphore};

    use super::super::{
        CameBack, Slot, Take, TpContext, WAIT_FAILED_OUTCOME, WAIT_SIGNALLED, WAIT_TIMED_OUT,
        timeout_budget, tp_wait_callback, unpack_result,
    };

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
        let ticket = slot.active_ticket().expect("waiting slot must carry a ticket");
        assert!(slot.waiting());
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "registered wait must wake on timeout");
        let outcome = slot.came_back(ticket);
        assert!(!slot.waiting());
        outcome
    }

    #[test]
    fn came_contains_panicking_wake_closure_without_unwinding() {
        for (wait_result, expected) in [(WAIT_OBJECT_0, WAIT_SIGNALLED), (WAIT_TIMEOUT, WAIT_TIMED_OUT)] {
            let ctx = TpContext::new(std::sync::Arc::new(|_| panic!("thread-pool wake panic")));
            ctx.armed_ticket.store(7, Ordering::Release);
            let ptr = Box::into_raw(Box::new(ctx));
            // SAFETY: `ptr` points to a live `Box<TpContext>`, matching `ReusableTpWait::new`.
            unsafe {
                tp_wait_callback(0, ptr.cast(), 0, wait_result);
                let ctx = Box::from_raw(ptr);
                assert_eq!(unpack_result(ctx.completed.load(Ordering::Acquire)), (7, expected));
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
        let ticket = slot.active_ticket().expect("waiting ticket");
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
        assert_eq!(slot.came_back(ticket), CameBack::Ready);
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
    fn slot_preserves_multi_frame_permits_and_handles_manual_event() {
        // Legitimate FRAME_LATENCY=2 permits (count 2) are NOT blindly drained on frame 1.
        let sem = Semaphore::new(2, 64);
        let mut slot = Slot::default();
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw, "2nd in-flight permit must stay available");
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Later, "3rd frame must block until one retires");
        assert!(slot.waiting());

        // A manual-reset event that stays signalled terminates cleanly without looping.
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
        let ticket = slot.active_ticket().expect("waiting ticket");
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(slot.came_back(ticket), CameBack::Ready);
        assert!(!slot.waiting());
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
    }

    #[test]
    fn slot_ignores_stale_wake_while_wait_is_still_pending() {
        let unsignalled = Event::new(false);
        let mut slot = Slot::default();

        slot.presented();
        assert_eq!(slot.take_with_timeout(Some(unsignalled.0), 5_000, || {}), Take::Later);
        let ticket = slot.active_ticket().expect("waiting ticket");
        assert!(slot.waiting());
        // A stale `FrameSlot` event arriving before the current wait completes must not cancel it.
        assert_eq!(slot.came_back(ticket), CameBack::Stale);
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
        let ticket = slot.active_ticket().expect("waiting ticket");
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "default wait must time out and wake");

        // A single timeout means the GPU/compositor is still busy: do NOT mark the slot Free.
        assert_eq!(slot.came_back(ticket), CameBack::TimedOut);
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
        let ticket = slot.active_ticket().expect("waiting ticket");
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(slot.came_back(ticket), CameBack::Ready);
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

        // Once the semaphore repays the 2 unpaid probe draws plus 1 permit, backoff resets to `timeout_budget(0)`.
        slot.presented();
        sem.release(3);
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
        assert!(CameBack::Ready.should_redraw() && CameBack::Ready.is_compositor_signal());
        assert!(!CameBack::Ready.should_drain_input() && CameBack::Ready.preserves_quiet_timer());
        assert!(CameBack::DebtPaid.should_redraw() && CameBack::DebtPaid.is_compositor_signal());
        assert!(!CameBack::DebtPaid.should_drain_input() && CameBack::DebtPaid.preserves_quiet_timer());

        assert!(CameBack::TimedOut.should_redraw());
        assert!(CameBack::TimedOut.should_drain_input());
        assert!(!CameBack::TimedOut.preserves_quiet_timer());

        assert!(CameBack::Probe.should_redraw());
        assert!(!CameBack::Probe.should_drain_input());
        assert!(!CameBack::Probe.preserves_quiet_timer());

        assert!(CameBack::Failed.should_redraw());
        assert!(!CameBack::Failed.should_drain_input());
        assert!(!CameBack::Failed.preserves_quiet_timer());

        assert!(!CameBack::Stale.should_redraw());
        assert!(!CameBack::Stale.should_drain_input());
        assert!(CameBack::Stale.preserves_quiet_timer());
    }

    /// Regression test for anomalyco/rune#4114: when a heavy/WARP modal-menu frame keeps the DXGI
    /// swap-chain waitable semaphore unsignalled past `WAIT_MS`, `CameBack::TimedOut` must keep
    /// swap-chain backpressure (`Take::Later`) while draining queued user input (e.g. `Escape`
    /// closing the modal menu) via `step_immediate_input_core` so AccessKit/UIA drops the closed
    /// menu and moves focus back to the trigger without queueing an extra GPU frame.
    #[test]
    fn slot_timeout_drains_modal_escape_and_updates_a11y_while_preserving_backpressure() {
        use std::collections::HashMap;

        use rune_a11y::{Node as AkNode, NodeId as AkId, Role};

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

        fn apply_update(nodes: &mut HashMap<AkId, AkNode>, root: &mut AkId, update: &rune_a11y::TreeUpdate) {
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

    /// Verifies that a genuine `WAIT_SIGNALLED` `WakeEvent::FrameSlot` preserves an already-quiet
    /// `Gate::QuietTimer` frame (skipping swapchain acquire/present on unchanged turns and leaving
    /// the slot `Free` with zero re-wait), while any interrupting key/IME/live update, resize,
    /// expose, capture, or `after_presented` callback arriving before or after readiness draws new
    /// content immediately and delivers callbacks without added input latency.
    #[test]
    fn slot_quiet_timer_preserves_ready_and_draws_on_input_live_resize_expose_or_capture() {
        use std::sync::Arc;

        use crate::frame::capture::CapturedData;
        use crate::input::host_events::{ImeSync, ime_event_core, ime_sync_step};
        use crate::window::host::events::note_wake_pacing;
        use crate::window::surface::{LoopFrame, TimerFrame};
        use crate::window::{Presented, WakeEvent};
        use crate::{
            Cx, El, Env, FramePixels, Ime, Key, KeyEvent, Mods, PhysicalInput,
            PhysicalKeyCode as Code, PresentedOutcome, Runtime, TextEdit, TextStyle, col, text,
            text_input,
        };

        struct State { field: TextEdit, ticks: u32, label: String, captures: u32, presented_cbs: u32 }
        fn view(s: &State, _: &mut Cx<State>) -> El {
            col().key("root").size(320.0, 120.0).child(text(&s.label)).child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field").label("Field").size(200.0, 32.0).caret_blink(false)
                    .on_edit(|st: &mut State| &mut st.field),
            )
        }
        fn cfg(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
            rune_gpu::SurfaceConfiguration {
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
                format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
                width, height,
                present_mode: rune_gpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: 1,
                alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
                view_formats: vec![],
                color_space: Default::default(),
            }
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum GateStep { Skip, QuietUnchanged, QuietDrew, FullDraw }
        struct Harness {
            rt: Runtime<State>, ime: ImeSync, config: rune_gpu::SurfaceConfiguration,
            presented: Option<Presented>, slot: Slot, timer: TimerFrame, loops: LoopFrame, presents: u32,
        }
        impl Harness {
            fn gate(&mut self, handle: HANDLE, wake: impl Fn() + Send + 'static) -> GateStep {
                if self.slot.take(Some(handle), wake) == Take::Later { return GateStep::Skip; }
                self.timer.drawn();
                let quiet = self.timer.take_quiet()
                    && Presented::is_valid(&self.presented)
                    && !self.rt.core().has_pending_frame_captures()
                    && !self.rt.core().has_pending_after_presented();
                let _only_loops = self.loops.only_loops();
                let animating = self.rt.frame(1.0 / 60.0);
                if quiet {
                    if self.presented.as_ref().is_some_and(|p| p.unchanged(&self.rt, &self.config, animating, None)) {
                        return GateStep::QuietUnchanged;
                    }
                    self.present(animating);
                    return GateStep::QuietDrew;
                }
                self.present(animating);
                GateStep::FullDraw
            }
            fn present(&mut self, animating: bool) {
                self.presents += 1;
                self.slot.presented();
                let now = crate::time::now();
                let captures = self.rt.core_mut().take_frame_captures();
                let after = self.rt.core_mut().take_after_presented();
                // Simulate the GPU renderer consuming pending glyph/image atlas uploads on present.
                {
                    let core = self.rt.core_mut();
                    core.text.atlas.dirty = None;
                    for p in &mut core.text.atlas.pages {
                        p.dirty = None;
                    }
                    let _ = core.text.atlas.take_fills();
                    for p in &mut core.images.pages {
                        p.dirty = None;
                    }
                }
                let idle = Presented::settle(&mut self.presented, &self.rt, &self.config, animating, None, true, false);
                assert!(idle || animating);
                for cap in captures {
                    let px = FramePixels { width: 1, height: 1, scale: 1.0, rgba: Arc::from([255u8, 0, 0, 255]) };
                    self.rt.core_mut().answer_frame_capture(cap.id, Ok(CapturedData::Srgb8(px)));
                }
                for id in after {
                    self.rt.core_mut().answer_after_presented(id, PresentedOutcome::Presented(Some(now)));
                }
            }
            fn deliver_slot(&mut self) -> CameBack {
                let ticket = self.slot.active_ticket().unwrap_or(0);
                note_wake_pacing(&WakeEvent::FrameSlot(0, ticket), &mut self.timer, &mut self.loops);
                let out = self.slot.came_back(ticket);
                out.apply_quiet_timer(&mut self.timer);
                out
            }
            fn wait_quiet(&mut self, sem: &Semaphore, now: crate::time::Instant) -> mpsc::Receiver<()> {
                let (tx, rx) = mpsc::channel();
                self.timer.asked_quiet(now);
                assert_eq!(self.gate(sem.0, move || { tx.send(()).ok(); }), GateStep::Skip);
                assert!(self.slot.waiting());
                rx
            }
        }

        let now = crate::time::now();
        let mut field = TextEdit::default();
        field.focused = true;
        let mut rt = Runtime::new(
            State { field, ticks: 0, label: "idle".into(), captures: 0, presented_cbs: 0 },
            view, (320.0, 120.0), Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let mut ime = ImeSync::default();
        assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));

        let sem = Semaphore::new(0, 64);
        let mut h = Harness {
            rt, ime, config: cfg(320, 120), presented: None,
            slot: Slot::default(), timer: TimerFrame::default(), loops: LoopFrame::default(), presents: 0,
        };
        h.present(false);
        assert_eq!(h.presents, 1);

        // 1. Unchanged timer across FrameSlot::Ready skips acquire/present and leaves Slot::Free.
        let rx = h.wait_quiet(&sem, now);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        assert_eq!(h.gate(sem.0, || {}), GateStep::QuietUnchanged);
        assert_eq!(h.presents, 1);
        assert!(!h.slot.waiting());
        h.timer.asked_quiet(now);
        assert_eq!(h.gate(sem.0, || {}), GateStep::QuietUnchanged, "Slot stays Free after no-present turn");

        // 2. Changed timer step on Gate::QuietTimer still draws and presents normally.
        h.present(false);
        let rx = h.wait_quiet(&sem, now);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        h.rt.update(|s, _| { s.ticks += 1; s.label = format!("tick:{}", s.ticks); });
        assert_eq!(h.gate(sem.0, || {}), GateStep::QuietDrew);
        assert_eq!(h.rt.state.label, "tick:1");

        // 3. Key input before FrameSlot readiness is never promoted back to quiet.
        let rx = h.wait_quiet(&sem, now);
        let none = Mods::default();
        let ev = PhysicalInput::Key {
            key: Code::KeyA, mods: none, pressed: true, repeat: false,
            text: Some("a".into()), consumed_mods: none,
        };
        h.rt.physical_key_input(ev, KeyEvent { key: Key::Text("a".into()), mods: none }, None);
        h.timer.no_longer_quiet();
        h.loops.touched();
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        assert_eq!(h.gate(sem.0, || {}), GateStep::FullDraw);
        assert_eq!(h.rt.state.field.text, "a");

        // 4. IME commit arriving AFTER FrameSlot readiness (before paint) draws immediately.
        let rx = h.wait_quiet(&sem, now);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        assert!(ime_event_core(h.rt.core_mut(), false, &mut h.ime, None, Ime::Commit("hi".into())).redraw);
        h.timer.no_longer_quiet();
        h.loops.touched();
        assert_eq!(h.gate(sem.0, || {}), GateStep::FullDraw);
        assert_eq!(h.rt.state.field.text, "ahi");

        // 5. WakeEvent::Live before readiness clears quiet and draws immediately.
        let rx = h.wait_quiet(&sem, now);
        note_wake_pacing(&WakeEvent::Live(0), &mut h.timer, &mut h.loops);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        assert_eq!(h.gate(sem.0, || {}), GateStep::FullDraw);

        // 6. Resize (in-place reconfigure) before readiness keeps waiting, clears quiet, draws new size.
        let resized = sem.duplicate();
        let rx = h.wait_quiet(&sem, now);
        h.slot.reconfigured(true);
        h.config = cfg(480, 240);
        h.rt.set_viewport((480.0, 240.0), 1.0);
        Presented::invalidate(&mut h.presented);
        h.timer.no_longer_quiet();
        h.loops.touched();
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        assert_eq!(h.gate(resized.0, || {}), GateStep::FullDraw);
        assert_eq!(h.rt.viewport(), (480.0, 240.0));

        // 7. Expose (invalidated Presented) forces FullDraw even after FrameSlot::Ready.
        let rx = h.wait_quiet(&sem, now);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        Presented::invalidate(&mut h.presented);
        assert_eq!(h.gate(sem.0, || {}), GateStep::FullDraw);

        // 8. Frame capture & after_presented callbacks before/after readiness force FullDraw and deliver.
        let rx = h.wait_quiet(&sem, now);
        h.rt.update(|_, tx| tx.capture_frame::<State>(|s, r, _| { assert!(r.is_ok()); s.captures += 1; }));
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        assert_eq!(h.gate(sem.0, || {}), GateStep::FullDraw);
        h.rt.frame(1.0 / 60.0);
        assert_eq!(h.rt.state.captures, 1);

        let rx = h.wait_quiet(&sem, now);
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(h.deliver_slot(), CameBack::Ready);
        h.rt.update(|_, tx| {
            tx.after_presented::<State>(|s, o, _| {
                assert!(matches!(o, PresentedOutcome::Presented(Some(_))));
                s.presented_cbs += 1;
            });
        });
        assert_eq!(h.gate(sem.0, || {}), GateStep::FullDraw);
        h.rt.frame(1.0 / 60.0);
        assert_eq!(h.rt.state.presented_cbs, 1);
    }

    /// Verifies conservative non-quiet recovery and slot accounting across stale callbacks (after
    /// reconfigure), wait timeouts with input drain, unknown/failed wait outcomes, repeated probes,
    /// terminal GPU loss, and no-present quiet turns.
    #[test]
    fn slot_quiet_timer_non_quiet_recovery_on_timeout_stale_failed_probe_and_loss() {
        use crate::frame::clock::FrameClock;
        use crate::window::host::events::note_wake_pacing;
        use crate::window::host::gpu_loss::{LatchedWakeAction, classify_latched_wake_event};
        use crate::window::surface::{LoopFrame, TimerFrame};
        use crate::window::{WakeEvent, step_immediate_input_core};
        use crate::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode as Code, Runtime, el};

        let now = crate::time::now();
        let sem = Semaphore::new(0, 64);
        let resized = sem.duplicate();
        let mut slot = Slot::default();
        let mut timer = TimerFrame::default();
        let mut loops = LoopFrame::default();

        // 1. Stale callback after in-place reconfigure is NOT new work: keeps wait & quiet intact.
        slot.presented();
        timer.asked_quiet(now);
        timer.drawn();
        let (tx, rx) = mpsc::channel();
        assert_eq!(slot.take_with_timeout(Some(sem.0), 5_000, move || { tx.send(()).ok(); }), Take::Later);
        let ticket = slot.active_ticket().expect("waiting ticket");
        slot.reconfigured(true);
        assert_eq!(slot.take(Some(resized.0), || {}), Take::Later);
        note_wake_pacing(&WakeEvent::FrameSlot(0, ticket), &mut timer, &mut loops);
        let stale = slot.came_back(ticket);
        assert_eq!(stale, CameBack::Stale);
        assert!(!stale.should_redraw() && !stale.should_drain_input());
        stale.apply_quiet_timer(&mut timer);
        assert!(slot.waiting());
        sem.release(1);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
        note_wake_pacing(&WakeEvent::FrameSlot(0, ticket), &mut timer, &mut loops);
        let ready = slot.came_back(ticket);
        assert_eq!(ready, CameBack::Ready);
        ready.apply_quiet_timer(&mut timer);
        assert!(timer.take_quiet() && loops.only_loops());
        assert_eq!(slot.take(Some(resized.0), || {}), Take::Draw, "no-present turn leaves Slot::Free");

        // 2. Timeout clears quiet eligibility, drains queued input, and preserves backpressure.
        #[derive(Default)]
        struct InputState { keys: u32 }
        fn input_view(_: &InputState, _: &mut Cx<InputState>) -> El { el().key("root").size(100.0, 100.0) }
        let mut rt = Runtime::new(InputState::default(), input_view, (100.0, 100.0), Env::default());
        rt.on_key = Some(|s, ev, _| { if ev.key == Key::Escape { s.keys += 1; return true; } false });
        rt.frame(0.0);
        let mut clock = FrameClock::new(now);
        let none = Mods::default();
        let esc = PhysicalInput::Key {
            key: Code::Escape, mods: none, pressed: true, repeat: false, text: None, consumed_mods: none,
        };
        rt.physical_key_input(esc, KeyEvent { key: Key::Escape, mods: none }, None);
        slot.presented();
        timer.asked_quiet(now);
        timer.drawn();
        let timed_out = run_timeout_wait(&mut slot, sem.0, 0);
        assert_eq!(timed_out, CameBack::TimedOut);
        timed_out.apply_quiet_timer(&mut timer);
        assert!(!timer.take_quiet() && timed_out.should_drain_input());
        let drained = {
            let (core, mut app) = rt.split_mut();
            step_immediate_input_core(timed_out.should_drain_input(), core, &mut app, &mut clock, now, false)
        };
        assert!(drained && rt.state.keys == 1);
        assert_eq!(slot.take_with_timeout(Some(sem.0), 5_000, || {}), Take::Later);
        slot.reset();

        // 3. Unknown/failed wait outcome maps to CameBack::Failed (never Ready) and clears quiet.
        let unsignalled = Event::new(false);
        slot.presented();
        timer.asked_quiet(now);
        timer.drawn();
        assert_eq!(slot.take_with_timeout(Some(unsignalled.0), u32::MAX, || {}), Take::Later);
        let ticket = slot.active_ticket().expect("expected SlotState::Waiting");
        slot.inject_test_outcome(WAIT_FAILED_OUTCOME);
        note_wake_pacing(&WakeEvent::FrameSlot(0, ticket), &mut timer, &mut loops);
        let failed = slot.came_back(ticket);
        assert_eq!(failed, CameBack::Failed);
        assert!(failed.should_redraw() && !failed.should_drain_input() && !failed.preserves_quiet_timer());
        failed.apply_quiet_timer(&mut timer);
        assert!(!timer.take_quiet() && !slot.waiting());
        assert_eq!(slot.take(Some(unsignalled.0), || {}), Take::Draw);

        // 4. Repeated timeouts reaching probe budget clear quiet and keep exponential backoff.
        slot.presented();
        for _ in 0..(timeout_budget(0) - 1) {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }
        timer.asked_quiet(now);
        timer.drawn();
        let probe = run_timeout_wait(&mut slot, sem.0, 0);
        assert_eq!(probe, CameBack::Probe);
        probe.apply_quiet_timer(&mut timer);
        assert!(!timer.take_quiet());
        assert_eq!(slot.take(Some(sem.0), || {}), Take::Draw);
        slot.presented();
        for _ in 0..(timeout_budget(1) - 1) {
            assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::TimedOut);
        }
        assert_eq!(run_timeout_wait(&mut slot, sem.0, 0), CameBack::Probe);

        // 5. Terminal GPU loss resets the slot cleanly and drops subsequent FrameSlot wakes.
        slot.reset();
        assert!(!slot.waiting());
        assert_eq!(slot.came_back(0), CameBack::Stale);
        assert_eq!(classify_latched_wake_event(&WakeEvent::FrameSlot(0, 0)), LatchedWakeAction::Drop);
    }

    #[test]
    fn turn_ends_paint_now_syncs_accessibility_in_the_same_turn() {
        let src = include_str!("../../../../rune-host/src/window/host/any_host/turn.rs");
        let start = src.find("RedrawEffect::PaintNow => {").expect("PaintNow arm in turn_ends_in_turn");
        let arm = &src[start..start + 260];
        let paint_at = arm.find("self.paint(event_loop);").expect("PaintNow calls self.paint");
        let a11y_at = arm.find("self.a11y_turn();").expect("PaintNow must sync accessibility after painting");
        assert!(a11y_at > paint_at, "a11y_turn must run after self.paint in PaintNow");
    }
}
