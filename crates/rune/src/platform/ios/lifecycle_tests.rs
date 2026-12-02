use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use super::lifecycle::{EventPump, ViewGate};
use super::machine::{self, Effect, Event, LinkState, State, Surface};
use super::touch::UI_TOUCH_PHASE_BEGAN;

/// Minimal host-side harness mirroring `RuneView`'s `ViewCell` + strong retain hold + `EventPump`
/// + `ViewGate` so every lifetime hazard in #3327 is exercised without UIKit.
struct MockView {
    gate: Arc<ViewGate>,
    pump: EventPump,
    inner: RefCell<MockInner>,
    deallocated: Cell<bool>,
}

type EffectCallback = Box<dyn FnMut(Effect, &Rc<MockView>)>;

struct MockInner {
    state: State,
    effects_log: Vec<Effect>,
    on_effect: Option<EffectCallback>,
}

impl MockView {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            gate: Arc::new(ViewGate::new()),
            pump: EventPump::new(),
            inner: RefCell::new(MockInner {
                state: State::default(),
                effects_log: Vec::new(),
                on_effect: None,
            }),
            deallocated: Cell::new(false),
        })
    }

    fn set_on_effect(&self, cb: impl FnMut(Effect, &Rc<MockView>) + 'static) {
        self.inner.borrow_mut().on_effect = Some(Box::new(cb));
    }

    fn step(view: &Rc<Self>, event: Event) {
        // Hold a strong clone across the entire dispatch, mirroring `Retained::retain`.
        let keep_alive = Rc::clone(view);
        if matches!(event, Event::Destroy) {
            keep_alive.gate.mark_destroying();
        }
        keep_alive.pump.dispatch(event, |next_event| {
            Self::run_event(&keep_alive, next_event);
        });
    }

    fn run_event(view: &Rc<Self>, initial: Event) {
        let mut queue = vec![initial];
        let mut idx = 0;
        while idx < queue.len() {
            let ev = queue[idx].clone();
            idx += 1;
            if matches!(ev, Event::Destroy) {
                view.gate.mark_destroying();
            }
            let (effects, mut cb) = {
                let mut inner = view.inner.borrow_mut();
                let fx: Vec<Effect> = machine::step(&mut inner.state, ev).into_iter().collect();
                let cb = inner.on_effect.take();
                (fx, cb)
            };
            // Hold a borrow of `inner` across effect execution, mirroring `view.rs` holding
            // `RefMut<Option<ViewInner>>` across `inner.app.*` callbacks!
            let _borrow_guard = view
                .inner
                .try_borrow_mut()
                .expect("EventPump must serialize reentrant dispatches before borrowing inner");
            drop(_borrow_guard);

            // Re-borrow while logging and invoking callbacks (callback cannot re-borrow `inner`
            // directly, so if `EventPump` failed to defer reentrant calls this would panic!).
            for effect in effects {
                let is_draw = matches!(effect, Effect::DrawFrame);
                {
                    let mut inner = view.inner.borrow_mut();
                    inner.effects_log.push(effect.clone());
                }
                if let Some(ref mut f) = cb {
                    // Hold an active mutable borrow on `inner` during the callback just like
                    // `run_event` does in `view.rs`.
                    let _active_borrow = view.inner.borrow_mut();
                    f(effect, view);
                }
                if is_draw {
                    queue.push(Event::FrameDone {
                        animating: false,
                        wake_after_secs: None,
                    });
                }
            }
            view.inner.borrow_mut().on_effect = cb;
        }
    }

    fn dealloc(&self) {
        self.gate.mark_deallocating();
        self.pump.dispatch(Event::Destroy, |ev| {
            let mut inner = self.inner.borrow_mut();
            for effect in machine::step(&mut inner.state, ev) {
                inner.effects_log.push(effect);
            }
        });
        self.deallocated.set(true);
    }

    fn attach_default(view: &Rc<Self>) {
        Self::step(
            view,
            Event::WindowAttached {
                viewport: (390.0, 844.0),
                scale: 3.0,
                dark: true,
                safe_area: [47.0, 0.0, 34.0, 0.0],
            },
        );
    }
}

#[test]
fn view_gate_transitions_are_strictly_monotonic() {
    let gate = ViewGate::new();
    assert!(gate.is_wake_alive());
    assert!(gate.can_retain());

    gate.mark_destroying();
    assert!(!gate.is_wake_alive());
    assert!(gate.can_retain(), "destroying view is not in dealloc yet");

    gate.mark_deallocating();
    assert!(!gate.is_wake_alive());
    assert!(!gate.can_retain(), "deallocating view must never be retained");

    // Calling mark_destroying after mark_deallocating must never re-enable retain.
    gate.mark_destroying();
    assert!(!gate.is_wake_alive());
    assert!(!gate.can_retain());
}

#[test]
fn queued_cross_thread_wakes_drop_safely_after_destroy_or_dealloc() {
    let gate = Arc::new(ViewGate::new());

    // Simulate background threads capturing the gate (like `dispatch_wake`) and queuing jobs
    // that will run on the main queue only after the view is destroyed/deallocated.
    let mut queued_jobs = Vec::new();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let g = Arc::clone(&gate);
            thread::spawn(move || {
                assert!(g.is_wake_alive());
                g
            })
        })
        .collect();
    for h in handles {
        queued_jobs.push(h.join().unwrap());
    }

    // Main thread destroys and deallocates the view before any queued main-queue wake runs.
    gate.mark_destroying();
    gate.mark_deallocating();

    let mut delivered = 0usize;
    for slot in queued_jobs {
        if slot.is_wake_alive() {
            delivered += 1;
        }
    }
    assert_eq!(delivered, 0, "queued wakes must be dropped after teardown");
}

#[test]
fn reentrant_destroy_inside_frame_is_deferred_and_completes_teardown() {
    let view = MockView::new();
    MockView::attach_default(&view);

    // Simulate `on_ready` calling `rune_ios_view_destroy` while Swift still owns the view.
    let fired = Rc::new(Cell::new(false));
    let fired_cb = Rc::clone(&fired);
    view.set_on_effect(move |effect, v| {
        if matches!(effect, Effect::DrawFrame) && !fired_cb.replace(true) {
            MockView::step(v, Event::Destroy);
            // Wake gate must already be closed immediately when Destroy is deferred.
            assert!(!v.gate.is_wake_alive());
            // Subsequent events after Destroy is queued must be dropped cleanly.
            MockView::step(v, Event::Wake);
        }
    });

    MockView::step(&view, Event::DisplayLinkTick);

    let inner = view.inner.borrow();
    assert!(inner.state.destroyed, "deferred Destroy must run once frame ends");
    assert_eq!(inner.state.surface, Surface::Detached);
    assert_eq!(inner.state.link, LinkState::Stopped);
    assert!(inner.effects_log.contains(&Effect::DetachSurface));
    assert!(inner.effects_log.contains(&Effect::Shutdown));
    drop(inner);

    // Later dealloc must not duplicate Shutdown.
    let shutdowns_before = view
        .inner
        .borrow()
        .effects_log
        .iter()
        .filter(|e| matches!(e, Effect::Shutdown))
        .count();
    view.dealloc();
    let shutdowns_after = view
        .inner
        .borrow()
        .effects_log
        .iter()
        .filter(|e| matches!(e, Effect::Shutdown))
        .count();
    assert_eq!(shutdowns_before, 1);
    assert_eq!(shutdowns_after, 1);
}

#[test]
fn reentrant_window_detach_inside_frame_is_not_lost() {
    let view = MockView::new();
    MockView::attach_default(&view);

    let fired = Rc::new(Cell::new(false));
    let fired_cb = Rc::clone(&fired);
    view.set_on_effect(move |effect, v| {
        if matches!(effect, Effect::DrawFrame) && !fired_cb.replace(true) {
            // Simulate removing view from superview during on_ready -> synchronous didMoveToWindow(nil).
            MockView::step(v, Event::WindowDetached);
        }
    });

    MockView::step(&view, Event::DisplayLinkTick);

    let inner = view.inner.borrow();
    assert!(!inner.state.window_attached);
    assert_eq!(inner.state.surface, Surface::Detached);
    assert_eq!(inner.state.link, LinkState::Stopped);
    assert!(inner.effects_log.contains(&Effect::DetachSurface));
}

#[test]
fn reentrant_layout_change_during_idle_frame_is_not_swallowed_by_frame_done() {
    let view = MockView::new();
    MockView::attach_default(&view);

    let fired = Rc::new(Cell::new(false));
    let fired_cb = Rc::clone(&fired);
    view.set_on_effect(move |effect, v| {
        if matches!(effect, Effect::DrawFrame) && !fired_cb.replace(true) {
            MockView::step(
                v,
                Event::LayoutChanged {
                    viewport: (844.0, 390.0),
                    scale: 3.0,
                },
            );
        }
    });

    MockView::step(&view, Event::DisplayLinkTick);

    let inner = view.inner.borrow();
    assert_eq!(
        inner.state.surface,
        Surface::Attached {
            viewport: (844.0, 390.0),
            scale: 3.0,
        }
    );
    assert_eq!(
        inner.state.link,
        LinkState::Running,
        "deferred resize must restart display link after FrameDone(animating: false)"
    );
}

#[test]
fn destroy_closes_wake_gate_before_touch_cancel_and_detach_callbacks() {
    let view = MockView::new();
    MockView::attach_default(&view);
    MockView::step(
        &view,
        Event::Touch {
            id: 1,
            raw_phase: UI_TOUCH_PHASE_BEGAN,
            x: 10.0,
            y: 20.0,
            time_secs: 1.0,
        },
    );

    let saw_alive_during_teardown = Rc::new(Cell::new(false));
    let saw_flag = Rc::clone(&saw_alive_during_teardown);
    let saw_detach = Rc::new(Cell::new(false));
    let detach_flag = Rc::clone(&saw_detach);

    view.set_on_effect(move |effect, v| {
        if matches!(effect, Effect::Touch { .. } | Effect::DetachSurface | Effect::Shutdown) {
            if v.gate.is_wake_alive() {
                saw_flag.set(true);
            }
            if matches!(effect, Effect::DetachSurface) {
                detach_flag.set(true);
                // Simulate a detach callback posting a lifecycle notification / wake.
                if v.gate.is_wake_alive() {
                    MockView::step(v, Event::Backgrounded);
                }
                // Even a direct reentrant step during teardown must be ignored cleanly.
                MockView::step(v, Event::Foregrounded);
            }
        }
    });

    MockView::step(&view, Event::Destroy);

    assert!(saw_detach.get(), "DetachSurface must have run during Destroy");
    assert!(
        !saw_alive_during_teardown.get(),
        "WakeSlot/ViewGate must be cleared BEFORE Touch(Cancelled) and DetachSurface callbacks run"
    );
    assert!(view.inner.borrow().state.destroyed);
}

#[test]
fn strong_hold_keeps_view_alive_across_multi_step_layout_callback_when_owner_drops() {
    let owner: Rc<RefCell<Option<Rc<MockView>>>> = Rc::new(RefCell::new(Some(MockView::new())));
    let weak_view = Rc::downgrade(owner.borrow().as_ref().unwrap());

    let owner_cb = Rc::clone(&owner);
    owner.borrow().as_ref().unwrap().set_on_effect(move |effect, _| {
        if matches!(effect, Effect::AttachSurface { .. }) {
            // Drop the last external owner during the first step (like `on_window` removing view).
            let _ = owner_cb.borrow_mut().take();
        }
    });

    // Simulate `layout_subviews`: retain strongly at entry across BOTH steps!
    {
        let keep_alive = Rc::clone(owner.borrow().as_ref().unwrap());
        MockView::step(
            &keep_alive,
            Event::WindowAttached {
                viewport: (390.0, 844.0),
                scale: 3.0,
                dark: true,
                safe_area: [0.0; 4],
            },
        );
        // External owner is already gone, yet `keep_alive` still keeps the view live for step 2!
        assert!(owner.borrow().is_none());
        assert!(weak_view.upgrade().is_some());
        MockView::step(&keep_alive, Event::SafeAreaChanged([59.0, 0.0, 34.0, 0.0]));
        assert_eq!(keep_alive.inner.borrow().state.safe_area, [59.0, 0.0, 34.0, 0.0]);
        // Only now, after all borrows end, `keep_alive` drops (triggering dealloc in UIKit).
    }
    assert!(weak_view.upgrade().is_none());
}

#[test]
fn nested_reentrant_detach_then_destroy_drains_in_fifo_order() {
    let pump = EventPump::new();
    let order = RefCell::new(Vec::new());

    pump.dispatch(Event::DisplayLinkTick, |ev| {
        let is_tick = matches!(ev, Event::DisplayLinkTick);
        let is_detach = matches!(ev, Event::WindowDetached);
        order.borrow_mut().push(ev);
        if is_tick {
            pump.dispatch(Event::WindowDetached, |_| unreachable!());
        } else if is_detach {
            pump.dispatch(Event::Destroy, |_| unreachable!());
            // Must be ignored once Destroy is queued.
            pump.dispatch(Event::Foregrounded, |_| unreachable!());
        }
    });

    assert_eq!(
        *order.borrow(),
        vec![Event::DisplayLinkTick, Event::WindowDetached, Event::Destroy]
    );
}

#[test]
fn panic_during_active_dispatch_unwinds_guard_so_dealloc_destroy_still_runs() {
    let pump = EventPump::new();
    let ran = RefCell::new(Vec::new());

    let res = catch_unwind(AssertUnwindSafe(|| {
        pump.dispatch(Event::DisplayLinkTick, |ev| {
            ran.borrow_mut().push(ev);
            // Queue a reentrant Destroy, then panic before the outer loop drains it.
            pump.dispatch(Event::Destroy, |_| unreachable!());
            panic!("simulated callback panic");
        });
    }));
    assert!(res.is_err());

    // After unwind, dealloc calling Destroy must still execute teardown.
    pump.dispatch(Event::Destroy, |ev| {
        ran.borrow_mut().push(ev);
    });
    assert_eq!(*ran.borrow(), vec![Event::DisplayLinkTick, Event::Destroy]);
}
