//! Content-defined Gear-anchor `>= 1 MiB` identical-span skip for binary delta generation.
//!
//! Shift-invariant so large unchanged runtime bodies skip suffix sorting even when preceding
//! headers grow/shrink and trailing signatures change.

#![forbid(unsafe_code)]

use std::collections::HashMap;
#[cfg(feature = "fast-diff")]
use std::io;
use std::ops::Range;

#[cfg(feature = "fast-diff")]
use bidiff::{Control, DiffParams, Match, Translator, enc::Writer};
#[cfg(not(feature = "fast-diff"))]
use rune_patch::{Control, DiffParams, Match, PatchError, Translator, Writer};

#[cfg(feature = "fast-diff")]
type DiffError = io::Error;
#[cfg(not(feature = "fast-diff"))]
type DiffError = PatchError;

const MIN_SKIP_SPAN_BYTES: usize = 1024 * 1024;
const EXPAND_BLOCK_BYTES: usize = 64 * 1024;
const GEAR_ANCHOR_MASK: u64 = (1u64 << 16) - 1;
const ANCHOR_FINGERPRINT_LEN: usize = 64;
const IDENTICAL_MATCH_CHUNK_BYTES: usize = 1024 * 1024;
const MIN_BIDIFF_SEGMENT_BYTES: usize = 64;

const fn make_gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state: u64 = 0x243f_6a88_85a3_08d3;
    let mut i = 0usize;
    while i < 256 {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
}

static GEAR: [u64; 256] = make_gear_table();

#[derive(Clone, Copy, Debug)]
struct IdenticalSpan {
    old_start: usize,
    new_start: usize,
    len: usize,
}

pub(super) fn diff_file_bytes(
    old_bytes: &[u8],
    new_bytes: &[u8],
    out: &mut Vec<u8>,
    diff_params: &DiffParams,
) -> Result<(), DiffError> {
    let spans = find_identical_spans(old_bytes, new_bytes);
    if spans.is_empty() {
        #[cfg(feature = "fast-diff")]
        return bidiff::simple_diff_with_params(old_bytes, new_bytes, out, diff_params);
        #[cfg(not(feature = "fast-diff"))]
        return rune_patch::diff_into_with_params(old_bytes, new_bytes, diff_params, out);
    }
    let mut writer = Writer::new(out)?;
    let mut translator = Translator::new(old_bytes, new_bytes, |control| writer.write(control));
    let (mut emitted_any, mut old_cursor, mut new_cursor) = (false, 0usize, 0usize);
    for span in spans {
        emit_diff_segment(
            &mut translator,
            &mut emitted_any,
            old_bytes,
            new_bytes,
            old_cursor..span.old_start,
            new_cursor..span.new_start,
            diff_params,
        )?;
        emit_identical_span(
            &mut translator,
            &mut emitted_any,
            span.old_start,
            span.new_start,
            span.len,
        )?;
        old_cursor = span.old_start + span.len;
        new_cursor = span.new_start + span.len;
    }
    emit_diff_segment(
        &mut translator,
        &mut emitted_any,
        old_bytes,
        new_bytes,
        old_cursor..old_bytes.len(),
        new_cursor..new_bytes.len(),
        diff_params,
    )?;
    translator.close()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn find_identical_spans(old: &[u8], new: &[u8]) -> Vec<IdenticalSpan> {
    if old.len() < MIN_SKIP_SPAN_BYTES || new.len() < MIN_SKIP_SPAN_BYTES {
        return Vec::new();
    }
    let est_anchors = (old.len() >> 16).saturating_add(64);
    let mut old_anchors: HashMap<u64, Option<usize>> = HashMap::with_capacity(est_anchors);
    let mut fp: u64 = 0;
    let mut last_hash: Option<u64> = None;
    for (i, &b) in old.iter().enumerate() {
        fp = (fp << 1).wrapping_add(GEAR[usize::from(b)]);
        if i + 1 >= ANCHOR_FINGERPRINT_LEN && (fp & GEAR_ANCHOR_MASK) == 0 {
            let start = i + 1 - ANCHOR_FINGERPRINT_LEN;
            let h = fnv1a_64(&old[start..start + ANCHOR_FINGERPRINT_LEN]);
            if last_hash == Some(h) {
                old_anchors.insert(h, None);
                continue;
            }
            last_hash = Some(h);
            old_anchors
                .entry(h)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(start));
        }
    }
    let mut candidates: Vec<IdenticalSpan> = Vec::new();
    let mut new_min = 0usize;
    let mut j = 0usize;
    let mut warm_until = ANCHOR_FINGERPRINT_LEN - 1;
    fp = 0;
    while j < new.len() {
        fp = (fp << 1).wrapping_add(GEAR[usize::from(new[j])]);
        if j >= warm_until && (fp & GEAR_ANCHOR_MASK) == 0 {
            let new_anchor = j + 1 - ANCHOR_FINGERPRINT_LEN;
            let h = fnv1a_64(&new[new_anchor..new_anchor + ANCHOR_FINGERPRINT_LEN]);
            if let Some(&Some(old_anchor)) = old_anchors.get(&h)
                && old[old_anchor..old_anchor + ANCHOR_FINGERPRINT_LEN]
                    == new[new_anchor..new_anchor + ANCHOR_FINGERPRINT_LEN]
            {
                let (old_start, new_start) =
                    expand_backward(old, new, old_anchor, new_anchor, new_min);
                let (_, new_end) = expand_forward(
                    old,
                    new,
                    old_anchor + ANCHOR_FINGERPRINT_LEN,
                    new_anchor + ANCHOR_FINGERPRINT_LEN,
                );
                let len = new_end - new_start;
                if len >= MIN_SKIP_SPAN_BYTES {
                    candidates.push(IdenticalSpan {
                        old_start,
                        new_start,
                        len,
                    });
                    new_min = new_end;
                }
                j = new_end;
                fp = 0;
                warm_until = j.saturating_add(ANCHOR_FINGERPRINT_LEN - 1);
                continue;
            }
        }
        j += 1;
    }
    select_monotone_spans(candidates)
}

fn expand_backward(
    old: &[u8],
    new: &[u8],
    old_pos: usize,
    new_pos: usize,
    new_floor: usize,
) -> (usize, usize) {
    let max_back = old_pos.min(new_pos.saturating_sub(new_floor));
    let old_pre = &old[old_pos - max_back..old_pos];
    let new_pre = &new[new_pos - max_back..new_pos];
    let blocks = old_pre
        .rchunks_exact(EXPAND_BLOCK_BYTES)
        .zip(new_pre.rchunks_exact(EXPAND_BLOCK_BYTES));
    let matched = blocks.take_while(|(oc, nc)| oc == nc).count() * EXPAND_BLOCK_BYTES;
    let rem = max_back - matched;
    let tail_match = old_pre[..rem]
        .iter()
        .rev()
        .zip(new_pre[..rem].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let total = matched + tail_match;
    (old_pos - total, new_pos - total)
}

fn expand_forward(old: &[u8], new: &[u8], old_pos: usize, new_pos: usize) -> (usize, usize) {
    let max_fwd = old
        .len()
        .saturating_sub(old_pos)
        .min(new.len().saturating_sub(new_pos));
    let old_suf = &old[old_pos..old_pos + max_fwd];
    let new_suf = &new[new_pos..new_pos + max_fwd];
    let blocks = old_suf
        .chunks_exact(EXPAND_BLOCK_BYTES)
        .zip(new_suf.chunks_exact(EXPAND_BLOCK_BYTES));
    let matched = blocks.take_while(|(oc, nc)| oc == nc).count() * EXPAND_BLOCK_BYTES;
    let tail_match = old_suf[matched..]
        .iter()
        .zip(&new_suf[matched..])
        .take_while(|(a, b)| a == b)
        .count();
    let total = matched + tail_match;
    (old_pos + total, new_pos + total)
}

fn select_monotone_spans(candidates: Vec<IdenticalSpan>) -> Vec<IdenticalSpan> {
    let n = candidates.len();
    if n <= 1 {
        return candidates;
    }
    let mut best_weight = vec![0usize; n];
    let mut prev: Vec<Option<usize>> = vec![None; n];
    let mut best_end = 0usize;
    let mut best_end_w = 0usize;
    for (i, prev_slot) in prev.iter_mut().enumerate() {
        let (cand_head, cand_tail) = candidates.split_at(i);
        let Some(&cand_i) = cand_tail.first() else {
            break;
        };
        let (bw_head, bw_tail) = best_weight.split_at_mut(i);
        let Some(bw_slot) = bw_tail.first_mut() else {
            break;
        };
        let mut w = cand_i.len;
        let mut p = None;
        for (j, (&cand_j, &bw_j)) in cand_head.iter().zip(bw_head.iter()).enumerate() {
            if cand_j.old_start + cand_j.len <= cand_i.old_start {
                let cand_w = bw_j.saturating_add(cand_i.len);
                if cand_w > w {
                    w = cand_w;
                    p = Some(j);
                }
            }
        }
        *bw_slot = w;
        *prev_slot = p;
        if w > best_end_w {
            best_end_w = w;
            best_end = i;
        }
    }
    let mut chosen = Vec::new();
    let mut cur = Some(best_end);
    while let Some(idx) = cur {
        let (Some(&span), Some(&parent)) = (candidates.get(idx), prev.get(idx)) else {
            break;
        };
        chosen.push(span);
        cur = parent;
    }
    chosen.reverse();
    chosen
}

fn translate_match<F: FnMut(&Control<'_>) -> Result<(), DiffError>>(
    translator: &mut Translator<'_, F, DiffError>,
    emitted_any: &mut bool,
    m: Match,
) -> Result<(), DiffError> {
    *emitted_any = true;
    translator.translate(m)
}

fn ensure_zero_anchor<F: FnMut(&Control<'_>) -> Result<(), DiffError>>(
    translator: &mut Translator<'_, F, DiffError>,
    emitted_any: &mut bool,
    first_old_start: usize,
) -> Result<(), DiffError> {
    if !*emitted_any && first_old_start > 0 {
        translate_match(
            translator,
            emitted_any,
            Match {
                add_old_start: 0,
                add_new_start: 0,
                add_length: 0,
                copy_end: 0,
            },
        )?;
    }
    Ok(())
}

fn emit_identical_span<F: FnMut(&Control<'_>) -> Result<(), DiffError>>(
    translator: &mut Translator<'_, F, DiffError>,
    emitted_any: &mut bool,
    old_start: usize,
    new_start: usize,
    len: usize,
) -> Result<(), DiffError> {
    if len == 0 {
        return Ok(());
    }
    ensure_zero_anchor(translator, emitted_any, old_start)?;
    let mut off = 0usize;
    while off < len {
        let chunk = (len - off).min(IDENTICAL_MATCH_CHUNK_BYTES);
        let (add_old_start, add_new_start) = (old_start + off, new_start + off);
        translate_match(
            translator,
            emitted_any,
            Match {
                add_old_start,
                add_new_start,
                add_length: chunk,
                copy_end: add_new_start + chunk,
            },
        )?;
        off += chunk;
    }
    Ok(())
}

fn emit_diff_segment<F: FnMut(&Control<'_>) -> Result<(), DiffError>>(
    translator: &mut Translator<'_, F, DiffError>,
    emitted_any: &mut bool,
    old_bytes: &[u8],
    new_bytes: &[u8],
    old_range: Range<usize>,
    new_range: Range<usize>,
    diff_params: &DiffParams,
) -> Result<(), DiffError> {
    if new_range.is_empty() {
        return Ok(());
    }
    ensure_zero_anchor(translator, emitted_any, old_range.start)?;
    if old_range.is_empty()
        || old_range.len() < MIN_BIDIFF_SEGMENT_BYTES
        || new_range.len() < MIN_BIDIFF_SEGMENT_BYTES
    {
        let add_length = if old_range.len() == new_range.len() {
            new_range.len()
        } else {
            0
        };
        return translate_match(
            translator,
            emitted_any,
            Match {
                add_old_start: old_range.start,
                add_new_start: new_range.start,
                add_length,
                copy_end: new_range.end,
            },
        );
    }
    #[cfg(feature = "fast-diff")]
    let run_diff = bidiff::diff;
    #[cfg(not(feature = "fast-diff"))]
    let run_diff = rune_patch::diff_matches;
    run_diff(
        &old_bytes[old_range.clone()],
        &new_bytes[new_range.clone()],
        diff_params,
        |mut m: Match| {
            m.add_old_start += old_range.start;
            m.add_new_start += new_range.start;
            m.copy_end += new_range.start;
            translate_match(translator, emitted_any, m)
        },
    )
}
