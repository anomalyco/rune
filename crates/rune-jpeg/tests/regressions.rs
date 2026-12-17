//! Regression tests for DQT snapshotting, single-component MCU geometry, EOI enforcement,
//! Huffman all-ones rejection, progressive progression/coverage, ZRL bounds, DNL height, and
//! column-then-row IDCT parity.

use rune_jpeg::{
    ColorSpace, DecodeLimits, Encoding, JpegError, decode_info, decode_raw, decode_rgb8,
    decode_rgba8, decode_rgba8_into,
};

const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

const DC_12_BITS: [u8; 16] = [0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const DC_12_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_256_BITS: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 255, 1, 0, 0, 0, 0, 0, 0, 0];

fn ac_256_vals() -> Vec<u8> {
    (0u8..=255).collect()
}

fn push_seg(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    let len = u16::try_from(payload.len() + 2).expect("segment fits u16");
    out.push(0xFF);
    out.push(marker);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
}

fn push_dqt8(out: &mut Vec<u8>, id: u8, q_val: u8) {
    let mut p = vec![id];
    p.extend_from_slice(&[q_val; 64]);
    push_seg(out, 0xDB, &p);
}

fn push_dht(out: &mut Vec<u8>, class_id: u8, bits: &[u8; 16], vals: &[u8]) {
    let mut p = Vec::with_capacity(17 + vals.len());
    p.push(class_id);
    p.extend_from_slice(bits);
    p.extend_from_slice(vals);
    push_seg(out, 0xC4, &p);
}

fn push_sof(out: &mut Vec<u8>, marker: u8, w: u16, h: u16, comps: &[(u8, u8, u8, u8)]) {
    let mut p = Vec::with_capacity(6 + comps.len() * 3);
    p.push(8);
    p.extend_from_slice(&h.to_be_bytes());
    p.extend_from_slice(&w.to_be_bytes());
    p.push(comps.len() as u8);
    for &(id, hs, vs, qt) in comps {
        p.push(id);
        p.push((hs << 4) | vs);
        p.push(qt);
    }
    push_seg(out, marker, &p);
}

fn push_sos(out: &mut Vec<u8>, comps: &[(u8, u8)], ss: u8, se: u8, ah: u8, al: u8) {
    let mut p = Vec::with_capacity(4 + comps.len() * 2);
    p.push(comps.len() as u8);
    for &(cs, td_ta) in comps {
        p.push(cs);
        p.push(td_ta);
    }
    p.push(ss);
    p.push(se);
    p.push((ah << 4) | al);
    push_seg(out, 0xDA, &p);
}

struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { buf: Vec::new(), acc: 0, bits: 0 }
    }

    fn put(&mut self, val: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.acc = (self.acc << n) | u64::from(val & ((1u32 << n) - 1));
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            let b = ((self.acc >> self.bits) & 0xFF) as u8;
            self.buf.push(b);
            if b == 0xFF {
                self.buf.push(0x00);
            }
        }
        self.acc &= (1u64 << self.bits) - 1;
    }

    fn put_ac(&mut self, sym: u8) {
        if sym < 255 {
            self.put(u32::from(sym), 8);
        } else {
            self.put(0x1FE, 9);
        }
    }

    fn put_dc_diff(&mut self, diff: i32) {
        if diff == 0 {
            self.put(0, 4);
            return;
        }
        let abs = diff.unsigned_abs();
        let cat = 32 - abs.leading_zeros();
        let bits = if diff > 0 { abs } else { ((1u32 << cat) - 1) - abs };
        self.put(cat, 4);
        self.put(bits, cat);
    }

    fn put_dc_only(&mut self, dc: i32, pred: &mut i32) {
        self.put_dc_diff(dc - *pred);
        *pred = dc;
        self.put_ac(0x00);
    }

    fn flush_ones(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.put((1u32 << pad) - 1, pad);
        }
    }

    fn push_marker(&mut self, marker: u8) {
        self.flush_ones();
        self.buf.push(0xFF);
        self.buf.push(marker);
    }

    fn finish(mut self) -> Vec<u8> {
        self.flush_ones();
        self.buf
    }
}

fn push_std_tables(out: &mut Vec<u8>) {
    push_dht(out, 0x00, &DC_12_BITS, &DC_12_VALS);
    push_dht(out, 0x10, &AC_256_BITS, &ac_256_vals());
}

fn encode_block(bw: &mut BitWriter, coeffs: &[i16; 64], pred: &mut i32) {
    let dc = i32::from(coeffs[0]);
    bw.put_dc_diff(dc - *pred);
    *pred = dc;
    let mut run = 0u8;
    for &zi in &ZIGZAG[1..] {
        let v = i32::from(coeffs[zi]);
        if v == 0 {
            run += 1;
            continue;
        }
        let abs = v.unsigned_abs();
        let cat = 32 - abs.leading_zeros();
        let bits = if v > 0 { abs } else { ((1u32 << cat) - 1) - abs };
        bw.put_ac((run << 4) | (cat as u8));
        bw.put(bits, cat);
        run = 0;
    }
    if run > 0 {
        bw.put_ac(0x00);
    }
}

#[test]
fn dqt_snapshot_on_first_scan_sequential_and_progressive() {
    // Non-interleaved 3-component RGB sharing quant slot 0: R uses Q=1, G redefines Q=2,
    // B redefines Q=4, each with DC=80 -> R = 128+10=138, G = 128+20=148, B = 128+40=168.
    let mut seq = vec![0xFF, 0xD8];
    push_seg(&mut seq, 0xEE, b"Adobe\x00\x64\x00\x00\x00\x00\x00");
    push_sof(&mut seq, 0xC0, 8, 8, &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_std_tables(&mut seq);
    for &(id, q) in &[(1u8, 1u8), (2, 2), (3, 4)] {
        push_dqt8(&mut seq, 0, q);
        push_sos(&mut seq, &[(id, 0x00)], 0, 63, 0, 0);
        let mut bw = BitWriter::new();
        let mut pred = 0;
        bw.put_dc_only(80, &mut pred);
        seq.extend_from_slice(&bw.finish());
    }
    seq.extend_from_slice(&[0xFF, 0xD9]);
    let dec = decode_rgb8(&seq, DecodeLimits::default()).unwrap();
    assert_eq!(&dec.pixels[..3], &[138, 148, 168]);

    // Progressive grayscale: DC scan uses Q=1 (DC=80 -> 138), then DQT redefines Q=10 before AC scan;
    // component keeps its first-scan snapshot Q=1 (not Q=10 -> 228).
    let mut prog = vec![0xFF, 0xD8];
    push_dqt8(&mut prog, 0, 1);
    push_sof(&mut prog, 0xC2, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut prog);
    push_sos(&mut prog, &[(1, 0x00)], 0, 0, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_dc_diff(80);
    prog.extend_from_slice(&bw.finish());
    push_dqt8(&mut prog, 0, 10);
    push_sos(&mut prog, &[(1, 0x00)], 1, 63, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_ac(0x00);
    prog.extend_from_slice(&bw.finish());
    prog.extend_from_slice(&[0xFF, 0xD9]);
    let dp = decode_raw(&prog, DecodeLimits::default()).unwrap();
    assert_eq!(dp.info.encoding, Encoding::Progressive);
    assert!(dp.pixels.iter().all(|&v| v == 138));
}

#[test]
fn single_component_non_interleaved_1_block_mcu_with_2x2_sampling() {
    // 8x8 grayscale with 2x2 sampling: ITU-T T.81 §A.2.2 encodes exactly 1 block (NOT 4).
    let mut j8 = vec![0xFF, 0xD8];
    push_dqt8(&mut j8, 0, 1);
    push_sof(&mut j8, 0xC0, 8, 8, &[(1, 2, 2, 0)]);
    push_std_tables(&mut j8);
    push_sos(&mut j8, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    let mut pred = 0;
    bw.put_dc_only((200 - 128) * 8, &mut pred);
    j8.extend_from_slice(&bw.finish());
    j8.extend_from_slice(&[0xFF, 0xD9]);
    let d8 = decode_raw(&j8, DecodeLimits::default()).unwrap();
    assert_eq!(d8.pixels, vec![200u8; 64]);

    // 16x8 grayscale with 2x2 sampling and DRI=1: 2 single-block MCUs separated by RST0.
    let mut j16 = vec![0xFF, 0xD8];
    push_dqt8(&mut j16, 0, 1);
    push_sof(&mut j16, 0xC0, 16, 8, &[(1, 2, 2, 0)]);
    push_std_tables(&mut j16);
    push_seg(&mut j16, 0xDD, &1u16.to_be_bytes());
    push_sos(&mut j16, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    let mut pred = 0;
    bw.put_dc_only((60 - 128) * 8, &mut pred);
    bw.push_marker(0xD0);
    pred = 0;
    bw.put_dc_only((210 - 128) * 8, &mut pred);
    j16.extend_from_slice(&bw.finish());
    j16.extend_from_slice(&[0xFF, 0xD9]);
    let d16 = decode_raw(&j16, DecodeLimits::default()).unwrap();
    for y in 0..8 {
        for x in 0..16 {
            assert_eq!(d16.pixels[y * 16 + x], if x < 8 { 60 } else { 210 });
        }
    }

    // 12x12 grayscale with 2x2 sampling: 2x2 = 4 blocks in raster order (NOT 1 MCU).
    let mut j12 = vec![0xFF, 0xD8];
    push_dqt8(&mut j12, 0, 1);
    push_sof(&mut j12, 0xC0, 12, 12, &[(1, 2, 2, 0)]);
    push_std_tables(&mut j12);
    push_sos(&mut j12, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    let mut pred = 0;
    for s in [40, 100, 160, 220] {
        bw.put_dc_only((s - 128) * 8, &mut pred);
    }
    j12.extend_from_slice(&bw.finish());
    j12.extend_from_slice(&[0xFF, 0xD9]);
    let d12 = decode_raw(&j12, DecodeLimits::default()).unwrap();
    assert_eq!(d12.pixels[0], 40);
    assert_eq!(d12.pixels[10], 100);
    assert_eq!(d12.pixels[10 * 12], 160);
    assert_eq!(d12.pixels[10 * 12 + 10], 220);
}

#[test]
fn missing_eoi_rejected_and_trailing_scan_respects_max_scans() {
    let lim = DecodeLimits::default();

    // Baseline 1x1 (8x8 gray).
    let mut seq1 = vec![0xFF, 0xD8];
    push_dqt8(&mut seq1, 0, 1);
    push_sof(&mut seq1, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut seq1);
    push_sos(&mut seq1, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    let mut pred = 0;
    bw.put_dc_only(0, &mut pred);
    seq1.extend_from_slice(&bw.finish());
    assert_eq!(decode_raw(&seq1, lim), Err(JpegError::UnexpectedEof));
    let mut with_ff = seq1.clone();
    with_ff.push(0xFF);
    assert_eq!(decode_raw(&with_ff, lim), Err(JpegError::UnexpectedEof));

    // Trailing duplicate SOS after baseline 1x1 enforces max_scans then rejects repeated scan.
    let mut extra_sos = seq1.clone();
    push_sos(&mut extra_sos, &[(1, 0x00)], 0, 63, 0, 0);
    extra_sos.extend_from_slice(&[0x00, 0x00, 0xFF, 0xD9]);
    assert_eq!(decode_raw(&extra_sos, lim.with_max_scans(1)), Err(JpegError::TooManyScans { max: 1 }));
    assert_eq!(decode_raw(&extra_sos, lim.with_max_scans(2)), Err(JpegError::InvalidScanHeader));

    // Baseline 4:2:0 streaming path without EOI.
    let mut seq420 = vec![0xFF, 0xD8];
    push_dqt8(&mut seq420, 0, 1);
    push_sof(&mut seq420, 0xC0, 16, 16, &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_std_tables(&mut seq420);
    push_sos(&mut seq420, &[(1, 0x00), (2, 0x00), (3, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    let mut pred = 0;
    for _ in 0..6 {
        bw.put_dc_only(0, &mut pred);
    }
    seq420.extend_from_slice(&bw.finish());
    assert_eq!(decode_rgba8(&seq420, lim), Err(JpegError::UnexpectedEof));

    // Progressive SOF2 without EOI.
    let mut prog = vec![0xFF, 0xD8];
    push_dqt8(&mut prog, 0, 1);
    push_sof(&mut prog, 0xC2, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut prog);
    push_sos(&mut prog, &[(1, 0x00)], 0, 0, 0, 0);
    prog.push(0x00);
    assert_eq!(decode_raw(&prog, lim), Err(JpegError::UnexpectedEof));
}

#[test]
fn all_ones_huffman_code_rejected_and_valid_tables_accepted() {
    let lim = DecodeLimits::default();
    let check_dht = |bits: &[u8; 16], vals: &[u8]| {
        let mut s = vec![0xFF, 0xD8];
        push_dht(&mut s, 0x00, bits, vals);
        push_sof(&mut s, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
        s.extend_from_slice(&[0xFF, 0xD9]);
        decode_info(&s, lim)
    };

    // 2 symbols of length 1 assigns `0` and all-ones `1` -> rejected.
    let mut b_len1 = [0u8; 16];
    b_len1[0] = 2;
    assert_eq!(check_dht(&b_len1, &[0, 1]), Err(JpegError::InvalidHuffmanTable));

    // Assigning 0xFFFF at length 16 -> rejected.
    let mut b_len16 = [1u8; 16];
    b_len16[15] = 2;
    assert_eq!(check_dht(&b_len16, &[0u8; 17]), Err(JpegError::InvalidHuffmanTable));

    // Valid single-symbol table (`0` only) -> accepted.
    let mut b_single = [0u8; 16];
    b_single[0] = 1;
    assert!(check_dht(&b_single, &[0]).is_ok());

    // Valid ITU-T T.81 Annex K Table K.5 (162 symbols, excludes 0xFFFF) -> accepted.
    let k5 = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
    let k5_vals: Vec<u8> = (0u8..162).collect();
    assert!(check_dht(&k5, &k5_vals).is_ok());
}

#[test]
fn progressive_progression_and_component_coverage_validated() {
    let lim = DecodeLimits::default();
    let header_gray = || {
        let mut s = vec![0xFF, 0xD8];
        push_dqt8(&mut s, 0, 1);
        push_sof(&mut s, 0xC2, 8, 8, &[(1, 1, 1, 0)]);
        push_std_tables(&mut s);
        s
    };

    // Refinement (ah=1) before initial scan -> InvalidScanHeader.
    let mut ref_first = header_gray();
    push_sos(&mut ref_first, &[(1, 0x00)], 0, 0, 1, 0);
    ref_first.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    assert_eq!(decode_raw(&ref_first, lim), Err(JpegError::InvalidScanHeader));

    // Mismatched ah != prev_al (initial al=2, refine ah=1 al=0) -> InvalidScanHeader.
    let mut skip_al = header_gray();
    push_sos(&mut skip_al, &[(1, 0x00)], 0, 0, 0, 2);
    skip_al.push(0x00);
    push_sos(&mut skip_al, &[(1, 0x00)], 0, 0, 1, 0);
    skip_al.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    assert_eq!(decode_raw(&skip_al, lim), Err(JpegError::InvalidScanHeader));

    // Repeated initial scan (ah=0 twice on DC) -> InvalidScanHeader.
    let mut dup_init = header_gray();
    push_sos(&mut dup_init, &[(1, 0x00)], 0, 0, 0, 0);
    dup_init.push(0x00);
    push_sos(&mut dup_init, &[(1, 0x00)], 0, 0, 0, 0);
    dup_init.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    assert_eq!(decode_raw(&dup_init, lim), Err(JpegError::InvalidScanHeader));

    // Overlapping AC initial bands (1..=5 then 4..=10) -> InvalidScanHeader.
    let mut overlap = header_gray();
    push_sos(&mut overlap, &[(1, 0x00)], 0, 0, 0, 0);
    overlap.push(0x00);
    push_sos(&mut overlap, &[(1, 0x00)], 1, 5, 0, 0);
    overlap.push(0x00);
    push_sos(&mut overlap, &[(1, 0x00)], 4, 10, 0, 0);
    overlap.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    assert_eq!(decode_raw(&overlap, lim), Err(JpegError::InvalidScanHeader));

    // 3-component image finishing at EOI with only component 1 scanned -> MissingScanData.
    let mut missing = vec![0xFF, 0xD8];
    push_dqt8(&mut missing, 0, 1);
    push_sof(&mut missing, 0xC2, 8, 8, &[(1, 1, 1, 0), (2, 1, 1, 0), (3, 1, 1, 0)]);
    push_std_tables(&mut missing);
    push_sos(&mut missing, &[(1, 0x00)], 0, 0, 0, 0);
    missing.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    assert_eq!(decode_rgba8(&missing, lim), Err(JpegError::MissingScanData));
}

#[test]
fn zrl_past_spectral_band_boundary_rejected() {
    let lim = DecodeLimits::default();

    // Sequential: 4 ZRLs starting at k=1 -> 1, 17, 33, 49, 49+16=65 > 63 -> InvalidScanData.
    let mut seq = vec![0xFF, 0xD8];
    push_dqt8(&mut seq, 0, 1);
    push_sof(&mut seq, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut seq);
    push_sos(&mut seq, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_dc_diff(0);
    for _ in 0..4 {
        bw.put_ac(0xF0);
    }
    seq.extend_from_slice(&bw.finish());
    seq.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(decode_raw(&seq, lim), Err(JpegError::InvalidScanData));

    // Progressive AC-first: Ss=1, Se=10, single ZRL -> 1+16=17 > 10 -> InvalidScanData.
    let mut prog = vec![0xFF, 0xD8];
    push_dqt8(&mut prog, 0, 1);
    push_sof(&mut prog, 0xC2, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut prog);
    push_sos(&mut prog, &[(1, 0x00)], 0, 0, 0, 0);
    prog.push(0x00);
    push_sos(&mut prog, &[(1, 0x00)], 1, 10, 0, 0);
    let mut bw = BitWriter::new();
    bw.put_ac(0xF0);
    prog.extend_from_slice(&bw.finish());
    prog.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(decode_raw(&prog, lim), Err(JpegError::InvalidScanData));
}

#[test]
fn dnl_deferred_height_resolved_and_limits_enforced() {
    let lim = DecodeLimits::default();
    let build_dnl = |dnl_payload: Option<&[u8]>| {
        let mut s = vec![0xFF, 0xD8];
        push_dqt8(&mut s, 0, 1);
        push_sof(&mut s, 0xC0, 8, 0, &[(1, 1, 1, 0)]);
        push_std_tables(&mut s);
        push_sos(&mut s, &[(1, 0x00)], 0, 63, 0, 0);
        let mut bw = BitWriter::new();
        let mut pred = 0;
        bw.put_dc_only((175 - 128) * 8, &mut pred);
        s.extend_from_slice(&bw.finish());
        if let Some(p) = dnl_payload {
            push_seg(&mut s, 0xDC, p);
        }
        s.extend_from_slice(&[0xFF, 0xD9]);
        s
    };

    let valid = build_dnl(Some(&8u16.to_be_bytes()));
    let info = decode_info(&valid, lim).unwrap();
    assert_eq!((info.width, info.height), (8, 8));
    let dec = decode_raw(&valid, lim).unwrap();
    assert_eq!(dec.pixels, vec![175u8; 64]);

    // Bomb height in DNL rejected before allocation.
    let bomb = build_dnl(Some(&65_535u16.to_be_bytes()));
    assert!(matches!(decode_info(&bomb, lim), Err(JpegError::DimensionsExceeded { width: 8, height: 65_535 })));

    // Zero DNL height, malformed DNL length, and absent DNL are rejected.
    assert_eq!(decode_info(&build_dnl(Some(&0u16.to_be_bytes())), lim), Err(JpegError::InvalidDimensions));
    assert_eq!(decode_info(&build_dnl(Some(&[0, 8, 0])), lim), Err(JpegError::InvalidMarker));
    assert_eq!(decode_info(&build_dnl(None), lim), Err(JpegError::InvalidDimensions));
}

#[test]
fn idct_dc5_ac1_5_equals_129_end_to_end() {
    let mut s = vec![0xFF, 0xD8];
    push_dqt8(&mut s, 0, 1);
    push_sof(&mut s, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut s);
    push_sos(&mut s, &[(1, 0x00)], 0, 63, 0, 0);
    let mut coeffs = [0i16; 64];
    coeffs[0] = 5;
    coeffs[1] = 5;
    let mut bw = BitWriter::new();
    let mut pred = 0;
    encode_block(&mut bw, &coeffs, &mut pred);
    s.extend_from_slice(&bw.finish());
    s.extend_from_slice(&[0xFF, 0xD9]);
    let dec = decode_raw(&s, DecodeLimits::default()).unwrap();
    assert_eq!(&dec.pixels[..8], &[129, 129, 129, 129, 128, 128, 128, 128]);
}

#[test]
fn jpeg_info_clamps_mutated_num_components_and_caps_byte_len_at_isize_max() {
    let mut s = vec![0xFF, 0xD8];
    push_sof(&mut s, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    s.extend_from_slice(&[0xFF, 0xD9]);
    let mut info = decode_info(&s, DecodeLimits::default()).unwrap();
    assert_eq!(info.components().len(), 1);

    info.num_components = 4;
    assert_eq!(info.components().len(), 4);
    info.num_components = 5;
    assert_eq!(info.components().len(), 4);
    info.num_components = u8::MAX;
    assert_eq!(info.components().len(), 4);

    // Pick `width * height = 2^(usize::BITS - 3)` so `* 4` equals `isize::MAX + 1` (rejected)
    // while `* 3` remains within `isize::MAX` (accepted) on both 32-bit and 64-bit targets.
    let hi = (usize::BITS - 3).div_ceil(2);
    let lo = (usize::BITS - 3) / 2;
    info.width = 1u32 << hi;
    info.height = 1u32 << lo;
    assert_eq!(info.rgba8_byte_len(), None);
    assert_eq!(info.rgb8_byte_len(), Some(3usize << (hi + lo)));
    assert_eq!(info.raw_byte_len(), Some(1usize << (hi + lo)));

    info.color_space = ColorSpace::Cmyk;
    assert_eq!(info.raw_byte_len(), None);

    info.width = (1u32 << hi) - 1;
    assert_eq!(info.rgba8_byte_len(), Some(((1usize << hi) - 1) * (1usize << lo) * 4));

    info.width = u32::MAX;
    info.height = u32::MAX;
    info.color_space = ColorSpace::Gray;
    assert_eq!(info.raw_byte_len(), None);
    assert_eq!(info.rgba8_byte_len(), None);
}

#[test]
fn truncated_or_invalid_large_jpegs_fail_before_output_allocation() {
    let lim = DecodeLimits::unlimited();
    let build = |sof: u8,
                 w: u16,
                 h: u16,
                 comps: &[(u8, u8, u8, u8)],
                 scan_comps: &[(u8, u8)],
                 ss: u8,
                 se: u8,
                 with_dqt: bool,
                 tail: &[u8]| {
        let mut s = vec![0xFF, 0xD8];
        if with_dqt {
            push_dqt8(&mut s, 0, 1);
        }
        push_sof(&mut s, sof, w, h, comps);
        push_std_tables(&mut s);
        push_sos(&mut s, scan_comps, ss, se, 0, 0);
        s.extend_from_slice(tail);
        s
    };

    let gray: &[(u8, u8, u8, u8)] = &[(1, 1, 1, 0)];
    let gray_scan: &[(u8, u8)] = &[(1, 0x00)];
    let ycbcr420: &[(u8, u8, u8, u8)] = &[(1, 2, 2, 0), (2, 1, 1, 0), (3, 1, 1, 0)];
    let ycbcr_scan: &[(u8, u8)] = &[(1, 0x00), (2, 0x00), (3, 0x00)];

    // 16,384 x 16,384 RGBA fits `isize::MAX` on both 32-bit and 64-bit targets (1 GiB).
    let (w, h) = (16_384u16, 16_384u16);

    // Missing quantization table takes precedence over `UnexpectedEof` on every decode path.
    assert_eq!(
        decode_rgba8(&build(0xC0, w, h, gray, gray_scan, 0, 63, false, &[]), lim),
        Err(JpegError::MissingQuantTable(0))
    );
    assert_eq!(
        decode_rgba8(&build(0xC0, w, h, ycbcr420, ycbcr_scan, 0, 63, false, &[]), lim),
        Err(JpegError::MissingQuantTable(0))
    );
    assert_eq!(
        decode_rgba8(&build(0xC2, w, h, gray, gray_scan, 0, 0, false, &[]), lim),
        Err(JpegError::MissingQuantTable(0))
    );

    // Truncated scan payloads and streams missing EOI fail before output/strip/coeff allocation.
    for &(sof, comps, scan_comps, ss, se) in &[
        (0xC0u8, gray, gray_scan, 0u8, 63u8),
        (0xC0, ycbcr420, ycbcr_scan, 0, 63),
        (0xC2, gray, gray_scan, 0, 0),
        (0xC2, gray, gray_scan, 1, 63),
    ] {
        assert_eq!(
            decode_rgba8(&build(sof, w, h, comps, scan_comps, ss, se, true, &[0x00]), lim),
            Err(JpegError::UnexpectedEof)
        );
        assert_eq!(
            decode_rgba8(
                &build(sof, w, h, comps, scan_comps, ss, se, true, &[0x00, 0xFF, 0xD9]),
                lim,
            ),
            Err(JpegError::UnexpectedEof)
        );
    }

    // Subsequent progressive scan with fewer bytes than its minimum bit bound also fails preflight.
    let mut multi = build(0xC2, 32, 32, gray, gray_scan, 1, 63, true, &[]);
    let mut bw = BitWriter::new();
    bw.put_ac(0x40); // EOB4 base run = 16 blocks (covers all 4x4 blocks).
    bw.put(0, 4);
    multi.extend_from_slice(&bw.finish());
    push_sos(&mut multi, gray_scan, 0, 0, 0, 0);
    multi.extend_from_slice(&[0x00, 0xFF, 0xD9]); // 16 DC blocks require >= 2 bytes before EOI.
    assert_eq!(decode_raw(&multi, DecodeLimits::default()), Err(JpegError::UnexpectedEof));

    // Strip-pool budget precedes `UnexpectedEof` on truncated sequential subsampled scans
    // (8x8 4:2:0 RGBA = 256 B; triangle strip pool = 384 + 32 + 16 = 432 B).
    assert_eq!(
        decode_rgba8(
            &build(0xC0, 8, 8, ycbcr420, ycbcr_scan, 0, 63, true, &[0x00]),
            DecodeLimits::new(8, 8, 64, 256),
        ),
        Err(JpegError::MemoryLimitExceeded { needed: Some(432), max: 256 })
    );

    // Max-dimension 65,535 x 65,535 (16 GiB RGBA) also fails preflight without allocating on 64-bit.
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(
            decode_rgba8(&build(0xC0, u16::MAX, u16::MAX, gray, gray_scan, 0, 63, false, &[]), lim),
            Err(JpegError::MissingQuantTable(0))
        );
        assert_eq!(
            decode_rgba8(
                &build(0xC2, u16::MAX, u16::MAX, gray, gray_scan, 1, 63, true, &[0x00, 0xFF, 0xD9]),
                lim,
            ),
            Err(JpegError::UnexpectedEof)
        );
    }
}

#[test]
fn deferred_jpeg_info_collects_post_scan_metadata_and_checks_dst_len() {
    fn icc_chunk(seq: u8, total: u8, body: &[u8]) -> Vec<u8> {
        let mut p = b"ICC_PROFILE\0".to_vec();
        p.push(seq);
        p.push(total);
        p.extend_from_slice(body);
        p
    }

    let lim = DecodeLimits::default();
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend_from_slice(b"II*\0");

    // Split ICC chunk 1/2 before SOS; chunk 2/2 and Exif after the scan before EOI.
    let mut s = vec![0xFF, 0xD8];
    push_seg(&mut s, 0xE2, &icc_chunk(1, 2, b"AAA"));
    push_dqt8(&mut s, 0, 1);
    push_sof(&mut s, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    push_std_tables(&mut s);
    push_sos(&mut s, &[(1, 0x00)], 0, 63, 0, 0);
    let mut bw = BitWriter::new();
    let mut pred = 0;
    bw.put_dc_only((160 - 128) * 8, &mut pred);
    s.extend_from_slice(&bw.finish());
    push_seg(&mut s, 0xE2, &icc_chunk(2, 2, b"BBB"));
    push_seg(&mut s, 0xE1, &exif);
    s.extend_from_slice(&[0xFF, 0xD9]);

    // `decode_info` stops at the first SOS, before chunk 2/2 and Exif arrive.
    let head = decode_info(&s, lim).unwrap();
    assert_eq!(head.icc_profile, None);
    assert_eq!(head.exif, None);

    // Full decode assembles `JpegInfo` after `decode_body`, capturing trailing metadata.
    let dec = decode_rgba8(&s, lim).unwrap();
    assert_eq!(dec.info.icc_profile.as_deref(), Some(&b"AAABBB"[..]));
    assert_eq!(dec.info.exif.as_deref(), Some(&b"II*\0"[..]));
    assert_eq!(&dec.pixels[..4], &[160, 160, 160, 255]);

    // `decode_into` validates destination length before decoding and omits metadata allocations.
    let mut short = vec![0xA5u8; 255];
    assert_eq!(
        decode_rgba8_into(&s, lim, &mut short),
        Err(JpegError::InvalidBufferLength { expected: 256, actual: 255 })
    );
    assert!(short.iter().all(|&b| b == 0xA5));
    let mut exact = vec![0u8; 256];
    let into_info = decode_rgba8_into(&s, lim, &mut exact).unwrap();
    assert_eq!(into_info.icc_profile, None);
    assert_eq!(into_info.exif, None);
    assert_eq!(exact, dec.pixels);

    // Tight byte budgets and truncated streams fail before assembling `JpegInfo`.
    assert_eq!(
        decode_rgba8(&s, DecodeLimits::new(8, 8, 64, 255)),
        Err(JpegError::MemoryLimitExceeded { needed: Some(256), max: 255 })
    );
    assert_eq!(decode_rgba8(&s[..s.len() - 2], lim), Err(JpegError::UnexpectedEof));

    // Trailing APP14 after SOS must not overwrite the `color_space` used to decode the pixels.
    let mut rgb = vec![0xFF, 0xD8];
    push_dqt8(&mut rgb, 0, 1);
    push_sof(&mut rgb, 0xC0, 8, 8, &[(b'R', 1, 1, 0), (b'G', 1, 1, 0), (b'B', 1, 1, 0)]);
    push_std_tables(&mut rgb);
    push_sos(&mut rgb, &[(b'R', 0x00), (b'G', 0x00), (b'B', 0x00)], 0, 63, 0, 0);
    let mut bw_rgb = BitWriter::new();
    let (mut pr, mut pg, mut pb) = (0, 0, 0);
    bw_rgb.put_dc_only((200 - 128) * 8, &mut pr);
    bw_rgb.put_dc_only((100 - 128) * 8, &mut pg);
    bw_rgb.put_dc_only((50 - 128) * 8, &mut pb);
    rgb.extend_from_slice(&bw_rgb.finish());
    push_seg(&mut rgb, 0xEE, b"Adobe\0\x64\0\0\0\0\x01");
    rgb.extend_from_slice(&[0xFF, 0xD9]);
    let dec_rgb = decode_rgb8(&rgb, lim).unwrap();
    assert_eq!(dec_rgb.info.color_space, ColorSpace::Rgb);
    assert_eq!(&dec_rgb.pixels[..3], &[200, 100, 50]);
}

#[test]
fn dnl_marker_validates_frame_presence_nonzero_and_height_match() {
    fn build_dnl(sof_h: u16, before_sos: Option<&[u8]>, after_scan: &[&[u8]]) -> Vec<u8> {
        let mut s = vec![0xFF, 0xD8];
        push_dqt8(&mut s, 0, 1);
        push_sof(&mut s, 0xC0, 8, sof_h, &[(1, 1, 1, 0)]);
        if let Some(p) = before_sos {
            push_seg(&mut s, 0xDC, p);
        }
        push_std_tables(&mut s);
        push_sos(&mut s, &[(1, 0x00)], 0, 63, 0, 0);
        let mut bw = BitWriter::new();
        let mut pred = 0;
        bw.put_dc_only((140 - 128) * 8, &mut pred);
        s.extend_from_slice(&bw.finish());
        for p in after_scan {
            push_seg(&mut s, 0xDC, p);
        }
        s.extend_from_slice(&[0xFF, 0xD9]);
        s
    }

    let lim = DecodeLimits::default();

    // DNL before any SOF frame header is rejected as an invalid marker.
    let mut before_sof = vec![0xFF, 0xD8];
    push_seg(&mut before_sof, 0xDC, &[0, 8]);
    push_sof(&mut before_sof, 0xC0, 8, 8, &[(1, 1, 1, 0)]);
    before_sof.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(decode_info(&before_sof, lim), Err(JpegError::InvalidMarker));

    // Matching DNL (both explicit and deferred SOF height) decodes cleanly.
    assert_eq!(decode_raw(&build_dnl(8, None, &[&[0, 8]]), lim).unwrap().pixels, vec![140u8; 64]);
    assert_eq!(decode_raw(&build_dnl(0, None, &[&[0, 8]]), lim).unwrap().pixels, vec![140u8; 64]);

    // Zero, mismatched, and malformed-length DNL markers are rejected after SOF and after scan.
    let cases: &[(Option<&[u8]>, &[&[u8]], JpegError)] = &[
        (Some(&[0, 0]), &[], JpegError::InvalidDimensions),
        (Some(&[0, 4]), &[], JpegError::InvalidDimensions),
        (Some(&[0]), &[], JpegError::InvalidMarker),
        (None, &[&[0, 0]], JpegError::InvalidDimensions),
        (None, &[&[0, 16]], JpegError::InvalidDimensions),
        (None, &[&[0, 8, 0]], JpegError::InvalidMarker),
    ];
    for &(before, after, expected) in cases {
        assert_eq!(decode_raw(&build_dnl(8, before, after), lim), Err(expected));
    }

    // A second conflicting DNL after a deferred-height DNL is rejected.
    assert_eq!(
        decode_raw(&build_dnl(0, None, &[&[0, 8], &[0, 4]]), lim),
        Err(JpegError::InvalidDimensions)
    );
}
