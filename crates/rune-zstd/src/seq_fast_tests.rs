use alloc::vec;
use alloc::vec::Vec;

use super::{
    FrameState, PREDEF_LL_SEQ, PREDEF_ML_SEQ, PREDEF_OF_SEQ, SeqActive, decode_sequences,
};
use crate::error::ZstdError;
use crate::fse::{
    FseEncTable, LL_BASE, LL_BITS, MAX_LL_SYM, MAX_ML_SYM, MAX_OF_SYM, ML_BASE, ML_BITS,
    PredefDecTables, PredefEncTables, RevBitWriter, ll_code_and_extra, ml_code_and_extra,
    of_code_and_extra,
};

#[derive(Clone, Copy)]
enum ModeEnc<'a> {
    Predef(&'a FseEncTable),
    Rle(u8),
    Custom(&'a [i16], &'a FseEncTable),
    Repeat(Option<&'a FseEncTable>),
}

impl ModeEnc<'_> {
    fn mode_bits(self) -> u8 {
        match self {
            Self::Predef(_) => 0,
            Self::Rle(_) => 1,
            Self::Custom(_, _) => 2,
            Self::Repeat(_) => 3,
        }
    }

    fn log(self) -> u8 {
        match self {
            Self::Predef(t) | Self::Custom(_, t) | Self::Repeat(Some(t)) => t.accuracy_log,
            Self::Rle(_) | Self::Repeat(None) => 0,
        }
    }

    fn init(self, sym: u8) -> u16 {
        match self {
            Self::Predef(t) | Self::Custom(_, t) | Self::Repeat(Some(t)) => t.init_state(sym),
            Self::Rle(_) | Self::Repeat(None) => 0,
        }
    }

    fn step(self, state: u16, sym: u8) -> (u16, u32, u8) {
        match self {
            Self::Predef(t) | Self::Custom(_, t) | Self::Repeat(Some(t)) => t.encode(state, sym),
            Self::Rle(_) | Self::Repeat(None) => (0, 0, 0),
        }
    }

    fn write_header(self, out: &mut Vec<u8>) {
        match self {
            Self::Rle(sym) => out.push(sym),
            Self::Custom(probs, t) => write_fse_header(probs, t.accuracy_log, out),
            Self::Predef(_) | Self::Repeat(_) => {}
        }
    }
}

fn write_fse_header(probs: &[i16], accuracy_log: u8, out: &mut Vec<u8>) {
    let mut acc = 0u64;
    let mut bits = 0u32;
    let mut push = |val: u32, n: u8| {
        acc |= (u64::from(val) & ((1u64 << n) - 1)) << bits;
        bits += u32::from(n);
        while bits >= 8 {
            out.push(acc as u8);
            acc >>= 8;
            bits -= 8;
        }
    };
    push(u32::from(accuracy_log - 5), 4);
    let mut remaining = (1i32 << accuracy_log) + 1;
    let mut threshold = 1i32 << accuracy_log;
    let mut nb_bits = accuracy_log + 1;
    let mut prev_zero = false;
    let mut i = 0usize;
    while remaining > 1 {
        if prev_zero {
            let mut zeros = 0usize;
            while i < probs.len() && probs[i] == 0 {
                zeros += 1;
                i += 1;
            }
            while zeros >= 3 {
                push(3, 2);
                zeros -= 3;
            }
            push(zeros as u32, 2);
        }
        let prob = probs[i];
        i += 1;
        let value = i32::from(prob) + 1;
        let small = 2 * threshold - 1 - remaining;
        if value < small {
            push(value as u32, nb_bits - 1);
        } else if value < threshold {
            push(value as u32, nb_bits);
        } else {
            push((value + small) as u32, nb_bits);
        }
        remaining -= if prob == -1 { 1 } else { i32::from(prob) };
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

fn encode_section(
    seqs: &[(usize, usize, usize)],
    ll: ModeEnc<'_>,
    of: ModeEnc<'_>,
    ml: ModeEnc<'_>,
    pad_zero_bits: usize,
) -> Vec<u8> {
    let mut out = vec![
        seqs.len() as u8,
        (ll.mode_bits() << 6) | (of.mode_bits() << 4) | (ml.mode_bits() << 2),
    ];
    ll.write_header(&mut out);
    of.write_header(&mut out);
    ml.write_header(&mut out);
    let mut bw = RevBitWriter::new(&mut out);
    let mut rem_pad = pad_zero_bits;
    while rem_pad > 0 {
        let take = rem_pad.min(32) as u8;
        bw.write_bits(0, take);
        rem_pad -= usize::from(take);
    }
    let last = seqs[seqs.len() - 1];
    let (llc, llx, llb) = ll_code_and_extra(last.0);
    let (ofc, ofx, ofb) = of_code_and_extra(last.1 + 3);
    let (mlc, mlx, mlb) = ml_code_and_extra(last.2);
    let mut ll_s = ll.init(llc);
    let mut of_s = of.init(ofc);
    let mut ml_s = ml.init(mlc);
    bw.write_bits(llx, llb);
    bw.write_bits(mlx, mlb);
    bw.write_bits(ofx, ofb);
    for &(lit_len, offset, match_len) in seqs[..seqs.len() - 1].iter().rev() {
        let (lc, lx, lb) = ll_code_and_extra(lit_len);
        let (oc, ox, ob) = of_code_and_extra(offset + 3);
        let (mc, mx, mb) = ml_code_and_extra(match_len);
        let (no, bo, nbo) = of.step(of_s, oc);
        of_s = no;
        bw.write_bits(bo, nbo);
        let (nm, bm, nbm) = ml.step(ml_s, mc);
        ml_s = nm;
        bw.write_bits(bm, nbm);
        let (nl, bl, nbl) = ll.step(ll_s, lc);
        ll_s = nl;
        bw.write_bits(bl, nbl);
        bw.write_bits(lx, lb);
        bw.write_bits(mx, mb);
        bw.write_bits(ox, ob);
    }
    bw.write_bits(u32::from(ml_s), ml.log());
    bw.write_bits(u32::from(of_s), of.log());
    bw.write_bits(u32::from(ll_s), ll.log());
    bw.finish();
    out
}

fn replay(literals: &[u8], seqs: &[(usize, usize, usize)], out: &mut Vec<u8>) -> usize {
    let start = out.len();
    let mut lp = 0usize;
    for &(lit_len, offset, match_len) in seqs {
        out.extend_from_slice(&literals[lp..lp + lit_len]);
        lp += lit_len;
        for _ in 0..match_len {
            let b = out[out.len() - offset];
            out.push(b);
        }
    }
    out.extend_from_slice(&literals[lp..]);
    out.len() - start
}

fn make_literals(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| seed.wrapping_add((i as u8).wrapping_mul(37))).collect()
}

fn uniform_two_probs(sym_a: usize, sym_b: usize, log: u8) -> Vec<i16> {
    let half = 1i16 << (log - 1);
    let mut probs = vec![0i16; sym_a.max(sym_b) + 1];
    probs[sym_a] = half;
    probs[sym_b] = half;
    probs
}

#[test]
fn predef_baked_tables_match_fse_and_base_recurrence() {
    let mut ll_acc = 0u32;
    for i in 0..LL_BASE.len() {
        assert_eq!(LL_BASE[i], ll_acc);
        ll_acc += 1u32 << LL_BITS[i];
    }
    let mut ml_acc = 3u32;
    for i in 0..ML_BASE.len() {
        assert_eq!(ML_BASE[i], ml_acc);
        ml_acc += 1u32 << ML_BITS[i];
    }
    for (baked, raw) in PREDEF_LL_SEQ.iter().zip(PredefDecTables::LL.iter()) {
        let s = usize::from(raw.symbol);
        assert_eq!(
            (baked.val_base, baked.ext_bits, baked.next_base, baked.nb_bits),
            (LL_BASE[s], LL_BITS[s], raw.baseline, raw.nb_bits)
        );
    }
    for (baked, raw) in PREDEF_OF_SEQ.iter().zip(PredefDecTables::OF.iter()) {
        assert_eq!(
            (baked.val_base, baked.ext_bits, baked.next_base, baked.nb_bits),
            (1u32 << raw.symbol, raw.symbol, raw.baseline, raw.nb_bits)
        );
    }
    for (baked, raw) in PREDEF_ML_SEQ.iter().zip(PredefDecTables::ML.iter()) {
        let s = usize::from(raw.symbol);
        assert_eq!(
            (baked.val_base, baked.ext_bits, baked.next_base, baked.nb_bits),
            (ML_BASE[s], ML_BITS[s], raw.baseline, raw.nb_bits)
        );
    }
}

#[test]
fn predef_rle_custom_and_repeat_modes_reuse_slot_capacity() {
    let predef = PredefEncTables::new();
    let seqs: Vec<(usize, usize, usize)> = (0..36usize)
        .map(|i| {
            let off = if i % 3 == 0 {
                1
            } else if i >= 2 && i % 3 == 1 {
                5
            } else {
                2
            };
            (if i & 1 == 0 { 2 } else { 4 }, off, if i & 1 == 0 { 3 } else { 5 })
        })
        .collect();
    let lits = make_literals(200, 0x13);
    // `ll` in {2, 4}, `of_val` in {4, 5, 8} -> `of_code` in {2, 3}, `ml` in {3, 5} -> {0, 2}.
    let (ll_p8, of_p7, ml_p8) =
        (uniform_two_probs(2, 4, 8), uniform_two_probs(2, 3, 7), uniform_two_probs(0, 2, 8));
    let (ll_t8, of_t7, ml_t8) = (
        FseEncTable::from_probs(&ll_p8, 8).unwrap(),
        FseEncTable::from_probs(&of_p7, 7).unwrap(),
        FseEncTable::from_probs(&ml_p8, 8).unwrap(),
    );
    let (ll_p5, of_p5, ml_p5) =
        (uniform_two_probs(2, 4, 5), uniform_two_probs(2, 3, 5), uniform_two_probs(0, 2, 5));
    let (ll_t5, of_t5, ml_t5) = (
        FseEncTable::from_probs(&ll_p5, 5).unwrap(),
        FseEncTable::from_probs(&of_p5, 5).unwrap(),
        FseEncTable::from_probs(&ml_p5, 5).unwrap(),
    );
    let (ll_p9, of_p8, ml_p9) =
        (uniform_two_probs(2, 4, 9), uniform_two_probs(2, 3, 8), uniform_two_probs(0, 2, 9));
    let (ll_t9, of_t8, ml_t9) = (
        FseEncTable::from_probs(&ll_p9, 9).unwrap(),
        FseEncTable::from_probs(&of_p8, 8).unwrap(),
        FseEncTable::from_probs(&ml_p9, 9).unwrap(),
    );
    let rle_seqs = [(2usize, 1usize, 3usize); 20];
    let (of_rle_code, _, _) = of_code_and_extra(4);

    let mut state = FrameState::new();
    let (mut got, mut exp) = (Vec::new(), Vec::new());
    let mut check = |sec: &[u8], s: &[(usize, usize, usize)], st: &mut FrameState| {
        let prior = got.len();
        let n = decode_sequences(sec, &lits, st, 0, 65_536, 128 * 1024, prior, usize::MAX, &mut got)
            .unwrap();
        assert_eq!(n, replay(&lits, s, &mut exp));
        assert_eq!(got, exp);
    };

    check(
        &encode_section(&seqs, ModeEnc::Predef(&predef.ll), ModeEnc::Predef(&predef.of), ModeEnc::Predef(&predef.ml), 0),
        &seqs,
        &mut state,
    );
    check(
        &encode_section(&seqs, ModeEnc::Repeat(Some(&predef.ll)), ModeEnc::Repeat(Some(&predef.of)), ModeEnc::Repeat(Some(&predef.ml)), 0),
        &seqs,
        &mut state,
    );
    check(
        &encode_section(&seqs, ModeEnc::Custom(&ll_p8, &ll_t8), ModeEnc::Custom(&of_p7, &of_t7), ModeEnc::Custom(&ml_p8, &ml_t8), 0),
        &seqs,
        &mut state,
    );
    let snap = (
        (state.ll.custom.as_ptr(), state.ll.custom.capacity()),
        (state.of.custom.as_ptr(), state.of.custom.capacity()),
        (state.ml.custom.as_ptr(), state.ml.custom.capacity()),
    );
    check(
        &encode_section(&seqs, ModeEnc::Repeat(Some(&ll_t8)), ModeEnc::Repeat(Some(&of_t7)), ModeEnc::Repeat(Some(&ml_t8)), 0),
        &seqs,
        &mut state,
    );
    check(
        &encode_section(&rle_seqs, ModeEnc::Rle(2), ModeEnc::Rle(of_rle_code), ModeEnc::Rle(0), 0),
        &rle_seqs,
        &mut state,
    );
    assert_eq!((state.ll.active, state.of.active, state.ml.active), (SeqActive::Rle, SeqActive::Rle, SeqActive::Rle));
    check(
        &encode_section(&rle_seqs, ModeEnc::Repeat(None), ModeEnc::Repeat(None), ModeEnc::Repeat(None), 0),
        &rle_seqs,
        &mut state,
    );
    check(
        &encode_section(&seqs, ModeEnc::Custom(&ll_p5, &ll_t5), ModeEnc::Custom(&of_p5, &of_t5), ModeEnc::Custom(&ml_p5, &ml_t5), 0),
        &seqs,
        &mut state,
    );
    assert_eq!(snap.0, (state.ll.custom.as_ptr(), state.ll.custom.capacity()));
    assert_eq!(snap.1, (state.of.custom.as_ptr(), state.of.custom.capacity()));
    assert_eq!(snap.2, (state.ml.custom.as_ptr(), state.ml.custom.capacity()));
    assert_eq!((state.ll.custom.len(), state.of.custom.len(), state.ml.custom.len()), (32, 32, 32));
    check(
        &encode_section(&seqs, ModeEnc::Custom(&ll_p9, &ll_t9), ModeEnc::Custom(&of_p8, &of_t8), ModeEnc::Custom(&ml_p9, &ml_t9), 0),
        &seqs,
        &mut state,
    );
    assert_eq!((state.ll.custom.len(), state.of.custom.len(), state.ml.custom.len()), (512, 256, 512));

    for modes in [0xC0u8, 0x30u8, 0x0Cu8] {
        let mut fresh = FrameState::new();
        let err = decode_sequences(&[1, modes, 0x01], &[], &mut fresh, 0, 1024, 1024, 0, 1024, &mut Vec::new());
        assert_eq!(err, Err(ZstdError::MissingSequenceTable));
    }
}

#[test]
fn byte_pos_eight_boundary_matches_reference_across_counts() {
    let predef = PredefEncTables::new();
    let lits = make_literals(512, 0x71);
    let mut saw_boundary = false;
    for count in 1..=64usize {
        let seqs: Vec<(usize, usize, usize)> =
            (0..count).map(|i| (1 + (i % 5), 1 + (i % 4), 3 + (i % 7))).collect();
        let sec = encode_section(
            &seqs,
            ModeEnc::Predef(&predef.ll),
            ModeEnc::Predef(&predef.of),
            ModeEnc::Predef(&predef.ml),
            0,
        );
        if (9..=18).contains(&sec.len()) {
            saw_boundary = true;
        }
        let (mut got, mut exp) = (Vec::new(), Vec::new());
        let n = decode_sequences(&sec, &lits, &mut FrameState::new(), 0, 65_536, 128 * 1024, 0, usize::MAX, &mut got)
            .unwrap();
        assert_eq!(n, replay(&lits, &seqs, &mut exp));
        assert_eq!(got, exp);
    }
    assert!(saw_boundary);
}

#[test]
fn large_extra_bits_and_wide_offset_codes_decode_exact_values() {
    let ll_len = 65_536 + 1_234;
    let ml_len = 65_539 + 567;
    let lits = make_literals(ll_len, 0x2B);
    let of_rle = of_code_and_extra(4).0;
    let mut out = Vec::new();
    let sec_ll = encode_section(&[(ll_len, 1, 3)], ModeEnc::Rle(35), ModeEnc::Rle(of_rle), ModeEnc::Rle(0), 0);
    assert_eq!(
        decode_sequences(&sec_ll, &lits, &mut FrameState::new(), 0, 128 * 1024, 128 * 1024, 0, usize::MAX, &mut out).unwrap(),
        ll_len + 3
    );
    assert_eq!(out[..ll_len], lits[..]);
    assert_eq!(out[ll_len..], [lits[ll_len - 1]; 3]);

    out.clear();
    let sec_ml = encode_section(&[(1, 1, ml_len)], ModeEnc::Rle(1), ModeEnc::Rle(of_rle), ModeEnc::Rle(52), 0);
    assert_eq!(
        decode_sequences(&sec_ml, &[0xCC], &mut FrameState::new(), 0, 128 * 1024, 128 * 1024, 0, usize::MAX, &mut out).unwrap(),
        1 + ml_len
    );
    assert!(out.iter().all(|&b| b == 0xCC));

    for of_code in 25..=31u8 {
        let of_extra = 0x5A3C_1E79u32 & ((1u32 << of_code) - 1);
        let of_val = (1u32 << of_code) | of_extra;
        for pad_words in [0usize, 3] {
            let mut sec = vec![1, (1 << 6) | (1 << 4) | (1 << 2), 0, of_code, 0];
            let mut bw = RevBitWriter::new(&mut sec);
            for _ in 0..pad_words {
                bw.write_bits(0, 32);
            }
            bw.write_bits(of_extra, of_code);
            bw.finish();
            let mut state = FrameState::new();
            let err = decode_sequences(&sec, &[], &mut state, 0, u64::MAX, 128 * 1024, 0, usize::MAX, &mut Vec::new());
            assert_eq!(err, Err(ZstdError::InvalidOffset));
            assert_eq!(state.rep[0], (of_val - 3) as usize);

            // `ext_bits = of_code + 16 + 16` (`57..=63`): exercises exact 57-bit cap and fallback.
            let mut wide = vec![1, (1 << 6) | (1 << 4) | (1 << 2), 35, of_code, 52];
            let mut bw = RevBitWriter::new(&mut wide);
            for _ in 0..pad_words {
                bw.write_bits(0, 32);
            }
            bw.write_bits(1_234, 16);
            bw.write_bits(567, 16);
            bw.write_bits(of_extra, of_code);
            bw.finish();
            let mut state = FrameState::new();
            let err = decode_sequences(&wide, &lits, &mut state, 0, u64::MAX, 128 * 1024, 0, usize::MAX, &mut Vec::new());
            assert_eq!(err, Err(ZstdError::BlockSizeTooLarge { block_size: ll_len + ml_len, max_block_size: 128 * 1024 }));
            assert_eq!(state.rep[0], (of_val - 3) as usize);
        }
    }
}

#[test]
fn rejects_out_of_range_symbols_and_bad_fast_path_streams() {
    let predef = PredefEncTables::new();
    let seqs = [(2usize, 1usize, 3usize); 32];
    let lits = make_literals(256, 0x05);
    let mut state = FrameState::new();
    let valid = encode_section(&seqs, ModeEnc::Predef(&predef.ll), ModeEnc::Predef(&predef.of), ModeEnc::Predef(&predef.ml), 0);
    let n = decode_sequences(&valid, &lits, &mut state, 0, 65_536, 128 * 1024, 0, usize::MAX, &mut Vec::new()).unwrap();
    assert_eq!(n, 256 + 32 * 3);

    for (modes, bad_sym) in [(0x40u8, (MAX_LL_SYM + 1) as u8), (0x10u8, (MAX_OF_SYM + 1) as u8), (0x04u8, (MAX_ML_SYM + 1) as u8)] {
        let err = decode_sequences(&[1, modes, bad_sym, 0x01], &lits, &mut state, 0, 1024, 1024, 0, 1024, &mut Vec::new());
        assert_eq!(err, Err(ZstdError::InvalidSequences));
        assert_eq!((state.ll.active, state.of.active, state.ml.active), (SeqActive::Predef, SeqActive::Predef, SeqActive::Predef));
    }
    for (modes, max_sym) in [(0x80u8, MAX_LL_SYM), (0x20u8, MAX_OF_SYM), (0x08u8, MAX_ML_SYM)] {
        let mut probs = vec![0i16; max_sym + 2];
        probs[0] = 30;
        probs[1] = 1;
        probs[max_sym + 1] = 1;
        let mut sec = vec![1, modes];
        write_fse_header(&probs, 5, &mut sec);
        sec.push(0x01);
        let err = decode_sequences(&sec, &lits, &mut state, 0, 1024, 1024, 0, 1024, &mut Vec::new());
        assert_eq!(err, Err(ZstdError::InvalidFseTable));
        assert_eq!((state.ll.active, state.of.active, state.ml.active), (SeqActive::Predef, SeqActive::Predef, SeqActive::Predef));
    }

    for pad in [1usize, 96] {
        let trailing = encode_section(&seqs, ModeEnc::Predef(&predef.ll), ModeEnc::Predef(&predef.of), ModeEnc::Predef(&predef.ml), pad);
        let err = decode_sequences(&trailing, &lits, &mut FrameState::new(), 0, 65_536, 128 * 1024, 0, usize::MAX, &mut Vec::new());
        assert_eq!(err, Err(ZstdError::TrailingBitstream));
    }

    // 64 fixed-width RLE sequences (`of_code = 2` -> 128 bits = 16 bytes) cross the fast path;
    // omitting 1 bit from the tail must fail with `MalformedBitstream`.
    let of_rle = of_code_and_extra(4).0;
    let mut short_rle = vec![64, (1 << 6) | (1 << 4) | (1 << 2), 1, of_rle, 0];
    let mut bw = RevBitWriter::new(&mut short_rle);
    bw.write_bits(0, 1); // last sequence has only 1 of its 2 required `of_extra` bits
    for _ in 0..63 {
        bw.write_bits(0, 2);
    }
    bw.finish();
    assert_eq!(
        decode_sequences(&short_rle, &lits, &mut FrameState::new(), 0, 65_536, 128 * 1024, 0, usize::MAX, &mut Vec::new()),
        Err(ZstdError::MalformedBitstream)
    );
}
