//! Splice bookkeeping for [`super::composite_presented_instances`].

/// Summary of one [`super::composite_presented_instances`] pass, recording cumulative instance insertions
/// per `z_slot` so deferred index-bearing draw records (`SurfaceDraw::before_instance`,
/// `ElementShaderDraw::layer_instance`, `LayerMaskDraw::layer_instance`) remain exact.
/// Single non-empty retained splice recorded during [`super::composite_presented_instances`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompositeShift {
    pub z_slot: usize,
    pub surface_slot: usize,
    pub inserted: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompositeShifts {
    /// Sorted by `(z_slot, surface_slot)` for every non-empty retained splice.
    pub entries: Vec<CompositeShift>,
}

impl CompositeShifts {
    #[inline]
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Shifts a base `Kind::Layer` instance index (`ElementShaderDraw` / `LayerMaskDraw`) by all
    /// retained instances spliced at or before `base_index`.
    #[inline]
    pub fn offset_for(&self, base_index: u32) -> u32 {
        let base = base_index as usize;
        let mut add = 0usize;
        for entry in &self.entries {
            if entry.z_slot <= base {
                add = add.saturating_add(entry.inserted);
            } else {
                break;
            }
        }
        base.saturating_add(add).min(u32::MAX as usize) as u32
    }

    /// Shifts `surfaces[surface_idx].before_instance` without inverting a native surface emitted
    /// immediately BEFORE a retained layer at the same `z_slot` (`surface_idx < surface_slot`).
    #[inline]
    pub fn surface_offset_for(&self, surface_idx: usize, base_before: u32) -> u32 {
        let base = base_before as usize;
        let mut add = 0usize;
        for entry in &self.entries {
            if entry.z_slot < base || (entry.z_slot == base && surface_idx >= entry.surface_slot) {
                add = add.saturating_add(entry.inserted);
            } else if entry.z_slot > base {
                break;
            }
        }
        base.saturating_add(add).min(u32::MAX as usize) as u32
    }

    /// Maps a composited `RuntimeCore::instances` index back to its original index in
    /// `PresentBridge::base_instances`, or `None` if `composited_index` belongs to a spliced
    /// retained layer.
    #[inline]
    pub fn base_index_for(&self, composited_index: usize) -> Option<usize> {
        let mut add = 0usize;
        for entry in &self.entries {
            let start = entry.z_slot.saturating_add(add);
            let end = start.saturating_add(entry.inserted);
            if composited_index < start {
                return Some(composited_index - add);
            }
            if composited_index < end {
                return None;
            }
            add = add.saturating_add(entry.inserted);
        }
        Some(composited_index - add)
    }

    /// Returns `true` when no non-empty retained splice splits the interior of
    /// `[base_start, base_end)`.
    #[inline]
    pub fn range_is_contiguous(&self, base_start: usize, base_end: usize) -> bool {
        if base_start >= base_end {
            return true;
        }
        !self
            .entries
            .iter()
            .any(|e| e.inserted > 0 && e.z_slot > base_start && e.z_slot < base_end)
    }

    /// Allocation-free fingerprint of the splice layout for detecting changes across recomposites.
    #[inline]
    pub fn fingerprint(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (self.entries.len() as u64);
        for e in &self.entries {
            for v in [e.z_slot as u64, e.surface_slot as u64, e.inserted as u64] {
                h ^= v;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        h
    }
}
