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
                let is_draw = matches!(effect, Effect::DrawFrame { .. });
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
        if matches!(effect, Effect::DrawFrame { .. }) && !fired_cb.replace(true) {
            MockView::step(v, Event::Destroy);
            // Wake gate must already be closed immediately when Destroy is deferred.
            assert!(!v.gate.is_wake_alive());
            // Subsequent events after Destroy is queued must be dropped cleanly.
            MockView::step(v, Event::Wake);
        }
    });

    MockView::step(&view, Event::DisplayLinkTick { target_timestamp: None });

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
        if matches!(effect, Effect::DrawFrame { .. }) && !fired_cb.replace(true) {
            // Simulate removing view from superview during on_ready -> synchronous didMoveToWindow(nil).
            MockView::step(v, Event::WindowDetached);
        }
    });

    MockView::step(&view, Event::DisplayLinkTick { target_timestamp: None });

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
        if matches!(effect, Effect::DrawFrame { .. }) && !fired_cb.replace(true) {
            MockView::step(
                v,
                Event::LayoutChanged {
                    viewport: (844.0, 390.0),
                    scale: 3.0,
                },
            );
        }
    });

    MockView::step(&view, Event::DisplayLinkTick { target_timestamp: None });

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
            telemetry: Default::default(),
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

    pump.dispatch(Event::DisplayLinkTick { target_timestamp: None }, |ev| {
        let is_tick = matches!(ev, Event::DisplayLinkTick { target_timestamp: None });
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
        vec![Event::DisplayLinkTick { target_timestamp: None }, Event::WindowDetached, Event::Destroy]
    );
}

#[test]
fn panic_during_active_dispatch_unwinds_guard_so_dealloc_destroy_still_runs() {
    let pump = EventPump::new();
    let ran = RefCell::new(Vec::new());

    let res = catch_unwind(AssertUnwindSafe(|| {
        pump.dispatch(Event::DisplayLinkTick { target_timestamp: None }, |ev| {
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
    assert_eq!(*ran.borrow(), vec![Event::DisplayLinkTick { target_timestamp: None }, Event::Destroy]);
}


#[test]
fn maps_every_ui_content_size_category_symbolic_and_raw_value_monotonically() {
    use super::lifecycle::{DEFAULT_TEXT_SCALE, content_size_category_to_text_scale};

    // Every UIContentSizeCategory size from Apple's HIG (body pt size relative to 17 pt Large).
    let ordered: &[(&str, &str, f64)] = &[
        ("UIContentSizeCategoryExtraSmall", "UICTContentSizeCategoryXS", 14.0 / 17.0),
        ("UIContentSizeCategorySmall", "UICTContentSizeCategoryS", 15.0 / 17.0),
        ("UIContentSizeCategoryMedium", "UICTContentSizeCategoryM", 16.0 / 17.0),
        ("UIContentSizeCategoryLarge", "UICTContentSizeCategoryL", 17.0 / 17.0),
        ("UIContentSizeCategoryExtraLarge", "UICTContentSizeCategoryXL", 19.0 / 17.0),
        ("UIContentSizeCategoryExtraExtraLarge", "UICTContentSizeCategoryXXL", 21.0 / 17.0),
        ("UIContentSizeCategoryExtraExtraExtraLarge", "UICTContentSizeCategoryXXXL", 23.0 / 17.0),
        (
            "UIContentSizeCategoryAccessibilityMedium",
            "UICTContentSizeCategoryAccessibilityM",
            28.0 / 17.0,
        ),
        (
            "UIContentSizeCategoryAccessibilityLarge",
            "UICTContentSizeCategoryAccessibilityL",
            33.0 / 17.0,
        ),
        (
            "UIContentSizeCategoryAccessibilityExtraLarge",
            "UICTContentSizeCategoryAccessibilityXL",
            40.0 / 17.0,
        ),
        (
            "UIContentSizeCategoryAccessibilityExtraExtraLarge",
            "UICTContentSizeCategoryAccessibilityXXL",
            47.0 / 17.0,
        ),
        (
            "UIContentSizeCategoryAccessibilityExtraExtraExtraLarge",
            "UICTContentSizeCategoryAccessibilityXXXL",
            53.0 / 17.0,
        ),
    ];

    assert_eq!(ordered.len(), 12);
    let mut prev = 0.0_f32;
    for &(symbolic, raw, expected) in ordered {
        let sym_scale = content_size_category_to_text_scale(symbolic)
            .unwrap_or_else(|| panic!("missing mapping for {symbolic}"));
        let raw_scale = content_size_category_to_text_scale(raw)
            .unwrap_or_else(|| panic!("missing mapping for {raw}"));
        assert_eq!(sym_scale.to_bits(), raw_scale.to_bits(), "{symbolic} vs {raw}");
        assert!(
            (sym_scale - expected as f32).abs() < 1e-6,
            "{symbolic}: got {sym_scale}, expected {expected}"
        );
        assert!(sym_scale > prev, "{symbolic} ({sym_scale}) must exceed previous ({prev})");
        prev = sym_scale;
    }

    assert_eq!(
        content_size_category_to_text_scale("UIContentSizeCategoryLarge"),
        Some(DEFAULT_TEXT_SCALE)
    );
    assert_eq!(
        content_size_category_to_text_scale("UICTContentSizeCategoryL"),
        Some(DEFAULT_TEXT_SCALE)
    );

    assert_eq!(content_size_category_to_text_scale("UIContentSizeCategoryUnspecified"), None);
    assert_eq!(content_size_category_to_text_scale("UICTContentSizeCategoryUnspecified"), None);
    assert_eq!(content_size_category_to_text_scale(""), None);
    assert_eq!(content_size_category_to_text_scale("UnknownCategory"), None);
}

#[test]
fn sanitizes_dynamic_type_text_scale_bounds_and_invalid_values() {
    use super::lifecycle::{DEFAULT_TEXT_SCALE, sanitize_text_scale};

    assert_eq!(sanitize_text_scale(1.0), 1.0);
    assert_eq!(sanitize_text_scale(2.35), 2.35);
    assert_eq!(sanitize_text_scale(0.05), crate::platform::text_scale::MIN);
    assert_eq!(sanitize_text_scale(20.0), crate::platform::text_scale::MAX);
    assert_eq!(sanitize_text_scale(0.0), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(-1.0), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(f32::NAN), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(f32::INFINITY), DEFAULT_TEXT_SCALE);
}

#[test]
fn decodes_all_observed_uikit_lifecycle_notifications() {
    use super::lifecycle::{
        LifecycleNotification, NS_CURRENT_LOCALE_DID_CHANGE, NS_SYSTEM_CLOCK_DID_CHANGE,
        NS_SYSTEM_TIME_ZONE_DID_CHANGE, OBSERVED_NOTIFICATIONS, UI_A11Y_BOLD_TEXT_CHANGED,
        UI_A11Y_BUTTON_SHAPES_CHANGED, UI_A11Y_DARKER_SYSTEM_COLORS_CHANGED,
        UI_A11Y_DIFFERENTIATE_WITHOUT_COLOR_CHANGED, UI_A11Y_INVERT_COLORS_CHANGED,
        UI_A11Y_REDUCE_MOTION_CHANGED, UI_A11Y_REDUCE_TRANSPARENCY_CHANGED,
        UI_APP_DID_BECOME_ACTIVE, UI_APP_DID_ENTER_BACKGROUND, UI_APP_DID_RECEIVE_MEMORY_WARNING,
        UI_APP_SIGNIFICANT_TIME_CHANGE, UI_APP_WILL_ENTER_FOREGROUND, UI_APP_WILL_RESIGN_ACTIVE,
        UI_APP_WILL_TERMINATE, UI_CONTENT_SIZE_CATEGORY_CHANGED,
        UI_LARGE_CONTENT_VIEWER_ENABLED_STATUS_CHANGED, notification_from_name,
    };

    assert_eq!(OBSERVED_NOTIFICATIONS.len(), 19);
    assert_eq!(
        notification_from_name(UI_LARGE_CONTENT_VIEWER_ENABLED_STATUS_CHANGED),
        Some(LifecycleNotification::LargeContentViewerEnabledChanged)
    );
    assert_eq!(
        notification_from_name(UI_APP_WILL_RESIGN_ACTIVE),
        Some(LifecycleNotification::WillResignActive)
    );
    assert_eq!(
        notification_from_name(UI_APP_DID_BECOME_ACTIVE),
        Some(LifecycleNotification::DidBecomeActive)
    );
    assert_eq!(
        notification_from_name(UI_APP_DID_ENTER_BACKGROUND),
        Some(LifecycleNotification::DidEnterBackground)
    );
    assert_eq!(
        notification_from_name(UI_APP_WILL_ENTER_FOREGROUND),
        Some(LifecycleNotification::WillEnterForeground)
    );
    assert_eq!(
        notification_from_name(UI_APP_WILL_TERMINATE),
        Some(LifecycleNotification::WillTerminate)
    );
    assert_eq!(
        notification_from_name(UI_APP_DID_RECEIVE_MEMORY_WARNING),
        Some(LifecycleNotification::DidReceiveMemoryWarning)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_REDUCE_MOTION_CHANGED),
        Some(LifecycleNotification::ReduceMotionChanged)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_DARKER_SYSTEM_COLORS_CHANGED),
        Some(LifecycleNotification::IncreasedContrastChanged)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_REDUCE_TRANSPARENCY_CHANGED),
        Some(LifecycleNotification::ReducedTransparencyChanged)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_BOLD_TEXT_CHANGED),
        Some(LifecycleNotification::BoldTextChanged)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_BUTTON_SHAPES_CHANGED),
        Some(LifecycleNotification::ButtonShapesChanged)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_DIFFERENTIATE_WITHOUT_COLOR_CHANGED),
        Some(LifecycleNotification::DifferentiateWithoutColorChanged)
    );
    assert_eq!(
        notification_from_name(UI_A11Y_INVERT_COLORS_CHANGED),
        Some(LifecycleNotification::InvertColorsChanged)
    );
    assert_eq!(
        notification_from_name(UI_CONTENT_SIZE_CATEGORY_CHANGED),
        Some(LifecycleNotification::ContentSizeCategoryChanged)
    );
    assert_eq!(
        notification_from_name(NS_SYSTEM_TIME_ZONE_DID_CHANGE),
        Some(LifecycleNotification::TimeZoneChanged)
    );
    assert_eq!(
        notification_from_name(NS_CURRENT_LOCALE_DID_CHANGE),
        Some(LifecycleNotification::LocaleChanged)
    );
    assert_eq!(
        notification_from_name(NS_SYSTEM_CLOCK_DID_CHANGE),
        Some(LifecycleNotification::SystemClockChanged)
    );
    assert_eq!(
        notification_from_name(UI_APP_SIGNIFICANT_TIME_CHANGE),
        Some(LifecycleNotification::SignificantTimeChange)
    );
    assert_eq!(notification_from_name("UIDeviceOrientationDidChangeNotification"), None);
}

#[test]
fn reduce_motion_and_dynamic_type_propagate_into_cx_and_invalidate_memos() {
    use super::lifecycle::content_size_category_to_text_scale;
    use crate::{Cx, El, Env, Runtime, el, memo, text};

    struct Probe {
        reduced: Rc<Cell<bool>>,
        scale: Rc<Cell<f32>>,
        memo_builds: Rc<Cell<usize>>,
    }

    let reduced = Rc::new(Cell::new(false));
    let scale = Rc::new(Cell::new(0.0));
    let memo_builds = Rc::new(Cell::new(0));

    let mut rt = Runtime::new(
        Probe {
            reduced: reduced.clone(),
            scale: scale.clone(),
            memo_builds: memo_builds.clone(),
        },
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            let rm = cx.system_reduced_motion();
            let ts = cx.system_text_scale();
            s.reduced.set(rm);
            s.scale.set(ts);
            let builds = s.memo_builds.clone();
            el().size(390.0, 844.0).child(memo("ios-prefs", 0u8, move || {
                builds.set(builds.get() + 1);
                text(format!("{rm}:{ts:.2}"))
            }))
        },
        (390.0, 844.0),
        Env::new(true, 3.0),
    );

    rt.frame(0.0);
    assert!(!reduced.get());
    assert_eq!(scale.get(), 1.0);
    assert_eq!(memo_builds.get(), 1);

    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    assert!(reduced.get());
    assert_eq!(memo_builds.get(), 2);

    let ax_large = content_size_category_to_text_scale("UIContentSizeCategoryAccessibilityLarge")
        .expect("AccessibilityLarge mapped");
    rt.set_system_text_scale(ax_large);
    rt.frame(0.0);
    assert!((scale.get() - (33.0 / 17.0)).abs() < 1e-6);
    assert_eq!(memo_builds.get(), 3);
}

#[test]
fn increased_contrast_and_reduced_transparency_propagate_into_cx_and_invalidate_memos() {
    use crate::{Cx, El, Env, Runtime, el, memo, text};

    struct Probe {
        contrast: Rc<Cell<bool>>,
        transparency: Rc<Cell<bool>>,
        memo_builds: Rc<Cell<usize>>,
    }

    let contrast = Rc::new(Cell::new(false));
    let transparency = Rc::new(Cell::new(false));
    let memo_builds = Rc::new(Cell::new(0));

    let mut rt = Runtime::new(
        Probe {
            contrast: contrast.clone(),
            transparency: transparency.clone(),
            memo_builds: memo_builds.clone(),
        },
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            let ic = cx.system_increased_contrast();
            let rt_pref = cx.system_reduced_transparency();
            s.contrast.set(ic);
            s.transparency.set(rt_pref);
            let builds = s.memo_builds.clone();
            el().size(390.0, 844.0).child(memo("ios-a11y-prefs", 0u8, move || {
                builds.set(builds.get() + 1);
                text(format!("{ic}:{rt_pref}"))
            }))
        },
        (390.0, 844.0),
        Env::new(true, 3.0),
    );

    rt.frame(0.0);
    assert!(!contrast.get());
    assert!(!transparency.get());
    assert_eq!(memo_builds.get(), 1);

    rt.set_system_increased_contrast(true);
    rt.frame(0.0);
    assert!(contrast.get());
    assert!(!transparency.get());
    assert_eq!(memo_builds.get(), 2);

    rt.set_system_reduced_transparency(true);
    rt.frame(0.0);
    assert!(contrast.get());
    assert!(transparency.get());
    assert_eq!(memo_builds.get(), 3);

    rt.set_system_increased_contrast(false);
    rt.set_system_reduced_transparency(false);
    rt.frame(0.0);
    assert!(!contrast.get());
    assert!(!transparency.get());
    assert_eq!(memo_builds.get(), 4);
}

#[test]
fn app_on_memory_warning_builder_registers_hook() {
    use crate::{App, AppSpec, el};

    let spec = AppSpec::new("Mem", (390.0, 844.0), || 0u32, |_, _| el());
    let app = App::new(spec).on_memory_warning(|count, _| {
        *count += 1;
        false
    });
    assert!(app.on_memory_warning.is_some());
}

#[test]
fn observer_dispatch_and_teardown_guards_prevent_off_main_borrow_and_dealloc_resurrection() {
    use super::lifecycle::{
        ObserverDispatch, can_destroy_view_on_current_thread, classify_observer_dispatch,
    };

    let gate = ViewGate::new();
    assert!(gate.can_retain());
    assert!(gate.is_wake_alive());
    assert_eq!(
        classify_observer_dispatch(true, gate.is_wake_alive()),
        ObserverDispatch::DeliverImmediate
    );
    assert_eq!(
        classify_observer_dispatch(false, gate.is_wake_alive()),
        ObserverDispatch::HopToMainQueue
    );

    // Once `Destroy` begins, off-main-thread notifications drop instead of queuing main-queue hops.
    gate.mark_destroying();
    assert!(gate.can_retain());
    assert!(!gate.is_wake_alive());
    assert_eq!(
        classify_observer_dispatch(false, gate.is_wake_alive()),
        ObserverDispatch::DropDead
    );

    // Inside `dealloc`, `can_retain()` becomes false so `retain_live_view` (used by
    // `view_accessibility_escape`) returns `None` instead of resurrecting the object.
    gate.mark_deallocating();
    assert!(!gate.can_retain());

    // `rune_ios_view_destroy` only touches `!Sync` `RefCell` ivars when non-null AND on main thread.
    assert!(can_destroy_view_on_current_thread(true, true));
    assert!(!can_destroy_view_on_current_thread(false, true));
    assert!(!can_destroy_view_on_current_thread(true, false));
    assert!(!can_destroy_view_on_current_thread(false, false));
}