//! `CADisplayLink` pacing handle and zeroing-weak `WakeSlot` liveness guard for `RuneView`.

#![allow(unsafe_code)]

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune_objc::quartz_core::CAFrameRateRange;
use rune_objc::{AnyObject, Class, Retained, Sel, Weak, YES, lookup_class, msg_send, objc_bool, sel};

use crate::machine::Attempt;
use crate::platform::main_queue;

use super::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, read_boxed_ivars,
    responds_to, rune_subclass,
};
use super::lifecycle::ViewGate;
use super::machine::Event;
use super::pacing::{
    Effect as PacingEffect, Event as PacingEvent, Pacer, resolve_display_link_period,
    resolve_display_link_target,
};
use super::view::step_view_retained;

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    // SAFETY: `NSRunLoopCommonModes` is an immutable, non-null global `NSString * const` exported
    // by Foundation (iOS 2.0+, toll-free bridged to `kCFRunLoopCommonModes`). `CFRunLoop` checks
    // object identity rather than string value to recognize the common-modes pseudo-mode; a freshly
    // allocated `NSString` with the same text is treated as an ordinary mode name and never ticks.
    static NSRunLoopCommonModes: *const AnyObject;
}

/// Cross-thread wrapper around an Objective-C zeroing weak pointer to `RuneView`.
struct SendWeak(Weak<AnyObject>);

// SAFETY: Apple's Objective-C runtime synchronizes `objc_initWeak`, `objc_loadWeakRetained`, and
// `objc_destroyWeak` behind global side-table locks; any loaded `Retained<AnyObject>` is only
// dereferenced on UIKit's main thread.
unsafe impl Send for SendWeak {}
unsafe impl Sync for SendWeak {}

/// Thread-safe handle allowing background wakers, FFI wakes, timed main-queue callbacks,
/// `CADisplayLink`, delegates, and notification observers to reach a live `RuneView` without ever
/// dereferencing a freed pointer or resurrecting a deallocating view.
pub(super) struct WakeSlot {
    gate: ViewGate,
    weak: SendWeak,
}

impl WakeSlot {
    pub(super) fn new(view: &Retained<AnyObject>) -> Arc<Self> {
        Arc::new(Self {
            gate: ViewGate::new(),
            weak: SendWeak(Weak::from_retained(view)),
        })
    }

    #[inline]
    pub(super) fn is_alive(&self) -> bool {
        self.gate.is_wake_alive()
    }

    #[inline]
    pub(super) fn can_retain(&self) -> bool {
        self.gate.can_retain()
    }

    #[inline]
    pub(super) fn mark_destroying(&self) {
        self.gate.mark_destroying();
    }

    #[inline]
    pub(super) fn mark_deallocating(&self) {
        self.gate.mark_deallocating();
    }

    /// Loads a strongly retained `RuneView` if and only if teardown has not started and the
    /// Objective-C runtime confirms the instance is still live.
    pub(super) fn upgrade(&self) -> Option<Retained<AnyObject>> {
        if !self.gate.is_wake_alive() {
            return None;
        }
        self.weak.0.load()
    }
}

/// Advances the display-link fallback pacing machine under its mutex, drops the lock, and executes
/// the resulting effects on UIKit's main thread.
///
/// # Safety
/// Must be called on UIKit's main thread.
unsafe fn apply_pacing_event(
    pacer: &Arc<Mutex<Pacer>>,
    slot: &Arc<WakeSlot>,
    event: PacingEvent,
) {
    let effects = {
        let mut guard = pacer.lock().unwrap_or_else(|e| e.into_inner());
        guard.step_pure(event)
    };
    for effect in effects {
        match effect {
            PacingEffect::ScheduleTimer { attempt, delay } => {
                schedule_fallback_timer(Arc::clone(pacer), Arc::clone(slot), attempt, delay);
            }
            PacingEffect::WatchdogTripped(report) => {
                // Emit outside the pacer mutex so diagnostic hooks never run under Rune's lock.
                report.emit_diagnostic(None);
            }
            PacingEffect::DeliverTick => {
                if let Some(view) = slot.upgrade() {
                    // SAFETY: caller guarantees main-thread execution with a strongly retained
                    // live `RuneView`. Fallback ticks have no `CADisplayLink.targetTimestamp`.
                    unsafe {
                        step_view_retained(
                            &view,
                            Event::DisplayLinkTick {
                                target_timestamp: None,
                                refresh_period_secs: None,
                            },
                        )
                    };
                }
            }
        }
    }
}

fn record_pacing_event(pacer: &Mutex<Pacer>, event: PacingEvent) {
    let _effects = pacer.lock().unwrap_or_else(|e| e.into_inner()).step_pure(event);
    debug_assert!(_effects.is_empty());
}

fn schedule_fallback_timer(
    pacer: Arc<Mutex<Pacer>>,
    slot: Arc<WakeSlot>,
    attempt: Attempt,
    delay: Duration,
) {
    if !slot.is_alive() {
        record_pacing_event(&pacer, PacingEvent::Invalidate);
        return;
    }
    main_queue::on_main_after(delay, move || {
        if !slot.is_alive() {
            record_pacing_event(&pacer, PacingEvent::Invalidate);
            return;
        }
        // SAFETY: `main_queue::on_main_after` executes on UIKit's main queue.
        unsafe {
            apply_pacing_event(
                &pacer,
                &slot,
                PacingEvent::TimerFired {
                    attempt,
                    now: crate::time::now(),
                },
            );
        }
    });
}

struct DisplayLinkIvars {
    slot: Arc<WakeSlot>,
    pacer: Arc<Mutex<Pacer>>,
}

extern "C-unwind" fn on_display_link(this: *mut AnyObject, _cmd: Sel, link: *mut AnyObject) {
    // SAFETY: `this` is a live `RuneIosDisplayLinkTarget` storing `DisplayLinkIvars`.
    let Some(ivars) = (unsafe { read_boxed_ivars::<DisplayLinkIvars>(this) }) else {
        return;
    };
    record_pacing_event(&ivars.pacer, PacingEvent::NativeTick);
    if let Some(view) = ivars.slot.upgrade() {
        let (target_timestamp, refresh_period_secs) = if link.is_null() {
            (None, None)
        } else {
            // SAFETY: `CADisplayLink` passes a live `CADisplayLink *` on the main thread;
            // `targetTimestamp`, `timestamp`, and `duration` are standard `CFTimeInterval`
            // (`f64`) properties on iOS 10+.
            unsafe {
                let target: f64 = msg_send![link, targetTimestamp];
                let timestamp: f64 = msg_send![link, timestamp];
                let duration: f64 = msg_send![link, duration];
                (
                    resolve_display_link_target(target, timestamp, duration),
                    resolve_display_link_period(target, timestamp, duration),
                )
            }
        };
        // SAFETY: main-thread `CADisplayLink` callback with strongly retained live `RuneView`.
        unsafe {
            step_view_retained(
                &view,
                Event::DisplayLinkTick {
                    target_timestamp,
                    refresh_period_secs,
                },
            )
        };
    }
}

fn display_link_target_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosDisplayLinkTarget", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match `CADisplayLink` target-action and `NSObject.dealloc`.
        unsafe {
            add_method!(
                builder,
                sel!(onDisplayLink:),
                c"v@:@",
                on_display_link => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<DisplayLinkIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

fn new_display_link_target(
    slot: Arc<WakeSlot>,
    pacer: Arc<Mutex<Pacer>>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `display_link_target_class` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
    unsafe { alloc_init_with_ivars(display_link_target_class(), DisplayLinkIvars { slot, pacer }) }
}

/// Owns a lazy `CADisplayLink` attached to `NSRunLoop.mainRunLoop` in `NSRunLoopCommonModes`.
///
/// On every iOS build (devices and simulators), runs a [`Pacer`] watchdog that falls back to
/// 60 Hz main-queue ticks if `CADisplayLink` delivers no callbacks within 250 ms, yielding back to
/// `CADisplayLink` immediately once a native tick arrives. When paused, backgrounded, or
/// invalidated, pending watchdog and fallback timers become no-ops and schedule no further
/// wakeups.
#[derive(Default)]
pub(super) struct DisplayLink {
    link: Option<Retained<AnyObject>>,
    _target: Option<Retained<AnyObject>>,
    pacer: Arc<Mutex<Pacer>>,
}

impl DisplayLink {
    unsafe fn ensure(&mut self, slot: &Arc<WakeSlot>) {
        if self.link.is_some() {
            return;
        }
        let Some(link_cls) = lookup_class(c"CADisplayLink") else {
            return;
        };
        let Some(target) = new_display_link_target(Arc::clone(slot), Arc::clone(&self.pacer)) else {
            return;
        };
        // SAFETY: `CADisplayLink.displayLinkWithTarget:selector:` returns an autoreleased link.
        let link_raw: *mut AnyObject = unsafe {
            msg_send![link_cls, displayLinkWithTarget: target.as_ptr(), selector: sel!(onDisplayLink:)]
        };
        // SAFETY: retains the returned autoreleased `CADisplayLink *` if non-null.
        let Some(link) = (unsafe { Retained::retain_raw(link_raw) }) else {
            return;
        };
        // Ask ProMotion panels for 120 Hz while staying compatible with pre-iOS 15 APIs.
        // SAFETY: selector presence is checked before sending `setPreferredFrameRateRange:`.
        unsafe {
            if responds_to(link.as_ptr(), sel!(setPreferredFrameRateRange:)) {
                let range = CAFrameRateRange::new(60.0, 120.0, 120.0);
                let _: () = msg_send![&*link, setPreferredFrameRateRange: range];
            } else {
                let _: () = msg_send![&*link, setPreferredFramesPerSecond: 120isize];
            }
            let _: () = msg_send![&*link, setPaused: YES];
            if let Some(rl_cls) = lookup_class(c"NSRunLoop") {
                let run_loop: *mut AnyObject = msg_send![rl_cls, mainRunLoop];
                if !run_loop.is_null() {
                    // SAFETY: `NSRunLoopCommonModes` is the linked Foundation constant whose
                    // pointer identity `CFRunLoop` requires for common-modes registration;
                    // `link` and `run_loop` are live main-thread Objective-C objects.
                    let _: () =
                        msg_send![&*link, addToRunLoop: run_loop, forMode: NSRunLoopCommonModes];
                }
            }
        }
        self.link = Some(link);
        self._target = Some(target);
    }

    pub(super) unsafe fn set_paused(&mut self, slot: &Arc<WakeSlot>, paused: bool) {
        if !paused {
            // SAFETY: main-thread `RuneView` initialization.
            unsafe { self.ensure(slot) };
        }
        if let Some(link) = &self.link {
            // SAFETY: `CADisplayLink.paused` is a standard main-thread property.
            unsafe {
                let _: () = msg_send![&**link, setPaused: objc_bool(paused)];
            }
        }
        let event = if paused {
            PacingEvent::Pause
        } else {
            PacingEvent::Resume {
                now: crate::time::now(),
            }
        };
        // SAFETY: `set_paused` is called exclusively on UIKit's main thread.
        unsafe { apply_pacing_event(&self.pacer, slot, event) };
    }

    /// Re-arms the 250 ms native-tick watchdog after returning to the foreground or reattaching
    /// the rendering layer while keeping ordinary idle pause/resume cycles zero-timer.
    pub(super) unsafe fn on_foreground(&mut self, slot: &Arc<WakeSlot>) {
        // SAFETY: `on_foreground` is called exclusively on UIKit's main thread.
        unsafe {
            apply_pacing_event(
                &self.pacer,
                slot,
                PacingEvent::Foreground {
                    now: crate::time::now(),
                },
            );
        }
    }

    pub(super) unsafe fn invalidate(&mut self) {
        if let Some(link) = self.link.take() {
            // SAFETY: invalidating detaches the link from its run loop and breaks its retain on target.
            unsafe {
                let _: () = msg_send![&*link, invalidate];
            }
        }
        self._target = None;
        record_pacing_event(&self.pacer, PacingEvent::Invalidate);
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        record_pacing_event(&self.pacer, PacingEvent::Invalidate);
    }
}
