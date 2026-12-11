//! Packed 8-byte cold slot ([`VisualColdSlot`]) backing both [`VisualBox`] and [`VisualCold`] on
//! [`Visual`](crate::el::Visual) so `Visual` stays 32 bytes (down from 40 B) with zero heap
//! allocations on plain elements (`fill` / `radius` / `opacity` only).

use std::ops::{Deref, DerefMut};

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{VisualCold, VisualRare};

/// Border, hover and press colours and per-corner radii: interactive boxes set them, most
/// boxes don't, so they wait inside [`VisualExtra`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VisualBox {
    pub(crate) border: Color,
    pub(crate) hover: Color,
    pub(crate) press: Color,
    /// Per-corner radii `[tl, tr, br, bl]`, read when `Visual::radius` is NaN.
    pub(crate) corners: [f32; 4],
    pub(crate) border_width: f32,
}

impl VisualBox {
    pub(crate) const EMPTY: &'static Self = &VisualBox {
        border: Color::TRANSPARENT,
        hover: Color::TRANSPARENT,
        press: Color::TRANSPARENT,
        corners: [0.0; 4],
        border_width: 0.0,
    };
}

/// Combined cold payload behind [`VisualColdSlot`]: keeps `VisualBox` inline while leaving
/// [`VisualCold`] unallocated for boxes that only set borders, hover/press fills, or per-corner
/// radii.
#[derive(Clone, Debug)]
pub(crate) struct VisualExtra {
    pub(crate) box_paint: VisualBox,
    pub(crate) cold: Cold<VisualCold>,
}

impl Empty for VisualExtra {
    const EMPTY: &'static Self = &VisualExtra {
        box_paint: VisualBox {
            border: Color::TRANSPARENT,
            hover: Color::TRANSPARENT,
            press: Color::TRANSPARENT,
            corners: [0.0; 4],
            border_width: 0.0,
        },
        cold: Cold::NONE,
    };
}

/// 8-byte slot on [`Visual`](crate::el::Visual) unifying `box_paint` and [`VisualCold`] behind
/// one `Cold<VisualExtra>` while preserving `Cold<VisualCold>`'s read/write API.
#[derive(Clone, Debug)]
pub(crate) struct VisualColdSlot(pub(crate) Cold<VisualExtra>);

impl VisualColdSlot {
    pub(crate) const NONE: Self = Self(Cold::NONE);

    /// True when [`VisualCold`] itself has not been allocated (even if `box_paint` was set).
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.get().is_none_or(|e| e.cold.is_empty())
    }

    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&VisualCold> {
        self.0.get().and_then(|e| e.cold.get())
    }

    /// Mutable access to an already-allocated [`VisualCold`], returning `None` without allocating
    /// or cloning a shared `VisualExtra` when `VisualCold` is absent.
    #[inline(always)]
    pub(crate) fn get_mut_if_some(&mut self) -> Option<&mut VisualCold> {
        if self.is_empty() {
            return None;
        }
        self.0
            .get_mut_if_some()
            .and_then(|e| e.cold.get_mut_if_some())
    }

    /// Borrowed access to an already-allocated [`VisualRare`], returning `None` without allocating.
    #[inline(always)]
    pub(crate) fn rare_get(&self) -> Option<&VisualRare> {
        self.get().and_then(|c| c.rare.get())
    }

    /// Mutable access to an already-allocated [`VisualRare`], returning `None` without allocating
    /// or cloning a shared `VisualExtra` / `VisualCold` when `VisualRare` is absent.
    #[inline(always)]
    pub(crate) fn rare_get_mut_if_some(&mut self) -> Option<&mut VisualRare> {
        if self.rare_get().is_none() {
            return None;
        }
        self.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
    }

    #[inline(always)]
    pub(crate) fn box_paint(&self) -> &VisualBox {
        self.0.get().map_or(VisualBox::EMPTY, |e| &e.box_paint)
    }

    #[inline]
    pub(crate) fn box_paint_mut(&mut self) -> &mut VisualBox {
        &mut self.0.box_paint
    }

    #[inline(always)]
    pub(crate) fn extra_get(&self) -> Option<&VisualExtra> {
        self.0.get()
    }

    #[inline(always)]
    pub(crate) fn extra_strong_count(&self) -> usize {
        self.0.strong_count()
    }

    #[inline(always)]
    pub(crate) fn extra_ptr_eq(a: &Self, b: &Self) -> bool {
        Cold::ptr_eq(&a.0, &b.0)
    }

    #[inline(always)]
    pub(crate) fn cold_ptr_eq(a: &Self, b: &Self) -> bool {
        match (a.0.get(), b.0.get()) {
            (None, None) => true,
            (Some(x), Some(y)) => Cold::ptr_eq(&x.cold, &y.cold),
            (Some(x), None) => x.cold.is_empty(),
            (None, Some(y)) => y.cold.is_empty(),
        }
    }
}

impl Deref for VisualColdSlot {
    type Target = VisualCold;
    #[inline(always)]
    fn deref(&self) -> &VisualCold {
        self.get().unwrap_or(VisualCold::EMPTY)
    }
}

impl DerefMut for VisualColdSlot {
    #[inline]
    fn deref_mut(&mut self) -> &mut VisualCold {
        &mut self.0.cold
    }
}
