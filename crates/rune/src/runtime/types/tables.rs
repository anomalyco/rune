//! Per-tree interned lookup tables for repeated [`super::Node`] fields (`motion`,
//! `hover_within`, and `inset`).
//!
//! Real UI trees contain thousands of nodes sharing a handful of distinct layout springs,
//! `hover_motion_within` curves, and padding+border insets. Storing 1-byte table indices inline
//! on [`super::Node`] keeps `Node` packed at `144 B` (down from `192 B`) with zero per-node
//! heap allocations and zero `Rc::clone` traffic during `flatten()`, while index `255`
//! overflows losslessly into [`super::NodeRare`].

use super::{Node, Spring};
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

/// Append-only per-tree deduplicated tables for [`Node::motion_idx`],
/// [`Node::hover_within_idx`], and [`Node::inset_idx`].
///
/// Entries are append-only while any node or memo slice exists so cached `u8` indices stay
/// valid across commits and `same_node` equality reduces to single-byte comparisons.
#[derive(Clone, Default)]
pub(crate) struct NodeTables {
    /// Distinct springs beyond `DEFAULT_MOTION` (`0`) and `NONE_MOTION` (`1`), indexed at
    /// `2..=254` (`springs[idx - 2]`).
    springs: Vec<Spring>,
    /// Distinct `hover_motion_within` pairs beyond `NO_HOVER_WITHIN` (`0`), indexed at
    /// `1..=254` (`hover_withins[idx - 1]`).
    hover_withins: Vec<(Anim, Anim)>,
    /// Distinct non-zero `[f32; 4]` insets beyond `ZERO_INSET` (`0`), indexed at `1..=254`
    /// (`insets[idx - 1]`).
    insets: Vec<[f32; 4]>,
}

const _: () = {
    let d = spring_bits(crate::tok::motion::DEFAULT);
    let n = spring_bits(Spring::NONE);
    assert!(d.0 != n.0 || d.1 != n.1, "DEFAULT_MOTION and NONE_MOTION sentinels must differ");
};

impl NodeTables {
    /// Built-in sentinel for [`crate::tok::motion::DEFAULT`].
    pub(in crate::runtime) const DEFAULT_MOTION: u8 = 0;
    /// Built-in sentinel for [`Spring::NONE`].
    pub(in crate::runtime) const NONE_MOTION: u8 = 1;
    /// Built-in sentinel for no inherited `hover_motion_within`.
    pub(in crate::runtime) const NO_HOVER_WITHIN: u8 = 0;
    /// Built-in sentinel for `[0.0; 4]` (all-zero bits) inset.
    pub(in crate::runtime) const ZERO_INSET: u8 = 0;
    /// Overflow sentinel reading the corresponding field from [`super::NodeRare`].
    pub(in crate::runtime) const OVERFLOW: u8 = u8::MAX;

    const MAX_SPRINGS: usize = (Self::OVERFLOW as usize) - 2;
    const MAX_HOVER_WITHINS: usize = (Self::OVERFLOW as usize) - 1;
    const MAX_INSETS: usize = (Self::OVERFLOW as usize) - 1;

    /// Interns `spring` into `self.springs`, returning `(idx, overflow)`.
    /// When `idx == Self::OVERFLOW`, `overflow` is `Some(spring)` for storage in `NodeRare`.
    #[inline]
    pub(in crate::runtime) fn intern_motion(&mut self, spring: Spring) -> (u8, Option<Spring>) {
        let key = spring_bits(spring);
        if key == spring_bits(crate::tok::motion::DEFAULT) {
            return (Self::DEFAULT_MOTION, None);
        }
        if key == spring_bits(Spring::NONE) {
            return (Self::NONE_MOTION, None);
        }
        if let Some(pos) = self.springs.iter().position(|&s| spring_bits(s) == key) {
            return ((pos + 2) as u8, None);
        }
        if self.springs.len() < Self::MAX_SPRINGS {
            self.springs.push(spring);
            return ((self.springs.len() + 1) as u8, None);
        }
        (Self::OVERFLOW, Some(spring))
    }

    /// Interns `hw` into `self.hover_withins`, returning `(idx, overflow)`.
    #[inline]
    pub(in crate::runtime) fn intern_hover_within(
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
    pub(in crate::runtime) fn intern_inset(&mut self, inset: [f32; 4]) -> (u8, Option<[f32; 4]>) {
        let bits = inset.map(f32::to_bits);
        if bits == [0u32; 4] {
            return (Self::ZERO_INSET, None);
        }
        if let Some(pos) = self.insets.iter().position(|v| v.map(f32::to_bits) == bits) {
            return ((pos + 1) as u8, None);
        }
        if self.insets.len() < Self::MAX_INSETS {
            self.insets.push(inset);
            return (self.insets.len() as u8, None);
        }
        (Self::OVERFLOW, Some(inset))
    }

    /// Resolves `n`'s inherited layout [`Spring`].
    #[inline(always)]
    pub(crate) fn node_motion(&self, n: &Node) -> Spring {
        match n.motion_idx {
            Self::DEFAULT_MOTION => crate::tok::motion::DEFAULT,
            Self::NONE_MOTION => Spring::NONE,
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.motion_overflow)
                .unwrap_or(crate::tok::motion::DEFAULT),
            idx => self
                .springs
                .get((idx - 2) as usize)
                .copied()
                .unwrap_or(crate::tok::motion::DEFAULT),
        }
    }

    /// Resolves `n`'s inherited `El::hover_motion_within` curves, if any.
    #[inline(always)]
    pub(crate) fn node_hover_within(&self, n: &Node) -> Option<(Anim, Anim)> {
        match n.hover_within_idx {
            Self::NO_HOVER_WITHIN => None,
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.hover_within_overflow.as_deref().copied()),
            idx => self.hover_withins.get((idx - 1) as usize).copied(),
        }
    }

    /// Resolves `n`'s effective hover track curves: its own explicit `El::hover_motion`, else
    /// its inherited `El::hover_motion_within`, else its token default (`El::token_hover_motion`).
    #[inline]
    pub(in crate::runtime) fn node_hover_motion(&self, n: &Node) -> Option<(Anim, Anim)> {
        if n.vis.hover_motion_default {
            self.node_hover_within(n).or_else(|| n.vis.hover_motion.as_deref().copied())
        } else {
            n.vis.hover_motion.as_deref().copied().or_else(|| self.node_hover_within(n))
        }
    }

    /// Resolves `n`'s padding + border inset `[left, top, right, bottom]` in logical points.
    #[inline(always)]
    pub(crate) fn node_inset(&self, n: &Node) -> [f32; 4] {
        match n.inset_idx {
            Self::ZERO_INSET => [0.0; 4],
            Self::OVERFLOW => n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.inset_overflow)
                .unwrap_or([0.0; 4]),
            idx => self.insets.get((idx - 1) as usize).copied().unwrap_or([0.0; 4]),
        }
    }

    /// Updates `n`'s inset in place, clearing any prior overflow slot without allocating when
    /// returning to a tabled or zero inset.
    #[inline]
    pub(in crate::runtime) fn set_node_inset(&mut self, n: &mut Node, inset: [f32; 4]) {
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

    /// Retained heap bytes owned by the per-tree intern tables (for `rune.runtime.nodes`).
    #[inline]
    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.springs)
            .saturating_add(vec_cap_bytes(&self.hover_withins))
            .saturating_add(vec_cap_bytes(&self.insets))
    }

    #[cfg(test)]
    pub(in crate::runtime) fn table_lens(&self) -> (usize, usize, usize) {
        (self.springs.len(), self.hover_withins.len(), self.insets.len())
    }
}