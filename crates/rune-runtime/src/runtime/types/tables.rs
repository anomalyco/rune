//! Per-tree interned lookup tables for repeated [`super::Node`] fields (`motion`,
//! `hover_within`, and `inset`).
//!
//! Real UI trees contain thousands of nodes sharing a handful of distinct layout springs,
//! `hover_motion_within` curves, and padding+border insets. Storing 1-byte table indices inline
//! on [`super::Node`] keeps `Node` packed at `160 B` (down from `192 B`) with zero per-node
//! heap allocations and zero `Rc::clone` traffic during `flatten()`, while index `255`
//! overflows losslessly into [`super::NodeRare`].

use super::{Node, Spring};
use crate::text::Language;
use rune_motion::Anim;

#[inline(always)]
const fn norm_f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

#[inline(always)]
const fn spring_bits(s: Spring) -> (u32, u32) {
    (norm_f32_bits(s.duration), norm_f32_bits(s.bounce))
}

#[inline(always)]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

/// Per-tree deduplicated tables for [`Node::motion_idx`], [`Node::hover_within_idx`], and
/// [`Node::lang_idx`].
///
/// Entries are append-only during commits so cached `u8` indices stay valid across memo reuse
/// and `same_node` equality reduces to single-byte comparisons. When a table reaches
/// [`Self::COMPACT_THRESHOLD`] (e.g. after responsive resize drags), [`Self::compact`] re-interns
/// live entries from `TreeState::nodes` while `spare_nodes` is empty so tables never permanently
/// saturate.
#[doc(hidden)] pub struct NodeTables {
    /// Distinct springs beyond `DEFAULT_MOTION` (`0`) and `NONE_MOTION` (`1`), indexed at
    /// `2..=254` (`springs[idx - 2]`).
    springs: Vec<Spring>,
    /// Distinct `hover_motion_within` pairs beyond `NO_HOVER_WITHIN` (`0`), indexed at
    /// `1..=254` (`hover_withins[idx - 1]`).
    hover_withins: Vec<(Anim, Anim)>,
    /// Distinct inherited `El::lang` tags beyond `NO_LANG` (`0`), indexed at `1..=254`.
    languages: Vec<Language>,
    /// O(1) last-hit cache for consecutive nodes sharing the same non-default spring.
    last_motion: ((u32, u32), u8),
    /// O(1) last-hit cache for consecutive nodes sharing the same explicit `El::lang`.
    last_lang: (Language, u8),
}

impl Default for NodeTables {
    #[inline]
    fn default() -> Self {
        Self {
            springs: Vec::new(),
            hover_withins: Vec::new(),
            languages: Vec::new(),
            last_motion: (spring_bits(crate::tok::motion::DEFAULT), Self::DEFAULT_MOTION),
            last_lang: (Language::UND, Self::NO_LANG),
        }
    }
}

const _: () = {
    let d = spring_bits(crate::tok::motion::DEFAULT);
    let n = spring_bits(Spring::NONE);
    assert!(d.0 != n.0 || d.1 != n.1, "DEFAULT_MOTION and NONE_MOTION sentinels must differ");
};

impl NodeTables {
    /// Built-in sentinel for [`crate::tok::motion::DEFAULT`].
    #[doc(hidden)] pub const DEFAULT_MOTION: u8 = 0;
    /// Built-in sentinel for [`Spring::NONE`].
    #[doc(hidden)] pub const NONE_MOTION: u8 = 1;
    /// Built-in sentinel for no inherited `hover_motion_within`.
    #[doc(hidden)] pub const NO_HOVER_WITHIN: u8 = 0;
    /// Built-in sentinel for no inherited `El::lang`.
    #[doc(hidden)] pub const NO_LANG: u8 = 0;
    /// Overflow sentinel reading the corresponding field from [`super::NodeRare`].
    #[doc(hidden)] pub const OVERFLOW: u8 = u8::MAX;

    const MAX_SPRINGS: usize = (Self::OVERFLOW as usize) - 2;
    const MAX_HOVER_WITHINS: usize = (Self::OVERFLOW as usize) - 1;
    const MAX_LANGUAGES: usize = (Self::OVERFLOW as usize) - 1;
    const COMPACT_THRESHOLD: usize = 128;

    /// Interns `spring` into `self.springs`, returning `(idx, overflow)`.
    /// When `idx == Self::OVERFLOW`, `overflow` is `Some(spring)` for storage in `NodeRare`.
    #[inline]
    #[doc(hidden)] pub fn intern_motion(&mut self, spring: Spring) -> (u8, Option<Spring>) {
        let key = spring_bits(spring);
        if key == spring_bits(crate::tok::motion::DEFAULT) {
            return (Self::DEFAULT_MOTION, None);
        }
        if key == spring_bits(Spring::NONE) {
            return (Self::NONE_MOTION, None);
        }
        if key == self.last_motion.0 {
            return (self.last_motion.1, None);
        }
        if let Some(pos) = self.springs.iter().position(|&s| spring_bits(s) == key) {
            let idx = (pos + 2) as u8;
            self.last_motion = (key, idx);
            return (idx, None);
        }
        if self.springs.len() < Self::MAX_SPRINGS {
            self.springs.push(spring);
            let idx = (self.springs.len() + 1) as u8;
            self.last_motion = (key, idx);
            return (idx, None);
        }
        (Self::OVERFLOW, Some(spring))
    }

    /// Returns the non-overflow table index for `spring` if it is a built-in sentinel or already
    /// interned in `self.springs`.
    ///
    /// Returns `None` when either component is `NaN` (matching `Spring`'s `PartialEq`, where
    /// `NaN != NaN`) or when `spring` is not interned (including overflowed springs). Because
    /// `NodeTables` is append-only during commits, for any node with
    /// `n.motion_idx != Self::OVERFLOW`, `n.motion_idx == idx` matches `self.node_motion(n) == spring`.
    #[inline]
    #[doc(hidden)] pub fn lookup_motion_idx(&self, spring: Spring) -> Option<u8> {
        if spring.duration.is_nan() || spring.bounce.is_nan() {
            return None;
        }
        let key = spring_bits(spring);
        if key == spring_bits(crate::tok::motion::DEFAULT) {
            return Some(Self::DEFAULT_MOTION);
        }
        if key == spring_bits(Spring::NONE) {
            return Some(Self::NONE_MOTION);
        }
        if key == self.last_motion.0 {
            return Some(self.last_motion.1);
        }
        self.springs
            .iter()
            .position(|&s| spring_bits(s) == key)
            .map(|pos| (pos + 2) as u8)
    }

    /// Interns `hw` into `self.hover_withins`, returning `(idx, overflow)`.
    #[inline]
    #[doc(hidden)] pub fn intern_hover_within(
        &mut self,
        hw: Option<(Anim, Anim)>,
    ) -> (u8, Option<Box<(Anim, Anim)>>) {
        let Some(pair) = hw else {
            return (Self::NO_HOVER_WITHIN, None);
        };
        if let Some(pos) = self.hover_withins.iter().position(|p| *p == pair) {
            return ((pos + 1) as u8, None);
        }
        if self.hover_withins.len() < Self::MAX_HOVER_WITHINS {
            self.hover_withins.push(pair);
            return (self.hover_withins.len() as u8, None);
        }
        (Self::OVERFLOW, Some(Box::new(pair)))
    }

    /// Interns `lang` into `self.languages`, returning `(idx, overflow)`.
    #[inline]
    #[doc(hidden)] pub fn intern_lang(&mut self, lang: Option<Language>) -> (u8, Option<Language>) {
        let Some(lang) = lang else {
            return (Self::NO_LANG, None);
        };
        if self.last_lang.1 != Self::NO_LANG && self.last_lang.0 == lang {
            return (self.last_lang.1, None);
        }
        if let Some(pos) = self.languages.iter().position(|&l| l == lang) {
            let idx = (pos + 1) as u8;
            self.last_lang = (lang, idx);
            return (idx, None);
        }
        if self.languages.len() < Self::MAX_LANGUAGES {
            self.languages.push(lang);
            let idx = self.languages.len() as u8;
            self.last_lang = (lang, idx);
            return (idx, None);
        }
        (Self::OVERFLOW, Some(lang))
    }

    /// Resolves `n`'s inherited `El::lang`, if any.
    #[inline(always)]
    #[doc(hidden)] pub fn node_lang(&self, n: &Node) -> Option<Language> {
        match n.lang_idx {
            Self::NO_LANG => None,
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.lang_overflow),
            idx => {
                let slot = (idx - 1) as usize;
                debug_assert!(slot < self.languages.len(), "lang_idx {idx} out of range (len {})", self.languages.len());
                self.languages.get(slot).copied()
            }
        }
    }

    /// Updates `n`'s inherited `El::lang` in place, clearing any prior overflow slot without
    /// allocating when returning to a tabled or empty entry.
    #[inline]
    #[doc(hidden)] pub fn set_node_lang(&mut self, n: &mut Node, lang: Option<Language>) {
        let (idx, overflow) = self.intern_lang(lang);
        if let Some(ov) = overflow {
            n.cold_mut().rare_mut().lang_overflow = Some(ov);
        } else if n.lang_idx == Self::OVERFLOW
            && let Some(r) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            r.lang_overflow = None;
        }
        n.lang_idx = idx;
    }

    /// Resolves `n`'s inherited layout [`Spring`].
    #[inline(always)]
    #[doc(hidden)] pub fn node_motion(&self, n: &Node) -> Spring {
        match n.motion_idx {
            Self::DEFAULT_MOTION => crate::tok::motion::DEFAULT,
            Self::NONE_MOTION => Spring::NONE,
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.motion_overflow)
                .unwrap_or(crate::tok::motion::DEFAULT),
            idx => {
                let slot = (idx - 2) as usize;
                debug_assert!(slot < self.springs.len(), "motion_idx {idx} out of range (len {})", self.springs.len());
                self.springs.get(slot).copied().unwrap_or(crate::tok::motion::DEFAULT)
            }
        }
    }

    /// Resolves `n`'s inherited `El::hover_motion_within` curves, if any.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn node_hover_within(&self, n: &Node) -> Option<(Anim, Anim)> {
        match n.hover_within_idx {
            Self::NO_HOVER_WITHIN => None,
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.hover_within_overflow.as_deref().copied()),
            idx => {
                let slot = (idx - 1) as usize;
                debug_assert!(
                    slot < self.hover_withins.len(),
                    "hover_within_idx {idx} out of range (len {})",
                    self.hover_withins.len()
                );
                self.hover_withins.get(slot).copied()
            }
        }
    }

    /// Resolves `n`'s effective hover track curves: its own explicit `El::hover_motion`, else
    /// its inherited `El::hover_motion_within`, else its token default (`El::token_hover_motion`).
    #[inline]
    #[doc(hidden)] pub fn node_hover_motion(&self, n: &Node) -> Option<(Anim, Anim)> {
        if n.vis.hover_motion_default {
            self.node_hover_within(n).or_else(|| n.vis.hover_motion.as_deref().copied())
        } else {
            n.vis.hover_motion.as_deref().copied().or_else(|| self.node_hover_within(n))
        }
    }

    /// Updates `n`'s motion in place, clearing any prior overflow slot without allocating when
    /// returning to a tabled or sentinel spring.
    #[inline]
    #[doc(hidden)] pub fn set_node_motion(&mut self, n: &mut Node, spring: Spring) {
        let (idx, overflow) = self.intern_motion(spring);
        if let Some(ov) = overflow {
            n.cold_mut().rare_mut().motion_overflow = Some(ov);
        } else if n.motion_idx == Self::OVERFLOW
            && let Some(r) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            r.motion_overflow = None;
        }
        n.motion_idx = idx;
    }

    /// Updates `n`'s inherited `hover_within` in place, clearing any prior overflow slot without
    /// allocating when returning to a tabled or empty entry.
    #[inline]
    #[doc(hidden)] pub fn set_node_hover_within(&mut self, n: &mut Node, hw: Option<(Anim, Anim)>) {
        let (idx, overflow) = self.intern_hover_within(hw);
        if let Some(ov) = overflow {
            n.cold_mut().rare_mut().hover_within_overflow = Some(ov);
        } else if n.hover_within_idx == Self::OVERFLOW
            && let Some(r) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            r.hover_within_overflow = None;
        }
        n.hover_within_idx = idx;
    }

    /// Whether any table has grown past half capacity and should compact stale entries on rest.
    #[inline]
    #[doc(hidden)] pub fn needs_compact(&self) -> bool {
        self.springs.len() >= Self::COMPACT_THRESHOLD
            || self.hover_withins.len() >= Self::COMPACT_THRESHOLD
            || self.languages.len() >= Self::COMPACT_THRESHOLD
    }

    /// Re-interns every live node's `motion`, `hover_within`, and `inset` into fresh compact
    /// tables, reclaiming stale entries and pulling recovered overflow nodes back into `u8` slots.
    ///
    /// Caller must ensure `nodes` holds every live `Node` referencing `self` (i.e. `spare_nodes`
    /// is empty).
    #[doc(hidden)] pub fn compact(&mut self, nodes: &mut [Node]) {
        let mut next = Self::default();
        for n in nodes.iter_mut() {
            let spring = self.node_motion(n);
            let hw = self.node_hover_within(n);
            let lang = self.node_lang(n);
            next.set_node_motion(n, spring);
            next.set_node_hover_within(n, hw);
            next.set_node_lang(n, lang);
        }
        *self = next;
    }

    /// Retained heap bytes owned by the per-tree intern tables (for `rune.runtime.nodes`).
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.springs)
            .saturating_add(vec_cap_bytes(&self.hover_withins))
            .saturating_add(vec_cap_bytes(&self.languages))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn table_lens(&self) -> (usize, usize) {
        (self.springs.len(), self.hover_withins.len())
    }
}

#[cfg(test)]
mod tests {
    use super::{NodeTables, Spring};

    #[test]
    fn lookup_motion_idx_parity_sentinels_signed_zero_nan_and_overflow() {
        let mut tables = NodeTables::default();
        let default_sp = crate::tok::motion::DEFAULT;
        assert_eq!(tables.lookup_motion_idx(default_sp), Some(NodeTables::DEFAULT_MOTION));
        assert_eq!(
            tables.lookup_motion_idx(Spring { duration: default_sp.duration, bounce: -0.0 }),
            Some(NodeTables::DEFAULT_MOTION)
        );
        assert_eq!(tables.lookup_motion_idx(Spring::NONE), Some(NodeTables::NONE_MOTION));
        assert_eq!(
            tables.lookup_motion_idx(Spring { duration: Spring::NONE.duration, bounce: -0.0 }),
            Some(NodeTables::NONE_MOTION)
        );

        let custom_a = Spring::new(0.42, 0.0);
        let custom_a_neg_zero = Spring { duration: 0.42, bounce: -0.0 };
        let custom_b = Spring::new(0.43, 0.25);
        assert_eq!(tables.lookup_motion_idx(custom_a), None);

        let (idx_a, ov_a) = tables.intern_motion(custom_a);
        assert_eq!((idx_a, ov_a), (2, None));
        assert_eq!(tables.lookup_motion_idx(custom_a), Some(2));
        assert_eq!(tables.lookup_motion_idx(custom_a_neg_zero), Some(2));

        let (idx_b, ov_b) = tables.intern_motion(custom_b);
        assert_eq!((idx_b, ov_b), (3, None));
        // `custom_b` hits `last_motion`; `custom_a` falls back to scanning `springs`.
        assert_eq!(tables.lookup_motion_idx(custom_b), Some(3));
        assert_eq!(tables.lookup_motion_idx(custom_a), Some(2));
        assert_eq!(tables.lookup_motion_idx(custom_a_neg_zero), Some(2));

        // `NaN` springs never compare equal under `Spring`'s `PartialEq`, even after interning.
        let nan_dur = Spring { duration: f32::NAN, bounce: 0.0 };
        let nan_bounce = Spring { duration: 0.44, bounce: f32::NAN };
        let _ = tables.intern_motion(nan_dur);
        let _ = tables.intern_motion(nan_bounce);
        assert_eq!(tables.lookup_motion_idx(nan_dur), None);
        assert_eq!(tables.lookup_motion_idx(nan_bounce), None);

        // Fill all 253 table slots and verify overflow returns `None`.
        let mut tables = NodeTables::default();
        let mut interned = Vec::new();
        for i in 0..256u32 {
            let sp = Spring::new(0.5 + i as f32 * 0.01, 0.0);
            let (idx, ov) = tables.intern_motion(sp);
            interned.push((sp, idx, ov));
        }
        assert_eq!(interned[0].1, 2);
        assert_eq!(interned[252].1, 254);
        assert_eq!(interned[253].1, NodeTables::OVERFLOW);
        for &(sp, idx, _) in &interned {
            let expected = (idx != NodeTables::OVERFLOW).then_some(idx);
            assert_eq!(tables.lookup_motion_idx(sp), expected);
        }
    }
}
