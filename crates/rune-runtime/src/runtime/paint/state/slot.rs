//! Type-erased storage slot for lazy paint-only state owned by [`PaintState`] so core
//! `rune-runtime` never names types moving into `crates/rune-runtime-paint` (matching
//! [`A11yTreeSlot`](crate::runtime::semantic::A11yTreeSlot)).

use std::any::Any;
use std::cell::OnceCell;

use super::PaintState;

/// Type-erased slot owning lazy paint-only state (such as `PaintFastState` or `PixelProbe`
/// storage) inside [`PaintState`] so core runtime modules never name concrete paint-module types.
#[doc(hidden)]
pub trait PaintEngineSlot: Any {
    /// Returns a shared `Any` reference for downcasting inside paint modules.
    fn as_any(&self) -> &dyn Any;
    /// Returns a mutable `Any` reference for downcasting inside paint modules.
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Lazily initialized, zero-allocation-by-default type-erased slot for `PaintState::fast`.
///
/// The concrete `PaintFastState` definition and `PaintStateShapePatchExt::{fast, fast_mut,
/// fast_or_insert}` helpers live in `paint::content::shape_patch` (with `PaintSlotExt` implemented
/// in `paint::caches`) so `paint::state` carries zero dependency on it.
#[derive(Default)]
#[doc(hidden)]
pub struct PaintFastSlot {
    inner: OnceCell<Box<dyn PaintEngineSlot>>,
}

impl PaintFastSlot {
    /// Returns an empty slot without allocating.
    #[inline]
    #[doc(hidden)]
    pub const fn new() -> Self {
        Self {
            inner: OnceCell::new(),
        }
    }

    /// Returns the initialized slot value without allocating, or `None` if untouched.
    #[inline]
    #[doc(hidden)]
    pub fn as_slot(&self) -> Option<&dyn PaintEngineSlot> {
        self.inner.get().map(Box::as_ref)
    }

    /// Returns the initialized slot value mutably without allocating, or `None` if untouched.
    #[inline]
    #[doc(hidden)]
    pub fn as_slot_mut(&mut self) -> Option<&mut dyn PaintEngineSlot> {
        self.inner.get_mut().map(Box::as_mut)
    }

    /// Returns the slot value, initializing it once with `make` if empty.
    #[inline]
    #[doc(hidden)]
    pub fn get_or_init_slot(
        &self,
        make: impl FnOnce() -> Box<dyn PaintEngineSlot>,
    ) -> &dyn PaintEngineSlot {
        self.inner.get_or_init(make).as_ref()
    }

    /// Returns the slot value mutably, initializing it once with `make` if empty.
    #[inline]
    #[doc(hidden)]
    pub fn get_or_init_slot_mut(
        &mut self,
        make: impl FnOnce() -> Box<dyn PaintEngineSlot>,
    ) -> &mut dyn PaintEngineSlot {
        if self.inner.get().is_none() {
            assert!(
                self.inner.set(make()).is_ok(),
                "PaintState::fast slot was already initialized"
            );
        }
        self.inner
            .get_mut()
            .map(Box::as_mut)
            .expect("PaintState::fast slot must be initialized")
    }
}

impl PaintState {
    #[inline]
    #[doc(hidden)]
    pub fn fast_slot(&self) -> Option<&dyn PaintEngineSlot> {
        self.fast.as_slot()
    }

    #[inline]
    #[doc(hidden)]
    pub fn fast_slot_mut(&mut self) -> Option<&mut dyn PaintEngineSlot> {
        self.fast.as_slot_mut()
    }

    #[inline]
    #[doc(hidden)]
    pub fn fast_slot_or_insert_with(
        &mut self,
        make: impl FnOnce() -> Box<dyn PaintEngineSlot>,
    ) -> &mut dyn PaintEngineSlot {
        self.fast.get_or_init_slot_mut(make)
    }

    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[inline]
    #[doc(hidden)]
    pub fn pixel_probes_slot(&self) -> Option<&dyn PaintEngineSlot> {
        self.pixel_probes.as_deref()
    }

    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[inline]
    #[doc(hidden)]
    pub fn pixel_probes_slot_mut(&mut self) -> Option<&mut dyn PaintEngineSlot> {
        self.pixel_probes.as_deref_mut()
    }

    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[inline]
    #[doc(hidden)]
    pub fn pixel_probes_slot_or_insert_with(
        &mut self,
        make: impl FnOnce() -> Box<dyn PaintEngineSlot>,
    ) -> &mut dyn PaintEngineSlot {
        &mut **self.pixel_probes.get_or_insert_with(make)
    }
}

macro_rules! define_paint_engine_slot {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Default)]
        #[repr(transparent)]
        #[doc(hidden)]
        pub struct $name {
            inner: OnceCell<Box<dyn PaintEngineSlot>>,
        }

        impl $name {
            /// Returns an empty slot without allocating.
            #[inline]
            #[doc(hidden)]
            pub const fn new() -> Self {
                Self {
                    inner: OnceCell::new(),
                }
            }

            /// Returns the initialized slot value without allocating, or `None` if untouched.
            #[inline]
            #[doc(hidden)]
            pub fn as_slot(&self) -> Option<&dyn PaintEngineSlot> {
                self.inner.get().map(Box::as_ref)
            }

            /// Returns the initialized slot value mutably without allocating, or `None` if untouched.
            #[inline]
            #[doc(hidden)]
            pub fn as_slot_mut(&mut self) -> Option<&mut dyn PaintEngineSlot> {
                self.inner.get_mut().map(Box::as_mut)
            }

            /// Returns the slot value, initializing it once with `make` if empty.
            #[inline]
            #[doc(hidden)]
            pub fn get_or_init_slot(
                &self,
                make: impl FnOnce() -> Box<dyn PaintEngineSlot>,
            ) -> &dyn PaintEngineSlot {
                self.inner.get_or_init(make).as_ref()
            }

            /// Returns the slot value mutably, initializing it once with `make` if empty.
            #[inline]
            #[doc(hidden)]
            pub fn get_or_init_slot_mut(
                &mut self,
                make: impl FnOnce() -> Box<dyn PaintEngineSlot>,
            ) -> &mut dyn PaintEngineSlot {
                if self.inner.get().is_none() {
                    assert!(
                        self.inner.set(make()).is_ok(),
                        concat!("PaintState::", stringify!($name), " slot was already initialized")
                    );
                }
                self.inner
                    .get_mut()
                    .map(Box::as_mut)
                    .expect(concat!("PaintState::", stringify!($name), " slot must be initialized"))
            }
        }
    };
}

define_paint_engine_slot!(
    /// Lazily initialized, zero-allocation-by-default slot for `PaintState::pixel_snap`.
    PixelSnapSlot
);
define_paint_engine_slot!(
    /// Lazily initialized, zero-allocation-by-default slot for `PaintState::static_scales`.
    StaticScalesSlot
);
define_paint_engine_slot!(
    /// Lazily initialized, zero-allocation-by-default slot for `PaintState::keep`.
    PaintKeepSlot
);
define_paint_engine_slot!(
    /// Lazily initialized, zero-allocation-by-default slot for `PaintState::node_caches`.
    NodeCachesSlot
);
define_paint_engine_slot!(
    /// Lazily initialized, zero-allocation-by-default slot for `PaintState::text_quads` and
    /// `PaintState::isolated_text_quads`.
    TextQuadsSlot
);
define_paint_engine_slot!(
    /// Lazily initialized, zero-allocation-by-default slot for `PaintState::gradient_glyphs`.
    GradientGlyphsSlot
);
