use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::size_of;

use crate::CodecError;

use super::{
    FramePixelSink, LzwState, MAX_CODES, NO_PREFIX, PIXEL_BATCH_CAP, PixelBatch, RGBA_BATCH_BYTES,
    RGBA_BATCH_PIXELS,
};

fn prng_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

fn lut_256(transparent: Option<u8>) -> [[u8; 4]; 256] {
    let mut lut = [[0u8, 0, 0, 255]; 256];
    for (i, entry) in lut.iter_mut().enumerate() {
        let v = i as u8;
        *entry = [v, v.wrapping_mul(3).wrapping_add(17), v ^ 0xA5, 255];
    }
    if let Some(t) = transparent {
        lut[usize::from(t)] = [0, 0, 0, 0];
    }
    lut
}

fn indices_to_rgba(indices: &[u8], lut: &[[u8; 4]; 256]) -> Vec<u8> {
    let mut out = Vec::with_capacity(indices.len() * 4);
    for &idx in indices {
        out.extend_from_slice(&lut[usize::from(idx)]);
    }
    out
}

fn interlace_indices(w: usize, h: usize, linear: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(linear.len());
    for (start, step) in [(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < h {
            out.extend_from_slice(&linear[y * w..(y + 1) * w]);
            y += step;
        }
    }
    out
}

struct LsbWriter {
    bytes: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl LsbWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), buf: 0, bits: 0 }
    }

    fn write(&mut self, code: u16, width: u8) {
        self.buf |= u32::from(code) << self.bits;
        self.bits += width;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xFF) as u8);
        }
        self.bytes
    }
}

fn lzw_encode_gif(
    indices: &[u8],
    min_code_size: u8,
    emit_initial_clear: bool,
    defer_clear: bool,
    delayed_clear_after: Option<usize>,
    emit_eoi: bool,
) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let eoi = clear + 1;
    let mut code_size = min_code_size + 1;
    let mut next_code = eoi + 1;
    let mut dict: BTreeMap<(u16, u8), u16> = BTreeMap::new();
    let mut w = LsbWriter::new();
    if emit_initial_clear {
        w.write(clear, code_size);
    }
    if indices.is_empty() {
        if emit_eoi {
            w.write(eoi, code_size);
        }
        return w.finish();
    }
    let mut prefix = u16::from(indices[0]);
    let mut full_codes = 0usize;
    let mut cleared_once = false;
    for &k in &indices[1..] {
        if let Some(&c) = dict.get(&(prefix, k)) {
            prefix = c;
        } else {
            w.write(prefix, code_size);
            if usize::from(next_code) < MAX_CODES {
                dict.insert((prefix, k), next_code);
                if next_code == (1u16 << code_size) && code_size < 12 {
                    code_size += 1;
                }
                next_code += 1;
            } else if let Some(delay) = delayed_clear_after.filter(|_| !cleared_once) {
                full_codes += 1;
                if full_codes >= delay {
                    w.write(clear, code_size);
                    dict.clear();
                    code_size = min_code_size + 1;
                    next_code = eoi + 1;
                    cleared_once = true;
                }
            } else if !defer_clear {
                w.write(clear, code_size);
                dict.clear();
                code_size = min_code_size + 1;
                next_code = eoi + 1;
            }
            prefix = u16::from(k);
        }
    }
    w.write(prefix, code_size);
    if emit_eoi {
        w.write(eoi, code_size);
    }
    w.finish()
}

fn encode_raw_codes(min_code_size: u8, codes: &[u16]) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let eoi = clear + 1;
    let mut cs = min_code_size + 1;
    let mut next = eoi + 1;
    let mut has_prev = false;
    let mut w = LsbWriter::new();
    for &code in codes {
        w.write(code, cs);
        if code == clear {
            cs = min_code_size + 1;
            next = eoi + 1;
            has_prev = false;
        } else if code == eoi {
            break;
        } else if has_prev && usize::from(next) < MAX_CODES {
            next += 1;
            if next == (1u16 << cs) && cs < 12 {
                cs += 1;
            }
        } else {
            has_prev = true;
        }
    }
    w.finish()
}

fn wrap_sub_blocks(data: &[u8], pattern: &[usize]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut pi = 0usize;
    while i < data.len() {
        let step = pattern[pi % pattern.len()].clamp(1, 255);
        pi += 1;
        let end = (i + step).min(data.len());
        out.push((end - i) as u8);
        out.extend_from_slice(&data[i..end]);
        i = end;
    }
    out.push(0);
    out
}

fn decode_linear_with(
    state: &mut LzwState,
    stream: &[u8],
    start_pos: usize,
    min_code_size: u8,
    pixel_count: usize,
    lut: &[[u8; 4]; 256],
) -> Result<(usize, Vec<u8>), CodecError> {
    let rgba_len = pixel_count * 4;
    let mut out = Vec::with_capacity(rgba_len);
    let mut sink = FramePixelSink::new_linear(&mut out, rgba_len, lut);
    let end = state.decode_into(stream, start_pos, min_code_size, &mut sink)?;
    Ok((end, out))
}

fn decode_interlaced_with(
    state: &mut LzwState,
    stream: &[u8],
    start_pos: usize,
    min_code_size: u8,
    width: usize,
    height: usize,
    lut: &[[u8; 4]; 256],
) -> Result<(usize, Vec<u8>), CodecError> {
    let mut out = vec![0u8; width * height * 4];
    let mut sink = FramePixelSink::new_interlaced(&mut out, lut, width, height);
    let end = state.decode_into(stream, start_pos, min_code_size, &mut sink)?;
    Ok((end, out))
}

#[test]
fn constants_and_lzw_state_size_lock() {
    assert_eq!(PIXEL_BATCH_CAP, 256);
    assert_eq!(RGBA_BATCH_PIXELS, 64);
    assert_eq!(RGBA_BATCH_BYTES, 256);
    assert_eq!(size_of::<LzwState>(), 28 * 1024);
}

#[test]
fn all_min_code_sizes_and_width_transitions() {
    let lut = lut_256(Some(2));
    let raw = prng_bytes(0x51A7_9001, 6_000);
    let mut state = LzwState::new();
    for mcs in 2u8..=8 {
        let mask = ((1u16 << mcs) - 1) as u8;
        let idx: Vec<u8> = raw.iter().map(|&b| b & mask).collect();
        let expected = indices_to_rgba(&idx, &lut);
        let enc = lzw_encode_gif(&idx, mcs, true, false, None, true);
        let stream = wrap_sub_blocks(&enc, &[7, 8, 9, 255]);
        let (end, out) = decode_linear_with(&mut state, &stream, 0, mcs, idx.len(), &lut).unwrap();
        assert_eq!(end, stream.len());
        assert_eq!(out, expected, "linear mcs={mcs}");

        let w = 75usize;
        let h = 80usize;
        let inter = interlace_indices(w, h, &idx);
        let enc_i = lzw_encode_gif(&inter, mcs, true, false, None, true);
        let stream_i = wrap_sub_blocks(&enc_i, &[13, 64, 255]);
        let (end_i, out_i) =
            decode_interlaced_with(&mut state, &stream_i, 0, mcs, w, h, &lut).unwrap();
        assert_eq!(end_i, stream_i.len());
        assert_eq!(out_i, expected, "interlaced mcs={mcs}");
    }

    for bad_mcs in [0u8, 1, 9, 12, 255] {
        let err = decode_linear_with(&mut state, &[0], 0, bad_mcs, 1, &lut).unwrap_err();
        assert_eq!(err, CodecError::InvalidLzwCode, "bad_mcs={bad_mcs}");
    }
}

#[test]
fn batch_boundary_lengths_and_sub_block_patterns() {
    let lut = lut_256(None);
    let mut state = LzwState::new();
    let lengths = [
        0usize, 1, 2, 63, 64, 65, 127, 128, 129, 255, 256, 257, 319, 320, 321, 511, 512, 513,
    ];
    let patterns: [&[usize]; 6] = [&[1], &[7], &[8], &[9], &[15], &[255]];
    for len in lengths {
        let idx = prng_bytes(0xBADC_0FFE + len as u64, len);
        let expected = indices_to_rgba(&idx, &lut);
        let enc = lzw_encode_gif(&idx, 8, true, false, None, true);
        for pat in patterns {
            let stream = wrap_sub_blocks(&enc, pat);
            let (end, out) = decode_linear_with(&mut state, &stream, 0, 8, len, &lut).unwrap();
            assert_eq!(end, stream.len());
            assert_eq!(out, expected, "linear len={len} pat={pat:?}");
        }
        if len >= 1 {
            let inter = interlace_indices(1, len, &idx);
            let enc_i = lzw_encode_gif(&inter, 8, true, false, None, true);
            let stream_i = wrap_sub_blocks(&enc_i, &[9, 31]);
            let (end_i, out_i) =
                decode_interlaced_with(&mut state, &stream_i, 0, 8, 1, len, &lut).unwrap();
            assert_eq!(end_i, stream_i.len());
            assert_eq!(out_i, expected, "interlaced 1x{len}");
        }
    }
}

#[test]
fn long_strings_past_batch_cap_and_4096_chain() {
    let lut = lut_256(None);
    let mut state = LzwState::new();

    // 34,000 identical bytes at mcs=2 emit KwKwK codes growing past lengths 64, 256, and 257.
    let run = vec![2u8; 34_000];
    let enc = lzw_encode_gif(&run, 2, true, false, None, true);
    let stream = wrap_sub_blocks(&enc, &[255]);
    let (end, out) = decode_linear_with(&mut state, &stream, 0, 2, run.len(), &lut).unwrap();
    assert_eq!(end, stream.len());
    assert_eq!(out, indices_to_rgba(&run, &lut));

    // Direct 4,096-byte chain exercises `self.stack[0..MAX_CODES]` after flushing a 3-pixel prefix.
    state.prefix[0] = NO_PREFIX;
    state.suffix[0] = 0;
    state.first[0] = 0;
    state.length[0] = 1;
    for i in 1..MAX_CODES {
        state.prefix[i] = (i - 1) as u16;
        state.suffix[i] = (i as u8).wrapping_mul(37);
        state.first[i] = 0;
        state.length[i] = (i + 1) as u16;
    }
    let mut expected_idx = vec![9u8, 10, 11];
    for i in 0..MAX_CODES {
        expected_idx.push((i as u8).wrapping_mul(37));
    }
    let rgba_len = expected_idx.len() * 4;
    let mut direct_out = Vec::with_capacity(rgba_len);
    let mut sink = FramePixelSink::new_linear(&mut direct_out, rgba_len, &lut);
    let mut batch = PixelBatch::new(sink.remaining_pixels());
    for b in [9u8, 10, 11] {
        batch.push(b, &mut sink).unwrap();
    }
    state.push_code((MAX_CODES - 1) as u16, &mut batch, &mut sink).unwrap();
    batch.flush(&mut sink).unwrap();
    assert_eq!(sink.remaining_pixels(), 0);
    assert_eq!(direct_out, indices_to_rgba(&expected_idx, &lut));

    // Overflowing by 1 pixel on a 4,096-byte chain rejects immediately with TrailingData.
    let mut short_out = Vec::with_capacity((MAX_CODES - 1) * 4);
    let mut short_sink = FramePixelSink::new_linear(&mut short_out, (MAX_CODES - 1) * 4, &lut);
    let mut short_batch = PixelBatch::new(short_sink.remaining_pixels());
    assert_eq!(
        state.push_code((MAX_CODES - 1) as u16, &mut short_batch, &mut short_sink),
        Err(CodecError::TrailingData)
    );
}

#[test]
fn kwkwk_across_batch_boundaries() {
    let lut = lut_256(None);
    let mut state = LzwState::new();
    for prefix_len in [63usize, 64, 65, 254, 255, 256, 257] {
        // Single-byte `prev` KwKwK across the boundary.
        let mut codes = vec![256u16];
        let mut expected_idx = Vec::with_capacity(prefix_len + 2);
        for i in 0..prefix_len {
            let b = (i & 0xFF) as u8;
            codes.push(u16::from(b));
            expected_idx.push(b);
        }
        let last = ((prefix_len - 1) & 0xFF) as u8;
        let kw_code = (258 + prefix_len - 1) as u16;
        codes.push(kw_code);
        codes.push(257);
        expected_idx.push(last);
        expected_idx.push(last);
        let stream = wrap_sub_blocks(&encode_raw_codes(8, &codes), &[17, 255]);
        let (end, out) =
            decode_linear_with(&mut state, &stream, 0, 8, expected_idx.len(), &lut).unwrap();
        assert_eq!(end, stream.len());
        assert_eq!(out, indices_to_rgba(&expected_idx, &lut), "single kwkwk prefix={prefix_len}");

        // Multi-byte `prev` KwKwK (`[10, 11]` -> `[10, 11, 10]`) straddling the boundary.
        let mut mcodes = vec![256u16];
        let mut mexp = Vec::with_capacity(prefix_len + 5);
        for i in 0..(prefix_len - 2) {
            let b = (i & 0xFF) as u8;
            mcodes.push(u16::from(b));
            mexp.push(b);
        }
        mcodes.push(10);
        mcodes.push(11);
        mexp.extend_from_slice(&[10, 11]);
        let pair_code = (258 + prefix_len - 2) as u16;
        let next_kw = pair_code + 2;
        mcodes.push(pair_code);
        mcodes.push(next_kw);
        mcodes.push(257);
        mexp.extend_from_slice(&[10, 11, 10, 11, 10]);
        let mstream = wrap_sub_blocks(&encode_raw_codes(8, &mcodes), &[11, 255]);
        let (mend, mout) =
            decode_linear_with(&mut state, &mstream, 0, 8, mexp.len(), &lut).unwrap();
        assert_eq!(mend, mstream.len());
        assert_eq!(mout, indices_to_rgba(&mexp, &lut), "multi kwkwk prefix={prefix_len}");
    }
}

#[test]
fn clear_code_and_deferred_clear_table_full() {
    let lut = lut_256(None);
    let raw = prng_bytes(0xC1EA_4096, 18_000);
    let mut state = LzwState::new();
    for mcs in [2u8, 4, 8] {
        let mask = ((1u16 << mcs) - 1) as u8;
        let idx: Vec<u8> = raw.iter().map(|&b| b & mask).collect();
        let expected = indices_to_rgba(&idx, &lut);
        for (init_clear, defer, delay) in
            [(true, false, None), (true, true, None), (true, true, Some(500)), (false, true, None)]
        {
            let enc = lzw_encode_gif(&idx, mcs, init_clear, defer, delay, true);
            let stream = wrap_sub_blocks(&enc, &[255]);
            let (end, out) =
                decode_linear_with(&mut state, &stream, 0, mcs, idx.len(), &lut).unwrap();
            assert_eq!(end, stream.len());
            assert_eq!(out, expected, "mcs={mcs} init={init_clear} defer={defer} delay={delay:?}");
        }
    }

    // Multiple consecutive clear codes mid-batch keep prior pixels intact.
    let codes = [256u16, 256, 1, 2, 256, 256, 3, 4, 257];
    let stream = wrap_sub_blocks(&encode_raw_codes(8, &codes), &[8]);
    let (end, out) = decode_linear_with(&mut state, &stream, 0, 8, 4, &lut).unwrap();
    assert_eq!(end, stream.len());
    assert_eq!(out, indices_to_rgba(&[1, 2, 3, 4], &lut));
}

#[test]
fn early_eoi_omitted_eoi_truncation_and_start_offset() {
    let lut = lut_256(None);
    let mut state = LzwState::new();
    for len in [1usize, 64, 255, 256, 257, 300] {
        let idx = prng_bytes(0xE010_0000 + len as u64, len);
        let expected = indices_to_rgba(&idx, &lut);

        // Omitted EOI succeeds only when the exact pixel count was decoded.
        let enc_no_eoi = lzw_encode_gif(&idx, 8, true, false, None, false);
        let stream_no_eoi = wrap_sub_blocks(&enc_no_eoi, &[8, 255]);
        let (end, out) = decode_linear_with(&mut state, &stream_no_eoi, 0, 8, len, &lut).unwrap();
        assert_eq!(end, stream_no_eoi.len());
        assert_eq!(out, expected, "no-eoi len={len}");

        // 1 pixel short (with and without EOI) fails with UnexpectedEof.
        for emit_eoi in [true, false] {
            let short = lzw_encode_gif(&idx[..len - 1], 8, true, false, None, emit_eoi);
            let s = wrap_sub_blocks(&short, &[8]);
            assert_eq!(
                decode_linear_with(&mut state, &s, 0, 8, len, &lut).unwrap_err(),
                CodecError::UnexpectedEof,
                "short len={len} eoi={emit_eoi}"
            );
        }
    }

    // Extra trailing sub-block after EOI is drained; leading bytes before `start_pos` are skipped.
    let idx = prng_bytes(0x7777, 130);
    let enc = lzw_encode_gif(&idx, 8, true, false, None, true);
    let mut stream = vec![0xDE, 0xAD, 0xBE, 0xEF];
    let mut body = wrap_sub_blocks(&enc, &[16]);
    body.pop(); // drop 0x00 terminator temporarily
    body.extend_from_slice(&[3, 0xAA, 0xBB, 0xCC, 0x00]);
    stream.extend_from_slice(&body);
    let (end, out) = decode_linear_with(&mut state, &stream, 4, 8, idx.len(), &lut).unwrap();
    assert_eq!(end, stream.len());
    assert_eq!(out, indices_to_rgba(&idx, &lut));

    // Missing 0x00 terminator after full frame + EOI returns UnexpectedEof.
    let mut no_term = wrap_sub_blocks(&enc, &[16]);
    no_term.pop();
    assert_eq!(
        decode_linear_with(&mut state, &no_term, 0, 8, idx.len(), &lut).unwrap_err(),
        CodecError::UnexpectedEof
    );

    // Truncated sub-block payload (declared length > available bytes) returns UnexpectedEof.
    let trunc = [10u8, 1, 2, 3];
    assert_eq!(
        decode_linear_with(&mut state, &trunc, 0, 2, 4, &lut).unwrap_err(),
        CodecError::UnexpectedEof
    );
}

#[test]
fn overflow_and_error_precedence() {
    let lut = lut_256(None);
    let mut state = LzwState::new();

    for len in [1usize, 64, 255, 256, 257] {
        let mut over = prng_bytes(0x0F0F + len as u64, len);
        over.push(5);
        let stream = wrap_sub_blocks(&lzw_encode_gif(&over, 8, true, false, None, true), &[255]);
        assert_eq!(
            decode_linear_with(&mut state, &stream, 0, 8, len, &lut).unwrap_err(),
            CodecError::TrailingData,
            "linear overflow len={len}"
        );
        assert_eq!(
            decode_interlaced_with(&mut state, &stream, 0, 8, 1, len, &lut).unwrap_err(),
            CodecError::TrailingData,
            "interlaced overflow len={len}"
        );
    }

    // Overflow while the 256-byte batch is still partially full, followed by a genuinely invalid
    // code (mcs=3: clear=8, next_code=10; after 0 and 1, next_code=11, so 12 > next_code) and a
    // truncated sub-block, must still report TrailingData immediately (not defer until flush).
    let mut bw = LsbWriter::new();
    bw.write(8, 4); // clear (mcs=3, next_code=10)
    bw.write(0, 4); // px 1
    bw.write(1, 4); // px 2 (overflows 1-pixel sink; next_code=11 if accepted)
    bw.write(12, 4); // invalid code (12 > next_code=11)
    let raw = bw.finish();
    let mut stream = vec![raw.len() as u8];
    stream.extend_from_slice(&raw);
    stream.extend_from_slice(&[20, 1, 2]); // truncated second sub-block
    assert_eq!(
        decode_linear_with(&mut state, &stream, 0, 3, 1, &lut).unwrap_err(),
        CodecError::TrailingData
    );
    // Confirm the same stream indeed hits InvalidLzwCode when pixel 2 does not overflow.
    assert_eq!(
        decode_linear_with(&mut state, &stream, 0, 3, 4, &lut).unwrap_err(),
        CodecError::InvalidLzwCode
    );

    // KwKwK immediately after a mid-stream clear resets `prev_code` and fails with InvalidLzwCode.
    let mut bw_kw = LsbWriter::new();
    for (code, bits) in [(4u16, 3u8), (0, 3), (4, 3), (6, 3)] {
        bw_kw.write(code, bits);
    }
    let kw_stream = wrap_sub_blocks(&bw_kw.finish(), &[8]);
    assert_eq!(
        decode_linear_with(&mut state, &kw_stream, 0, 2, 4, &lut).unwrap_err(),
        CodecError::InvalidLzwCode
    );

    // KwKwK whose prefix fills pixel 256 and whose trailing byte is pixel 257 -> TrailingData.
    let mut kw256 = vec![256u16];
    for i in 0..255u16 {
        kw256.push(i);
    }
    kw256.push(258 + 254); // [254, 254] -> pixels 256 and 257
    kw256.push(257);
    let kw256_stream = wrap_sub_blocks(&encode_raw_codes(8, &kw256), &[255]);
    assert_eq!(
        decode_linear_with(&mut state, &kw256_stream, 0, 8, 256, &lut).unwrap_err(),
        CodecError::TrailingData
    );

    // InvalidLzwCode inside an 8+ byte sub-block followed by a truncated sub-block does not
    // read past the active sub-block boundary.
    let mut bw_bad = LsbWriter::new();
    bw_bad.write(4, 3);
    bw_bad.write(7, 3);
    let mut bad_bytes = bw_bad.finish();
    bad_bytes.resize(12, 0);
    let mut bad_stream = vec![bad_bytes.len() as u8];
    bad_stream.extend_from_slice(&bad_bytes);
    bad_stream.extend_from_slice(&[20, 1, 2]);
    assert_eq!(
        decode_linear_with(&mut state, &bad_stream, 0, 2, 16, &lut).unwrap_err(),
        CodecError::InvalidLzwCode
    );

    // Reusing `LzwState` after an error still decodes a subsequent valid frame cleanly.
    let ok_idx = prng_bytes(0x0A11_C0DE, 300);
    let ok_stream = wrap_sub_blocks(&lzw_encode_gif(&ok_idx, 8, true, false, None, true), &[255]);
    let (end, out) = decode_linear_with(&mut state, &ok_stream, 0, 8, ok_idx.len(), &lut).unwrap();
    assert_eq!(end, ok_stream.len());
    assert_eq!(out, indices_to_rgba(&ok_idx, &lut));
}

#[test]
fn interlaced_geometry_and_direct_sink_contracts() {
    let lut = lut_256(Some(7));
    let mut state = LzwState::new();
    for w in [1usize, 2, 3, 7, 16, 63, 64, 65] {
        for h in [1usize, 2, 3, 4, 5, 8, 9, 17] {
            let linear = prng_bytes((w * 100 + h) as u64, w * h);
            let inter = interlace_indices(w, h, &linear);
            let stream =
                wrap_sub_blocks(&lzw_encode_gif(&inter, 8, true, false, None, true), &[255]);
            let (end, out) = decode_interlaced_with(&mut state, &stream, 0, 8, w, h, &lut).unwrap();
            assert_eq!(end, stream.len());
            assert_eq!(out, indices_to_rgba(&linear, &lut), "interlaced {w}x{h}");
        }
    }

    // Direct linear sink across 0/64/256/300-pixel slices and atomic overflow rejection.
    let total = 1_258usize;
    let src = prng_bytes(0xD14E_C700, total);
    let mut out = Vec::with_capacity(total * 4);
    let mut sink = FramePixelSink::new_linear(&mut out, total * 4, &lut);
    let mut off = 0usize;
    for sz in [0usize, 1, 63, 64, 65, 128, 191, 256, 300, 190] {
        sink.push_slice(&src[off..off + sz]).unwrap();
        off += sz;
        assert_eq!(sink.remaining_pixels(), total - off);
    }
    assert_eq!(off, total);
    assert_eq!(sink.push_slice(&[0]), Err(CodecError::TrailingData));
    assert_eq!(sink.push_slice(&[]), Ok(()));
    assert_eq!(out, indices_to_rgba(&src, &lut));

    // Zero-pixel linear sink accepts empty slice and rejects non-empty slice.
    let mut empty = Vec::new();
    let mut empty_sink = FramePixelSink::new_linear(&mut empty, 0, &lut);
    assert_eq!(empty_sink.remaining_pixels(), 0);
    assert_eq!(empty_sink.push_slice(&[]), Ok(()));
    assert_eq!(empty_sink.push_slice(&[1]), Err(CodecError::TrailingData));

    // Direct linear sink rejects a straddling slice atomically without partial writes.
    let mut lpart = Vec::with_capacity(63 * 4);
    let mut lsink = FramePixelSink::new_linear(&mut lpart, 63 * 4, &lut);
    lsink.push_slice(&src[..60]).unwrap();
    assert_eq!(lsink.remaining_pixels(), 3);
    assert_eq!(lsink.push_slice(&src[60..64]), Err(CodecError::TrailingData));
    assert_eq!(lsink.remaining_pixels(), 3);
    assert_eq!(lpart, indices_to_rgba(&src[..60], &lut));

    // Direct interlaced sink writes the accepted prefix up to the frame boundary before failing.
    let mut ibuf = [0xEEu8; 7 * 9 * 4];
    let mut isink = FramePixelSink::new_interlaced(&mut ibuf, &lut, 7, 9);
    isink.push_slice(&src[..60]).unwrap();
    assert_eq!(isink.remaining_pixels(), 3);
    assert_eq!(isink.push_slice(&src[60..64]), Err(CodecError::TrailingData));
    assert_eq!(isink.remaining_pixels(), 0);
    assert_eq!(isink.push_slice(&[99]), Err(CodecError::TrailingData));
    assert_eq!(isink.push_slice(&[]), Ok(()));
    assert_eq!(
        ibuf.as_slice(),
        scatter_interlaced_partial(7, 9, &src[..63], &lut, 0xEE).as_slice()
    );
}

fn scatter_interlaced_partial(
    width: usize,
    height: usize,
    indices: &[u8],
    lut: &[[u8; 4]; 256],
    fill: u8,
) -> Vec<u8> {
    let mut out = vec![fill; width * height * 4];
    let mut pos = 0usize;
    for (start, step) in [(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < height && pos < indices.len() {
            let take = width.min(indices.len() - pos);
            for x in 0..take {
                let d = (y * width + x) * 4;
                out[d..d + 4].copy_from_slice(&lut[usize::from(indices[pos + x])]);
            }
            pos += take;
            y += step;
        }
    }
    out
}

fn decode_linear_err(
    state: &mut LzwState,
    stream: &[u8],
    min_code_size: u8,
    pixel_count: usize,
    lut: &[[u8; 4]; 256],
) -> (CodecError, usize, Vec<u8>) {
    let rgba_len = pixel_count * 4;
    let mut out = Vec::with_capacity(rgba_len);
    let mut sink = FramePixelSink::new_linear(&mut out, rgba_len, lut);
    let err = state.decode_into(stream, 0, min_code_size, &mut sink).unwrap_err();
    let rem = sink.remaining_pixels();
    (err, rem, out)
}

fn decode_interlaced_err(
    state: &mut LzwState,
    stream: &[u8],
    min_code_size: u8,
    width: usize,
    height: usize,
    lut: &[[u8; 4]; 256],
) -> (CodecError, usize, Vec<u8>) {
    let mut out = vec![0xEEu8; width * height * 4];
    let mut sink = FramePixelSink::new_interlaced(&mut out, lut, width, height);
    let err = state.decode_into(stream, 0, min_code_size, &mut sink).unwrap_err();
    let rem = sink.remaining_pixels();
    (err, rem, out)
}

#[test]
fn partial_output_bytes_on_error_linear_and_interlaced() {
    let lut = lut_256(Some(7));
    let mut state = LzwState::new();

    // 1. One-pixel overflow (mcs=3: clear=8, 0, 1, invalid 12) + 4-px sink -> InvalidLzwCode.
    let mut bw = LsbWriter::new();
    for code in [8u16, 0, 1, 12] {
        bw.write(code, 4);
    }
    let raw = bw.finish();
    let mut over_stream = vec![raw.len() as u8];
    over_stream.extend_from_slice(&raw);
    over_stream.extend_from_slice(&[20, 1, 2]);
    let (le, lrem, lout) = decode_linear_err(&mut state, &over_stream, 3, 1, &lut);
    assert_eq!((le, lrem), (CodecError::TrailingData, 0));
    assert_eq!(lout, indices_to_rgba(&[0], &lut));
    let (ie, irem, iout) = decode_interlaced_err(&mut state, &over_stream, 3, 1, 1, &lut);
    assert_eq!((ie, irem), (CodecError::TrailingData, 0));
    assert_eq!(iout, scatter_interlaced_partial(1, 1, &[0], &lut, 0xEE));

    let (le4, lrem4, lout4) = decode_linear_err(&mut state, &over_stream, 3, 4, &lut);
    assert_eq!((le4, lrem4), (CodecError::InvalidLzwCode, 2));
    assert_eq!(lout4, indices_to_rgba(&[0, 1], &lut));
    let (ie4, irem4, iout4) = decode_interlaced_err(&mut state, &over_stream, 3, 2, 2, &lut);
    assert_eq!((ie4, irem4), (CodecError::InvalidLzwCode, 2));
    assert_eq!(iout4, scatter_interlaced_partial(2, 2, &[0, 1], &lut, 0xEE));

    // 2. Early EOI (sub-batch 3 pixels into 2x3 / 5x1, and cross-batch 300 pixels into 310x1).
    let early = wrap_sub_blocks(&lzw_encode_gif(&[3, 7, 9], 8, true, false, None, true), &[8]);
    let (el, er, eo) = decode_linear_err(&mut state, &early, 8, 5, &lut);
    assert_eq!((el, er), (CodecError::UnexpectedEof, 2));
    assert_eq!(eo, indices_to_rgba(&[3, 7, 9], &lut));
    let (eli, eri, eoi) = decode_interlaced_err(&mut state, &early, 8, 2, 3, &lut);
    assert_eq!((eli, eri), (CodecError::UnexpectedEof, 3));
    assert_eq!(eoi, scatter_interlaced_partial(2, 3, &[3, 7, 9], &lut, 0xEE));

    let px300 = prng_bytes(0xEA41_7300, 300);
    let early300 = wrap_sub_blocks(&lzw_encode_gif(&px300, 8, true, false, None, true), &[255]);
    let (e3, r3, o3) = decode_linear_err(&mut state, &early300, 8, 310, &lut);
    assert_eq!((e3, r3), (CodecError::UnexpectedEof, 10));
    assert_eq!(o3, indices_to_rgba(&px300, &lut));

    // 3. Invalid code (KwKwK) immediately after mid-stream clear flushes the prior accepted pixel.
    let mut bw_clr = LsbWriter::new();
    for code in [4u16, 2, 4, 6] {
        bw_clr.write(code, 3);
    }
    let clr_stream = wrap_sub_blocks(&bw_clr.finish(), &[8]);
    let (cl, cr, co) = decode_linear_err(&mut state, &clr_stream, 2, 4, &lut);
    assert_eq!((cl, cr), (CodecError::InvalidLzwCode, 3));
    assert_eq!(co, indices_to_rgba(&[2], &lut));
    let (cli, cri, coi) = decode_interlaced_err(&mut state, &clr_stream, 2, 2, 2, &lut);
    assert_eq!((cli, cri), (CodecError::InvalidLzwCode, 3));
    assert_eq!(coi, scatter_interlaced_partial(2, 2, &[2], &lut, 0xEE));

    // 4. Truncated sub-block after emitting 3 pixels flushes those 3 pixels before UnexpectedEof.
    // Use mcs=3 (4 codes * 4 bits = 16 bits) so no trailing zero padding bits decode a 4th pixel.
    let mut bw_tr = LsbWriter::new();
    for code in [8u16, 1, 2, 3] {
        bw_tr.write(code, 4);
    }
    let tr_raw = bw_tr.finish();
    let mut tr_stream = vec![tr_raw.len() as u8];
    tr_stream.extend_from_slice(&tr_raw);
    tr_stream.extend_from_slice(&[10, 0xAA]); // truncated second sub-block
    let (tl, tr, to) = decode_linear_err(&mut state, &tr_stream, 3, 10, &lut);
    assert_eq!((tl, tr), (CodecError::UnexpectedEof, 7));
    assert_eq!(to, indices_to_rgba(&[1, 2, 3], &lut));
    let (tli, tri, toi) = decode_interlaced_err(&mut state, &tr_stream, 3, 2, 5, &lut);
    assert_eq!((tli, tri), (CodecError::UnexpectedEof, 7));
    assert_eq!(toi, scatter_interlaced_partial(2, 5, &[1, 2, 3], &lut, 0xEE));

    // 5. Missing 0x00 terminator after full frame + EOI still flushes all 10 accepted pixels.
    let px10 = prng_bytes(0x0010_7E40, 10);
    let mut no_term = wrap_sub_blocks(&lzw_encode_gif(&px10, 8, true, false, None, true), &[16]);
    no_term.pop();
    let (nl, nr, no) = decode_linear_err(&mut state, &no_term, 8, 10, &lut);
    assert_eq!((nl, nr), (CodecError::UnexpectedEof, 0));
    assert_eq!(no, indices_to_rgba(&px10, &lut));
    let (nli, nri, noi) = decode_interlaced_err(&mut state, &no_term, 8, 2, 5, &lut);
    assert_eq!((nli, nri), (CodecError::UnexpectedEof, 0));
    assert_eq!(noi, scatter_interlaced_partial(2, 5, &px10, &lut, 0xEE));

    // 6. KwKwK overflow at pixel 257 flushes all 256 accepted pixels (1,024 RGBA bytes).
    let mut kw256 = vec![256u16];
    let mut kw_exp = Vec::with_capacity(256);
    for i in 0..255u16 {
        kw256.push(i);
        kw_exp.push(i as u8);
    }
    kw256.push(258 + 254); // [254, 254]: byte 0 fills pixel 256, byte 1 overflows pixel 257
    kw256.push(257);
    kw_exp.push(254);
    let kw_stream = wrap_sub_blocks(&encode_raw_codes(8, &kw256), &[255]);
    let (kl, kr, ko) = decode_linear_err(&mut state, &kw_stream, 8, 256, &lut);
    assert_eq!((kl, kr), (CodecError::TrailingData, 0));
    assert_eq!(ko.len(), 256 * 4);
    assert_eq!(ko, indices_to_rgba(&kw_exp, &lut));
    let (kli, kri, koi) = decode_interlaced_err(&mut state, &kw_stream, 8, 16, 16, &lut);
    assert_eq!((kli, kri), (CodecError::TrailingData, 0));
    assert_eq!(koi, scatter_interlaced_partial(16, 16, &kw_exp, &lut, 0xEE));

    // 7. Straddling multi-pixel dictionary code (len 3 into remaining 2):
    // clear(4), 1, 2 (6=[1,2]), 6 (7=[2,1], cs->4), 3 (8=[1,2,3]), 8 -> 5 + 3 = 8 > 7.
    let mut bw_str = LsbWriter::new();
    for (code, bits) in [(4u16, 3u8), (1, 3), (2, 3), (6, 3), (3, 4), (8, 4), (5, 4)] {
        bw_str.write(code, bits);
    }
    let str_stream = wrap_sub_blocks(&bw_str.finish(), &[16]);
    // Linear rejects the straddling 3-pixel code atomically, keeping only the 5 prior pixels.
    let (sl, sr, so) = decode_linear_err(&mut state, &str_stream, 2, 7, &lut);
    assert_eq!((sl, sr), (CodecError::TrailingData, 2));
    assert_eq!(so, indices_to_rgba(&[1, 2, 1, 2, 3], &lut));
    // Interlaced writes the 2 accepted prefix pixels [1, 2] of code 8 across passes before failing.
    let (sli, sri, soi) = decode_interlaced_err(&mut state, &str_stream, 2, 1, 7, &lut);
    assert_eq!((sli, sri), (CodecError::TrailingData, 0));
    assert_eq!(soi, scatter_interlaced_partial(1, 7, &[1, 2, 1, 2, 3, 1, 2], &lut, 0xEE));

    // 8. Long 4,096-byte chain overflowing remaining=4,095 on interlaced vs linear sinks.
    state.prefix[0] = NO_PREFIX;
    state.suffix[0] = 0;
    state.first[0] = 0;
    state.length[0] = 1;
    let mut chain_exp = Vec::with_capacity(MAX_CODES + 3);
    chain_exp.extend_from_slice(&[9, 10, 11, 0]);
    for i in 1..MAX_CODES {
        state.prefix[i] = (i - 1) as u16;
        let b = (i as u8).wrapping_mul(37);
        state.suffix[i] = b;
        state.first[i] = 0;
        state.length[i] = (i + 1) as u16;
        chain_exp.push(b);
    }
    let frame_px = 3 + (MAX_CODES - 1); // 4,098 = 2 * 2,049
    let mut lin_long = Vec::with_capacity(frame_px * 4);
    let mut lin_sink = FramePixelSink::new_linear(&mut lin_long, frame_px * 4, &lut);
    let mut lin_batch = PixelBatch::new(lin_sink.remaining_pixels());
    for b in [9u8, 10, 11] {
        lin_batch.push(b, &mut lin_sink).unwrap();
    }
    assert_eq!(
        state.push_code((MAX_CODES - 1) as u16, &mut lin_batch, &mut lin_sink),
        Err(CodecError::TrailingData)
    );
    lin_batch.flush(&mut lin_sink).unwrap();
    assert_eq!(lin_sink.remaining_pixels(), MAX_CODES - 1);
    assert_eq!(lin_long, indices_to_rgba(&[9, 10, 11], &lut));

    let mut int_long = vec![0xEEu8; frame_px * 4];
    let mut int_sink = FramePixelSink::new_interlaced(&mut int_long, &lut, 2, 2_049);
    let mut int_batch = PixelBatch::new(int_sink.remaining_pixels());
    for b in [9u8, 10, 11] {
        int_batch.push(b, &mut int_sink).unwrap();
    }
    assert_eq!(
        state.push_code((MAX_CODES - 1) as u16, &mut int_batch, &mut int_sink),
        Err(CodecError::TrailingData)
    );
    int_batch.flush(&mut int_sink).unwrap();
    assert_eq!(int_sink.remaining_pixels(), 0);
    assert_eq!(int_long, scatter_interlaced_partial(2, 2_049, &chain_exp[..frame_px], &lut, 0xEE));
}
