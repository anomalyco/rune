//! Block digests that let `CullScratch` skip or patch unchanged cached units.

use super::bounds::is_plain_inline_layer;
use super::{Instance, Kind};
use crate::{MAX_SPATIAL_NODES, SpatialNode};

/// 128-bit digest of the `Instance` fields affecting `units_into` (`rect`, `params`, `uv`, `clip`,
/// plus `fill`, `border`, and `is_plain_inline_layer` classification on actual `Kind::Layer`
/// markers). Four independent `u64` lanes avoid serial loop-carried dependencies and are folded
/// once at block end; colour, radii, or fade edits on ordinary instances (even inside a layer
/// block) leave the digest unchanged.
pub(super) fn hash_block_geom(block: &[Instance], has_layer: bool) -> [u64; 2] {
    const K: [u64; 4] = [0x9E37_79B9_7F4A_7C15, 0xBF58_476D_1CE4_E5B9, 0x94D0_49BB_1331_11EB, 0xA076_1D64_78BD_642F];
    let mix = |mut x: u64, k: u64| { x = x.wrapping_mul(k); x ^ (x >> 31) };
    let lane = |h: &mut u64, q: [f32; 4], k: u64| {
        let a = u64::from(q[0].to_bits()) | (u64::from(q[1].to_bits()) << 32);
        let b = u64::from(q[2].to_bits()) | (u64::from(q[3].to_bits()) << 32);
        *h = (*h ^ a).wrapping_mul(k).rotate_left(27).wrapping_add(b);
    };
    let len = block.len() as u64;
    let (mut h0, mut h1) = (len.wrapping_mul(K[0]) ^ 0x243F_6A88_85A3_08D3, len.wrapping_mul(K[1]) ^ 0x1319_8A2E_0370_7344);
    let (mut h2, mut h3) = (len.wrapping_mul(K[2]) ^ 0xA409_3822_299F_31D0, len.wrapping_mul(K[3]) ^ 0x082E_FA98_EC4E_6C89);
    for inst in block {
        lane(&mut h0, inst.rect, K[0]);
        lane(&mut h1, inst.params, K[1]);
        lane(&mut h2, inst.uv, K[2]);
        lane(&mut h3, inst.clip, K[3]);
        if has_layer && inst.kind() == Some(Kind::Layer) {
            lane(&mut h0, inst.fill, K[2]);
            lane(&mut h1, inst.border, K[3]);
            h2 = mix(h2 ^ u64::from(is_plain_inline_layer(inst)), K[0]);
        }
    }
    let a = mix(h0 ^ h2.rotate_left(17), K[0]) ^ mix(h1.rotate_left(29) ^ h3, K[1]);
    let b = mix(h1 ^ h3.rotate_left(23), K[2]) ^ mix(h2.rotate_left(31) ^ h0, K[3]);
    [mix(a ^ b.rotate_left(29), K[2]), mix(b ^ a.rotate_left(33), K[3])]
}

/// Non-zero 64-bit digest of every `Kind::Layer` / `Kind::LayerEnd` marker in `block`
/// (index, kind, and for `Kind::Layer`, `is_plain_inline_layer` plus
/// `rect`/`params`/`uv`/`clip`/`fill`/`border`). Returns `0` when `block` contains no layer markers.
pub(super) fn hash_block_layers(block: &[Instance]) -> u64 {
    const K: [u64; 3] = [0x9E37_79B9_7F4A_7C15, 0xBF58_476D_1CE4_E5B9, 0x94D0_49BB_1331_11EB];
    let mix = |mut x: u64, k: u64| { x = x.wrapping_mul(k); x ^ (x >> 31) };
    let lane = |h: &mut u64, q: [f32; 4], k: u64| {
        let a = u64::from(q[0].to_bits()) | (u64::from(q[1].to_bits()) << 32);
        let b = u64::from(q[2].to_bits()) | (u64::from(q[3].to_bits()) << 32);
        *h = (*h ^ a).wrapping_mul(k).rotate_left(27).wrapping_add(b);
    };
    let (mut found, mut h) = (false, 0x243F_6A88_85A3_08D3u64);
    for (k, inst) in block.iter().enumerate() {
        match inst.kind() {
            Some(Kind::Layer) => {
                found = true;
                let tag = ((k as u64) << 2) | (u64::from(is_plain_inline_layer(inst)) << 1) | 1;
                h = mix(h ^ tag, K[0]);
                lane(&mut h, inst.rect, K[0]); lane(&mut h, inst.params, K[1]); lane(&mut h, inst.uv, K[2]);
                lane(&mut h, inst.clip, K[0]); lane(&mut h, inst.fill, K[1]); lane(&mut h, inst.border, K[2]);
            }
            Some(Kind::LayerEnd) => { found = true; h = mix(h ^ ((k as u64) << 2), K[1]); }
            _ => {}
        }
    }
    if !found { 0 } else { mix(h, K[2]) | 1 }
}

/// Returns a 128-bit digest of the active `1..len.min(MAX_SPATIAL_NODES)` [`SpatialNode`] slots
/// (covering all 48 bytes of each active slot, including `offset`, `opacity`, `meta`, `clip`, and
/// all four `fade` words, plus active length), or `None` when no non-identity slot is active
/// (`nodes.len() <= 1`, matching `base_vs` and `Uploads::active_spatial_nodes` where slot `0` and
/// slots `>= len` are always `IDENTITY`).
pub(super) fn hash_spatial_nodes(nodes: &[SpatialNode]) -> Option<[u64; 2]> {
    if nodes.len() <= 1 {
        return None;
    }
    const K: [u64; 4] = [0x9E37_79B9_7F4A_7C15, 0xBF58_476D_1CE4_E5B9, 0x94D0_49BB_1331_11EB, 0xA076_1D64_78BD_642F];
    let mix = |mut x: u64, k: u64| { x = x.wrapping_mul(k); x ^ (x >> 31) };
    let active = &nodes[1..nodes.len().min(MAX_SPATIAL_NODES)];
    let len = active.len() as u64;
    let mut h0 = len.wrapping_mul(K[0]) ^ 0x243F_6A88_85A3_08D3;
    let mut h1 = len.wrapping_mul(K[1]) ^ 0x1319_8A2E_0370_7344;
    for sn in active {
        let w0 = u64::from(sn.offset[0].to_bits()) | (u64::from(sn.offset[1].to_bits()) << 32);
        let w1 = u64::from(sn.opacity.to_bits()) | (u64::from(sn.meta) << 32);
        let w2 = u64::from(sn.clip[0].to_bits()) | (u64::from(sn.clip[1].to_bits()) << 32);
        let w3 = u64::from(sn.clip[2].to_bits()) | (u64::from(sn.clip[3].to_bits()) << 32);
        let w4 = u64::from(sn.fade[0]) | (u64::from(sn.fade[1]) << 32);
        let w5 = u64::from(sn.fade[2]) | (u64::from(sn.fade[3]) << 32);
        h0 = (h0 ^ w0).wrapping_mul(K[0]).rotate_left(27).wrapping_add(w1);
        h1 = (h1 ^ w2).wrapping_mul(K[1]).rotate_left(31).wrapping_add(w3);
        h0 = (h0 ^ w4).wrapping_mul(K[2]).rotate_left(29).wrapping_add(w5);
    }
    let a = mix(h0 ^ h1.rotate_left(17), K[2]);
    let b = mix(h1 ^ h0.rotate_left(23), K[3]);
    Some([mix(a ^ b.rotate_left(29), K[0]), mix(b ^ a.rotate_left(33), K[1])])
}
