//! Cross-platform predictive back gesture types (Android 14+ `OnBackAnimationCallback` and
//! headless / cross-platform back-gesture dispatch).

/// Screen edge from which a predictive back swipe originated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BackSwipeEdge {
    /// Swipe started from the left edge of the screen (`BackEvent.EDGE_LEFT = 0`).
    Left,
    /// Swipe started from the right edge of the screen (`BackEvent.EDGE_RIGHT = 1`).
    Right,
}

impl BackSwipeEdge {
    /// Converts an Android `android.window.BackEvent` swipe-edge constant (`EDGE_LEFT = 0`,
    /// `EDGE_RIGHT = 1`) into a [`BackSwipeEdge`]. Unknown values default to [`Self::Left`].
    #[inline]
    pub const fn from_android_edge(edge: i32) -> Self {
        match edge {
            1 => Self::Right,
            _ => Self::Left,
        }
    }
}

/// One phase of a predictive back gesture.
///
/// Active on Android 14+ (`Build.VERSION.SDK_INT >= 34`) via `OnBackAnimationCallback`, with
/// [`Self::Committed`] also delivered on older Android versions when Back is pressed, and
/// drivable off-device in headless tests via `Runtime::back_gesture`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackGestureEvent {
    /// The user started a predictive back swipe from `edge` at vertical position `touch_y`
    /// (logical points / dp from the top of the window).
    Started {
        touch_y: f32,
        edge: BackSwipeEdge,
    },
    /// The user moved their finger during an active predictive back swipe.
    ///
    /// `progress` is clamped into `0.0..=1.0` during dispatch (and `NaN` updates are ignored);
    /// `touch_y` is in logical points / dp from the top of the window.
    Progressed {
        progress: f32,
        touch_y: f32,
        edge: BackSwipeEdge,
    },
    /// The user aborted or released the back swipe without committing navigation.
    Cancelled,
    /// The user committed the back navigation (`onBackInvoked`).
    Committed,
}

#[inline]
fn sanitize_touch_y(touch_y: f32) -> f32 {
    if !touch_y.is_finite() || touch_y == 0.0 {
        0.0
    } else {
        touch_y
    }
}

impl BackGestureEvent {
    /// Validates and normalizes this event before delivery to handlers:
    /// - ignores [`Self::Progressed`] when `progress` is `NaN` (returning `None`),
    /// - clamps [`Self::Progressed`] `progress` into `0.0..=1.0` (normalizing `-0.0` to `0.0`),
    /// - normalizes non-finite or `-0.0` `touch_y` coordinates to `0.0`.
    #[inline]
    pub fn sanitized(self) -> Option<Self> {
        match self {
            Self::Started { touch_y, edge } => Some(Self::Started {
                touch_y: sanitize_touch_y(touch_y),
                edge,
            }),
            Self::Progressed { progress, touch_y, edge } => {
                if progress.is_nan() {
                    return None;
                }
                let clamped = progress.clamp(0.0, 1.0);
                let progress = if clamped == 0.0 { 0.0 } else { clamped };
                Some(Self::Progressed {
                    progress,
                    touch_y: sanitize_touch_y(touch_y),
                    edge,
                })
            }
            Self::Cancelled => Some(Self::Cancelled),
            Self::Committed => Some(Self::Committed),
        }
    }

    /// Returns the gesture progress (`0.0..=1.0` after sanitization) for [`Self::Progressed`].
    #[inline]
    pub const fn progress(self) -> Option<f32> {
        match self {
            Self::Progressed { progress, .. } => Some(progress),
            Self::Started { .. } | Self::Cancelled | Self::Committed => None,
        }
    }

    /// Returns the vertical touch position (logical points / dp) when present.
    #[inline]
    pub const fn touch_y(self) -> Option<f32> {
        match self {
            Self::Started { touch_y, .. } | Self::Progressed { touch_y, .. } => Some(touch_y),
            Self::Cancelled | Self::Committed => None,
        }
    }

    /// Returns the screen edge the swipe started from when present.
    #[inline]
    pub const fn edge(self) -> Option<BackSwipeEdge> {
        match self {
            Self::Started { edge, .. } | Self::Progressed { edge, .. } => Some(edge),
            Self::Cancelled | Self::Committed => None,
        }
    }

    /// Returns `true` when this event is [`Self::Committed`].
    #[inline]
    pub const fn is_commit(self) -> bool {
        matches!(self, Self::Committed)
    }
}

#[cfg(test)]
mod tests {
    use super::{BackGestureEvent, BackSwipeEdge};

    #[test]
    fn sanitized_clamps_progress_ignores_nan_and_normalizes_touch_y() {
        assert_eq!(
            BackGestureEvent::Progressed {
                progress: f32::NAN,
                touch_y: 120.0,
                edge: BackSwipeEdge::Left,
            }
            .sanitized(),
            None,
        );
        assert_eq!(
            BackGestureEvent::Progressed {
                progress: -0.5,
                touch_y: 120.0,
                edge: BackSwipeEdge::Left,
            }
            .sanitized(),
            Some(BackGestureEvent::Progressed {
                progress: 0.0,
                touch_y: 120.0,
                edge: BackSwipeEdge::Left,
            }),
        );
        assert_eq!(
            BackGestureEvent::Progressed {
                progress: 1.75,
                touch_y: f32::INFINITY,
                edge: BackSwipeEdge::Right,
            }
            .sanitized(),
            Some(BackGestureEvent::Progressed {
                progress: 1.0,
                touch_y: 0.0,
                edge: BackSwipeEdge::Right,
            }),
        );
        assert_eq!(
            BackGestureEvent::Progressed {
                progress: f32::NEG_INFINITY,
                touch_y: f32::NAN,
                edge: BackSwipeEdge::Left,
            }
            .sanitized(),
            Some(BackGestureEvent::Progressed {
                progress: 0.0,
                touch_y: 0.0,
                edge: BackSwipeEdge::Left,
            }),
        );
        let neg_zero = BackGestureEvent::Progressed {
            progress: -0.0,
            touch_y: -0.0,
            edge: BackSwipeEdge::Left,
        }
        .sanitized()
        .expect("finite -0.0 progress must sanitize");
        assert_eq!(neg_zero.progress().map(f32::to_bits), Some(0.0f32.to_bits()));
        assert_eq!(neg_zero.touch_y().map(f32::to_bits), Some(0.0f32.to_bits()));
        assert_eq!(neg_zero.edge(), Some(BackSwipeEdge::Left));
        assert!(!neg_zero.is_commit());

        assert_eq!(
            BackGestureEvent::Started { touch_y: f32::NAN, edge: BackSwipeEdge::Right }.sanitized(),
            Some(BackGestureEvent::Started { touch_y: 0.0, edge: BackSwipeEdge::Right }),
        );
        assert_eq!(BackGestureEvent::Cancelled.sanitized(), Some(BackGestureEvent::Cancelled));
        assert_eq!(BackGestureEvent::Committed.sanitized(), Some(BackGestureEvent::Committed));
        assert!(BackGestureEvent::Committed.is_commit());
        assert_eq!(BackGestureEvent::Cancelled.progress(), None);
        assert_eq!(BackGestureEvent::Cancelled.edge(), None);
        assert_eq!(BackGestureEvent::Cancelled.touch_y(), None);
    }

    #[test]
    fn android_edge_constants_decode_cleanly() {
        assert_eq!(BackSwipeEdge::from_android_edge(0), BackSwipeEdge::Left);
        assert_eq!(BackSwipeEdge::from_android_edge(1), BackSwipeEdge::Right);
        assert_eq!(BackSwipeEdge::from_android_edge(2), BackSwipeEdge::Left);
        assert_eq!(BackSwipeEdge::from_android_edge(-1), BackSwipeEdge::Left);
    }
}