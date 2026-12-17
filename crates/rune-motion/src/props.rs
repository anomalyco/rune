//! Typed property keys and the classes the runtime applies policy by.

use core::marker::PhantomData;

use crate::curve::Curve;
use crate::easing::Easing;
use crate::layer::Eps;
use crate::value::{Animatable, Color, Corners, Rect, Sides, Vec2};

/// A stable node key from the app side (a hash of the keyed path, a row id, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NodeId(pub u64);

/// An untyped property id, as it appears in events and traces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropId(pub u16);

/// What kind of quantity a property is. The runtime picks settle thresholds and reduced-motion
/// behaviour from this, so authors can't forget either.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropClass {
    /// Positions, edges, offsets, sizes (points).
    Spatial,
    Scale,
    /// Radians.
    Rotation,
    Opacity,
    /// Blur radius (points).
    Blur,
    /// Colours (premultiplied OKLab lanes).
    Color,
    /// Corner radii, borders, feathers (points).
    Shape,
    /// A 0…1 presence progress that fades content in and out.
    Presence,
    /// Values the user's own hand drives (scroll offset, drag position). Never reduced.
    Gesture,
    Other,
}

const REDUCED_FADE_DURATION: f32 = 0.18;

/// The fade that replaces travel under Reduce Motion (OpenCode `reducedFade` .20, 75 ms in a native app;
/// Kit: ≈ .15–.2 s).
pub const REDUCED_FADE: Curve = Curve::Tween { duration: REDUCED_FADE_DURATION, easing: Easing::EASE_IN_OUT };

impl PropClass {
    /// Settle thresholds, set below the 1/64 px snap quantum so the final snap is invisible
    /// (research 06 §2.3). `pixel_scale` is device pixels per point (clamped to `[1.0, 1e6]`,
    /// with `NaN` treated as `1.0`).
    pub fn eps(self, pixel_scale: f32) -> Eps {
        let scale = if pixel_scale.is_nan() { 1.0 } else { pixel_scale.clamp(1.0, 1e6) };
        let px = 1.0 / (128.0 * scale);
        let pos = match self {
            PropClass::Spatial | PropClass::Shape | PropClass::Gesture | PropClass::Blur => px,
            PropClass::Scale | PropClass::Rotation | PropClass::Presence => 1e-5,
            PropClass::Opacity | PropClass::Color => 1.0 / 1024.0,
            PropClass::Other => 1e-4,
        };
        Eps { pos, vel: pos * 10.0 }
    }

    /// What Reduce Motion turns `curve` into for this class (research 06 §2.12): instant and
    /// zero-duration curves stay instant; travel, scale, rotation, shape and blur jump; opacity,
    /// colour and presence take a short fade (capped at `REDUCED_FADE`, never lengthened); the
    /// user's own gestures are untouched.
    pub fn reduce(self, curve: Curve) -> Curve {
        if is_reduced_instant(curve) {
            return Curve::Instant;
        }
        if matches!(curve, Curve::Decay(_)) {
            return curve;
        }
        match self {
            PropClass::Spatial
            | PropClass::Scale
            | PropClass::Rotation
            | PropClass::Shape
            | PropClass::Blur => Curve::Instant,
            PropClass::Opacity | PropClass::Color | PropClass::Presence => match curve {
                Curve::Tween { duration, .. } | Curve::Hermite { duration, .. } if duration < REDUCED_FADE_DURATION => {
                    Curve::Tween { duration, easing: Easing::EASE_IN_OUT }
                }
                _ => REDUCED_FADE,
            },
            PropClass::Gesture | PropClass::Other => curve,
        }
    }

    /// Like [`Self::reduce`], except a positive-duration [`Curve::Tween`] on
    /// [`PropClass::Opacity`] or [`PropClass::Presence`] keeps its own [`Easing`] when
    /// [`Easing::is_monotonic_unit`] is `true`, while still capping duration at `REDUCED_FADE`
    /// (0.18 s).
    ///
    /// Non-monotonic, overshooting, or stepped easings (such as [`Easing::OVERSHOOT`] and
    /// [`Easing::Steps`]), non-tween curves, and all other property classes behave identically
    /// to [`Self::reduce`] (spatial, scale, rotation, shape, and blur still snap to
    /// [`Curve::Instant`]).
    pub fn reduce_preserving_easing(self, curve: Curve) -> Curve {
        if is_reduced_instant(curve) {
            return Curve::Instant;
        }
        match (self, curve) {
            (PropClass::Opacity | PropClass::Presence, Curve::Tween { duration, easing })
                if easing.is_monotonic_unit() =>
            {
                Curve::Tween { duration: duration.min(REDUCED_FADE_DURATION), easing }
            }
            _ => self.reduce(curve),
        }
    }
}

/// Whether `curve` stays instant under Reduce Motion. Positive-infinity tween and Hermite
/// durations stay non-instant here so [`PropClass::reduce`] caps them at [`REDUCED_FADE`].
#[inline]
fn is_reduced_instant(curve: Curve) -> bool {
    match curve {
        Curve::Tween { duration, .. } | Curve::Hermite { duration, .. } if duration == f32::INFINITY => false,
        _ => curve.is_instant(),
    }
}

/// A typed property key: `prop::OPACITY` is a `Prop<f32>`, `prop::FRAME` a `Prop<Rect>`.
pub struct Prop<T> {
    pub id: PropId,
    pub class: PropClass,
    _t: PhantomData<fn() -> T>,
}

impl<T> Clone for Prop<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Prop<T> {}
impl<T> core::fmt::Debug for Prop<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Prop({}, {:?})", self.id.0, self.class)
    }
}

impl<T: Animatable> Prop<T> {
    /// A custom property. Ids below 64 are reserved for the built-ins.
    pub const fn custom(id: u16, class: PropClass) -> Prop<T> {
        assert!(id >= 64, "custom property ids start at 64");
        Prop { id: PropId(id), class, _t: PhantomData }
    }
    const fn builtin(id: u16, class: PropClass) -> Prop<T> {
        Prop { id: PropId(id), class, _t: PhantomData }
    }
}

/// Built-in properties the scene and renderer understand.
pub mod prop {
    use super::*;

    pub const OPACITY: Prop<f32> = Prop::builtin(0, PropClass::Opacity);
    /// The layout frame in parent space, animated as four edges.
    pub const FRAME: Prop<Rect> = Prop::builtin(1, PropClass::Spatial);
    pub const OFFSET: Prop<Vec2> = Prop::builtin(2, PropClass::Spatial);
    pub const SCALE: Prop<f32> = Prop::builtin(3, PropClass::Scale);
    pub const ROTATION: Prop<f32> = Prop::builtin(4, PropClass::Rotation);
    pub const BLUR: Prop<f32> = Prop::builtin(5, PropClass::Blur);
    pub const RADIUS: Prop<Corners> = Prop::builtin(6, PropClass::Shape);
    pub const FILL: Prop<Color> = Prop::builtin(7, PropClass::Color);
    /// Soft-mask insets (left, top, right, bottom) in points.
    pub const MASK: Prop<Sides> = Prop::builtin(8, PropClass::Shape);
    /// Scroll or drag offset owned by the render thread.
    pub const SCROLL: Prop<Vec2> = Prop::builtin(9, PropClass::Gesture);
    /// Presence progress: 0 absent, 1 present. Driven by the scene.
    pub const PRESENCE: Prop<f32> = Prop::builtin(10, PropClass::Presence);
    /// Screen-space travel progress (x, y) for matched geometry and `Travel::Screen`. A
    /// fraction of the path, so it settles like a scale: a point-sized threshold would end a
    /// long flight a few points short and snap.
    pub const TRAVEL: Prop<Vec2> = Prop::builtin(11, PropClass::Scale);

    /// Separate presence progress (0 absent, 1 present) driving non-spatial transition effects
    /// (`opacity`, including `opacity_window`, and `blur`) when
    /// [`Scene::set_transition_opacity_motion`](crate::Scene::set_transition_opacity_motion) is
    /// installed. Stored in a sparse side map on `Scene` rather than `Node::tracks` so nodes
    /// without an effects curve override pay zero extra bytes.
    pub const PRESENCE_OPACITY: Prop<f32> = Prop::builtin(12, PropClass::Presence);

    /// Number of inline built-in property slots cached on every scene node (`0..BUILTIN_COUNT`).
    pub const BUILTIN_COUNT: usize = 12;
}
