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
/// [`Node::inset_idx`].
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
    /// Distinct non-zero `[f32; 4]` insets beyond `ZERO_INSET` (`0`), indexed at `1..=254`
    /// (`insets[idx - 1]`).
    insets: Vec<[f32; 4]>,
    /// Distinct inherited `El::lang` tags beyond `NO_LANG` (`0`), indexed at `1..=254`.
    languages: Vec<Language>,
    /// O(1) last-hit cache for consecutive siblings sharing the same non-zero inset.
    last_inset: ([u32; 4], u8),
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
            insets: Vec::new(),
            languages: Vec::new(),
            last_inset: ([0u32; 4], Self::ZERO_INSET),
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
    /// Built-in sentinel for `[0.0; 4]` (all-zero bits) inset.
    #[doc(hidden)] pub const ZERO_INSET: u8 = 0;
    /// Built-in sentinel for no inherited `El::lang`.
    #[doc(hidden)] pub const NO_LANG: u8 = 0;
    /// Overflow sentinel reading the corresponding field from [`super::NodeRare`].
    #[doc(hidden)] pub const OVERFLOW: u8 = u8::MAX;

    const MAX_SPRINGS: usize = (Self::OVERFLOW as usize) - 2;
    const MAX_HOVER_WITHINS: usize = (Self::OVERFLOW as usize) - 1;
    const MAX_INSETS: usize = (Self::OVERFLOW as usize) - 1;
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

    /// Interns `inset` into `self.insets` by exact `f32::to_bits()` equality.
    #[inline]
    #[doc(hidden)] pub fn intern_inset(&mut self, inset: [f32; 4]) -> (u8, Option<[f32; 4]>) {
        let bits = inset.map(f32::to_bits);
        if bits == [0u32; 4] {
            return (Self::ZERO_INSET, None);
        }
        if bits == self.last_inset.0 {
            return (self.last_inset.1, None);
        }
        if let Some(pos) = self.insets.iter().position(|v| v.map(f32::to_bits) == bits) {
            let idx = (pos + 1) as u8;
            self.last_inset = (bits, idx);
            return (idx, None);
        }
        if self.insets.len() < Self::MAX_INSETS {
            self.insets.push(inset);
            let idx = self.insets.len() as u8;
            self.last_inset = (bits, idx);
            return (idx, None);
        }
        (Self::OVERFLOW, Some(inset))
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

    /// Resolves `n`'s padding + border inset `[left, top, right, bottom]` in logical points.
    #[inline(always)]
    #[doc(hidden)] pub fn node_inset(&self, n: &Node) -> [f32; 4] {
        match n.inset_idx {
            Self::ZERO_INSET => [0.0; 4],
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.inset_overflow)
                .unwrap_or([0.0; 4]),
            idx => {
                let slot = (idx - 1) as usize;
                debug_assert!(slot < self.insets.len(), "inset_idx {idx} out of range (len {})", self.insets.len());
                self.insets.get(slot).copied().unwrap_or([0.0; 4])
            }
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

    /// Updates `n`'s inset in place, clearing any prior overflow slot without allocating when
    /// returning to a tabled or zero inset.
    #[inline]
    #[doc(hidden)] pub fn set_node_inset(&mut self, n: &mut Node, inset: [f32; 4]) {
        let (idx, overflow) = self.intern_inset(inset);
        if let Some(ov) = overflow {
            n.cold_mut().rare_mut().inset_overflow = Some(ov);
        } else if n.inset_idx == Self::OVERFLOW
            && let Some(r) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            r.inset_overflow = None;
        }
        n.inset_idx = idx;
    }

    /// Whether any table has grown past half capacity and should compact stale entries on rest.
    #[inline]
    #[doc(hidden)] pub fn needs_compact(&self) -> bool {
        self.insets.len() >= Self::COMPACT_THRESHOLD
            || self.springs.len() >= Self::COMPACT_THRESHOLD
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
            let ins = self.node_inset(n);
            let lang = self.node_lang(n);
            next.set_node_motion(n, spring);
            next.set_node_hover_within(n, hw);
            next.set_node_inset(n, ins);
            next.set_node_lang(n, lang);
        }
        *self = next;
    }

    /// Retained heap bytes owned by the per-tree intern tables (for `rune.runtime.nodes`).
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.springs)
            .saturating_add(vec_cap_bytes(&self.hover_withins))
            .saturating_add(vec_cap_bytes(&self.insets))
            .saturating_add(vec_cap_bytes(&self.languages))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn table_lens(&self) -> (usize, usize, usize) {
        (self.springs.len(), self.hover_withins.len(), self.insets.len())
    }
}
