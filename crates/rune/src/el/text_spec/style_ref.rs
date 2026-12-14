//! Interned [`TextStyle`] storage for [`super::TextSpec`].
//!
//! Apps typically share a few dozen distinct `TextStyle` constants across thousands of text nodes.
//! Storing an 8-byte `Option<Rc<StyleBox>>` behind `Deref<Target = StyleBox>` instead of an
//! inline 88-byte `TextStyle` saves 80 bytes per `TextSpec` while keeping `spec.style` readable
//! everywhere with zero per-text heap allocation for repeated or default (`BODY`) styles.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use crate::tok::{Family, OpticalSize, TextStyle};

/// Wrapper allowing `TextSpec` to expose `spec.style` via `Deref<Target = StyleBox>`.
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub struct StyleBox {
    pub style: TextStyle,
}

static BODY_BOX: StyleBox = StyleBox { style: crate::tok::type_::BODY };

const CACHE_SLOTS: usize = 128;
const PROBE_LEN: usize = 4;
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

thread_local! {
    /// Bounded 4-way linear-probing weak interner: drops transient styles (e.g. animated font
    /// sizes) as soon as their last `TextSpec` drops, capping per-thread overhead to 128 weak
    /// pointers while avoiding direct-mapped pair collisions (e.g. 14pt regular vs semibold).
    static STYLE_CACHE: RefCell<[Option<Weak<StyleBox>>; CACHE_SLOTS]> =
        const { RefCell::new([const { None }; CACHE_SLOTS]) };
}

struct BitHasher(u64);

impl BitHasher {
    #[inline]
    const fn new() -> Self {
        Self(FNV_OFFSET_BASIS)
    }
}

impl Hasher for BitHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        self.0 = h;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[inline]
fn optical_bits_eq(a: OpticalSize, b: OpticalSize) -> bool {
    match (a, b) {
        (OpticalSize::Auto, OpticalSize::Auto) | (OpticalSize::FontDefault, OpticalSize::FontDefault) => true,
        (OpticalSize::Fixed(x), OpticalSize::Fixed(y)) => x.to_bits() == y.to_bits(),
        _ => false,
    }
}

#[inline(always)]
fn str_eq_fast(a: &'static str, b: &'static str) -> bool {
    (a.as_ptr() == b.as_ptr() && a.len() == b.len()) || a == b
}

#[inline(always)]
fn family_eq_fast(a: Family, b: Family) -> bool {
    match (a, b) {
        (Family::Sans, Family::Sans)
        | (Family::Mono, Family::Mono)
        | (Family::SystemMono, Family::SystemMono) => true,
        (Family::Named(x), Family::Named(y)) => str_eq_fast(x, y),
        _ => false,
    }
}

#[inline]
pub(super) fn style_bits_eq(a: TextStyle, b: TextStyle) -> bool {
    // Exhaustive destructuring so adding a field to `TextStyle` fails to compile here instead of
    // silently aliasing distinct styles in the interner.
    let TextStyle {
        size: a_size,
        weight: a_weight,
        family: a_family,
        line_height: a_line_height,
        tracking: a_tracking,
        variations: a_variations,
        features: a_features,
        optical_size: a_optical_size,
        italic: a_italic,
    } = a;
    let TextStyle {
        size: b_size,
        weight: b_weight,
        family: b_family,
        line_height: b_line_height,
        tracking: b_tracking,
        variations: b_variations,
        features: b_features,
        optical_size: b_optical_size,
        italic: b_italic,
    } = b;
    a_size.to_bits() == b_size.to_bits()
        && a_weight.to_bits() == b_weight.to_bits()
        && a_line_height.to_bits() == b_line_height.to_bits()
        && a_tracking.to_bits() == b_tracking.to_bits()
        && a_italic == b_italic
        && optical_bits_eq(a_optical_size, b_optical_size)
        && family_eq_fast(a_family, b_family)
        && str_eq_fast(a_variations, b_variations)
        && str_eq_fast(a_features, b_features)
}

fn hash_style_bits(s: TextStyle) -> usize {
    let TextStyle {
        size,
        weight,
        family,
        line_height,
        tracking,
        variations,
        features,
        optical_size,
        italic,
    } = s;
    let mut h = BitHasher::new();
    size.to_bits().hash(&mut h);
    weight.to_bits().hash(&mut h);
    line_height.to_bits().hash(&mut h);
    tracking.to_bits().hash(&mut h);
    italic.hash(&mut h);
    match optical_size {
        OpticalSize::Auto => 0u8.hash(&mut h),
        OpticalSize::FontDefault => 1u8.hash(&mut h),
        OpticalSize::Fixed(v) => {
            2u8.hash(&mut h);
            v.to_bits().hash(&mut h);
        }
    }
    match family {
        Family::Sans => 0u8.hash(&mut h),
        Family::Mono => 1u8.hash(&mut h),
        Family::SystemMono => 2u8.hash(&mut h),
        Family::Named(name) => {
            3u8.hash(&mut h);
            name.hash(&mut h);
        }
    }
    variations.hash(&mut h);
    features.hash(&mut h);
    let x = h.finish();
    ((x ^ (x >> 32)) as usize) & (CACHE_SLOTS - 1)
}

/// Compact 8-byte reference to a [`StyleBox`]; `None` represents [`crate::tok::type_::BODY`].
#[derive(Clone)]
pub(crate) struct StyleRef(Option<Rc<StyleBox>>);

impl StyleRef {
    pub(crate) const NONE: Self = Self(None);

    #[inline(always)]
    pub(crate) fn as_box(&self) -> &StyleBox {
        self.0.as_deref().unwrap_or(&BODY_BOX)
    }

    #[inline(always)]
    pub(crate) fn ptr_eq(a: &Self, b: &Self) -> bool {
        match (&a.0, &b.0) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn matches(&self, style: TextStyle) -> bool {
        style_bits_eq(self.as_box().style, style)
    }

    #[inline]
    pub(crate) fn reuse_or_intern(&self, style: TextStyle) -> Self {
        if style_bits_eq(self.as_box().style, style) {
            self.clone()
        } else {
            Self::from_style(style)
        }
    }

    #[inline]
    pub(crate) fn from_style(style: TextStyle) -> Self {
        if style_bits_eq(style, BODY_BOX.style) {
            return Self::NONE;
        }
        Self::intern_slow(style)
    }

    #[inline(never)]
    fn intern_slow(style: TextStyle) -> Self {
        let base = hash_style_bits(style);
        let rc = STYLE_CACHE
            .try_with(|cache| {
                let mut slots = cache.borrow_mut();
                let mut free_slot = None;
                for step in 0..PROBE_LEN {
                    let idx = (base + step) & (CACHE_SLOTS - 1);
                    match slots[idx].as_ref().and_then(Weak::upgrade) {
                        Some(existing) if style_bits_eq(existing.style, style) => return existing,
                        Some(_) => {}
                        None => {
                            if free_slot.is_none() {
                                free_slot = Some(idx);
                            }
                        }
                    }
                }
                let fresh = Rc::new(StyleBox { style });
                let dst = free_slot.unwrap_or(base);
                slots[dst] = Some(Rc::downgrade(&fresh));
                fresh
            })
            .unwrap_or_else(|_| Rc::new(StyleBox { style }));
        Self(Some(rc))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StyleRef>() == 8);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_way_probe_keeps_colliding_regular_and_semibold_shared() {
        let reg = TextStyle::new(14.0, 400.0);
        let semi = TextStyle::new(14.0, 600.0);
        let r1 = StyleRef::from_style(reg);
        let s1 = StyleRef::from_style(semi);
        let r2 = StyleRef::from_style(reg);
        let s2 = StyleRef::from_style(semi);
        assert!(StyleRef::ptr_eq(&r1, &r2), "14pt regular reused despite hash collision with 14pt semibold");
        assert!(StyleRef::ptr_eq(&s1, &s2), "14pt semibold reused despite hash collision with 14pt regular");
        assert!(StyleRef::from_style(crate::tok::type_::BODY).0.is_none(), "BODY stays unallocated None");
        let unique = TextStyle::new(37.25, 456.0);
        let u = StyleRef::from_style(unique);
        let weak = Rc::downgrade(u.0.as_ref().unwrap());
        drop(u);
        assert!(weak.upgrade().is_none(), "transient style drops when last StyleRef drops");
    }
}
