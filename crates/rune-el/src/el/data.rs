//! App data attached to an element (`El::data`), read back from a hit (`Picked::data`).

use std::any::Any;
use std::sync::Arc;

use super::El;

/// One value attached with [`El::data`].
#[doc(hidden)] pub type ElData = Arc<dyn Any + Send + Sync>;

/// Additive focus-group / directional-focus metadata stored inside `ElRare::data` so `FocusSpec`
/// stays struct-literal compatible.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct FocusExtra {
    #[doc(hidden)] pub group_memory: bool,
    #[doc(hidden)] pub group_active: Option<Arc<str>>,
    #[doc(hidden)] pub directional_wrap: bool,
}

/// Additive press-group, inset-scale, and reduced-motion-snap metadata stored inside
/// `ElRare::data` so `VisualRare` stays struct-literal compatible.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PressVisualExtra {
    #[doc(hidden)] pub press_group: bool,
    #[doc(hidden)] pub group_press: bool,
    #[doc(hidden)] pub press_snap_reduced: bool,
    /// `[dx.to_bits(), dy.to_bits()]` when `El::press_scale_inset` is active.
    #[doc(hidden)] pub press_inset_bits: Option<[u32; 2]>,
}

impl PressVisualExtra {
    #[inline]
    #[doc(hidden)] pub fn press_inset(self) -> Option<[f32; 2]> {
        self.press_inset_bits.map(|[x, y]| [f32::from_bits(x), f32::from_bits(y)])
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PressTracksBounds;

fn press_tracks_bounds_arc() -> ElData {
    static MARK: std::sync::OnceLock<ElData> = std::sync::OnceLock::new();
    Arc::clone(MARK.get_or_init(|| Arc::new(PressTracksBounds)))
}

#[inline]
fn find_data<T: Any + Send + Sync>(data: &[ElData]) -> Option<&T> {
    data.iter().find_map(|d| (**d).downcast_ref::<T>())
}

#[inline]
#[doc(hidden)] pub fn focus_extra(data: &[ElData]) -> Option<&FocusExtra> {
    find_data::<FocusExtra>(data)
}

#[inline]
#[doc(hidden)] pub fn press_visual_extra(data: &[ElData]) -> Option<PressVisualExtra> {
    find_data::<PressVisualExtra>(data).copied()
}

#[inline]
#[doc(hidden)] pub fn has_pressing_tracks_bounds(data: &[ElData]) -> bool {
    find_data::<PressTracksBounds>(data).is_some()
}

/// Semantic equality for internal interaction metadata stored inside `ElRare::data` (used by
/// memo verification without inspecting arbitrary user `El::data` payloads).
#[doc(hidden)] pub fn same_internal_el_data(a: &[ElData], b: &[ElData]) -> bool {
    focus_extra(a) == focus_extra(b)
        && press_visual_extra(a) == press_visual_extra(b)
        && has_pressing_tracks_bounds(a) == has_pressing_tracks_bounds(b)
}

/// Equality for `ElRare::data` / `NodeRare::data`, preserving `Arc::ptr_eq` for user payloads and
/// comparing internal interaction metadata by value so memo reuse and keep-epoch stay intact.
#[doc(hidden)] pub fn same_el_data(a: &[ElData], b: &[ElData]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            Arc::ptr_eq(x, y)
                || matches!(
                    ((**x).downcast_ref::<FocusExtra>(), (**y).downcast_ref::<FocusExtra>()),
                    (Some(lx), Some(ly)) if lx == ly
                )
                || matches!(
                    (
                        (**x).downcast_ref::<PressVisualExtra>(),
                        (**y).downcast_ref::<PressVisualExtra>(),
                    ),
                    (Some(lx), Some(ly)) if lx == ly
                )
                || ((**x).is::<PressTracksBounds>() && (**y).is::<PressTracksBounds>())
        })
}

fn update_internal<T: Any + Send + Sync + Clone + Default + PartialEq>(
    el: &mut El,
    f: impl FnOnce(&mut T),
) {
    let mut next = el
        .cold
        .get()
        .and_then(|c| find_data::<T>(&c.data))
        .cloned()
        .unwrap_or_default();
    f(&mut next);
    if next == T::default() {
        if el.cold.get().is_some_and(|c| find_data::<T>(&c.data).is_some()) {
            el.cold_mut().data.retain(|d| !(**d).is::<T>());
        }
        return;
    }
    let data = &mut el.cold_mut().data;
    if let Some(slot) = data.iter_mut().find(|d| (**d).is::<T>()) {
        *slot = Arc::new(next);
    } else {
        data.push(Arc::new(next));
    }
}

impl El {
    /// Attaches a value to this element that a hit can read back: [`Picked::data`](crate::Picked::data)
    /// finds the nearest value of type `T` at or above the element [`Runtime::element_at`](crate::Runtime::element_at)
    /// or [`Tx::element_at`](crate::Tx::element_at) picked, so a drop zone, a row or a tile can say
    /// what it stands for without its key being parsed back.
    ///
    /// An element holds one value of each type: attaching a second `T` replaces the first, and a
    /// value of another type sits beside it, so a crate can attach its own type to a component's
    /// element without taking over the component's handlers or data. It changes nothing about
    /// layout, paint or input.
    ///
    /// Inside a [`memo`](crate::memo()), attach it in the build closure: the cached subtree keeps
    /// its values while the version holds. A value chained onto the element `memo` returns is a
    /// new `Arc` on every view build, so, as a closure set there does, it keeps that memo root
    /// from reusing its cached subtree.
    ///
    /// ```
    /// use rune::{Env, Pick, Runtime, col, el};
    ///
    /// #[derive(Debug, PartialEq)]
    /// struct Folder(u32);
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 40.0)
    ///         .child(col().data(Folder(7)).size(200.0, 40.0).child(el().key("label").size(100.0, 20.0))),
    ///     (200.0, 40.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let hit = rt.element_at(10.0, 10.0).unwrap();
    /// assert_eq!(hit.key(), Some("label"));
    /// assert_eq!(hit.data::<Folder>(), Some(&Folder(7)));
    /// ```
    pub fn data<T: Any + Send + Sync>(mut self, value: T) -> Self {
        let data = &mut self.cold_mut().data;
        data.retain(|d| !(**d).is::<T>());
        data.push(Arc::new(value));
        self
    }

    pub(crate) fn update_focus_extra(&mut self, f: impl FnOnce(&mut FocusExtra)) {
        update_internal(self, f);
    }

    pub(crate) fn update_press_visual_extra(&mut self, f: impl FnOnce(&mut PressVisualExtra)) {
        update_internal(self, f);
    }

    pub(crate) fn set_pressing_tracks_bounds(&mut self) {
        if !self.cold.get().is_some_and(|c| has_pressing_tracks_bounds(&c.data)) {
            self.cold_mut().data.push(press_tracks_bounds_arc());
        }
    }
}
