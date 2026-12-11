//! Active soft-trim expiration, warm-cap policy, and high-slot compaction for [`Layers::spare`].

use super::super::*;

/// Warm spare layer target byte cap during periodic active soft trims (`Renderer::trim_unused`)
/// at 4 B/px SDR (`1 MiB`); scaled by bytes-per-pixel via [`warm_spare_bytes`] (`2 MiB` at 8 B/px HDR).
pub const WARM_SPARE_BYTES: u64 = 1024 * 1024;

/// Maximum warm spare layer targets kept during periodic active soft trims
/// (`Renderer::trim_unused`), allowing `LayerSlabs` to shrink back to `INITIAL_CAPACITY`.
pub const WARM_SPARE_TARGETS: usize = 4;

/// Drawn frames an unused spare layer target stays warm before a periodic active soft trim
/// (`Renderer::trim_unused`) evicts it.
pub const SPARE_TRIM_GRACE_FRAMES: u64 = 120;

/// Scales [`WARM_SPARE_BYTES`] proportionally to `bpp` (`1 MiB` at 4 B/px SDR, `2 MiB` at 8 B/px HDR).
#[inline]
pub const fn warm_spare_bytes(bpp: u64) -> u64 {
    (WARM_SPARE_BYTES / 4).saturating_mul(bpp)
}

impl Layers {
    /// Evicts spare layer targets untouched for at least `grace_frames` drawn frames
    /// (`stamp.saturating_sub(t.last_used) >= grace_frames`) or individually exceeding `max_bytes`,
    /// then evicts remaining spares least-recently-used first (breaking ties by highest slab slot
    /// index so surviving warm spares stay densely packed near slot 0) until `spare.len() <=
    /// max_targets` and total spare bytes `<= max_bytes`.
    pub fn trim_spare_aged(
        &mut self,
        stamp: u64,
        grace_frames: u64,
        max_targets: usize,
        max_bytes: u64,
    ) {
        // One pass: drop aged or oversized spares and total the survivors' bytes.
        let mut bytes: u64 = 0;
        self.spare.retain(|t| {
            if stamp.saturating_sub(t.last_used) >= grace_frames {
                return false;
            }
            let b = Renderer::target_bytes(t);
            let keep = b <= max_bytes;
            if keep {
                bytes += b;
            }
            keep
        });
        while bytes > max_bytes || self.spare.len() > max_targets {
            let oldest = self
                .spare
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| (t.last_used, std::cmp::Reverse(t.slab_slot.index())))
                .expect("non-empty spare pool while over cap")
                .0;
            bytes -= Renderer::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    /// Reassigns any parked spare target holding a high slab slot into a strictly lower free slot
    /// when `LayerSlabs` exceeds `INITIAL_CAPACITY`, returning `true` if any spare moved (with its
    /// `slab_gen` invalidated so `rebind_stale_slab_targets` refreshes its `base` bind group).
    pub(crate) fn compact_spare_slots(&mut self) -> bool {
        if self.spare.is_empty() || !self.slabs.capacity_exceeds_initial() {
            return false;
        }
        let stale_gen = self.slabs.generation().wrapping_sub(1);
        let mut moved = false;
        for t in &mut self.spare {
            if self.slabs.try_lower_slot(&mut t.slab_slot) {
                t.slab_gen = stale_gen;
                moved = true;
            }
        }
        moved
    }
}
