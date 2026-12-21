//! Unit tests covering non-void-extent ASTC decoding (even/odd partition seeds & bilinear weight
//! infill under debug overflow checks), multi-mode BC7 decoding (modes 0, 1, 2, 3, 4, 5, 7),
//! software-fallback `max_alloc` enforcement, strict basic DFD & KVD validation, Zstd per-block
//! 128 KiB / window_size expansion caps, and web `from_url` KTX2 routing.

use std::sync::Arc;

use super::tests::{astc_void_extent, build_ktx2, zstd_wrap_raw_or_rle};
use super::*;
use crate::ImageCache;
use crate::pixels::ImageAtlas;

fn set_bits_128(lo: &mut u64, hi: &mut u64, start: u32, len: u32, val: u32) {
    if len == 0 {
        return;
    }
    let v = u64::from(val) & ((1u64 << len) - 1);
    if start + len <= 64 {
        *lo |= v << start;
    } else if start >= 64 {
        *hi |= v << (start - 64);
    } else {
        *lo |= v << start;
        *hi |= v >> (64 - start);
    }
}

/// Encodes a non-void-extent 6x6 ASTC block with a 4x4 weight grid (`weight_range = 5`, 3-bit
/// weights -> 48 bits), 2 partitions with `seed`, and shared CEM 8 (LDR RGB direct, 4-bit colors).
/// Partition 0 ramps `(34, 0, 0) -> (255, 17, 17)`; partition 1 ramps `(0, 0, 34) -> (0, 238, 255)`.
fn encode_astc_6x6_two_part_infill(seed: u32, weights4x4: [u8; 16]) -> [u8; 16] {
    let mut lo = 0u64;
    let mut hi = 0u64;
    // Block mode 0x53: grid 4x4, r = 7 (weight_range = 5, 3-bit BISE), h = 0, d = 0.
    set_bits_128(&mut lo, &mut hi, 0, 11, 0x53);
    set_bits_128(&mut lo, &mut hi, 11, 2, 1); // 2 partitions
    set_bits_128(&mut lo, &mut hi, 13, 10, seed);
    set_bits_128(&mut lo, &mut hi, 23, 6, 8 << 2); // shared CEM = 8
    let colors: [u32; 12] = [2, 15, 0, 1, 0, 1, 0, 0, 0, 14, 2, 15];
    for (i, &c) in colors.iter().enumerate() {
        set_bits_128(&mut lo, &mut hi, 29 + (i as u32) * 4, 4, c);
    }
    let mut wlo = 0u64;
    let mut whi = 0u64;
    for (i, &w) in weights4x4.iter().enumerate() {
        set_bits_128(&mut wlo, &mut whi, (i as u32) * 3, 3, u32::from(w));
    }
    // Weights are stored bit-reversed from bit 127 downwards.
    lo |= whi.reverse_bits();
    hi |= wlo.reverse_bits();
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    out
}

#[test]
fn astc_non_void_extent_two_partition_even_odd_seeds_and_infill_weights() {
    let weights: [u8; 16] = [
        0, 2, 5, 7,
        1, 3, 5, 7,
        2, 4, 6, 7,
        0, 3, 6, 7,
    ];
    let px = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] {
        let at = (y * 6 + x) * 4;
        [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]]
    };

    // Even seed = 2 (seed & 2 != 0): exercises fixed Khronos sh1/sh2 swap AND infill (3,3) where fs=13, ft=13.
    let blk_even2 = encode_astc_6x6_two_part_infill(2, weights);
    let rgba2 = decode_blocks_to_rgba(BlockFormat::Astc { w: 6, h: 6 }, 6, 6, &blk_even2, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&rgba2, 0, 0), [0, 0, 34, 255]);
    assert_eq!(px(&rgba2, 4, 0), [217, 14, 14, 255]);
    assert_eq!(px(&rgba2, 3, 3), [207, 13, 13, 255]);
    assert_eq!(px(&rgba2, 5, 5), [255, 17, 17, 255]);

    // Even seed = 4 (seed & 2 == 0): exercises fixed Khronos even-seed shift branch for bit 1 == 0.
    let blk_even4 = encode_astc_6x6_two_part_infill(4, weights);
    let rgba4 = decode_blocks_to_rgba(BlockFormat::Astc { w: 6, h: 6 }, 6, 6, &blk_even4, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&rgba4, 0, 0), [34, 0, 0, 255]);
    assert_eq!(px(&rgba4, 4, 2), [220, 14, 14, 255]);
    assert_eq!(px(&rgba4, 3, 3), [207, 13, 13, 255]);
    assert_eq!(px(&rgba4, 5, 5), [0, 238, 255, 255]);

    // Odd seed = 1: exercises odd-seed branch + infill (3,3) under debug overflow checks.
    let blk_odd1 = encode_astc_6x6_two_part_infill(1, weights);
    let rgba1 = decode_blocks_to_rgba(BlockFormat::Astc { w: 6, h: 6 }, 6, 6, &blk_odd1, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&rgba1, 0, 0), [34, 0, 0, 255]);
    assert_eq!(px(&rgba1, 3, 3), [0, 186, 207, 255]);
    assert_eq!(px(&rgba1, 5, 5), [255, 17, 17, 255]);

    // 3-partition even seed uses sh1 = 6, sh2 = (seed & 2) ? 4 : 5 per Khronos C.2.21
    // (old buggy even-seed shifts returned 1 at (4, 0) for seed 0 instead of 0).
    assert_eq!(astc::select_partition(0, 4, 0, 3, false), 0);
}

/// Generic BC7 block encoder for modes 0..=7 (matching Khronos Data Format Specification §17).
#[allow(clippy::too_many_arguments)]
fn encode_bc7_block(
    mode: usize,
    partition: u32,
    rotation: u32,
    idx_sel: u32,
    ep: &[[u32; 4]],
    pbits: &[u32],
    idx1: [u32; 16],
    idx2: [u32; 16],
) -> [u8; 16] {
    // (ns, pb, rb, isb, cb, ab, epb, spb, ib, ib2)
    const SPEC: [(usize, u32, u32, u32, u32, u32, bool, bool, u32, u32); 8] = [
        (3, 4, 0, 0, 4, 0, true, false, 3, 0),
        (2, 6, 0, 0, 6, 0, false, true, 3, 0),
        (3, 6, 0, 0, 5, 0, false, false, 2, 0),
        (2, 6, 0, 0, 7, 0, true, false, 2, 0),
        (1, 0, 2, 1, 5, 6, false, false, 2, 3),
        (1, 0, 2, 0, 7, 8, false, false, 2, 2),
        (1, 0, 0, 0, 7, 7, true, false, 4, 0),
        (2, 6, 0, 0, 5, 5, true, false, 2, 0),
    ];
    const ANCHOR_2_0: usize = 15;
    const ANCHOR_3A_0: usize = 3;
    const ANCHOR_3B_0: usize = 15;
    let (ns, pb, rb, isb, cb, ab, epb, spb, ib, ib2) = SPEC[mode];
    let mut lo = 0u64;
    let mut hi = 0u64;
    let mut pos = 0u32;
    let mut push = |val: u32, bits: u32| {
        set_bits_128(&mut lo, &mut hi, pos, bits, val);
        pos += bits;
    };
    push(1u32 << mode, (mode + 1) as u32);
    push(partition, pb);
    push(rotation, rb);
    push(idx_sel, isb);
    let ep_count = ns * 2;
    for ch in 0..3 {
        for e in &ep[..ep_count] {
            push(e[ch], cb);
        }
    }
    if ab > 0 {
        for e in &ep[..ep_count] {
            push(e[3], ab);
        }
    }
    if epb {
        for &p in &pbits[..ep_count] {
            push(p, 1);
        }
    } else if spb {
        for &p in &pbits[..ns] {
            push(p, 1);
        }
    }
    let is_anchor = |i: usize| -> bool {
        if i == 0 {
            return true;
        }
        assert_eq!(partition, 0);
        match ns {
            2 => i == ANCHOR_2_0,
            3 => i == ANCHOR_3A_0 || i == ANCHOR_3B_0,
            _ => false,
        }
    };
    for (i, &ix) in idx1.iter().enumerate() {
        push(ix, if is_anchor(i) { ib - 1 } else { ib });
    }
    if ib2 > 0 {
        for (i, &ix) in idx2.iter().enumerate() {
            push(ix, if i == 0 { ib2 - 1 } else { ib2 });
        }
    }
    assert_eq!(pos, 128, "BC7 mode {mode} bit length mismatch");
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    out
}

#[test]
fn bc7_multi_mode_decoder_verifies_modes_0_1_2_3_4_5_7() {
    let z = [0u32; 16];
    let px = |rgba: &[u8], i: usize| -> [u8; 4] {
        [rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2], rgba[i * 4 + 3]]
    };

    // Mode 0: 3 subsets, 4-bit RGB + per-endpoint p-bit.
    let m0 = encode_bc7_block(
        0,
        0,
        0,
        0,
        &[[15, 0, 0, 0], [15, 0, 0, 0], [0, 15, 0, 0], [0, 15, 0, 0], [0, 0, 15, 0], [0, 0, 15, 0]],
        &[1, 1, 1, 1, 1, 1],
        z,
        z,
    );
    let r0 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m0, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r0, 0), [255, 8, 8, 255]);
    assert_eq!(px(&r0, 3), [8, 255, 8, 255]);
    assert_eq!(px(&r0, 15), [8, 8, 255, 255]);

    // Mode 1: 2 subsets, 6-bit RGB + shared p-bit, 3-bit indices.
    let idx_07 = [0, 7, 0, 7, 0, 7, 0, 7, 0, 7, 0, 7, 0, 7, 0, 0];
    let m1 = encode_bc7_block(
        1,
        0,
        0,
        0,
        &[[0, 0, 0, 0], [63, 0, 0, 0], [0, 0, 63, 0], [0, 63, 63, 0]],
        &[1, 0],
        idx_07,
        z,
    );
    let r1 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m1, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r1, 0), [2, 2, 2, 255]);
    assert_eq!(px(&r1, 1), [255, 2, 2, 255]);
    assert_eq!(px(&r1, 2), [0, 0, 253, 255]);
    assert_eq!(px(&r1, 3), [0, 253, 253, 255]);

    // Mode 2: 3 subsets, 5-bit RGB, no p-bits, 2-bit indices.
    let m2 = encode_bc7_block(
        2,
        0,
        0,
        0,
        &[[31, 0, 0, 0], [31, 0, 0, 0], [0, 31, 0, 0], [0, 31, 0, 0], [0, 0, 31, 0], [0, 0, 31, 0]],
        &[],
        z,
        z,
    );
    let r2 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m2, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r2, 0), [255, 0, 0, 255]);
    assert_eq!(px(&r2, 3), [0, 255, 0, 255]);
    assert_eq!(px(&r2, 15), [0, 0, 255, 255]);

    // Mode 3: 2 subsets, 7-bit RGB + per-endpoint p-bit, 2-bit indices.
    let idx_03 = [0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 0];
    let m3 = encode_bc7_block(
        3,
        0,
        0,
        0,
        &[[0, 0, 0, 0], [127, 0, 0, 0], [0, 127, 0, 0], [0, 127, 127, 0]],
        &[0, 1, 0, 1],
        idx_03,
        z,
    );
    let r3 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m3, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r3, 0), [0, 0, 0, 255]);
    assert_eq!(px(&r3, 1), [255, 1, 1, 255]);
    assert_eq!(px(&r3, 2), [0, 254, 0, 255]);
    assert_eq!(px(&r3, 3), [1, 255, 255, 255]);

    // Mode 4: rotation = 1 (swaps R & A), idx_sel = 1 (idx2 selects color, idx1 selects alpha).
    let mut i1_m4 = z;
    i1_m4[1] = 3;
    let mut i2_m4 = z;
    i2_m4[1] = 7;
    i2_m4[2] = 7;
    let m4 = encode_bc7_block(4, 0, 1, 1, &[[0, 0, 31, 0], [31, 31, 31, 63]], &[], i1_m4, i2_m4);
    let r4 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m4, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r4, 0), [0, 0, 255, 0]);
    assert_eq!(px(&r4, 1), [255, 255, 255, 255]);
    assert_eq!(px(&r4, 2), [0, 255, 255, 255]);

    // Mode 5: rotation = 2 (swaps G & A), separate 2-bit color & 2-bit alpha indices.
    let mut i_m5 = z;
    i_m5[1] = 3;
    let m5 = encode_bc7_block(5, 0, 2, 0, &[[127, 0, 0, 64], [127, 0, 127, 192]], &[], i_m5, i_m5);
    let r5 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m5, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r5, 0), [255, 64, 0, 0]);
    assert_eq!(px(&r5, 1), [255, 192, 255, 0]);

    // Mode 7: 2 subsets with 5-bit RGBA + per-endpoint p-bit, 2-bit indices.
    let m7 = encode_bc7_block(
        7,
        0,
        0,
        0,
        &[[31, 0, 0, 16], [31, 0, 0, 31], [0, 31, 0, 0], [0, 31, 31, 31]],
        &[1, 1, 0, 1],
        idx_03,
        z,
    );
    let r7 = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &m7, true, MAX_ALLOC).unwrap();
    assert_eq!(px(&r7, 0), [255, 4, 4, 134]);
    assert_eq!(px(&r7, 1), [255, 4, 4, 255]);
    assert_eq!(px(&r7, 2), [0, 251, 0, 0]);
    assert_eq!(px(&r7, 3), [4, 255, 255, 255]);
}

#[test]
fn software_fallback_enforces_max_alloc_for_astc_and_bc7_without_oom() {
    // Direct decoder checks: huge dimensions with tiny max_alloc must reject before allocating.
    assert!(decode_blocks_to_rgba(BlockFormat::Astc { w: 8, h: 8 }, 8192, 8192, &[], true, 1024).is_err());
    assert!(decode_blocks_to_rgba(BlockFormat::Bc7, 8192, 8192, &[], true, 1024).is_err());

    // 256x256 ASTC 8x8: 16 KiB compressed fits max_alloc = 32 KiB, but 256 KiB RGBA fallback exceeds it.
    let blk = astc_void_extent([100, 150, 200, 255], true);
    let mut lv0 = Vec::with_capacity(32 * 32 * 16);
    for _ in 0..(32 * 32) {
        lv0.extend_from_slice(&blk);
    }
    assert!(decode_blocks_to_rgba(BlockFormat::Astc { w: 8, h: 8 }, 256, 256, &lv0, true, 32 * 1024).is_err());
    assert!(decode_blocks_to_rgba(BlockFormat::Astc { w: 8, h: 8 }, 256, 256, &lv0, true, 256 * 1024).is_ok());

    let (ktx, _) = build_ktx2(172, 256, 256, &[lv0], false, 1, 2, false, None);
    let cache = ImageCache::new(Arc::new(|| {}));
    let img = cache.load_with_limits(ktx.clone(), ImageLimits::new().with_max_alloc(32 * 1024));
    assert_eq!(img.wait(), Ok([256, 256]));
    assert_eq!(img.decoded_bytes(), 16 * 1024);
    assert_eq!(img.to_rgba(), None, "software RGBA fallback must reject when w*h*4 > max_alloc");
    assert_eq!(img.mip_to_rgba(0), None);
    assert_eq!(img.frame_rgba(0), None);

    let mut atlas = ImageAtlas::default();
    let placed = atlas.place(img.pixels(), [256.0, 256.0]).unwrap();
    let upload = atlas.take_block_upload(placed.page).unwrap();
    assert!(upload.decode_level_rgba(0).is_none());
    atlas.finish_block_upload(placed.page, upload);
    assert!(atlas.read_page_rgba(placed.page).is_empty(), "CpuPainter fallback must not allocate past max_alloc");

    // Same tight max_alloc with gpu_only(true): once CPU blocks are evicted after upload,
    // read_page_rgba must not allocate a 256 KiB transparent placeholder past the 32 KiB cap.
    let img_gpu = cache.load_with_limits(ktx, ImageLimits::new().with_max_alloc(32 * 1024).with_gpu_only(true));
    assert_eq!(img_gpu.wait(), Ok([256, 256]));
    let placed_gpu = atlas.place(img_gpu.pixels(), [256.0, 256.0]).unwrap();
    let upload_gpu = atlas.take_block_upload(placed_gpu.page).unwrap();
    atlas.finish_block_upload(placed_gpu.page, upload_gpu);
    assert_eq!(img_gpu.decoded_bytes(), 0);
    assert!(
        atlas.read_page_rgba(placed_gpu.page).is_empty(),
        "gpu_only evicted placeholder must not allocate past caller max_alloc"
    );

    // BC7 256x256: 64 KiB compressed vs 256 KiB RGBA.
    let bc7_lv = vec![0u8; 64 * 64 * 16];
    assert!(decode_blocks_to_rgba(BlockFormat::Bc7, 256, 256, &bc7_lv, true, 100 * 1024).is_err());
    assert!(decode_blocks_to_rgba(BlockFormat::Bc7, 256, 256, &bc7_lv, true, 256 * 1024).is_ok());
}

#[test]
fn ktx2_rejects_missing_basic_dfd_and_malformed_kvd_padding() {
    let blk = astc_void_extent([10, 20, 30, 255], true).to_vec();
    let (valid_ktx, _) = build_ktx2(158, 4, 4, &[blk], false, 1, 2, false, Some("rd"));
    let cache = ImageCache::new(Arc::new(|| {}));
    assert_eq!(cache.load(valid_ktx.clone()).wait(), Ok([4, 4]));

    // 1. Missing DFD (dfdByteLength = 0) must be rejected.
    let mut no_dfd = valid_ktx.clone();
    no_dfd[48..52].copy_from_slice(&0u32.to_le_bytes());
    no_dfd[52..56].copy_from_slice(&0u32.to_le_bytes());
    assert!(cache.load(no_dfd).wait().is_err(), "missing DFD must be rejected");

    // 2. Non-empty DFD with only a non-basic descriptor block (vendor_id = 1) must be rejected.
    let mut non_basic_dfd = valid_ktx.clone();
    let dfd_off = u32::from_le_bytes(non_basic_dfd[48..52].try_into().unwrap()) as usize;
    non_basic_dfd[dfd_off + 4..dfd_off + 8].copy_from_slice(&1u32.to_le_bytes()); // vendor_id = 1
    assert!(cache.load(non_basic_dfd).wait().is_err(), "DFD without basic block must be rejected");

    // 2b. Basic DFD with partial 16-byte sample record (24 + 4 = 28 B) must be rejected;
    // exact 24 + 16 = 40 B (1 full sample record) must be accepted.
    let mut partial_sample_dfd = vec![0u8; 32];
    partial_sample_dfd[0..4].copy_from_slice(&32u32.to_le_bytes());
    partial_sample_dfd[8..12].copy_from_slice(&((28u32 << 16) | 2u32).to_le_bytes());
    assert!(parse_dfd(&partial_sample_dfd, true).is_err(), "partial basic DFD sample record must fail");
    let mut one_sample_dfd = vec![0u8; 44];
    one_sample_dfd[0..4].copy_from_slice(&44u32.to_le_bytes());
    one_sample_dfd[8..12].copy_from_slice(&((40u32 << 16) | 2u32).to_le_bytes());
    assert!(parse_dfd(&one_sample_dfd, true).is_ok(), "basic DFD with 1 full 16-byte sample record must pass");

    // 3. Direct validate_kvd checks: trailing unaligned bytes, missing pad, non-zero pad, missing NUL, empty key.
    assert!(validate_kvd(&[1, 0, 0]).is_err(), "unaligned KVD length must fail");
    assert!(validate_kvd(&[5, 0, 0, 0, b'a', 0, b'b', b'c', b'd']).is_err(), "missing 4-byte padding must fail");
    // Entry length 5 ("a\0bcd") + 3 pad bytes where last pad byte is non-zero.
    assert!(
        validate_kvd(&[5, 0, 0, 0, b'a', 0, b'b', b'c', b'd', 0, 0, 1]).is_err(),
        "non-zero KVD alignment padding must fail"
    );
    // Entry missing NUL terminator ("abcd", len 4).
    assert!(validate_kvd(&[4, 0, 0, 0, b'a', b'b', b'c', b'd']).is_err(), "incomplete entry without NUL must fail");
    // Entry with empty key ("\0abc", len 4).
    assert!(validate_kvd(&[4, 0, 0, 0, 0, b'a', b'b', b'c']).is_err(), "empty key must fail");
    // Valid padded entry ("a\0bcd" + 3 zero pad bytes).
    assert!(validate_kvd(&[5, 0, 0, 0, b'a', 0, b'b', b'c', b'd', 0, 0, 0]).is_ok());

    // End-to-end malformed KVD padding inside a full KTX2 container.
    let mut bad_kvd_ktx = valid_ktx;
    let kvd_off = u32::from_le_bytes(bad_kvd_ktx[56..60].try_into().unwrap()) as usize;
    let kvd_len = u32::from_le_bytes(bad_kvd_ktx[60..64].try_into().unwrap()) as usize;
    bad_kvd_ktx[kvd_off + kvd_len - 1] = 0xAA; // corrupt alignment pad byte
    assert!(cache.load(bad_kvd_ktx).wait().is_err(), "corrupt KVD padding byte must be rejected");
}

#[test]
fn zstd_rejects_single_block_expanding_past_128kib_and_window_size() {
    // Helper: 1-frame zstd stream with window descriptor `wd` and 1 compressed block emitting
    // 1 literal ('A') + 1 match sequence at offset 1 with `ml_code` and `bitstream`.
    let make_frame = |wd: u8, ml_code: u8, bitstream: &[u8]| -> Vec<u8> {
        let mut s = Vec::new();
        s.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        s.push(0x00); // non-single-segment, no FCS, no dict, no checksum
        s.push(wd);
        let mut blk = vec![
            0x08, // raw literals, 1 byte
            b'A', // literal
            0x01, // num_seq = 1
            0x54, // RLE modes for LL, OF, ML
            0x01, // LL symbol 1 -> lit_len = 1
            0x02, // OF symbol 2 -> of_val = 4 -> offset = 1
            ml_code,
        ];
        blk.extend_from_slice(bitstream);
        let bh = 1u32 | (2u32 << 1) | ((blk.len() as u32) << 3);
        s.extend_from_slice(&[bh as u8, (bh >> 8) as u8, (bh >> 16) as u8]);
        s.extend_from_slice(&blk);
        s
    };

    // Case 1: window_size = 1 MiB (wd = 0x50), max_blk = 128 KiB (131_072), max_output = 256 KiB.
    // ML code 52: base = 65539, 16 extra bits. Total = 1 + 65539 + ml_extra.
    let ok_128k = make_frame(0x50, 52, &[65532u16 as u8, (65532u16 >> 8) as u8, 0x04]);
    assert_eq!(zstd::decompress(&ok_128k, 256 * 1024).unwrap().len(), 128 * 1024);

    let over_128k = make_frame(0x50, 52, &[65533u16 as u8, (65533u16 >> 8) as u8, 0x04]);
    assert!(
        zstd::decompress(&over_128k, 256 * 1024).is_err(),
        "single zstd block expanding past 128 KiB must be rejected"
    );

    // Case 2: window_size = 1024 (wd = 0x00), max_blk = 1024, max_output = 4096.
    // ML code 45: base = 515, 9 extra bits. Total = 1 + 515 + ml_extra.
    let ok_1k = make_frame(0x00, 45, &[508u16 as u8, ((508u16 >> 8) as u8 & 1) | 0x08]);
    assert_eq!(zstd::decompress(&ok_1k, 4096).unwrap().len(), 1024);

    let over_1k = make_frame(0x00, 45, &[509u16 as u8, ((509u16 >> 8) as u8 & 1) | 0x08]);
    assert!(
        zstd::decompress(&over_1k, 4096).is_err(),
        "single zstd block expanding past window_size must be rejected"
    );
}

#[test]
fn web_from_url_ktx2_helper_decodes_natively_and_prefixes_errors() {
    let blk = astc_void_extent([200, 120, 60, 255], true).to_vec();
    let (ktx, _) = build_ktx2(158, 4, 4, &[blk], false, 4, 2, false, Some("rd"));
    assert!(is_ktx2(&ktx));

    let decoded = crate::from_url::decode_fetched_ktx2(
        "https://example.com/tex.ktx2",
        &ktx,
        None,
        ImageLimits::new(),
        &|| true,
    )
    .unwrap()
    .unwrap();
    assert!(decoded.blocks.is_some());
    assert_eq!(decoded.size(), Some([4, 4]));
    assert_eq!(decoded.gamut, ColorGamut::Bt2020);

    let err = crate::from_url::decode_fetched_ktx2(
        "https://example.com/bad.ktx2",
        &KTX2_IDENTIFIER,
        None,
        ImageLimits::new(),
        &|| true,
    )
    .unwrap()
    .err()
    .unwrap();
    assert!(err.0.starts_with("https://example.com/bad.ktx2: "), "{err}");
}

#[test]
fn zstd_decompress_into_matches_decompress_across_edges_and_errors() {
    let assert_parity = |label: &str, input: &[u8], cap: usize| {
        let mut dst = vec![0xA5u8; cap];
        let got = zstd::decompress_into(input, &mut dst);
        let want = zstd::decompress(input, cap);
        match (got, want) {
            (Ok(n), Ok(vec)) => {
                assert_eq!(n, vec.len(), "{label}: written length mismatch (cap={cap})");
                assert_eq!(&dst[..n], vec.as_slice(), "{label}: payload mismatch (cap={cap})");
                assert!(dst[n..].iter().all(|&b| b == 0xA5), "{label}: overwrote tail past written={n}");
            }
            (Err(ge), Err(we)) => assert_eq!(ge.0, we.0, "{label}: error mismatch (cap={cap})"),
            (g, w) => panic!("{label}: result mismatch (cap={cap}): got={g:?} want={w:?}"),
        }
    };
    let push_blk = |out: &mut Vec<u8>, last: bool, btype: u32, size: usize| {
        let bh = u32::from(last) | (btype << 1) | ((size as u32) << 3);
        out.extend_from_slice(&[bh as u8, (bh >> 8) as u8, (bh >> 16) as u8]);
    };
    let make_seq_frame = |wd: u8, lits: &[u8], ll_sym: u8, of_sym: u8, ml_sym: u8, bits: &[u8]| -> Vec<u8> {
        let mut s = Vec::new();
        s.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        s.extend_from_slice(&[0x00, wd]); // non-single-segment, no FCS, no checksum
        let mut blk = Vec::with_capacity(7 + lits.len() + bits.len());
        blk.push((lits.len() as u8) << 3); // raw literals, 1-byte header
        blk.extend_from_slice(lits);
        blk.extend_from_slice(&[0x01, 0x54, ll_sym, of_sym, ml_sym]);
        blk.extend_from_slice(bits);
        push_blk(&mut s, true, 2, blk.len());
        s.extend_from_slice(&blk);
        s
    };

    // Empty and single-byte frames (with checksum), across exact / short / oversized buffers.
    let empty_frame = zstd_wrap_raw_or_rle(&[], true);
    for cap in [0, 1, 4] {
        assert_parity("empty", &empty_frame, cap);
    }
    let single = zstd_wrap_raw_or_rle(&[0x42], true);
    assert_eq!(zstd::decompress(&single, 1).unwrap().as_slice(), &[0x42]);
    for cap in [0, 1, 2] {
        assert_parity("single", &single, cap);
    }

    // Compressed block with 0 sequences (literals only), no FCS.
    let mut lit_only = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    let lo_blk = [0x18, b'h', b'i', b'!', 0x00];
    push_blk(&mut lit_only, true, 2, lo_blk.len());
    lit_only.extend_from_slice(&lo_blk);
    assert_eq!(zstd::decompress(&lit_only, 4).unwrap(), b"hi!");

    // LZ77 match modes: non-overlapping (offset >= len), RLE (offset == 1), overlapping doubling (1 < offset < len).
    let non_overlap = make_seq_frame(0x00, b"WXYZ", 4, 2, 0, &[0x07]); // offset=4, len=3
    assert_eq!(zstd::decompress(&non_overlap, 8).unwrap(), b"WXYZWXY");
    let off_one = make_seq_frame(0x00, b"X", 1, 2, 2, &[0x04]); // offset=1, len=5
    assert_eq!(zstd::decompress(&off_one, 8).unwrap(), b"XXXXXX");
    let overlap_3 = make_seq_frame(0x00, b"ABC", 3, 2, 7, &[0x06]); // offset=3, len=10
    assert_eq!(zstd::decompress(&overlap_3, 16).unwrap(), b"ABCABCABCABCA");
    let overlap_tail = make_seq_frame(0xFF, b"PQrs", 2, 2, 6, &[0x05]); // wd=0xFF clamps to MAX_WINDOW_SIZE
    assert_eq!(zstd::decompress(&overlap_tail, 16).unwrap(), b"PQPQPQPQPQPrs");

    // Multi-block frame (raw + RLE + compressed cross-block match) followed by skippable + second frame.
    let mut multi = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    push_blk(&mut multi, false, 0, 4);
    multi.extend_from_slice(b"1234");
    push_blk(&mut multi, false, 1, 3);
    multi.push(b'-');
    let mb_blk = [0x08, b'!', 0x01, 0x54, 0x01, 0x03, 0x01, 0x0B]; // offset=8, len=4 -> "1234"
    push_blk(&mut multi, true, 2, mb_blk.len());
    multi.extend_from_slice(&mb_blk);
    multi.extend_from_slice(&0x184D_2A50u32.to_le_bytes()); // skippable frame (2 bytes)
    multi.extend_from_slice(&2u32.to_le_bytes());
    multi.extend_from_slice(&[0xFE, 0xED]);
    multi.extend_from_slice(&zstd_wrap_raw_or_rle(b"OK", true));
    assert_eq!(zstd::decompress(&multi, 32).unwrap(), b"1234---!1234OK");

    // Exact-fit, 1-byte-short (truncated dst), and 1-byte-extra (oversized dst) parity.
    for (label, frame, len) in [
        ("lit_only", lit_only.as_slice(), 3usize),
        ("non_overlap", non_overlap.as_slice(), 7),
        ("off_one", off_one.as_slice(), 6),
        ("overlap_3", overlap_3.as_slice(), 13),
        ("overlap_tail", overlap_tail.as_slice(), 13),
    ] {
        for cap in [len - 1, len, len + 1] {
            assert_parity(label, frame, cap);
        }
    }
    // Truncate inside raw (3), RLE (6), compressed match (11), second-frame FCS (13), exact (14), extra (15).
    for cap in [3, 6, 11, 13, 14, 15] {
        assert_parity("multi", &multi, cap);
    }

    // Trailing garbage, empty/skippable-only, reserved header/block bits, window/OOB match, bad checksum.
    let mut trail_short = single.clone();
    trail_short.push(0xAA);
    let mut trail_word = single;
    trail_word.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    let skip_only = [0x50u8, 0x2A, 0x4D, 0x18, 0x00, 0x00, 0x00, 0x00];
    let bad_fhd = [0x28u8, 0xB5, 0x2F, 0xFD, 0x08];
    let bad_blk = [0x28u8, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x07, 0x00, 0x00];
    let bad_dict = [0x28u8, 0xB5, 0x2F, 0xFD, 0x01, 0x00, 0x01];
    let oob_match = make_seq_frame(0x00, b"A", 1, 2, 0, &[0x05]); // offset=2 with 1 byte written
    let mut over_win = vec![0x28, 0xB5, 0x2F, 0xFD, 0x20, 4]; // single-segment fcs=4 -> window=4
    push_blk(&mut over_win, true, 0, 8);
    over_win.extend_from_slice(&[0u8; 8]);
    let mut bad_cs = zstd_wrap_raw_or_rle(b"checksum", true);
    if let Some(last) = bad_cs.last_mut() {
        *last ^= 0x01;
    }
    for (label, bad) in [
        ("empty_input", b"".as_slice()),
        ("skip_only", skip_only.as_slice()),
        ("trail_short", trail_short.as_slice()),
        ("trail_word", trail_word.as_slice()),
        ("bad_fhd", bad_fhd.as_slice()),
        ("bad_blk", bad_blk.as_slice()),
        ("bad_dict", bad_dict.as_slice()),
        ("oob_match", oob_match.as_slice()),
        ("over_win", over_win.as_slice()),
        ("bad_cs", bad_cs.as_slice()),
    ] {
        assert_parity(label, bad, 32);
    }

    // Empty direct Arc<[u8]> allocation stays valid and uniquely mutable.
    let mut empty_arc = alloc_zeroed_arc(0);
    assert!(empty_arc.is_empty());
    assert_eq!(Arc::get_mut(&mut empty_arc).map(|s| s.len()), Some(0));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn ktx2_direct_arc_file_and_slice_round_trip_and_length_errors() {
    let dir = std::env::temp_dir().join(format!(
        "rune-ktx2-direct-arc-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    // 16x16 -> 1x1 ASTC 4x4; mip 0 is uniform (17 B RLE zstd) while mip 1 is varied (80 B raw zstd)
    // so the reused `raw_buf` exercises both shrink and grow across consecutive mip levels.
    let lv0 = vec![0x3Cu8; 16 * 16];
    let lv1: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(31).wrapping_add(7)).collect();
    let lv2 = vec![0x5Au8; 16];
    let lv3 = vec![0x11u8; 16];
    let lv4 = vec![0x99u8; 16];
    let levels = [lv0, lv1, lv2, lv3, lv4];
    let limits = ImageLimits::new();

    for zstd_on in [false, true] {
        let (ktx, _) = build_ktx2(158, 16, 16, &levels, zstd_on, 1, 2, false, Some("rd"));
        let path = dir.join(if zstd_on { "zstd.ktx2" } else { "raw.ktx2" });
        std::fs::write(&path, &ktx).unwrap();

        let Some(Ok(from_slice)) = decode_bytes_with_limits(&ktx, None, limits, &|| true) else {
            panic!("slice decode failed (zstd={zstd_on})");
        };
        let Some(Ok(FileOrKtx2::Ktx2 { decoded: from_file })) =
            read_file_or_ktx2(&path, 1024 * 1024, None, limits, &|| true)
        else {
            panic!("file decode failed (zstd={zstd_on})");
        };
        let s_chain = from_slice.blocks.expect("slice blocks");
        let f_chain = from_file.blocks.expect("file blocks");
        assert_eq!(s_chain.mip_count(), levels.len());
        assert_eq!(f_chain.mip_count(), levels.len());
        for (i, want) in levels.iter().enumerate() {
            assert_eq!(s_chain.level_bytes(i), Some(want.as_slice()), "slice lv{i} zstd={zstd_on}");
            assert_eq!(f_chain.level_bytes(i), Some(want.as_slice()), "file lv{i} zstd={zstd_on}");
        }
    }

    // Uncompressed byteLength mismatch on file load reports the exact existing error.
    let (mut bad_raw, _) = build_ktx2(158, 4, 4, &[vec![0xAB; 16]], false, 1, 2, false, None);
    bad_raw[88..96].copy_from_slice(&15u64.to_le_bytes());
    let bad_raw_path = dir.join("bad_raw_len.ktx2");
    std::fs::write(&bad_raw_path, &bad_raw).unwrap();
    let Some(Err(fail)) = read_file_or_ktx2(&bad_raw_path, 1024, None, limits, &|| true) else {
        panic!("expected byteLength mismatch error");
    };
    assert_eq!(fail.error.0, "KTX2 level byteLength 15 does not match expected 16");

    // Zstd level decoding 1 byte short or 1 byte long fails identically on slice and file paths.
    for (name, bad_len, needle) in [
        ("zstd_short.ktx2", 15usize, "KTX2 zstd level decoded 15 bytes, expected 16"),
        ("zstd_long.ktx2", 17usize, "declared frame content size exceeds limit"),
    ] {
        let mut payload = zstd_wrap_raw_or_rle(&vec![0x7E; bad_len], true);
        let (mut ktx, _) = build_ktx2(158, 4, 4, &[vec![0x7E; 16]], true, 1, 2, false, None);
        let off = ktx.len() as u64;
        ktx[80..88].copy_from_slice(&off.to_le_bytes());
        ktx[88..96].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        ktx[96..104].copy_from_slice(&16u64.to_le_bytes());
        ktx.append(&mut payload);
        let Some(Err(slice_err)) = decode_bytes_with_limits(&ktx, None, limits, &|| true) else {
            panic!("expected slice error for {name}");
        };
        assert!(slice_err.0.contains(needle), "{name} slice: {}", slice_err.0);
        let p = dir.join(name);
        std::fs::write(&p, &ktx).unwrap();
        let Some(Err(file_err)) = read_file_or_ktx2(&p, 1024, None, limits, &|| true) else {
            panic!("expected file error for {name}");
        };
        assert_eq!(file_err.error.0, slice_err.0, "{name} error parity");
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn decode_image_handles_odd_dimensions_zero_and_truncated_blocks() {
    for fmt in [BlockFormat::Bc7, BlockFormat::Astc { w: 5, h: 4 }] {
        assert!(decode_blocks_to_rgba(fmt, 0, 4, &[], true, MAX_ALLOC).is_err());
        assert!(decode_blocks_to_rgba(fmt, 4, 0, &[], true, MAX_ALLOC).is_err());
    }
    assert!(decode_blocks_to_rgba(BlockFormat::Astc { w: 0, h: 4 }, 4, 4, &[], true, MAX_ALLOC).is_err());

    // BC7 5x5 (2x2 blocks, partial right col and bottom row): verify strip clipping and no stale
    // strip bytes leaking into truncated trailing blocks on the same or following block row.
    let z = [0u32; 16];
    let solid_bc7 = |rgb: [u32; 4]| encode_bc7_block(2, 0, 0, 0, &[rgb; 6], &[], z, z);
    let bc7_blocks: Vec<u8> = [
        solid_bc7([31, 0, 0, 0]),
        solid_bc7([0, 31, 0, 0]),
        solid_bc7([0, 0, 31, 0]),
        solid_bc7([31, 31, 0, 0]),
    ]
    .into_iter()
    .flatten()
    .collect();
    let bc7_colors = [[255u8, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 0, 255]];
    let Ok(bc7_full) = decode_blocks_to_rgba(BlockFormat::Bc7, 5, 5, &bc7_blocks, true, MAX_ALLOC) else {
        panic!("BC7 5x5 decode failed");
    };
    let Ok(bc7_trunc) = decode_blocks_to_rgba(BlockFormat::Bc7, 5, 5, &bc7_blocks[..23], true, MAX_ALLOC) else {
        panic!("BC7 5x5 truncated decode failed");
    };
    assert_eq!((bc7_full.len(), bc7_trunc.len()), (5 * 5 * 4, 5 * 5 * 4));
    for y in 0..5usize {
        for x in 0..5usize {
            let idx = usize::from(y >= 4) * 2 + usize::from(x >= 4);
            let off = (y * 5 + x) * 4;
            assert_eq!(&bc7_full[off..off + 4], &bc7_colors[idx], "BC7 full ({x},{y})");
            let want_t = if idx == 0 { bc7_colors[0] } else { [0, 0, 0, 0] };
            assert_eq!(&bc7_trunc[off..off + 4], &want_t, "BC7 trunc ({x},{y})");
        }
    }

    // ASTC 5x4 at 7x6 (2x2 blocks, partial 2x2 edges) plus 1x1 under 12x12 footprint.
    let astc_colors = [[200u8, 10, 20, 255], [10, 200, 20, 255], [10, 20, 200, 255], [200, 200, 10, 128]];
    let astc_blocks: Vec<u8> = astc_colors.into_iter().flat_map(|c| astc_void_extent(c, true)).collect();
    let fmt = BlockFormat::Astc { w: 5, h: 4 };
    let Ok(astc_full) = decode_blocks_to_rgba(fmt, 7, 6, &astc_blocks, true, MAX_ALLOC) else {
        panic!("ASTC 7x6 decode failed");
    };
    let Ok(astc_trunc) = decode_blocks_to_rgba(fmt, 7, 6, &astc_blocks[..25], true, MAX_ALLOC) else {
        panic!("ASTC 7x6 truncated decode failed");
    };
    for y in 0..6usize {
        for x in 0..7usize {
            let idx = usize::from(y >= 4) * 2 + usize::from(x >= 5);
            let off = (y * 7 + x) * 4;
            assert_eq!(&astc_full[off..off + 4], &astc_colors[idx], "ASTC full ({x},{y})");
            let want_t = if idx == 0 { astc_colors[0] } else { [0, 0, 0, 0] };
            assert_eq!(&astc_trunc[off..off + 4], &want_t, "ASTC trunc ({x},{y})");
        }
    }
    let Ok(one) = decode_blocks_to_rgba(BlockFormat::Astc { w: 12, h: 12 }, 1, 1, &astc_blocks[..16], true, MAX_ALLOC) else {
        panic!("ASTC 12x12 1x1 decode failed");
    };
    assert_eq!(one, astc_colors[0]);

    // Non-uniform ASTC 6x6 clipped to 5x3 matches the top-left 5x3 of the full 6x6 decode.
    let blk6 = encode_astc_6x6_two_part_infill(17, [0, 2, 5, 7, 1, 3, 6, 4, 7, 5, 2, 0, 3, 6, 1, 4]);
    let f6 = BlockFormat::Astc { w: 6, h: 6 };
    let Ok(full6) = decode_blocks_to_rgba(f6, 6, 6, &blk6, false, MAX_ALLOC) else {
        panic!("ASTC 6x6 decode failed");
    };
    let Ok(clip53) = decode_blocks_to_rgba(f6, 5, 3, &blk6, false, MAX_ALLOC) else {
        panic!("ASTC 5x3 clip decode failed");
    };
    for y in 0..3usize {
        assert_eq!(&clip53[y * 5 * 4..(y + 1) * 5 * 4], &full6[y * 6 * 4..(y * 6 + 5) * 4]);
    }
}
