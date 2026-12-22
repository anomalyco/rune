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

const MRU_SLOTS: usize = 4;
const _: () = assert!(MRU_SLOTS.is_power_of_two());
const CACHE_SLOTS: usize = 128;
const PROBE_LEN: usize = 4;
const FX_K: u64 = 0x517c_c1b7_2722_0a95;

struct MruEntry {
    style: TextStyle,
    weak: Weak<StyleBox>,
}

struct StyleCache {
    /// Packed `(size, weight)` bit tags mirroring `mru` (`u64::MAX` when empty; `mru[i]` being
    /// `None` still prevents a false hit if a style's `size` and `weight` both have all-ones bits).
    mru_tags: [u64; MRU_SLOTS],
    /// 4-slot tag-filtered weak front-cache: read-only `borrow()` compares `style_bits_eq_ref`
    /// before calling `Weak::upgrade`, avoiding `RefCell::borrow_mut`, wasted refcount traffic,
    /// and slot swaps on alternating styles while keeping zero strong refs.
    mru: [Option<MruEntry>; MRU_SLOTS],
    mru_next: u8,
    /// Bounded 4-way linear-probing weak interner: drops transient styles (e.g. animated font
    /// sizes) as soon as their last `TextSpec` drops, capping per-thread overhead to 128 weak
    /// pointers while avoiding direct-mapped pair collisions (e.g. 14pt regular vs semibold).
    slots: [Option<Weak<StyleBox>>; CACHE_SLOTS],
}

impl StyleCache {
    const fn new() -> Self {
        Self {
            mru_tags: [u64::MAX; MRU_SLOTS],
            mru: [const { None }; MRU_SLOTS],
            mru_next: 0,
            slots: [const { None }; CACHE_SLOTS],
        }
    }

    #[inline]
    fn record_mru(&mut self, style: &TextStyle, tag: u64, rc: &Rc<StyleBox>) {
        // Reuse an existing slot for the same exact style (e.g. after its weak expired) so dead
        // duplicates never consume extra front-cache slots.
        for i in 0..MRU_SLOTS {
            if self.mru_tags[i] == tag
                && self.mru[i]
                    .as_ref()
                    .is_some_and(|entry| style_bits_eq_ref(&entry.style, style))
            {
                self.mru[i] = Some(MruEntry { style: *style, weak: Rc::downgrade(rc) });
                return;
            }
        }
        let slot = (self.mru_next as usize) & (MRU_SLOTS - 1);
        self.mru_next = self.mru_next.wrapping_add(1) & ((MRU_SLOTS - 1) as u8);
        self.mru_tags[slot] = tag;
        self.mru[slot] = Some(MruEntry { style: *style, weak: Rc::downgrade(rc) });
    }
}

#[inline(always)]
fn style_tag(s: &TextStyle) -> u64 {
    u64::from(s.size.to_bits()) | (u64::from(s.weight.to_bits()) << 32)
}

rune_core::tls::thread_local! {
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

#[inline(always)]
#[doc(hidden)] pub fn style_bits_eq_ref(a: &TextStyle, b: &TextStyle) -> bool {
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
        && optical_bits_eq(*a_optical_size, *b_optical_size)
        && family_eq_fast(*a_family, *b_family)
        && str_eq_fast(*a_variations, *b_variations)
        && str_eq_fast(*a_features, *b_features)
}

#[inline]
#[doc(hidden)] pub fn style_bits_eq(a: TextStyle, b: TextStyle) -> bool {
    style_bits_eq_ref(&a, &b)
}

#[inline]
fn hash_style_bits(s: &TextStyle) -> usize {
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
    } = *s;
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
#[doc(hidden)] pub struct StyleRef(#[doc(hidden)] pub Option<Rc<StyleBox>>);

impl StyleRef {
    #[doc(hidden)] pub const NONE: Self = Self(None);

    #[inline(always)]
    #[doc(hidden)] pub fn as_box(&self) -> &StyleBox {
        self.0.as_deref().unwrap_or(&BODY_BOX)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        match (&a.0, &b.0) {
            (None, None) => true,
            (Some(x), Some(y)) => Rc::ptr_eq(x, y),
            _ => false,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_none(&self) -> bool {
        self.0.is_none()
    }

    #[inline]
    #[doc(hidden)] pub fn matches(&self, style: TextStyle) -> bool {
        self.matches_ref(&style)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn matches_ref(&self, style: &TextStyle) -> bool {
        style_bits_eq_ref(&self.as_box().style, style)
    }

    #[inline]
    #[doc(hidden)] pub fn reuse_or_intern(&self, style: TextStyle) -> Self {
        if self.matches_ref(&style) {
            self.clone()
        } else {
            Self::from_style_ref(&style)
        }
    }

    #[inline]
    #[doc(hidden)] pub fn from_style(style: TextStyle) -> Self {
        Self::from_style_ref(&style)
    }

    #[inline]
    #[doc(hidden)] pub fn from_style_ref(style: &TextStyle) -> Self {
        if style_bits_eq_ref(style, &BODY_BOX.style) {
            return Self::NONE;
        }
        Self::intern_fast(style)
    }

    /// Interns `style` assuming the caller already proved it differs from `BODY`.
    #[inline]
    #[doc(hidden)] pub fn intern_non_body(style: &TextStyle) -> Self {
        debug_assert!(!style_bits_eq_ref(style, &BODY_BOX.style));
        Self::intern_fast(style)
    }

    #[inline(never)]
    fn intern_fast(style: &TextStyle) -> Self {
        let tag = style_tag(style);
        let hit = STYLE_CACHE
            .try_with(|cell| {
                let cache = cell.borrow();
                for i in 0..MRU_SLOTS {
                    if cache.mru_tags[i] == tag
                        && let Some(entry) = cache.mru[i].as_ref()
                        && style_bits_eq_ref(&entry.style, style)
                    {
                        return entry.weak.upgrade();
                    }
                }
                None
            })
            .ok()
            .flatten();
        if let Some(rc) = hit {
            return Self(Some(rc));
        }
        Self::intern_miss(style)
    }

    #[cold]
    #[inline(never)]
    fn intern_miss(style: &TextStyle) -> Self {
        let tag = style_tag(style);
        let rc = STYLE_CACHE
            .try_with(|cell| {
                let mut cache = cell.borrow_mut();
                let base = hash_style_bits(style);
                let mut free_slot = None;
                for step in 0..PROBE_LEN {
                    let idx = (base + step) & (CACHE_SLOTS - 1);
                    match cache.slots[idx].as_ref().and_then(Weak::upgrade) {
                        Some(existing) if style_bits_eq_ref(&existing.style, style) => {
                            cache.record_mru(style, tag, &existing);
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
                let fresh = Rc::new(StyleBox { style: *style });
                let dst = free_slot.unwrap_or(base);
                cache.slots[dst] = Some(Rc::downgrade(&fresh));
                cache.record_mru(style, tag, &fresh);
                fresh
            })
            .unwrap_or_else(|_| Rc::new(StyleBox { style: *style }));
        Self(Some(rc))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StyleRef>() == 8);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{TextSpec, TextStr, text};
    use crate::tok::type_::BODY;

    #[test]
    fn style_bits_eq_ref_parity_across_signed_zero_nan_and_fields() {
        let base = BODY;
        let variants = [
            base,
            TextStyle { size: 0.0, ..base },
            TextStyle { size: -0.0, ..base },
            TextStyle { weight: 0.0, ..base },
            TextStyle { weight: -0.0, ..base },
            TextStyle { line_height: -0.0, ..base },
            TextStyle { tracking: -0.0, ..base },
            TextStyle { optical_size: OpticalSize::Fixed(0.0), ..base },
            TextStyle { optical_size: OpticalSize::Fixed(-0.0), ..base },
            TextStyle { size: f32::NAN, ..base },
            TextStyle { size: f32::from_bits(0x7fc0_0001), ..base },
            TextStyle { size: f32::from_bits(0x7fc0_0002), ..base },
            TextStyle { optical_size: OpticalSize::Fixed(f32::NAN), ..base },
            TextStyle { size: 15.0, ..base },
            TextStyle { weight: 600.0, ..base },
            TextStyle { family: Family::Mono, ..base },
            TextStyle { family: Family::SystemMono, ..base },
            TextStyle { family: Family::Named("Inter"), ..base },
            TextStyle { family: Family::Named("Mono"), ..base },
            TextStyle { line_height: 20.0, ..base },
            TextStyle { tracking: 0.25, ..base },
            TextStyle { variations: "'wght' 500", ..base },
            TextStyle { features: "'tnum' 1", ..base },
            TextStyle { optical_size: OpticalSize::FontDefault, ..base },
            TextStyle { optical_size: OpticalSize::Fixed(13.0), ..base },
            TextStyle { italic: true, ..base },
        ];
        for a in &variants {
            assert!(style_bits_eq_ref(a, a));
            for b in &variants {
                assert_eq!(style_bits_eq_ref(a, b), style_bits_eq(*a, *b));
            }
        }
        assert!(!style_bits_eq_ref(
            &TextStyle { tracking: 0.0, ..base },
            &TextStyle { tracking: -0.0, ..base },
        ));
        assert!(!style_bits_eq_ref(
            &TextStyle { size: f32::from_bits(0x7fc0_0001), ..base },
            &TextStyle { size: f32::from_bits(0x7fc0_0002), ..base },
        ));
        assert!(style_bits_eq_ref(
            &TextStyle { size: f32::NAN, ..base },
            &TextStyle { size: f32::NAN, ..base },
        ));
    }

    #[test]
    fn el_font_and_set_style_preserve_body_and_sharing() {
        let mut shared = text("hello");
        assert!(shared.text.as_deref().unwrap().style_ref.is_none());
        let held = shared.text.as_ref().unwrap().clone();
        shared.set_font(BODY);
        assert!(shared.text.as_deref().unwrap().style_ref.is_none());
        assert!(std::ptr::eq(
            shared.text.as_deref().unwrap() as *const TextSpec,
            &*held as *const TextSpec,
        ));
        drop(held);

        let custom = TextStyle::new(16.0, 600.0);
        let styled = shared.font(custom);
        assert!(!styled.text.as_deref().unwrap().style_ref.is_none());
        assert!(style_bits_eq_ref(&styled.text.as_deref().unwrap().style, &custom));

        let mut styled_shared = styled;
        let held_custom = styled_shared.text.as_ref().unwrap().clone();
        styled_shared.set_font(custom);
        assert!(std::ptr::eq(
            styled_shared.text.as_deref().unwrap() as *const TextSpec,
            &*held_custom as *const TextSpec,
        ));

        let other = text("world").font(custom);
        assert!(StyleRef::ptr_eq(
            &styled_shared.text.as_deref().unwrap().style_ref,
            &other.text.as_deref().unwrap().style_ref,
        ));

        let back = styled_shared.font(BODY);
        assert!(back.text.as_deref().unwrap().style_ref.is_none());

        let neg_body = TextStyle { tracking: -0.0, ..BODY };
        let neg_el = text("z").font(neg_body);
        assert!(!neg_el.text.as_deref().unwrap().style_ref.is_none());

        let mut spec = TextSpec::new(TextStr::EMPTY);
        spec.set_style(BODY);
        assert!(spec.style_ref.is_none());
        spec.set_style(custom);
        assert!(!spec.style_ref.is_none());
        spec.set_style(BODY);
        assert!(spec.style_ref.is_none());
    }

    #[test]
    fn four_slot_mru_hit_miss_eviction_tag_collision_and_zero_strong_refs() {
        let clear = || {
            STYLE_CACHE.try_with(|c| *c.borrow_mut() = StyleCache::new()).ok();
        };
        clear();

        let s0 = TextStyle::new(11.0, 400.0);
        let s1 = TextStyle::new(12.0, 500.0);
        let s2 = TextStyle::new(14.0, 600.0);
        let s3 = TextStyle::new(15.0, 700.0);
        let s_coll = TextStyle { italic: true, ..s0 };
        let r0 = StyleRef::from_style(s0);
        let r1 = StyleRef::intern_non_body(&s1);
        let r2 = StyleRef::from_style(s2);
        let r3 = StyleRef::from_style(s3);
        for r in [&r0, &r1, &r2, &r3] {
            assert_eq!(Rc::strong_count(r.0.as_ref().unwrap()), 1);
        }

        // Read-only borrow fast path hits all 4 slots while another shared borrow is active.
        STYLE_CACHE
            .try_with(|cell| {
                let _shared = cell.borrow();
                assert!(StyleRef::ptr_eq(&StyleRef::from_style(s0), &r0));
                assert!(StyleRef::ptr_eq(&StyleRef::from_style(s1), &r1));
                assert!(StyleRef::ptr_eq(&StyleRef::from_style(s2), &r2));
                assert!(StyleRef::ptr_eq(&StyleRef::from_style(s3), &r3));
            })
            .unwrap();

        // Same (size, weight) tag with differing italic bit must miss and evict MRU slot 0.
        let r_coll = StyleRef::from_style(s_coll);
        assert!(!StyleRef::ptr_eq(&r_coll, &r0));
        assert_eq!(Rc::strong_count(r_coll.0.as_ref().unwrap()), 1);
        STYLE_CACHE
            .try_with(|cell| {
                let c = cell.borrow();
                assert!(style_bits_eq_ref(&c.mru[0].as_ref().unwrap().style, &s_coll));
                assert_eq!(c.mru_next, 1);
            })
            .unwrap();

        // Evicted s0 still resolves via the hash table without duplicating its StyleBox.
        let r0_again = StyleRef::from_style(s0);
        assert!(StyleRef::ptr_eq(&r0_again, &r0));

        // All-ones (size, weight) NaN bits share the u64::MAX sentinel tag without false hits.
        clear();
        let all_ones = TextStyle {
            size: f32::from_bits(u32::MAX),
            weight: f32::from_bits(u32::MAX),
            ..BODY
        };
        let ra = StyleRef::from_style(all_ones);
        assert_eq!(Rc::strong_count(ra.0.as_ref().unwrap()), 1);
        assert!(StyleRef::ptr_eq(&StyleRef::from_style(all_ones), &ra));
        let wa = Rc::downgrade(ra.0.as_ref().unwrap());
        drop(ra);
        assert!(wa.upgrade().is_none());

        // Re-interning an expired style reuses its MRU slot in place without duplicating entries.
        let rb = StyleRef::from_style(all_ones);
        assert!(rb.matches(all_ones));
        STYLE_CACHE
            .try_with(|cell| {
                let c = cell.borrow();
                assert_eq!(c.mru.iter().filter(|e| e.is_some()).count(), 1);
                assert_eq!(c.mru_next, 1);
            })
            .unwrap();
        clear();
    }
}
