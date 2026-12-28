//! RFC 8878 entropy encoding helpers: FSE count normalization and header serialization
//! (section 4.1.1), custom sequence FSE table selection, and canonical length-limited Huffman
//! literal compression with direct 4-bit or FSE-compressed weights (section 4.2.1).

use alloc::vec::Vec;

use crate::fse::{FseEncTable, MAX_FSE_LOG, RevBitWriter};
use crate::huffman::MAX_HUFF_BITS;

const MIN_FSE_LOG: u8 = 5;
const MAX_FSE_WEIGHT_LOG: u8 = 6;
const MAX_HUFF_DIRECT_WEIGHTS: usize = 128;
const MIN_HUFF_LITERALS: usize = 64;
const HUFF_KRAFT_TARGET: u32 = 1 << MAX_HUFF_BITS;

/// Chooses an FSE accuracy log in `5..=max_log` large enough to hold `non_zero` distinct symbols
/// without spending excessive header bytes on short symbol streams.
pub(crate) fn choose_fse_log(total: u32, non_zero: usize, max_log: u8) -> Option<u8> {
    if non_zero < 2 || total < 2 || max_log < MIN_FSE_LOG || max_log > MAX_FSE_LOG {
        return None;
    }
    let mut min_log = MIN_FSE_LOG;
    while (1usize << min_log) < non_zero {
        min_log += 1;
        if min_log > max_log {
            return None;
        }
    }
    let src_log = total.ilog2().saturating_sub(2) as u8;
    Some(src_log.clamp(min_log, max_log))
}

/// Normalizes `counts[..=max_sym]` into RFC 8878 FSE probabilities summing (with `-1` counted as
/// `1`) to `1 << table_log`. Returns `false` when fewer than 2 symbols are present or the table
/// cannot represent every active symbol.
pub(crate) fn normalize_counts(
    counts: &[u32],
    max_sym: usize,
    table_log: u8,
    out: &mut [i16],
) -> bool {
    if max_sym >= counts.len()
        || max_sym >= out.len()
        || !(MIN_FSE_LOG..=MAX_FSE_LOG).contains(&table_log)
    {
        return false;
    }
    out[..=max_sym].fill(0);
    let table_size = 1i32 << table_log;
    let mut total = 0u64;
    let mut non_zero = 0usize;
    let mut largest_sym = 0usize;
    let mut largest_cnt = 0u32;
    for (s, &c) in counts[..=max_sym].iter().enumerate() {
        if c > 0 {
            total += u64::from(c);
            non_zero += 1;
            if c > largest_cnt {
                largest_cnt = c;
                largest_sym = s;
            }
        }
    }
    if non_zero < 2 || non_zero > table_size as usize || total == 0 {
        return false;
    }
    if non_zero == table_size as usize {
        for (s, &c) in counts[..=max_sym].iter().enumerate() {
            if c > 0 {
                out[s] = 1;
            }
        }
        return true;
    }

    let low_thresh = (total - 1) >> table_log;
    let mut low_count = 0i32;
    let mut low_total = 0u64;
    for (s, &c) in counts[..=max_sym].iter().enumerate() {
        if c > 0 && u64::from(c) <= low_thresh {
            out[s] = -1;
            low_count += 1;
            low_total += u64::from(c);
        }
    }
    let rem_table = table_size - low_count;
    let rem_total = total - low_total;
    if rem_table <= 0 || rem_total == 0 {
        return false;
    }

    let mut used = low_count;
    for (s, &c) in counts[..=max_sym].iter().enumerate() {
        if c > 0 && out[s] == 0 {
            let scaled = ((u64::from(c) * (rem_table as u64)) / rem_total).max(1) as i32;
            let p = scaled.min(table_size - 1);
            out[s] = p as i16;
            used += p;
        }
    }

    if used < table_size {
        let mut add = table_size - used;
        // Distribute leftover slots by largest fractional remainder, then to the most frequent symbol.
        while add > 0 {
            let mut best_s = largest_sym;
            let mut best_rem = 0u128;
            let mut found = false;
            for (s, &c) in counts[..=max_sym].iter().enumerate() {
                if out[s] <= 0 {
                    continue;
                }
                let ideal = u128::from(c) * (rem_table as u128);
                let cur = (out[s] as u128) * u128::from(rem_total);
                if ideal > cur && (ideal - cur) > best_rem {
                    best_rem = ideal - cur;
                    best_s = s;
                    found = true;
                }
            }
            if !found {
                if out[largest_sym] <= 0 {
                    return false;
                }
                out[largest_sym] += add as i16;
                break;
            }
            out[best_s] += 1;
            add -= 1;
        }
    } else {
        while used > table_size {
            let mut best_s = None;
            let mut best_p = 1i16;
            for (s, &p) in out[..=max_sym].iter().enumerate() {
                if p > best_p {
                    best_p = p;
                    best_s = Some(s);
                }
            }
            let Some(s) = best_s else {
                return false;
            };
            out[s] -= 1;
            used -= 1;
        }
    }
    true
}

/// Writes an RFC 8878 section 4.1.1 normalized FSE probability header (LSB-first, byte-padded).
pub(crate) fn write_fse_header(probs: &[i16], accuracy_log: u8, out: &mut Vec<u8>) {
    let mut acc = 0u64;
    let mut bits = 0u32;
    let mut push_bits = |val: u32, n: u8, dst: &mut Vec<u8>| {
        if n == 0 {
            return;
        }
        let mask = (1u64 << n) - 1;
        acc |= (u64::from(val) & mask) << bits;
        bits += u32::from(n);
        while bits >= 8 {
            dst.push(acc as u8);
            acc >>= 8;
            bits -= 8;
        }
    };

    push_bits(u32::from(accuracy_log - MIN_FSE_LOG), 4, out);
    let mut remaining = (1i32 << accuracy_log) + 1;
    let mut threshold = 1i32 << accuracy_log;
    let mut nb_bits = accuracy_log + 1;
    let mut idx = 0usize;
    let mut prev_zero = false;

    while remaining > 1 && idx < probs.len() {
        if prev_zero {
            let mut zeros = 0usize;
            while idx < probs.len() && probs[idx] == 0 {
                zeros += 1;
                idx += 1;
            }
            while zeros >= 3 {
                push_bits(3, 2, out);
                zeros -= 3;
            }
            push_bits(zeros as u32, 2, out);
            if idx >= probs.len() {
                break;
            }
        }
        let prob = i32::from(probs[idx]);
        idx += 1;
        let value = prob + 1;
        let small = 2 * threshold - 1 - remaining;
        if value < small {
            push_bits(value as u32, nb_bits - 1, out);
        } else if value < threshold {
            push_bits(value as u32, nb_bits, out);
        } else {
            push_bits((value + small) as u32, nb_bits, out);
        }
        remaining -= if prob == -1 { 1 } else { prob };
        prev_zero = prob == 0;
        while remaining < threshold && nb_bits > 1 {
            nb_bits -= 1;
            threshold >>= 1;
        }
    }
    if bits > 0 {
        out.push(acc as u8);
    }
}

/// Estimates the bit cost of encoding `counts[..=max_sym]` with `probs` (in 1/8-bit units).
pub(crate) fn estimate_fse_cost_eighths(
    counts: &[u32],
    max_sym: usize,
    probs: &[i16],
    accuracy_log: u8,
) -> u64 {
    let log8 = u64::from(accuracy_log) * 8;
    let mut cost = 0u64;
    for (s, &c) in counts[..=max_sym].iter().enumerate() {
        if c == 0 {
            continue;
        }
        let p = probs.get(s).copied().unwrap_or(0);
        let norm = if p <= 0 { 1u32 } else { p as u32 };
        let hb = norm.ilog2();
        // Linear interpolation between `2^hb` and `2^(hb + 1)` in 1/8-bit units.
        let frac = ((norm - (1u32 << hb)) * 8) >> hb;
        let sym_cost = log8.saturating_sub(u64::from(hb) * 8 + u64::from(frac));
        cost += u64::from(c) * sym_cost;
    }
    cost
}

/// Builds a custom FSE encoding table and serialized header for `counts[..=max_sym]` when it
/// strictly beats the predefined distribution (including header overhead).
pub(crate) fn try_build_custom_fse(
    counts: &[u32],
    max_sym: usize,
    total: u32,
    non_zero: usize,
    max_log: u8,
    predef_probs: &[i16],
    predef_log: u8,
) -> Option<(FseEncTable, Vec<u8>)> {
    let table_log = choose_fse_log(total, non_zero, max_log)?;
    let mut probs = [0i16; 64];
    if !normalize_counts(counts, max_sym, table_log, &mut probs) {
        return None;
    }
    let mut header = Vec::with_capacity(32);
    write_fse_header(&probs[..=max_sym], table_log, &mut header);
    let predef_cost = estimate_fse_cost_eighths(counts, max_sym, predef_probs, predef_log);
    let custom_cost = estimate_fse_cost_eighths(counts, max_sym, &probs[..=max_sym], table_log)
        + (header.len() as u64) * 64
        + u64::from(table_log) * 8;
    if custom_cost + 64 >= predef_cost {
        return None;
    }
    let table = FseEncTable::from_probs(&probs[..=max_sym], table_log).ok()?;
    Some((table, header))
}

/// Computes canonical RFC 8878 Huffman weights (code lengths `<= 11` bits) for `counts`.
/// Returns `(weights, max_sym, max_bits)` where `max_sym >= 1` is the highest active symbol.
fn build_huffman_weights(counts: &[u32; 256]) -> Option<([u8; 256], usize, u8)> {
    let mut active = [(0u32, 0u8); 256];
    let mut n = 0usize;
    for (sym, &c) in counts.iter().enumerate() {
        if c > 0 {
            active[n] = (c, sym as u8);
            n += 1;
        }
    }
    if n < 2 {
        return None;
    }
    active[..n].sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut freq = [0u64; 512];
    let mut parent = [0u16; 512];
    for i in 0..n {
        freq[i] = u64::from(active[i].0);
    }
    let mut leaf = 0usize;
    let mut intern = n;
    for next_node in n..(2 * n - 1) {
        let a = if leaf < n && (intern == next_node || freq[leaf] <= freq[intern]) {
            let r = leaf;
            leaf += 1;
            r
        } else {
            let r = intern;
            intern += 1;
            r
        };
        let b = if leaf < n && (intern == next_node || freq[leaf] <= freq[intern]) {
            let r = leaf;
            leaf += 1;
            r
        } else {
            let r = intern;
            intern += 1;
            r
        };
        freq[next_node] = freq[a] + freq[b];
        parent[a] = next_node as u16;
        parent[b] = next_node as u16;
    }

    let root = 2 * n - 2;
    let mut depth = [0u16; 512];
    for i in (0..root).rev() {
        depth[i] = depth[usize::from(parent[i])] + 1;
    }

    let max_limit = usize::from(MAX_HUFF_BITS);
    let mut bl_count = [0usize; 12];
    let mut kraft = 0u32;
    for &d_raw in &depth[..n] {
        let d = usize::from(d_raw).clamp(1, max_limit);
        bl_count[d] += 1;
        kraft += 1u32 << (max_limit - d);
    }

    // Redistribute Kraft overflow when the unconstrained tree exceeded 11 bits.
    while kraft > HUFF_KRAFT_TARGET {
        let d = (1..max_limit).rev().find(|&d| bl_count[d] > 0)?;
        bl_count[d] -= 1;
        bl_count[d + 1] += 1;
        kraft -= 1u32 << (max_limit - 1 - d);
    }
    while kraft < HUFF_KRAFT_TARGET {
        let surplus = HUFF_KRAFT_TARGET - kraft;
        let d = (2..=max_limit)
            .find(|&d| bl_count[d] > 0 && (1u32 << (max_limit - d)) <= surplus)?;
        bl_count[d] -= 1;
        bl_count[d - 1] += 1;
        kraft += 1u32 << (max_limit - d);
    }

    let max_bits = (1..=max_limit).rev().find(|&d| bl_count[d] > 0)?;
    if bl_count[max_bits] < 2 || (bl_count[max_bits] & 1) != 0 {
        return None;
    }

    // Assign shortest code lengths to the most frequent symbols.
    let mut weights = [0u8; 256];
    let mut max_sym = 0usize;
    let mut cur_len = 1usize;
    let mut rem_at_len = bl_count[1];
    for &(_, sym) in active[..n].iter().rev() {
        while rem_at_len == 0 {
            cur_len += 1;
            rem_at_len = bl_count[cur_len];
        }
        let s = usize::from(sym);
        weights[s] = (max_bits + 1 - cur_len) as u8;
        if s > max_sym {
            max_sym = s;
        }
        rem_at_len -= 1;
    }
    if max_sym == 0 || weights[max_sym] == 0 {
        return None;
    }
    Some((weights, max_sym, max_bits as u8))
}

/// Builds canonical `(code, nb_bits)` pairs matching `HuffTable::build_from_weights`.
fn build_huffman_codes(weights: &[u8; 256], max_sym: usize, max_bits: u8) -> [(u16, u8); 256] {
    let mut rank_count = [0usize; 12];
    for &w in &weights[..=max_sym] {
        rank_count[usize::from(w)] += 1;
    }
    let mut rank_idx = [0usize; 12];
    let mut idx = 0usize;
    for w in 1..=usize::from(max_bits) {
        rank_idx[w] = idx;
        idx += rank_count[w] << (w - 1);
    }
    let mut codes = [(0u16, 0u8); 256];
    for (sym, &w) in weights[..=max_sym].iter().enumerate() {
        if w == 0 {
            continue;
        }
        let nb = max_bits + 1 - w;
        let start = rank_idx[usize::from(w)];
        codes[sym] = ((start >> (w - 1)) as u16, nb);
        rank_idx[usize::from(w)] = start + (1usize << (w - 1));
    }
    codes
}

/// Encodes `explicit` Huffman weights (`1..=255` entries, values `0..=11`) with a 2-state
/// interleaved FSE bitstream (RFC 8878 section 4.2.1.2). Returns `true` if `1 <= len < 128`.
fn try_encode_weights_fse(explicit: &[u8], out: &mut Vec<u8>) -> bool {
    let len = explicit.len();
    if len < 2 {
        return false;
    }
    let mut counts = [0u32; 13];
    let mut max_w = 0usize;
    for &w in explicit {
        let wi = usize::from(w);
        if wi > usize::from(MAX_HUFF_BITS) {
            return false;
        }
        counts[wi] += 1;
        if wi > max_w {
            max_w = wi;
        }
    }
    let non_zero = counts[..=max_w].iter().filter(|&&c| c > 0).count();
    let Some(table_log) = choose_fse_log(len as u32, non_zero, MAX_FSE_WEIGHT_LOG) else {
        return false;
    };
    let mut probs = [0i16; 13];
    if !normalize_counts(&counts, max_w, table_log, &mut probs) {
        return false;
    }
    let Ok(enc) = FseEncTable::from_probs(&probs[..=max_w], table_log) else {
        return false;
    };

    out.clear();
    write_fse_header(&probs[..=max_w], table_log, out);
    if out.len() >= 127 {
        return false;
    }

    // `s1` handles even indices and `s2` handles odd indices. `init_state` selects the first
    // occurrence (`state == norm < table_size`), so its `nb_bits >= 1`, guaranteeing the decoder
    // hits `remaining < nb_bits` on `explicit[len - 2]`, emits `explicit[len - 1]`, and stops.
    let (mut s1, mut s2) = if len & 1 == 0 {
        (enc.init_state(explicit[len - 2]), enc.init_state(explicit[len - 1]))
    } else {
        (enc.init_state(explicit[len - 1]), enc.init_state(explicit[len - 2]))
    };
    let mut bw = RevBitWriter::new(out);
    for i in (0..(len - 2)).rev() {
        if i & 1 == 0 {
            let (ns, bits, nb) = enc.encode(s1, explicit[i]);
            s1 = ns;
            bw.write_bits(bits, nb);
        } else {
            let (ns, bits, nb) = enc.encode(s2, explicit[i]);
            s2 = ns;
            bw.write_bits(bits, nb);
        }
    }
    bw.write_bits(u32::from(s2), table_log);
    bw.write_bits(u32::from(s1), table_log);
    bw.finish();
    !out.is_empty() && out.len() < 128
}

/// Writes an RFC 8878 section 4.2.1 Huffman tree description for `explicit` (`weights[..max_sym]`).
fn write_huffman_tree(explicit: &[u8], fse_tmp: &mut Vec<u8>, out: &mut Vec<u8>) -> bool {
    let len = explicit.len();
    if len == 0 || len > 255 {
        return false;
    }
    let direct_bytes = len.div_ceil(2);
    if (len > MAX_HUFF_DIRECT_WEIGHTS || len >= 16)
        && try_encode_weights_fse(explicit, fse_tmp)
        && (len > MAX_HUFF_DIRECT_WEIGHTS || fse_tmp.len() < direct_bytes)
    {
        out.push(fse_tmp.len() as u8);
        out.extend_from_slice(fse_tmp);
        return true;
    }
    if len > MAX_HUFF_DIRECT_WEIGHTS {
        return false;
    }
    out.push((127 + len) as u8);
    let mut i = 0usize;
    while i < len {
        let hi = explicit[i] << 4;
        let lo = if i + 1 < len { explicit[i + 1] & 0x0F } else { 0 };
        out.push(hi | lo);
        i += 2;
    }
    true
}

fn encode_huff_stream(codes: &[(u16, u8); 256], syms: &[u8], out: &mut Vec<u8>) {
    let mut bw = RevBitWriter::new(out);
    for &s in syms.iter().rev() {
        let (code, nb) = codes[usize::from(s)];
        bw.write_bits(u32::from(code), nb);
    }
    bw.finish();
}

#[inline]
fn raw_literals_header_len(len: usize) -> usize {
    if len < 32 {
        1
    } else if len < 4096 {
        2
    } else {
        3
    }
}

/// Attempts to append an RFC 8878 Huffman-compressed literals section (`Literals_Block_Type = 2`)
/// to `out`. Returns `true` only when the compressed section is strictly smaller than raw literals;
/// otherwise leaves `out` untouched.
pub(crate) fn try_write_huffman_literals(
    literals: &[u8],
    payload: &mut Vec<u8>,
    fse_tmp: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> bool {
    let regen = literals.len();
    if !(MIN_HUFF_LITERALS..=131_072).contains(&regen) {
        return false;
    }
    let mut counts = [0u32; 256];
    for &b in literals {
        counts[usize::from(b)] += 1;
    }
    let Some((weights, max_sym, max_bits)) = build_huffman_weights(&counts) else {
        return false;
    };
    let codes = build_huffman_codes(&weights, max_sym, max_bits);

    let mut total_bits = 0usize;
    for (s, &c) in counts[..=max_sym].iter().enumerate() {
        if c > 0 {
            total_bits += (c as usize) * usize::from(codes[s].1);
        }
    }
    let raw_total = raw_literals_header_len(regen) + regen;
    if total_bits.div_ceil(8) + 8 >= raw_total {
        return false;
    }

    payload.clear();
    if !write_huffman_tree(&weights[..max_sym], fse_tmp, payload) {
        return false;
    }

    let single_stream = regen < 1024;
    if single_stream {
        encode_huff_stream(&codes, literals, payload);
        let comp = payload.len();
        if comp >= 1024 || 3 + comp >= raw_total {
            return false;
        }
        let v = 2u32 | ((regen as u32) << 4) | ((comp as u32) << 14);
        out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8]);
        out.extend_from_slice(payload);
        true
    } else {
        let jump_pos = payload.len();
        payload.extend_from_slice(&[0u8; 6]);
        let chunk = regen.div_ceil(4);
        let s0_start = payload.len();
        encode_huff_stream(&codes, &literals[..chunk], payload);
        let s1_start = payload.len();
        encode_huff_stream(&codes, &literals[chunk..chunk * 2], payload);
        let s2_start = payload.len();
        encode_huff_stream(&codes, &literals[chunk * 2..chunk * 3], payload);
        let s3_start = payload.len();
        encode_huff_stream(&codes, &literals[chunk * 3..], payload);

        let (Ok(l0), Ok(l1), Ok(l2)) = (
            u16::try_from(s1_start - s0_start),
            u16::try_from(s2_start - s1_start),
            u16::try_from(s3_start - s2_start),
        ) else {
            return false;
        };
        payload[jump_pos..jump_pos + 2].copy_from_slice(&l0.to_le_bytes());
        payload[jump_pos + 2..jump_pos + 4].copy_from_slice(&l1.to_le_bytes());
        payload[jump_pos + 4..jump_pos + 6].copy_from_slice(&l2.to_le_bytes());

        let comp = payload.len();
        if regen < 16_384 && comp < 16_384 {
            if 4 + comp >= raw_total {
                return false;
            }
            let v = 2u32 | (2u32 << 2) | ((regen as u32) << 4) | ((comp as u32) << 18);
            out.extend_from_slice(&v.to_le_bytes());
        } else if comp < (1 << 18) {
            if 5 + comp >= raw_total {
                return false;
            }
            let v = 2u64 | (3u64 << 2) | ((regen as u64) << 4) | ((comp as u64) << 22);
            out.extend_from_slice(&[
                v as u8,
                (v >> 8) as u8,
                (v >> 16) as u8,
                (v >> 24) as u8,
                (v >> 32) as u8,
            ]);
        } else {
            return false;
        }
        out.extend_from_slice(payload);
        true
    }
}
