//! `CADisplayLink` pacing handle and `UIApplication` foreground/background notification
//! observers for `RuneView`.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use objc2::encode::{Encode, Encoding};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
use objc2_foundation::NSString;

use crate::machine::Attempt;
use crate::platform::main_queue;

use super::lifecycle::ViewGate;
use super::machine::Event;
use super::pacing::{Effect as PacingEffect, Event as PacingEvent, Pacer};
use super::view::step_view_retained;

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {}

/// ABI-compatible layout for QuartzCore's `CAFrameRateRange` (iOS 15+).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CaFrameRateRange {
    minimum: f32,
    maximum: f32,
    preferred: f32,
}

// SAFETY: matches QuartzCore's `CAFrameRateRange` struct encoding (`{CAFrameRateRange=fff}`).
unsafe impl Encode for CaFrameRateRange {
    const ENCODING: Encoding =
        Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]);
}

/// Cross-thread wrapper around an Objective-C zeroing weak pointer to `RuneView`.
struct SendWeak(Weak<AnyObject>);

// SAFETY: Apple's Objective-C runtime synchronizes `objc_initWeak`, `objc_loadWeakRetained`, and
// `objc_destroyWeak` behind global side-table locks; any loaded `Retained<AnyObject>` is only
// dereferenced on UIKit's main thread.
unsafe impl Send for SendWeak {}
unsafe impl Sync for SendWeak {}

/// Thread-safe handle allowing background wakers, FFI wakes, timed main-queue callbacks,
/// `CADisplayLink`, and notification observers to reach a live `RuneView` without ever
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

/// Advances the simulator fallback pacing machine under its mutex, drops the lock, and executes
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
        guard.step(event)
    };
    for effect in effects {
        match effect {
            PacingEffect::ScheduleTimer { attempt, delay } => {
                schedule_fallback_timer(Arc::clone(pacer), Arc::clone(slot), attempt, delay);
            }
            PacingEffect::DeliverTick => {
                if let Some(view) = slot.upgrade() {
                    // SAFETY: caller guarantees main-thread execution with a strongly retained
                    // live `RuneView`.
                    unsafe { step_view_retained(&view, Event::DisplayLinkTick) };
                }
            }
        }
    }
}

fn record_pacing_event(pacer: &Mutex<Pacer>, event: PacingEvent) {
    let _effects = pacer.lock().unwrap_or_else(|e| e.into_inner()).step(event);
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

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneIosDisplayLinkTarget"]
    #[ivars = DisplayLinkIvars]
    struct DisplayLinkTarget;

    impl DisplayLinkTarget {
        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, _link: *mut AnyObject) {
            if cfg!(target_abi = "sim") {
                record_pacing_event(&self.ivars().pacer, PacingEvent::NativeTick);
            }
            if let Some(view) = self.ivars().slot.upgrade() {
                // SAFETY: main-thread `CADisplayLink` callback with strongly retained live `RuneView`.
                unsafe { step_view_retained(&view, Event::DisplayLinkTick) };
            }
        }
    }
);

impl DisplayLinkTarget {
    fn new(slot: Arc<WakeSlot>, pacer: Arc<Mutex<Pacer>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DisplayLinkIvars { slot, pacer });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// Owns a lazy `CADisplayLink` attached to `NSRunLoop.mainRunLoop` in common modes.
///
/// On iOS Simulator builds (`target_abi = "sim"`), also runs a [`Pacer`] watchdog that falls back
/// to 60 Hz main-queue ticks if `CADisplayLink` delivers no callbacks within 250 ms, yielding back
/// to `CADisplayLink` immediately if a native tick ever arrives. Device builds stay on
/// `CADisplayLink` only.
#[derive(Default)]
pub(super) struct DisplayLink {
    link: Option<Retained<AnyObject>>,
    _target: Option<Retained<DisplayLinkTarget>>,
    pacer: Arc<Mutex<Pacer>>,
}

impl DisplayLink {
    unsafe fn ensure(&mut self, slot: &Arc<WakeSlot>) {
        if self.link.is_some() {
            return;
        }
        let Some(link_cls) = AnyClass::get(c"CADisplayLink") else {
            return;
        };
        let target = DisplayLinkTarget::new(Arc::clone(slot), Arc::clone(&self.pacer));
        // SAFETY: `CADisplayLink.displayLinkWithTarget:selector:` returns an autoreleased link.
        let link: Option<Retained<AnyObject>> = unsafe {
            msg_send![link_cls, displayLinkWithTarget: &*target, selector: sel!(onDisplayLink:)]
        };
        let Some(link) = link else { return };
        // Ask ProMotion panels for 120 Hz while staying compatible with pre-iOS 15 APIs.
        // SAFETY: selector presence is checked before sending `setPreferredFrameRateRange:`.
        unsafe {
            let has_range: bool =
                msg_send![&*link, respondsToSelector: sel!(setPreferredFrameRateRange:)];
            if has_range {
                let range = CaFrameRateRange {
                    minimum: 60.0,
                    maximum: 120.0,
                    preferred: 120.0,
                };
                let _: () = msg_send![&*link, setPreferredFrameRateRange: range];
            } else {
                let _: () = msg_send![&*link, setPreferredFramesPerSecond: 120isize];
            }
            let _: () = msg_send![&*link, setPaused: true];
            if let Some(rl_cls) = AnyClass::get(c"NSRunLoop") {
                let run_loop: *mut AnyObject = msg_send![rl_cls, mainRunLoop];
                if !run_loop.is_null() {
                    let mode = NSString::from_str("kCFRunLoopCommonModes");
                    let _: () = msg_send![&*link, addToRunLoop: run_loop, forMode: &*mode];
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
                let _: () = msg_send![&**link, setPaused: paused];
            }
        }
        if cfg!(target_abi = "sim") {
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
    }

    pub(super) unsafe fn invalidate(&mut self) {
        if let Some(link) = self.link.take() {
            // SAFETY: invalidating detaches the link from its run loop and breaks its retain on target.
            unsafe {
                let _: () = msg_send![&*link, invalidate];
            }
        }
        self._target = None;
        if cfg!(target_abi = "sim") {
            record_pacing_event(&self.pacer, PacingEvent::Invalidate);
        }
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        if cfg!(target_abi = "sim") {
            record_pacing_event(&self.pacer, PacingEvent::Invalidate);
        }
    }
}

/// Registers `UIApplication` foreground/background observers forwarding into `RuneView`.
pub(super) unsafe fn register_lifecycle_observers(slot: Arc<WakeSlot>) -> Vec<Retained<AnyObject>> {
    let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return Vec::new();
    };
    // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton.
    let center: Retained<AnyObject> = unsafe { msg_send![center_cls, defaultCenter] };
    let pairs: &[(&str, Event)] = &[
        ("UIApplicationDidEnterBackgroundNotification", Event::Backgrounded),
        ("UIApplicationWillEnterForegroundNotification", Event::Foregrounded),
        ("UIApplicationDidBecomeActiveNotification", Event::Foregrounded),
    ];
    let mut tokens = Vec::with_capacity(pairs.len());
    for &(name, ref event) in pairs {
        let slot_cb = Arc::clone(&slot);
        let event = event.clone();
        let block = RcBlock::new(move |_: *mut AnyObject| {
            if MainThreadMarker::new().is_some() {
                if let Some(view) = slot_cb.upgrade() {
                    // SAFETY: UIKit delivers app lifecycle notifications on the main thread with a
                    // strongly retained live `RuneView`.
                    unsafe { step_view_retained(&view, event.clone()) };
                }
            } else if slot_cb.is_alive() {
                let slot_main = Arc::clone(&slot_cb);
                let event_main = event.clone();
                main_queue::on_main(move || {
                    if let Some(view) = slot_main.upgrade() {
                        // SAFETY: main-queue dispatch with strongly retained live `RuneView`.
                        unsafe { step_view_retained(&view, event_main) };
                    }
                });
            }
        });
        let ns_name = NSString::from_str(name);
        // SAFETY: `addObserverForName:object:queue:usingBlock:` returns a retained token we remove on teardown.
        let token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: &*ns_name,
                object: ptr::null::<AnyObject>(),
                queue: ptr::null::<AnyObject>(),
                usingBlock: &*block
            ]
        };
        if let Some(token) = token {
            tokens.push(token);
        }
    }
    tokens
}

/// Removes all notification tokens previously returned by [`register_lifecycle_observers`].
pub(super) unsafe fn remove_lifecycle_observers(observers: &mut Vec<Retained<AnyObject>>) {
    if observers.is_empty() {
        return;
    }
    if let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") {
        // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton.
        let center: Retained<AnyObject> = unsafe { msg_send![center_cls, defaultCenter] };
        for token in observers.drain(..) {
            // SAFETY: each `token` was returned by `addObserverForName:object:queue:usingBlock:`.
            unsafe {
                let _: () = msg_send![&*center, removeObserver: &*token];
            }
        }
    } else {
        observers.clear();
    }
}
