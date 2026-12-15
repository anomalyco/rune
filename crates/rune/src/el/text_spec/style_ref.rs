//! Interned [`TextStyle`] storage for [`super::TextSpec`].
//!
//! Apps typically share a few dozen distinct `TextStyle` constants across thousands of text nodes.
//! Storing an 8-byte `Option<Rc<StyleBox>>` behind `Deref<Target = StyleBox>` instead of an
//! inline 88-byte `TextStyle` saves 80 bytes per `TextSpec` while keeping `spec.style` readable
//! everywhere with zero per-text heap allocation for repeated or default (`BODY`) styles.

use std::cell::RefCell;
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
const FX_K: u64 = 0x517c_c1b7_2722_0a95;

struct StyleCache {
    /// 2-slot weak MRU front-cache: hits on alternating row styles (e.g. title + detail) skip
    /// hashing and table probing completely while keeping zero strong refs / zero stale state.
    mru: [Option<Weak<StyleBox>>; 2],
    /// Bounded 4-way linear-probing weak interner: drops transient styles (e.g. animated font
    /// sizes) as soon as their last `TextSpec` drops, capping per-thread overhead to 128 weak
    /// pointers while avoiding direct-mapped pair collisions (e.g. 14pt regular vs semibold).
    slots: [Option<Weak<StyleBox>>; CACHE_SLOTS],
}

impl StyleCache {
    const fn new() -> Self {
        Self {
            mru: [const { None }; 2],
            slots: [const { None }; CACHE_SLOTS],
        }
    }

    #[inline]
    fn record_mru(&mut self, rc: &Rc<StyleBox>) {
        self.mru[1] = self.mru[0].take();
        self.mru[0] = Some(Rc::downgrade(rc));
    }
}

thread_local! {
    static STYLE_CACHE: RefCell<StyleCache> = const { RefCell::new(StyleCache::new()) };
}

#[inline(always)]
const fn fx_word(h: u64, word: u64) -> u64 {
    (h.rotate_left(5) ^ word).wrapping_mul(FX_K)
}

#[inline]
fn fx_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        h = fx_word(h, word);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            tail |= u64::from(b) << (i * 8);
        }
        h = fx_word(h, tail);
    }
    fx_word(h, bytes.len() as u64)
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

#[inline]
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
    let (opt_tag, opt_bits) = match optical_size {
        OpticalSize::Auto => (0u64, 0u32),
        OpticalSize::FontDefault => (1u64, 0u32),
        OpticalSize::Fixed(v) => (2u64, v.to_bits()),
    };
    let (fam_tag, fam_name) = match family {
        Family::Sans => (0u64, None),
        Family::Mono => (1u64, None),
        Family::SystemMono => (2u64, None),
        Family::Named(name) => (3u64, Some(name)),
    };
    let w0 = u64::from(size.to_bits()) | (u64::from(weight.to_bits()) << 32);
    let w1 = u64::from(line_height.to_bits()) | (u64::from(tracking.to_bits()) << 32);
    let w2 = u64::from(italic)
        | (opt_tag << 1)
        | (fam_tag << 3)
        | (u64::from(!variations.is_empty()) << 5)
        | (u64::from(!features.is_empty()) << 6)
        | (u64::from(opt_bits) << 32);
    let mut h = fx_word(fx_word(fx_word(0, w0), w1), w2);
    if let Some(name) = fam_name {
        h = fx_bytes(h, name.as_bytes());
    }
    if !variations.is_empty() {
        h = fx_bytes(h, variations.as_bytes());
    }
    if !features.is_empty() {
        h = fx_bytes(h, features.as_bytes());
    }
    ((h ^ (h >> 32)) as usize) & (CACHE_SLOTS - 1)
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
        let rc = STYLE_CACHE
            .try_with(|cell| {
                let mut cache = cell.borrow_mut();
                // 2-slot weak MRU fast path: bit-exact comparison, zero hashing/probing on hit.
                if let Some(w0) = cache.mru[0].as_ref() {
                    match w0.upgrade() {
                        Some(existing) if style_bits_eq(existing.style, style) => return existing,
                        Some(_) => {}
                        None => cache.mru[0] = None,
                    }
                }
                if let Some(w1) = cache.mru[1].as_ref() {
                    match w1.upgrade() {
                        Some(existing) if style_bits_eq(existing.style, style) => {
                            cache.mru.swap(0, 1);
                            return existing;
                        }
                        Some(_) => {}
                        None => cache.mru[1] = None,
                    }
                }
                let base = hash_style_bits(style);
                let mut free_slot = None;
                for step in 0..PROBE_LEN {
                    let idx = (base + step) & (CACHE_SLOTS - 1);
                    match cache.slots[idx].as_ref().and_then(Weak::upgrade) {
                        Some(existing) if style_bits_eq(existing.style, style) => {
                            cache.record_mru(&existing);
                            return existing;
                        }
                        Some(_) => {}
                        None => {
                            cache.slots[idx] = None;
                            if free_slot.is_none() {
                                free_slot = Some(idx);
                            }
                        }
                    }
                }
                let fresh = Rc::new(StyleBox { style });
                let dst = free_slot.unwrap_or(base);
                cache.slots[dst] = Some(Rc::downgrade(&fresh));
                cache.record_mru(&fresh);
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

    #[test]
    fn two_slot_mru_is_bit_exact_and_never_retains_stale_styles() {
        let title = TextStyle::new(15.0, 600.0).lh(20.0);
        let detail = TextStyle::new(12.0, 400.0).lh(16.0);
        let mono = TextStyle::new(12.0, 400.0).lh(16.0).mono();
        let named = TextStyle::new(13.0, 500.0).family(Family::Named("Inter Display"));
        let neg_zero = TextStyle { tracking: -0.0, ..detail };
        let italic = TextStyle { italic: true, ..detail };
        let opt_fixed = TextStyle { optical_size: OpticalSize::Fixed(12.0), ..detail };
        let with_var = TextStyle { variations: "wght=550,opsz=14", ..detail };
        let with_feat = TextStyle { features: "tnum=1,ss01=1", ..detail };

        let t1 = StyleRef::from_style(title);
        let d1 = StyleRef::from_style(detail);
        // Alternating between two styles hits the 2-slot MRU with zero allocation.
        let before = crate::tooling::test_alloc::allocs();
        for _ in 0..32 {
            let t = StyleRef::from_style(title);
            let d = StyleRef::from_style(detail);
            assert!(StyleRef::ptr_eq(&t, &t1));
            assert!(StyleRef::ptr_eq(&d, &d1));
        }
        assert_eq!(crate::tooling::test_alloc::allocs() - before, 0);

        // Distinct bit-level styles never alias an MRU entry.
        let distinct = [
            StyleRef::from_style(mono),
            StyleRef::from_style(named),
            StyleRef::from_style(neg_zero),
            StyleRef::from_style(italic),
            StyleRef::from_style(opt_fixed),
            StyleRef::from_style(with_var),
            StyleRef::from_style(with_feat),
        ];
        for s in &distinct {
            assert!(!StyleRef::ptr_eq(s, &d1));
            assert!(!StyleRef::ptr_eq(s, &t1));
        }
        assert!(StyleRef::ptr_eq(&StyleRef::from_style(with_var), &distinct[5]));
        assert!(StyleRef::ptr_eq(&StyleRef::from_style(with_feat), &distinct[6]));

        // Dropping the last strong owner immediately invalidates the MRU weak ref.
        let transient = TextStyle::new(41.5, 475.0);
        let tr = StyleRef::from_style(transient);
        let weak = Rc::downgrade(tr.0.as_ref().unwrap());
        drop(tr);
        assert!(weak.upgrade().is_none(), "MRU must hold Weak so transient style drops immediately");
        let tr2 = StyleRef::from_style(transient);
        assert!(tr2.matches(transient));
    }
}
