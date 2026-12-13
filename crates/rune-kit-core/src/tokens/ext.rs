//! Typed extension tokens on [`Kit`]: [`KitExt`] and [`KitExtensions`].
//!
//! Lets third-party components and app-level component libraries read their own typed token
//! structs from any [`Kit`] without forking it.

use std::any::{Any, TypeId};
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use super::kit::Kit;

type Entry = (TypeId, Arc<dyn Any + Send + Sync>);

/// Typed extension tokens read from any [`Kit`] via [`Kit::ext`].
///
/// Implement this trait on a component library's token struct to derive default tokens from a
/// [`Kit`]. Themes and apps can attach explicit overrides with [`Kit::with_ext`], [`Kit::set_ext`],
/// or [`KitTheme::with_ext`](crate::KitTheme::with_ext) without forking [`Kit`].
///
/// ```
/// use std::borrow::Cow;
/// use rune::Color;
/// use rune_kit_core::{Kit, KitExt};
///
/// #[derive(Clone, Debug, PartialEq)]
/// struct DeckTokens { surface: Color, radius: f32 }
///
/// impl KitExt for DeckTokens {
///     fn derive(kit: &Kit) -> Self {
///         Self { surface: kit.c.layer_02, radius: kit.radius.lg }
///     }
/// }
///
/// let base = Kit::neutral(true);
/// assert!(matches!(base.ext::<DeckTokens>(), Cow::Owned(_)));
/// let custom = DeckTokens { surface: Color::BLACK, radius: 12.0 };
/// let themed = base.with_ext(custom.clone());
/// assert_eq!(themed.ext::<DeckTokens>(), Cow::Borrowed(&custom));
/// ```
pub trait KitExt: Clone + Send + Sync + 'static {
    /// Derives default extension tokens from `kit` when no explicit override is attached.
    fn derive(kit: &Kit) -> Self;
}

/// Copy-on-write, type-keyed storage for [`Kit`] extension token overrides.
///
/// Empty by default with zero heap allocation (`size_of::<KitExtensions>() == size_of::<usize>()`).
#[derive(Clone, Default)]
pub struct KitExtensions(Option<Arc<Vec<Entry>>>);

impl fmt::Debug for KitExtensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KitExtensions").field("len", &self.len()).finish()
    }
}

impl KitExtensions {
    /// Creates an empty extension map with no heap allocation.
    #[inline]
    pub const fn new() -> Self {
        Self(None)
    }

    /// Returns `true` when no extension overrides are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the number of stored extension overrides.
    #[inline]
    pub fn len(&self) -> usize {
        self.0.as_deref().map_or(0, Vec::len)
    }

    /// Returns `true` if an explicit override of type `T` is stored.
    #[inline]
    pub fn contains<T: 'static>(&self) -> bool {
        let Some(entries) = self.0.as_deref() else {
            return false;
        };
        entries.binary_search_by_key(&TypeId::of::<T>(), |(id, _)| *id).is_ok()
    }

    /// Returns a shared reference to the stored override of type `T`, if present.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        let entries = self.0.as_deref()?;
        let idx = entries.binary_search_by_key(&TypeId::of::<T>(), |(id, _)| *id).ok()?;
        entries[idx].1.downcast_ref::<T>()
    }

    /// Inserts or replaces the override of type `T` (copy-on-write when shared across clones).
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        let id = TypeId::of::<T>();
        let boxed: Arc<dyn Any + Send + Sync> = Arc::new(value);
        match &mut self.0 {
            None => {
                self.0 = Some(Arc::new(vec![(id, boxed)]));
            }
            Some(arc) => {
                let entries = Arc::make_mut(arc);
                match entries.binary_search_by_key(&id, |(k, _)| *k) {
                    Ok(idx) => entries[idx].1 = boxed,
                    Err(idx) => entries.insert(idx, (id, boxed)),
                }
            }
        }
    }

    /// Removes the override of type `T`, returning `true` if one was present.
    ///
    /// Resets internal storage to the zero-allocation empty state when the last entry is removed.
    pub fn remove<T: 'static>(&mut self) -> bool {
        let id = TypeId::of::<T>();
        let Some(entries) = self.0.as_deref() else {
            return false;
        };
        let Ok(idx) = entries.binary_search_by_key(&id, |(k, _)| *k) else {
            return false;
        };
        if entries.len() == 1 {
            self.0 = None;
            return true;
        }
        if let Some(arc) = self.0.as_mut() {
            Arc::make_mut(arc).remove(idx);
        }
        true
    }

    /// Removes all stored extension overrides, returning to the zero-allocation empty state.
    #[inline]
    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// Merges all entries from `overrides` into `self`, replacing any matching `TypeId`.
    pub(crate) fn merge(&mut self, overrides: &Self) {
        let Some(src) = overrides.0.as_ref() else {
            return;
        };
        if self.0.is_none() {
            self.0 = Some(Arc::clone(src));
            return;
        }
        if let Some(dst_arc) = self.0.as_mut() {
            if Arc::ptr_eq(dst_arc, src) {
                return;
            }
            let dst = Arc::make_mut(dst_arc);
            for (id, value) in src.iter() {
                match dst.binary_search_by_key(id, |(k, _)| *k) {
                    Ok(idx) => dst[idx].1 = Arc::clone(value),
                    Err(idx) => dst.insert(idx, (*id, Arc::clone(value))),
                }
            }
        }
    }
}

impl Kit {
    /// Returns extension tokens of type `T`: [`Cow::Borrowed`] when an explicit override is
    /// attached, or [`Cow::Owned`] freshly computed by [`KitExt::derive`] otherwise.
    #[inline]
    pub fn ext<T: KitExt>(&self) -> Cow<'_, T> {
        match self.extensions.get::<T>() {
            Some(value) => Cow::Borrowed(value),
            None => Cow::Owned(T::derive(self)),
        }
    }

    /// Returns the explicit extension override of type `T`, or `None` when [`Kit::ext`] derives it.
    #[inline]
    pub fn ext_override<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Returns a copy of this kit with `value` attached as the explicit override for type `T`.
    pub fn with_ext<T: Send + Sync + 'static>(&self, value: T) -> Kit {
        let mut kit = self.clone();
        kit.extensions.insert(value);
        kit
    }

    /// Attaches or replaces `value` as the explicit override for type `T` in place.
    pub fn set_ext<T: Send + Sync + 'static>(&mut self, value: T) -> &mut Self {
        self.extensions.insert(value);
        self
    }

    /// Removes any explicit override for type `T`, returning `true` if one was present.
    pub fn remove_ext<T: 'static>(&mut self) -> bool {
        self.extensions.remove::<T>()
    }
}

#[cfg(test)]
#[path = "ext_tests.rs"]
mod tests;
