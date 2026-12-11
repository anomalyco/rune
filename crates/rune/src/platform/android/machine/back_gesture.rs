//! Predictive back gesture translation and dispatch helpers for the Android host state machine.
//!
//! Translates raw Android API 34+ `BackEvent` fields (`progress`, pixel `touchY`, `swipeEdge`)
//! into logical-dp [`BackGestureEvent`](crate::BackGestureEvent) values (clamping `progress` into
//! `0.0..=1.0` and ignoring `NaN`), tracks in-flight gestures so pause/detach/destroy emit
//! [`BackGestureEvent::Cancelled`](crate::BackGestureEvent::Cancelled), and hosts the core
//! `Key::Escape` and `BackGestureEvent` dispatch helpers.

use crate::machine::Effects;
use crate::{BackGestureEvent, BackSwipeEdge};

use super::Effect;

/// Raw predictive-back callback input forwarded from `dev.rune.RuneView` / `OnBackAnimationCallback`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RawBackGesture {
    /// `OnBackAnimationCallback.onBackStarted(BackEvent)` (`touch_y_px` in view pixels).
    Started { touch_y_px: f32, swipe_edge: i32 },
    /// `OnBackAnimationCallback.onBackProgressed(BackEvent)` (`touch_y_px` in view pixels).
    Progressed { progress: f32, touch_y_px: f32, swipe_edge: i32 },
    /// `OnBackAnimationCallback.onBackCancelled()`.
    Cancelled,
    /// `OnBackAnimationCallback.onBackInvoked()`.
    Committed,
}

/// Translates a raw Android back gesture payload into a sanitized logical-dp [`BackGestureEvent`].
///
/// Returns `None` when [`RawBackGesture::Progressed`] carries `NaN` progress.
#[inline]
pub(crate) fn translate_raw_back_gesture(
    raw: RawBackGesture,
    scale: f32,
) -> Option<BackGestureEvent> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let dp_y = |px: f32| if px.is_finite() { px / scale } else { 0.0 };
    match raw {
        RawBackGesture::Started { touch_y_px, swipe_edge } => BackGestureEvent::Started {
            touch_y: dp_y(touch_y_px),
            edge: BackSwipeEdge::from_android_edge(swipe_edge),
        }
        .sanitized(),
        RawBackGesture::Progressed { progress, touch_y_px, swipe_edge } => {
            BackGestureEvent::Progressed {
                progress,
                touch_y: dp_y(touch_y_px),
                edge: BackSwipeEdge::from_android_edge(swipe_edge),
            }
            .sanitized()
        }
        RawBackGesture::Cancelled => Some(BackGestureEvent::Cancelled),
        RawBackGesture::Committed => Some(BackGestureEvent::Committed),
    }
}

/// Applies one raw Android predictive-back event to the in-flight gesture flag and pushes
/// [`Effect::DispatchBackGesture`] when valid.
pub(crate) fn step_back_gesture(
    active: &mut bool,
    scale: f32,
    raw: RawBackGesture,
    effects: &mut Effects<Effect>,
) {
    let Some(event) = translate_raw_back_gesture(raw, scale) else {
        return;
    };
    match event {
        BackGestureEvent::Started { .. } | BackGestureEvent::Progressed { .. } => {
            *active = true;
        }
        BackGestureEvent::Cancelled | BackGestureEvent::Committed => {
            *active = false;
        }
    }
    effects.push(Effect::DispatchBackGesture(event));
}

/// Cancels any in-flight predictive back gesture during lifecycle suspension, detach, or teardown.
pub(crate) fn cancel_active_back_gesture(active: &mut bool, effects: &mut Effects<Effect>) {
    if std::mem::take(active) {
        effects.push(Effect::DispatchBackGesture(BackGestureEvent::Cancelled));
    }
}

/// Dispatches a predictive back gesture event directly to `rt`'s `El::on_back_gesture` /
/// `App::on_back_gesture` handlers and returns whether any handler consumed it.
pub(crate) fn dispatch_back_gesture_core(
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    event: BackGestureEvent,
) -> bool {
    rt.back_gesture(app, event)
}

/// Routes an Android Back press through `rt` as `Key::Escape` on a synchronous zero-dt frame and
/// returns whether Rune consumed the key (`RuntimeCore::take_key_consumed`).
///
/// Mirrors the web host's key-consumption contract: active modals, app `on_key` panels, focused
/// text fields (blur or IME composition), and active drags consume Escape so the Activity stays;
/// focused controls that ignore Escape (such as a tapped button or switch) return `false` so
/// Android navigates back.
pub(crate) fn dispatch_back_escape_core(
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
) -> bool {
    rt.take_key_consumed();
    rt.key(crate::KeyEvent {
        key: crate::Key::Escape,
        mods: crate::Mods::default(),
    });
    rt.frame(app, 0.0);
    rt.take_key_consumed()
}

#[cfg(test)]
pub(crate) fn dispatch_back_escape<S: 'static>(rt: &mut crate::Runtime<S>) -> bool {
    let (core, mut app) = rt.split_mut();
    dispatch_back_escape_core(core, &mut app)
}