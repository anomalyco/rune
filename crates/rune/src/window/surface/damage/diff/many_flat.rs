//! Pre-`MANY` top-K resizing opaque `Kind::Rect` extraction for [`super::primitive_clusters`].
//!
//! When instance diffing bails out on `> MANY` changes (such as a resizing workspace panel while
//! `> 1,024` glyphs shift), this module extracts up to [`MAX_SYM_HOLES`] large (`>= 4,096 px²`),
//! unique-style, order-preserving resizing opaque `Kind::Rect` pairs when `middle_layers_safe`
//! holds, so the clusterer emits only their thin exterior strips and preserves their interiors.

#![forbid(unsafe_code)]

use crate::render::{INSTANCE_WORDS, Instance, Kind};

use super::flat_rect::{
    MAX_SYM_HOLES, is_flat_opaque_rect, middle_layers_safe, same_flat_rect_style,
    shared_opaque_interior,
};
use super::{area_u64, bounds};

/// Minimum shared opaque interior area (`px²`) to extract a resizing `Kind::Rect` on `> MANY` paths.
const MIN_MANY_SYM_AREA: u64 = 4_096;

/// Stack cap on distinct large opaque `Kind::Rect` styles scanned per side on `> MANY` paths.
const MAX_MANY_STYLE_CANDS: usize = 32;

/// Order-preserving large resizing opaque `Kind::Rect` pair extracted on `> MANY` / reordered paths.
#[derive(Clone, Copy, Debug)]
pub(in crate::window::surface::damage) struct ManySymPair {
    pub old_idx: usize,
    pub new_idx: usize,
    pub inter: [u32; 4],
    pub identical: bool,
}

#[inline]
fn hash_flat_style_words(inst: &Instance) -> u64 {
    let words: &[u32; INSTANCE_WORDS] = bytemuck::cast_ref(inst);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &w in &words[4..] {
        h = (h ^ u64::from(w)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Checks [`middle_layers_safe`] without a `HashMap` by verifying the `Kind::Layer | Kind::LayerEnd`
/// subsequence in `old_mid` and `new_mid` is element-for-element byte-identical and safe.
fn middle_layers_identical_safe(
    prefix: &[Instance],
    old_mid: &[Instance],
    new_mid: &[Instance],
) -> bool {
    let mut new_layers = new_mid
        .iter()
        .filter(|i| matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)));
    for inst in old_mid {
        if !matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            continue;
        }
        let Some(other) = new_layers.next() else {
            return false;
        };
        if bytemuck::bytes_of(inst) != bytemuck::bytes_of(other) {
            return false;
        }
    }
    if new_layers.next().is_some() {
        return false;
    }
    middle_layers_safe(prefix, old_mid, new_mid, true)
}

#[derive(Clone, Copy)]
struct ManyStyleCand {
    style_hash: u64,
    idx: usize,
    layer_seq: u32,
    count: u32,
    area: u64,
}

#[inline]
fn bloom_masks(h: u64) -> (u64, u64) {
    let b0 = (1u64 << (h & 63)) | (1u64 << ((h >> 6) & 63));
    let b1 = (1u64 << ((h >> 12) & 63)) | (1u64 << ((h >> 18) & 63));
    (b0, b1)
}

fn collect_many_style_cands(
    mid: &[Instance],
    size: (u32, u32),
    out: &mut [ManyStyleCand; MAX_MANY_STYLE_CANDS],
) -> usize {
    let mut len = 0usize;
    let mut layer_seq = 0u32;
    let mut evicted = [0u64; 2];
    for (idx, inst) in mid.iter().enumerate() {
        if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            layer_seq = layer_seq.wrapping_add(1);
            continue;
        }
        if !is_flat_opaque_rect(inst) {
            continue;
        }
        let Some(b) = bounds(inst, size) else {
            continue;
        };
        let area = area_u64(b);
        if area < MIN_MANY_SYM_AREA {
            continue;
        }
        let sh = hash_flat_style_words(inst);
        if let Some(slot) = out[..len].iter_mut().find(|c| c.style_hash == sh) {
            slot.count = slot.count.saturating_add(1);
            continue;
        }
        let (b0, b1) = bloom_masks(sh);
        let seen_evicted = (evicted[0] & b0) == b0 && (evicted[1] & b1) == b1;
        let cand = ManyStyleCand {
            style_hash: sh,
            idx,
            layer_seq,
            count: if seen_evicted { 2 } else { 1 },
            area,
        };
        if len < MAX_MANY_STYLE_CANDS {
            out[len] = cand;
            len += 1;
        } else if let Some((min_i, min_c)) =
            out[..len].iter().enumerate().min_by_key(|&(_, c)| c.area)
        {
            if area > min_c.area {
                let (e0, e1) = bloom_masks(min_c.style_hash);
                evicted[0] |= e0;
                evicted[1] |= e1;
                out[min_i] = cand;
            } else {
                evicted[0] |= b0;
                evicted[1] |= b1;
            }
        }
    }
    len
}

/// Extracts up to [`MAX_SYM_HOLES`] large (`>= 4,096 px²`), unique-style, order-preserving resizing
/// opaque `Kind::Rect` pairs before `> MANY` / reordered clustering when [`middle_layers_safe`]
/// holds, writing pairs sorted by ascending `(old_idx, new_idx)` into `out`.
pub(in crate::window::surface::damage) fn extract_many_sym_pairs(
    prefix: &[Instance],
    old_mid: &[Instance],
    new_mid: &[Instance],
    size: (u32, u32),
    out: &mut [Option<ManySymPair>; MAX_SYM_HOLES],
) -> usize {
    if size.0 == 0 || size.1 == 0 || !middle_layers_identical_safe(prefix, old_mid, new_mid) {
        return 0;
    }
    let zero = ManyStyleCand {
        style_hash: 0,
        idx: 0,
        layer_seq: 0,
        count: 0,
        area: 0,
    };
    let mut old_cands = [zero; MAX_MANY_STYLE_CANDS];
    let old_n = collect_many_style_cands(old_mid, size, &mut old_cands);
    if old_n == 0 {
        return 0;
    }
    let mut new_cands = [zero; MAX_MANY_STYLE_CANDS];
    let new_n = collect_many_style_cands(new_mid, size, &mut new_cands);
    if new_n == 0 {
        return 0;
    }
    let same_len = old_mid.len() == new_mid.len();
    let empty = (
        ManySymPair {
            old_idx: 0,
            new_idx: 0,
            inter: [0; 4],
            identical: false,
        },
        0u64,
    );
    let mut matched = [empty; MAX_MANY_STYLE_CANDS];
    let mut m_len = 0usize;
    for oc in &old_cands[..old_n] {
        if oc.count != 1 {
            continue;
        }
        let Some(nc) = new_cands[..new_n]
            .iter()
            .find(|c| c.style_hash == oc.style_hash && c.count == 1 && c.layer_seq == oc.layer_seq)
        else {
            continue;
        };
        let (o_inst, n_inst) = (&old_mid[oc.idx], &new_mid[nc.idx]);
        if !same_flat_rect_style(o_inst, n_inst) {
            continue;
        }
        let identical = bytemuck::bytes_of(o_inst) == bytemuck::bytes_of(n_inst);
        if identical && same_len && oc.idx == nc.idx {
            continue;
        }
        let Some(inter) = shared_opaque_interior(o_inst, n_inst, size) else {
            continue;
        };
        let inter_area = area_u64(inter);
        if inter_area < MIN_MANY_SYM_AREA {
            continue;
        }
        matched[m_len] = (
            ManySymPair {
                old_idx: oc.idx,
                new_idx: nc.idx,
                inter,
                identical,
            },
            inter_area,
        );
        m_len += 1;
    }
    if m_len == 0 {
        return 0;
    }
    rune_core::sort::small_sort_unstable_by(&mut matched[..m_len], |a, b| {
        (b.1, a.0.old_idx, a.0.new_idx) < (a.1, b.0.old_idx, b.0.new_idx)
    });
    let mut chosen = [empty.0; MAX_SYM_HOLES];
    let mut k = 0usize;
    for &(pair, _) in &matched[..m_len] {
        if k >= MAX_SYM_HOLES {
            break;
        }
        let consistent = chosen[..k].iter().all(|p| {
            (pair.old_idx < p.old_idx && pair.new_idx < p.new_idx)
                || (pair.old_idx > p.old_idx && pair.new_idx > p.new_idx)
        });
        if consistent {
            chosen[k] = pair;
            k += 1;
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut chosen[..k], |a, b| a.old_idx < b.old_idx);
    for (dst, &src) in out[..k].iter_mut().zip(&chosen[..k]) {
        *dst = Some(src);
    }
    k
}
