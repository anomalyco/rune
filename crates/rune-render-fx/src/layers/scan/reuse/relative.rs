//! Origin-relative 128-bit content fingerprinting for translating uncached isolated layers.

use std::hash::Hasher;

use crate::hash_bits;
use crate::{Instance, NO_CLIP};

/// Zero-allocation 128-bit hasher feeding [`hash_bits::mix_words`].
struct DualHasher {
    h1: u64,
    h2: u64,
}

impl Default for DualHasher {
    #[inline]
    fn default() -> Self {
        Self {
            h1: 0xcbf2_9ce4_8422_2325,
            h2: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl Hasher for DualHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.h1
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(4);
        for chunk in &mut chunks {
            let w = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            hash_bits::mix_words(&mut self.h1, &mut self.h2, &[w]);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut buf = [0u8; 4];
            buf[..rem.len()].copy_from_slice(rem);
            hash_bits::mix_words(
                &mut self.h1,
                &mut self.h2,
                &[u32::from_le_bytes(buf), rem.len() as u32],
            );
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        hash_bits::mix_words(&mut self.h1, &mut self.h2, &[i]);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        let u = i as u64;
        hash_bits::mix_words(&mut self.h1, &mut self.h2, &[u as u32, (u >> 32) as u32]);
    }
}

/// Hashes `slice` relative to the integer device-pixel layer origin `rect[0..2]` using
/// [`Instance::hash_relative`].
///
/// Unfaded hard clips that strictly enclose `rect` with a 1 px antialiasing margin are normalized
/// to [`NO_CLIP`] so layers translating inside a stationary viewport clip keep reusing their
/// offscreen texture until they approach a clip edge.
pub(super) fn hash_instances_relative(slice: &[Instance], rect: [f32; 4]) -> (u64, u64) {
    let origin = [rect[0], rect[1]];
    let (rx0, ry0) = (rect[0] - 1.0, rect[1] - 1.0);
    let (rx1, ry1) = (rect[0] + rect[2] + 1.0, rect[1] + rect[3] + 1.0);
    let mut h = DualHasher::default();
    for inst in slice {
        if inst.fade == [0; 4]
            && inst.clip != NO_CLIP
            && inst.clip[0] <= rx0
            && inst.clip[1] <= ry0
            && inst.clip[2] >= rx1
            && inst.clip[3] >= ry1
        {
            let mut norm = *inst;
            norm.clip = NO_CLIP;
            norm.hash_relative(origin, &mut h);
        } else {
            inst.hash_relative(origin, &mut h);
        }
    }
    (h.h1, h.h2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;

    fn card(x: f32, y: f32, clip: [f32; 4], fill: [f32; 4]) -> Instance {
        Instance {
            rect: [x + 4.0, y + 4.0, 40.0, 24.0],
            fill,
            params: [0.0, crate::KIND_RECT, 0.0, 1.0],
            clip,
            ..Zeroable::zeroed()
        }
    }

    #[test]
    fn relative_hash_is_invariant_under_integer_translation_and_enclosing_hard_clip() {
        let vp = [0.0, 0.0, 800.0, 600.0];
        let r0 = [20.0, 30.0, 48.0, 32.0];
        let r1 = [140.0, 210.0, 48.0, 32.0];
        let h_unclipped_0 = hash_instances_relative(&[card(20.0, 30.0, NO_CLIP, [1.0; 4])], r0);
        let h_unclipped_1 = hash_instances_relative(&[card(140.0, 210.0, NO_CLIP, [1.0; 4])], r1);
        assert_eq!(h_unclipped_0, h_unclipped_1);

        let h_vp_0 = hash_instances_relative(&[card(20.0, 30.0, vp, [1.0; 4])], r0);
        let h_vp_1 = hash_instances_relative(&[card(140.0, 210.0, vp, [1.0; 4])], r1);
        assert_eq!(h_vp_0, h_vp_1);
        assert_eq!(h_vp_0, h_unclipped_0);

        // Crossing a clip edge or changing colour invalidates the hash.
        let r_edge = [0.0, 30.0, 48.0, 32.0];
        let h_edge = hash_instances_relative(&[card(0.0, 30.0, vp, [1.0; 4])], r_edge);
        assert_ne!(h_edge, h_vp_0);
        let h_color = hash_instances_relative(&[card(20.0, 30.0, NO_CLIP, [0.5, 1.0, 1.0, 1.0])], r0);
        assert_ne!(h_color, h_unclipped_0);
    }
}
