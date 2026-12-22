use alloc::vec;
use alloc::vec::Vec;

use super::{
    Control, DiffParams, DirectTranslator, Match, PatchError, Translator, Writer,
    best_extension, best_overlap_split, count_matches_at_offset,
    diff, diff_into_with_params, diff_matches, diff_with_params, sub_bytes_into,
    swar_count_equal_bytes, swar_equal_mask, swar_wrapping_sub_bytes,
};
use crate::patch::{HEADER_LEN, MAGIC, VERSION, patch};
use crate::suffix::common_prefix_len;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for byte in &mut out {
            *byte = self.next_u64() as u8;
        }
        out
    }

    fn fill_masked(&mut self, len: usize, mask: u8) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for byte in &mut out {
            *byte = (self.next_u64() as u8) & mask;
        }
        out
    }
}

fn best_extension_fwd(a: &[u8], b: &[u8]) -> usize { best_extension(a, b, false) }
fn best_extension_bwd(a: &[u8], b: &[u8]) -> usize { best_extension(a, b, true) }

fn ref_forward_ext(old: &[u8], new: &[u8]) -> usize {
    let (mut score, mut best, mut best_len) = (0isize, 0isize, 0usize);
    for (i, (&ob, &nb)) in old.iter().zip(new.iter()).enumerate() {
        score += if ob == nb { 1 } else { -1 };
        if score > best {
            best = score;
            best_len = i + 1;
        }
    }
    best_len
}

fn ref_backward_ext(old: &[u8], new: &[u8]) -> usize {
    let (mut score, mut best, mut best_len) = (0isize, 0isize, 0usize);
    for (i, (&ob, &nb)) in old.iter().rev().zip(new.iter().rev()).enumerate() {
        score += if ob == nb { 1 } else { -1 };
        if score > best {
            best = score;
            best_len = i + 1;
        }
    }
    best_len
}

fn ref_overlap_split(new: &[u8], fwd_old: &[u8], bwd_old: &[u8]) -> usize {
    let (mut score, mut best, mut lens) = (0isize, 0isize, 0usize);
    for (i, ((&nb, &fb), &bb)) in new.iter().zip(fwd_old.iter()).zip(bwd_old.iter()).enumerate() {
        score += isize::from(nb == fb) - isize::from(nb == bb);
        if score > best {
            best = score;
            lens = i + 1;
        }
    }
    lens
}

fn ref_count_matches(old: &[u8], new: &[u8], start: usize, end: usize, offset: isize) -> usize {
    let mut count = 0usize;
    let mut idx = start;
    while idx < end {
        if idx
            .checked_add_signed(offset)
            .and_then(|oi| old.get(oi))
            .is_some_and(|&ob| ob == new[idx])
        {
            count += 1;
        }
        idx += 1;
    }
    count
}

fn encode_with_translator(old: &[u8], new: &[u8], matches: &[Match]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = Writer::new(&mut out).expect("writer header");
    let mut tr = Translator::new(old, new, |c| writer.write(c));
    for &m in matches {
        tr.translate(m).expect("translator translate");
    }
    tr.close().expect("translator close");
    out
}

fn encode_with_direct(old: &[u8], new: &[u8], matches: &[Match]) -> Vec<u8> {
    let mut out = Vec::new();
    let writer = Writer::new(&mut out).expect("writer header");
    let mut tr = DirectTranslator::new(old, new, writer);
    for &m in matches {
        tr.translate(m).expect("direct translate");
    }
    tr.close().expect("direct close");
    out
}

#[test]
fn swar_wrapping_sub_exhaustive_pairs_and_borrow_boundaries() {
    for a in 0u16..=255 {
        for b in 0u16..=255 {
            let (ab, bb) = (a as u8, b as u8);
            let got = swar_wrapping_sub_bytes(
                u64::from_ne_bytes([ab; 8]),
                u64::from_ne_bytes([bb; 8]),
            );
            assert_eq!(got, u64::from_ne_bytes([ab.wrapping_sub(bb); 8]));
        }
    }
    let boundaries = [(0x00_u8, 0x01_u8), (0x00, 0xff), (0x7f, 0x80), (0x80, 0x01), (0x80, 0x7f), (0x80, 0x80), (0xff, 0x00), (0x01, 0x02)];
    for (ba, bb) in boundaries {
        for fill_a in [0x00_u8, 0x7f, 0x80, 0xff] {
            for fill_b in [0x00_u8, 0x7f, 0x80, 0xff] {
                for lane in 0usize..8 {
                    let (mut a_bytes, mut b_bytes) = ([fill_a; 8], [fill_b; 8]);
                    a_bytes[lane] = ba;
                    b_bytes[lane] = bb;
                    let mut expected = [0u8; 8];
                    for ((e, &ab), &bb_i) in
                        expected.iter_mut().zip(a_bytes.iter()).zip(b_bytes.iter())
                    {
                        *e = ab.wrapping_sub(bb_i);
                    }
                    let got = swar_wrapping_sub_bytes(
                        u64::from_ne_bytes(a_bytes),
                        u64::from_ne_bytes(b_bytes),
                    )
                    .to_ne_bytes();
                    assert_eq!(got, expected);
                }
            }
        }
    }
}

#[test]
fn sub_bytes_into_overwrites_stale_dst_across_lengths_and_alignments() {
    let mut rng = XorShift64(0x9e37_79b9_7f4a_7c15);
    let lengths: [usize; 12] = [0, 1, 7, 8, 9, 15, 16, 17, 63, 64, 65, 137];
    for len in (0usize..=33).chain(lengths) {
        let new = rng.fill(len + 7);
        let old = rng.fill(len + 7);
        for align in [0usize, 1, 3, 7] {
            let ns = &new[align..align + len];
            let os = &old[align..align + len];
            let expected: Vec<u8> = ns
                .iter()
                .zip(os.iter())
                .map(|(&n, &o)| n.wrapping_sub(o))
                .collect();
            let mut dst = vec![0xa5_u8; len];
            sub_bytes_into(&mut dst, ns, os);
            assert_eq!(dst, expected);
            // Equal inputs must clear stale bytes to zero.
            let mut dst_eq = vec![0x5a_u8; len];
            sub_bytes_into(&mut dst_eq, ns, ns);
            assert!(dst_eq.iter().all(|&b| b == 0));
        }
    }
}

#[test]
fn swar_equal_mask_count_and_common_prefix_len_exact() {
    for d in 0u16..=255 {
        let db = d as u8;
        let expected_lane = if db == 0 { 0x80_u8 } else { 0x00_u8 };
        let mask = swar_equal_mask(u64::from_ne_bytes([db; 8]), 0);
        assert_eq!(mask, u64::from_ne_bytes([expected_lane; 8]));
        assert_eq!(swar_count_equal_bytes(u64::from_ne_bytes([db; 8]), 0), if db == 0 { 8 } else { 0 });
    }
    let mut rng = XorShift64(0x243f_6a88_85a3_08d3);
    for _ in 0..2048 {
        let a = rng.next_u64() & 0x0303_0303_0303_0303;
        let b = rng.next_u64() & 0x0303_0303_0303_0303;
        let ab = a.to_ne_bytes();
        let bb = b.to_ne_bytes();
        let expected = ab.iter().zip(bb.iter()).filter(|pair| *pair.0 == *pair.1).count() as u32;
        assert_eq!(swar_count_equal_bytes(a, b), expected);
    }
    for len in 0usize..=64 {
        let base: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
        assert_eq!(common_prefix_len(&base, &base), len);
        for cut in 0..len {
            let mut mutated = base.clone();
            mutated[cut] ^= 0x80;
            assert_eq!(common_prefix_len(&base, &mutated), cut);
            mutated[cut] = base[cut] ^ 0x01;
            assert_eq!(common_prefix_len(&base, &mutated), cut);
        }
    }
}

#[test]
fn count_matches_at_offset_handles_signed_bounds_and_extremes() {
    let mut rng = XorShift64(0x517c_c1b7_2722_0a95);
    let old = rng.fill_masked(40, 0x01);
    let new = rng.fill_masked(40, 0x01);
    for offset in [isize::MIN, -41, -40, -39, -9, -8, -7, -1, 0, 1, 7, 8, 9, 39, 40, 41, isize::MAX] {
        for start in [0usize, 1, 7, 8, 9, 20, 39, 40] {
            for end in [start, (start + 1).min(40), (start + 8).min(40), 40] {
                assert_eq!(
                    count_matches_at_offset(&old, &new, start, end, offset),
                    ref_count_matches(&old, &new, start, end, offset)
                );
            }
        }
    }
    assert_eq!(count_matches_at_offset(b"abc", b"abc", 3, 2, 0), 0);
}

#[test]
fn forward_backward_and_overlap_scoring_preserve_intermediate_peaks_and_ties() {
    // Intermediate peaks and exact ties inside 8-byte chunks.
    let patterns: [(&[u8], &[u8]); 6] = [
        (b"AAAAAAAA", b"AAAAAXXX"),
        (b"AAAAAAAA", b"XXXAAAAA"),
        (b"AAAAAAAA", b"AAAAXXXX"),
        (b"AAAAAAAA", b"AXXXXXXX"),
        (b"AAAAAAAA", b"XXXXXXXX"),
        (b"AAAAAAAA", b"AAAAAAAA"),
    ];
    for &(a, b) in &patterns {
        assert_eq!(best_extension_fwd(a, b), ref_forward_ext(a, b));
        assert_eq!(best_extension_bwd(a, b), ref_backward_ext(a, b));
    }
    // `score + eq == best` (no update) vs `score + eq == best + 1` (update on intermediate lane).
    let tie_old = b"AAAXXXXAAAAAXXXX";
    let tie_new = b"AAAAAAAAAAAAAAAA";
    assert_eq!(best_extension_fwd(tie_old, tie_new), ref_forward_ext(tie_old, tie_new));
    assert_eq!(best_extension_bwd(tie_old, tie_new), ref_backward_ext(tie_old, tie_new));

    let mut rng = XorShift64(0xdead_beef_cafe_babe);
    for len in 0usize..=72 {
        for _ in 0..8 {
            let old = rng.fill_masked(len, 0x01);
            let new = rng.fill_masked(len, 0x01);
            let bwd = rng.fill_masked(len, 0x01);
            assert_eq!(best_extension_fwd(&old, &new), ref_forward_ext(&old, &new));
            assert_eq!(best_extension_bwd(&old, &new), ref_backward_ext(&old, &new));
            assert_eq!(
                best_overlap_split(&new, &old, &bwd),
                ref_overlap_split(&new, &old, &bwd)
            );
        }
    }
}

#[test]
fn direct_translator_and_high_water_translator_parity_and_boundaries() {
    let mut rng = XorShift64(0x1357_9bdf_2468_ace0);
    let old = rng.fill(8192);
    let mut new = old.clone();
    for i in (0..new.len()).step_by(17) {
        new[i] = new[i].wrapping_add(0x37);
    }
    // Growing, shrinking, zero-length, identical-after-dirty, and nonzero initial anchor matches.
    let mut matches_src = new.clone();
    matches_src[2000..2100].copy_from_slice(&old[2000..2100]);
    let seq = [
        Match { add_old_start: 19, add_new_start: 0, add_length: 1000, copy_end: 1007 },
        Match { add_old_start: 2000, add_new_start: 2000, add_length: 100, copy_end: 2100 },
        Match { add_old_start: 0, add_new_start: 0, add_length: 0, copy_end: 5 },
        Match { add_old_start: 10, add_new_start: 10, add_length: 4097, copy_end: 4110 },
        Match { add_old_start: 0, add_new_start: 0, add_length: 8192, copy_end: 8192 },
        Match { add_old_start: 500, add_new_start: 500, add_length: 13, copy_end: 515 },
    ];
    assert_eq!(
        encode_with_direct(&old, &matches_src, &seq),
        encode_with_translator(&old, &matches_src, &seq)
    );
    assert_eq!(encode_with_direct(&old, &new, &[]), encode_with_translator(&old, &new, &[]));

    // Invalid match leaves DirectTranslator clean without corrupting state.
    let mut out = Vec::new();
    let writer = Writer::new(&mut out).expect("header");
    let mut dt = DirectTranslator::new(b"abcd", b"1234", writer);
    let bad = Match { add_old_start: 3, add_new_start: 0, add_length: 2, copy_end: 2 };
    assert_eq!(dt.translate(bad), Err(PatchError::InvalidMatch));
    dt.close().expect("close after invalid");
    assert_eq!(out.len(), HEADER_LEN);
    assert_eq!(&out[..4], &MAGIC.to_le_bytes());
    assert_eq!(&out[4..8], &VERSION.to_le_bytes());
}

#[test]
fn diff_matches_translator_bytes_across_sizes_and_patterns() {
    let mut rng = XorShift64(0xfeed_face_0123_4567);
    let sizes: [usize; 14] = [0, 1, 7, 8, 9, 15, 16, 17, 63, 64, 65, 4095, 4096, 4097];
    for len in sizes {
        let old = rng.fill(len);
        // Identical
        let delta_eq = diff(&old, &old).expect("diff identical");
        let mut ref_eq = Vec::new();
        diff_matches(&old, &old, &DiffParams::default(), |m| {
            ref_eq.push(m);
            Ok::<(), PatchError>(())
        })
        .expect("diff_matches");
        assert_eq!(delta_eq, encode_with_translator(&old, &old, &ref_eq));
        assert_eq!(patch(&old, &delta_eq).expect("patch eq"), old);

        // Mutated
        let mut new = old.clone();
        if len > 0 {
            new[0] ^= 0xff;
            new[len / 2] = new[len / 2].wrapping_add(1);
            new[len - 1] ^= 0x80;
        }
        let delta = diff(&old, &new).expect("diff mutated");
        let mut spans = Vec::new();
        diff_matches(&old, &new, &DiffParams::default(), |m| {
            spans.push(m);
            Ok::<(), PatchError>(())
        })
        .expect("diff_matches");
        assert_eq!(delta, encode_with_translator(&old, &new, &spans));
        assert_eq!(patch(&old, &delta).expect("patch mutated"), new);
    }

    // Disjoint, empty, periodic, 8192-byte, and chunked scan_chunk_size parity.
    let old_8k = rng.fill_masked(8192, 0x03);
    let mut new_8k = old_8k.clone();
    new_8k.splice(1000..1020, vec![0x7f_u8; 33]);
    let params = DiffParams::new(1, Some(257)).expect("params");
    let delta_8k = diff_with_params(&old_8k, &new_8k, &params).expect("diff 8k");
    assert_eq!(patch(&old_8k, &delta_8k).expect("patch 8k"), new_8k);

    let mut prefixed = b"KEEP".to_vec();
    diff_into_with_params(&[], b"fresh", &params, &mut prefixed).expect("diff empty old");
    assert_eq!(&prefixed[..4], b"KEEP");
    assert_eq!(patch(&[], &prefixed[4..]).expect("patch fresh"), b"fresh");
    prefixed.truncate(4);
    diff_into_with_params(b"same1234", b"same1234", &params, &mut prefixed).expect("diff eq");
    assert_eq!(&prefixed[..4], b"KEEP");
    assert_eq!(patch(b"same1234", &prefixed[4..]).expect("patch eq"), b"same1234");
    prefixed.truncate(4);
    diff_into_with_params(b"drop", &[], &params, &mut prefixed).expect("diff empty new");
    assert_eq!(prefixed.len(), 4 + HEADER_LEN);
    assert_eq!(patch(b"drop", &prefixed[4..]).expect("patch empty"), b"");
}

#[derive(Debug, PartialEq, Eq)]
enum SinkErr {
    Patch(PatchError),
    Fail(usize),
}

impl From<PatchError> for SinkErr {
    fn from(err: PatchError) -> Self {
        Self::Patch(err)
    }
}

#[test]
fn translator_propagates_callback_errors_and_resets_state() {
    let calls = core::cell::Cell::new(0usize);
    let mut tr = Translator::new(b"abcdef", b"abcdef", |_: &Control<'_>| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            return Err(SinkErr::Fail(1));
        }
        Ok(())
    });
    // Nonzero initial anchor triggers immediate seek-only control and fails.
    let bad = Match { add_old_start: 7, add_new_start: 0, add_length: 0, copy_end: 0 };
    assert_eq!(tr.translate(bad), Err(SinkErr::Patch(PatchError::InvalidMatch)));
    let m1 = Match { add_old_start: 2, add_new_start: 0, add_length: 2, copy_end: 2 };
    assert_eq!(tr.translate(m1), Err(SinkErr::Fail(1)));
    assert_eq!(calls.get(), 1);
    // Subsequent translate succeeds and close flushes once.
    let m2 = Match { add_old_start: 0, add_new_start: 0, add_length: 3, copy_end: 3 };
    assert_eq!(tr.translate(m2), Ok(()));
    assert_eq!(tr.close(), Ok(()));
    assert_eq!(calls.get(), 2);
}

#[cfg(feature = "std")]
#[test]
fn translator_propagates_std_io_error() {
    let mut tr = Translator::new(b"abcd", b"wxyz", |_: &Control<'_>| {
        Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe closed"))
    });
    let m = Match { add_old_start: 0, add_new_start: 0, add_length: 4, copy_end: 4 };
    assert!(tr.translate(m).is_ok());
    let err = tr.close().expect_err("expected io error on close");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
}
