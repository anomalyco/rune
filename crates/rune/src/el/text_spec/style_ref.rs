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

thread_local! {
    /// Bounded direct-mapped weak interner: drops transient styles (e.g. animated font sizes)
    /// as soon as their last `TextSpec` drops, capping per-thread overhead to 128 weak pointers.
    static STYLE_CACHE: RefCell<[Option<Weak<StyleBox>>; CACHE_SLOTS]> =
        const { RefCell::new([const { None }; CACHE_SLOTS]) };
}

#[derive(Default)]
struct BitHasher(u64);

impl Hasher for BitHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 { 0xcbf2_9ce4_8422_2325 } else { self.0 };
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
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

#[inline]
pub(super) fn style_bits_eq(a: TextStyle, b: TextStyle) -> bool {
    a.size.to_bits() == b.size.to_bits()
        && a.weight.to_bits() == b.weight.to_bits()
        && a.line_height.to_bits() == b.line_height.to_bits()
        && a.tracking.to_bits() == b.tracking.to_bits()
        && a.italic == b.italic
        && optical_bits_eq(a.optical_size, b.optical_size)
        && a.family == b.family
        && a.variations == b.variations
        && a.features == b.features
}

fn hash_style_bits(s: TextStyle) -> usize {
    let mut h = BitHasher::default();
    s.size.to_bits().hash(&mut h);
    s.weight.to_bits().hash(&mut h);
    s.line_height.to_bits().hash(&mut h);
    s.tracking.to_bits().hash(&mut h);
    s.italic.hash(&mut h);
    match s.optical_size {
        OpticalSize::Auto => 0u8.hash(&mut h),
        OpticalSize::FontDefault => 1u8.hash(&mut h),
        OpticalSize::Fixed(v) => {
            2u8.hash(&mut h);
            v.to_bits().hash(&mut h);
        }
    }
    match s.family {
        Family::Sans => 0u8.hash(&mut h),
        Family::Mono => 1u8.hash(&mut h),
        Family::SystemMono => 2u8.hash(&mut h),
        Family::Named(name) => {
            3u8.hash(&mut h);
            name.hash(&mut h);
        }
    }
    s.variations.hash(&mut h);
    s.features.hash(&mut h);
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
    pub(crate) fn from_style(style: TextStyle) -> Self {
        if style_bits_eq(style, BODY_BOX.style) {
            return Self::NONE;
        }
        Self::intern_slow(style)
    }

    #[inline(never)]
    fn intern_slow(style: TextStyle) -> Self {
        let idx = hash_style_bits(style);
        let rc = STYLE_CACHE
            .try_with(|cache| {
                let mut slots = cache.borrow_mut();
                if let Some(existing) = slots[idx].as_ref().and_then(Weak::upgrade)
                    && style_bits_eq(existing.style, style)
                {
                    return existing;
                }
                let fresh = Rc::new(StyleBox { style });
                slots[idx] = Some(Rc::downgrade(&fresh));
                fresh
            })
            .unwrap_or_else(|_| Rc::new(StyleBox { style }));
        Self(Some(rc))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StyleRef>() == 8);
