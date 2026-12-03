//! iOS shake-to-undo (`motionEnded:withEvent:` `UIEventSubtypeMotionShake`) and three-finger
//! swipe / tap undo & redo gesture state machines.
//!
//! Pure state machines compile on every target so shake cooldown, prompt confirmation, three-finger
//! swipe left/right (Undo/Redo), three-finger single-tap (edit menu toggle), three-finger
//! double-tap (Undo), and cancellation/backgrounding are verified on host targets.

use crate::TouchPhase;
use crate::machine::Effects;
use crate::platform::ios::edit_actions::EditAction;

/// UIKit `UIEventSubtypeMotionShake` raw value (`1`).
pub(crate) const UI_EVENT_SUBTYPE_MOTION_SHAKE: isize = 1;

/// Minimum interval (seconds) between accepted shake-to-undo prompts to debounce accelerometer
/// double-firing.
pub(crate) const SHAKE_COOLDOWN_SECS: f64 = 0.5;

/// Minimum horizontal centroid displacement (points) to trigger three-finger swipe Undo/Redo.
pub(crate) const THREE_FINGER_SWIPE_MIN_PT: f32 = 44.0;

/// Horizontal-to-vertical dominance ratio required for three-finger swipe recognition.
pub(crate) const THREE_FINGER_SWIPE_RATIO: f32 = 1.5;

/// Maximum per-finger travel (points) allowed for a three-finger tap.
pub(crate) const THREE_FINGER_TAP_SLOP_PT: f32 = 20.0;

/// Maximum duration (seconds) between first finger down and last finger up for a three-finger tap.
pub(crate) const THREE_FINGER_TAP_MAX_SECS: f64 = 0.35;

/// Maximum interval (seconds) between two three-finger taps to classify as a three-finger
/// double-tap (Undo).
pub(crate) const THREE_FINGER_DOUBLE_TAP_SECS: f64 = 0.4;

/// User's choice from the iOS shake-to-undo confirmation alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShakeChoice {
    Undo,
    Redo,
    Cancel,
}

/// One active finger sample tracked by the three-finger gesture recognizer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FingerSample {
    id: u64,
    start: (f32, f32),
    current: (f32, f32),
    max_travel_sq: f32,
}

impl FingerSample {
    fn new(id: u64, pt: (f32, f32)) -> Self {
        Self {
            id,
            start: pt,
            current: pt,
            max_travel_sq: 0.0,
        }
    }

    fn update(&mut self, pt: (f32, f32)) {
        self.current = pt;
        let dx = pt.0 - self.start.0;
        let dy = pt.1 - self.start.1;
        self.max_travel_sq = self.max_travel_sq.max(dx * dx + dy * dy);
    }
}

/// Explicit phase of the three-finger gesture detector.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ThreeFingerPhase {
    /// Fewer than 3 simultaneous fingers active.
    #[default]
    Idle,
    /// Exactly 3 fingers are down and being evaluated for swipe left/right or tap.
    Tracking {
        centroid_start: (f32, f32),
        started_at: f64,
        max_travel_sq: f32,
        /// Fingers still touching (`1..=3` as fingers lift sequentially).
        remaining: usize,
    },
    /// A 3-finger swipe already fired (or 4+ fingers touched); ignore until all fingers lift.
    Consumed,
}

/// Explicit phase of shake-to-undo prompting.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ShakePhase {
    #[default]
    Idle,
    /// A shake-to-undo alert is currently presented to the user.
    Prompting { can_undo: bool, can_redo: bool },
}

/// Complete undo-gesture state for one `RuneView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UndoGestureState {
    pub(crate) shake: ShakePhase,
    last_shake_at: Option<f64>,
    pub(crate) three_finger: ThreeFingerPhase,
    fingers: Vec<FingerSample>,
    last_three_finger_tap_at: Option<f64>,
}

/// Input events routed into [`UndoGestureState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum UndoEvent {
    /// `UIResponder.motionEnded:withEvent:` fired with `subtype`.
    MotionEnded {
        subtype: isize,
        now_secs: f64,
        can_undo: bool,
        can_redo: bool,
    },
    /// User picked an action in the shake-to-undo confirmation alert (or it was dismissed).
    ShakeResolved(ShakeChoice),
    /// A raw touch transition observed by `RuneView` before normal touch dispatch.
    Touch {
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
    },
    /// View backgrounded, detached, or destroyed.
    CancelAll,
}

/// Declarative side effects emitted by [`step_undo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndoEffect {
    /// Present the native iOS shake-to-undo confirmation alert.
    PresentShakeAlert { can_undo: bool, can_redo: bool },
    /// Dismiss any currently visible shake alert (on background/detach).
    DismissShakeAlert,
    /// Execute Rune's `EditAction::Undo` or `EditAction::Redo`.
    Perform(EditAction),
    /// Toggle the native edit menu bar (three-finger single tap).
    ToggleEditMenu,
    /// Three fingers are now claimed by the undo gesture; cancel active 1/2-finger Rune touches.
    ClaimTouches,
}

impl UndoGestureState {
    /// Whether the three-finger recognizer currently owns active touches so normal Rune touch
    /// forwarding should be suppressed until fingers lift.
    #[inline]
    pub(crate) fn claims_touches(&self) -> bool {
        !matches!(self.three_finger, ThreeFingerPhase::Idle)
    }
}

fn centroid(fingers: &[FingerSample]) -> (f32, f32) {
    if fingers.is_empty() {
        return (0.0, 0.0);
    }
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    for f in fingers {
        sx += f.current.0;
        sy += f.current.1;
    }
    let n = fingers.len() as f32;
    (sx / n, sy / n)
}

/// Pure transition function for iOS shake-to-undo and three-finger undo/redo gestures.
pub(crate) fn step_undo(state: &mut UndoGestureState, event: UndoEvent) -> Effects<UndoEffect> {
    let mut effects = Effects::none();
    match event {
        UndoEvent::MotionEnded {
            subtype,
            now_secs,
            can_undo,
            can_redo,
        } => {
            if subtype != UI_EVENT_SUBTYPE_MOTION_SHAKE || (!can_undo && !can_redo) {
                return effects;
            }
            if matches!(state.shake, ShakePhase::Prompting { .. }) {
                return effects;
            }
            if let Some(prev) = state.last_shake_at
                && (now_secs - prev) < SHAKE_COOLDOWN_SECS
            {
                return effects;
            }
            state.last_shake_at = Some(now_secs);
            state.shake = ShakePhase::Prompting { can_undo, can_redo };
            effects.push(UndoEffect::PresentShakeAlert { can_undo, can_redo });
        }
        UndoEvent::ShakeResolved(choice) => {
            let ShakePhase::Prompting { can_undo, can_redo } = state.shake else {
                return effects;
            };
            state.shake = ShakePhase::Idle;
            match choice {
                ShakeChoice::Undo if can_undo => effects.push(UndoEffect::Perform(EditAction::Undo)),
                ShakeChoice::Redo if can_redo => effects.push(UndoEffect::Perform(EditAction::Redo)),
                _ => {}
            }
        }
        UndoEvent::Touch {
            id,
            phase,
            x,
            y,
            time_secs,
        } => {
            if !x.is_finite() || !y.is_finite() {
                return effects;
            }
            match phase {
                TouchPhase::Started => {
                    if !state.fingers.iter().any(|f| f.id == id) {
                        state.fingers.push(FingerSample::new(id, (x, y)));
                    }
                    match state.fingers.len() {
                        3 if matches!(state.three_finger, ThreeFingerPhase::Idle) => {
                            let c = centroid(&state.fingers);
                            // Reset per-finger start to current position at 3-finger onset so
                            // slight drift of finger 1 before finger 3 lands does not skew the
                            // swipe delta.
                            for f in &mut state.fingers {
                                f.start = f.current;
                                f.max_travel_sq = 0.0;
                            }
                            state.three_finger = ThreeFingerPhase::Tracking {
                                centroid_start: c,
                                started_at: time_secs,
                                max_travel_sq: 0.0,
                                remaining: 3,
                            };
                            effects.push(UndoEffect::ClaimTouches);
                        }
                        n if n >= 4 => {
                            state.three_finger = ThreeFingerPhase::Consumed;
                        }
                        _ => {}
                    }
                }
                TouchPhase::Moved => {
                    if let Some(f) = state.fingers.iter_mut().find(|f| f.id == id) {
                        f.update((x, y));
                    }
                    if let ThreeFingerPhase::Tracking {
                        centroid_start,
                        ref mut max_travel_sq,
                        remaining,
                        ..
                    } = state.three_finger
                    {
                        for f in &state.fingers {
                            *max_travel_sq = (*max_travel_sq).max(f.max_travel_sq);
                        }
                        if remaining == 3 && state.fingers.len() == 3 {
                            let c = centroid(&state.fingers);
                            let dx = c.0 - centroid_start.0;
                            let dy = c.1 - centroid_start.1;
                            if dx.abs() >= THREE_FINGER_SWIPE_MIN_PT
                                && dx.abs() > dy.abs() * THREE_FINGER_SWIPE_RATIO
                            {
                                state.three_finger = ThreeFingerPhase::Consumed;
                                state.last_three_finger_tap_at = None;
                                let action = if dx < 0.0 {
                                    EditAction::Undo
                                } else {
                                    EditAction::Redo
                                };
                                effects.push(UndoEffect::Perform(action));
                            }
                        }
                    }
                }
                TouchPhase::Ended => {
                    let removed = state.fingers.iter().position(|f| f.id == id).map(|idx| {
                        let mut sample = state.fingers.swap_remove(idx);
                        sample.update((x, y));
                        sample
                    });
                    if let Some(sample) = removed {
                        match state.three_finger {
                            ThreeFingerPhase::Tracking {
                                started_at,
                                mut max_travel_sq,
                                remaining,
                                centroid_start,
                            } => {
                                max_travel_sq = max_travel_sq.max(sample.max_travel_sq);
                                let next_rem = remaining.saturating_sub(1);
                                if next_rem == 0 {
                                    state.three_finger = ThreeFingerPhase::Idle;
                                    let dur = time_secs - started_at;
                                    let slop_sq = THREE_FINGER_TAP_SLOP_PT * THREE_FINGER_TAP_SLOP_PT;
                                    if (0.0..=THREE_FINGER_TAP_MAX_SECS).contains(&dur)
                                        && max_travel_sq <= slop_sq
                                    {
                                        if let Some(prev) = state.last_three_finger_tap_at
                                            && (time_secs - prev) <= THREE_FINGER_DOUBLE_TAP_SECS
                                        {
                                            state.last_three_finger_tap_at = None;
                                            effects.push(UndoEffect::Perform(EditAction::Undo));
                                        } else {
                                            state.last_three_finger_tap_at = Some(time_secs);
                                            effects.push(UndoEffect::ToggleEditMenu);
                                        }
                                    }
                                } else {
                                    state.three_finger = ThreeFingerPhase::Tracking {
                                        centroid_start,
                                        started_at,
                                        max_travel_sq,
                                        remaining: next_rem,
                                    };
                                }
                            }
                            ThreeFingerPhase::Consumed => {
                                if state.fingers.is_empty() {
                                    state.three_finger = ThreeFingerPhase::Idle;
                                }
                            }
                            ThreeFingerPhase::Idle => {}
                        }
                    }
                }
                TouchPhase::Cancelled => {
                    if let Some(idx) = state.fingers.iter().position(|f| f.id == id) {
                        state.fingers.swap_remove(idx);
                    }
                    if state.fingers.is_empty() {
                        state.three_finger = ThreeFingerPhase::Idle;
                    } else if matches!(state.three_finger, ThreeFingerPhase::Tracking { .. }) {
                        state.three_finger = ThreeFingerPhase::Consumed;
                    }
                }
            }
        }
        UndoEvent::CancelAll => {
            state.fingers.clear();
            state.three_finger = ThreeFingerPhase::Idle;
            state.last_three_finger_tap_at = None;
            if matches!(state.shake, ShakePhase::Prompting { .. }) {
                state.shake = ShakePhase::Idle;
                effects.push(UndoEffect::DismissShakeAlert);
            }
        }
    }
    effects
}

// ── UIKit `motionEnded:withEvent:` and shake `UIAlertController` presenter ──────────────────

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use std::sync::Arc;

    use block2::RcBlock;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
    use objc2::{msg_send, sel};
    use objc2_foundation::NSString;

    use crate::platform::ios::display_link::WakeSlot;
    use crate::platform::ios::view::{handle_motion_ended, handle_shake_choice};

    use super::ShakeChoice;

    const UI_ALERT_CONTROLLER_STYLE_ALERT: isize = 1;
    const UI_ALERT_ACTION_STYLE_DEFAULT: isize = 0;
    const UI_ALERT_ACTION_STYLE_CANCEL: isize = 1;

    /// Tracks a presented shake-to-undo `UIAlertController` weakly so backgrounding/teardown can
    /// dismiss it cleanly without leaking or retaining cycles.
    #[derive(Default)]
    pub(in crate::platform::ios) struct ShakeAlertHost {
        presented: Option<Weak<AnyObject>>,
    }

    impl ShakeAlertHost {
        /// Presents a native `UIAlertController` offering Undo / Redo / Cancel. Returns `false`
        /// when no presenting `UIViewController` is available (caller falls back to direct Undo).
        ///
        /// # Safety
        /// Must be called on UIKit's main thread with a live `RuneView`.
        pub(in crate::platform::ios) unsafe fn present(
            &mut self,
            view: &AnyObject,
            slot: Arc<WakeSlot>,
            can_undo: bool,
            can_redo: bool,
        ) -> bool {
            let Some(vc) = (unsafe { find_view_controller(view) }) else {
                return false;
            };
            let Some(alert_cls) = AnyClass::get(c"UIAlertController") else {
                return false;
            };
            let Some(action_cls) = AnyClass::get(c"UIAlertAction") else {
                return false;
            };

            let title = if can_undo {
                NSString::from_str("Undo Typing")
            } else {
                NSString::from_str("Redo Typing")
            };
            let alert: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    alert_cls,
                    alertControllerWithTitle: &*title,
                    message: std::ptr::null::<AnyObject>(),
                    preferredStyle: UI_ALERT_CONTROLLER_STYLE_ALERT
                ]
            };
            let Some(alert) = alert else {
                return false;
            };

            if can_undo {
                let undo_title = NSString::from_str("Undo");
                let s = Arc::clone(&slot);
                let block = RcBlock::new(move |_act: *mut AnyObject| {
                    if let Some(v) = s.upgrade() {
                        unsafe { handle_shake_choice(&v, ShakeChoice::Undo) };
                    }
                });
                let act: Option<Retained<AnyObject>> = unsafe {
                    msg_send![
                        action_cls,
                        actionWithTitle: &*undo_title,
                        style: UI_ALERT_ACTION_STYLE_DEFAULT,
                        handler: &*block
                    ]
                };
                if let Some(act) = act {
                    let _: () = unsafe { msg_send![&*alert, addAction: &*act] };
                }
            }

            if can_redo {
                let redo_title = NSString::from_str("Redo");
                let s = Arc::clone(&slot);
                let block = RcBlock::new(move |_act: *mut AnyObject| {
                    if let Some(v) = s.upgrade() {
                        unsafe { handle_shake_choice(&v, ShakeChoice::Redo) };
                    }
                });
                let act: Option<Retained<AnyObject>> = unsafe {
                    msg_send![
                        action_cls,
                        actionWithTitle: &*redo_title,
                        style: UI_ALERT_ACTION_STYLE_DEFAULT,
                        handler: &*block
                    ]
                };
                if let Some(act) = act {
                    let _: () = unsafe { msg_send![&*alert, addAction: &*act] };
                }
            }

            let cancel_title = NSString::from_str("Cancel");
            let s = Arc::clone(&slot);
            let cancel_block = RcBlock::new(move |_act: *mut AnyObject| {
                if let Some(v) = s.upgrade() {
                    unsafe { handle_shake_choice(&v, ShakeChoice::Cancel) };
                }
            });
            let cancel_act: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    action_cls,
                    actionWithTitle: &*cancel_title,
                    style: UI_ALERT_ACTION_STYLE_CANCEL,
                    handler: &*cancel_block
                ]
            };
            if let Some(act) = cancel_act {
                let _: () = unsafe { msg_send![&*alert, addAction: &*act] };
            }

            self.presented = Some(Weak::from_retained(&alert));
            unsafe {
                let _: () = msg_send![
                    &*vc,
                    presentViewController: &*alert,
                    animated: true,
                    completion: std::ptr::null::<AnyObject>()
                ];
            }
            true
        }

        /// Dismisses any currently presented shake alert.
        ///
        /// # Safety
        /// Must be called on UIKit's main thread.
        pub(in crate::platform::ios) unsafe fn dismiss(&mut self) {
            if let Some(alert) = self.presented.take().and_then(|w| w.load()) {
                unsafe {
                    let _: () = msg_send![
                        &*alert,
                        dismissViewControllerAnimated: false,
                        completion: std::ptr::null::<AnyObject>()
                    ];
                }
            }
        }
    }

    unsafe fn find_view_controller(view: &AnyObject) -> Option<Retained<AnyObject>> {
        let vc_cls = AnyClass::get(c"UIViewController")?;
        let mut responder: *mut AnyObject = unsafe { msg_send![view, nextResponder] };
        let mut hops = 0u8;
        while !responder.is_null() && hops < 32 {
            let is_vc: objc2::runtime::Bool = unsafe { msg_send![responder, isKindOfClass: vc_cls] };
            if is_vc.as_bool() {
                // Walk to the topmost presented VC so presentation never fails if a modal is up.
                let mut top = responder;
                for _ in 0..8 {
                    let presented: *mut AnyObject = unsafe { msg_send![top, presentedViewController] };
                    if presented.is_null() {
                        break;
                    }
                    top = presented;
                }
                return unsafe { Retained::retain(top) };
            }
            responder = unsafe { msg_send![responder, nextResponder] };
            hops += 1;
        }
        let window: *mut AnyObject = unsafe { msg_send![view, window] };
        if window.is_null() {
            return None;
        }
        let root: *mut AnyObject = unsafe { msg_send![window, rootViewController] };
        if root.is_null() {
            return None;
        }
        unsafe { Retained::retain(root) }
    }

    /// Registers `motionEnded:withEvent:` on `RuneView` for iOS shake-to-undo.
    ///
    /// # Safety
    /// Must be called once while constructing `RuneView`'s `UIView` subclass.
    pub(in crate::platform::ios) unsafe fn register_motion_methods(builder: &mut ClassBuilder) {
        // SAFETY: method signature matches `UIResponder.motionEnded:withEvent:`.
        unsafe {
            builder.add_method(
                sel!(motionEnded:withEvent:),
                motion_ended as extern "C" fn(*mut AnyObject, Sel, isize, *mut AnyObject),
            );
        }
    }

    extern "C" fn motion_ended(
        this: *mut AnyObject,
        _cmd: Sel,
        motion: isize,
        event: *mut AnyObject,
    ) {
        if this.is_null() {
            return;
        }
        // SAFETY: UIKit delivers `motionEnded:withEvent:` on the main thread.
        let handled = unsafe { handle_motion_ended(this, motion) };
        if !handled
            && let Some(superclass) = AnyClass::get(c"UIView")
        {
            unsafe {
                let _: () = msg_send![super(&*this, superclass), motionEnded: motion, withEvent: event];
            }
        }
    }
}

#[cfg(target_os = "ios")]
pub(in crate::platform::ios) use uikit::{ShakeAlertHost, register_motion_methods};