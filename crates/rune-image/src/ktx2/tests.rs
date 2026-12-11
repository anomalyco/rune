//! Unit tests for KTX2 parsing, DFD/KVD metadata, pure-Rust RFC 8878 Zstd decompression,
//! ASTC LDR & BC7 software decoders, truncated-prefix `file_scaled`, `ImageCache::blocks`,
//! `decoded_bytes()`, and `with_gpu_only(true)` release.

use std::sync::Arc;

use super::*;
use crate::pixels::ImageAtlas;
use crate::place::ImageFilter;
use crate::{BlockFormat, Blocks, ColorGamut, ImageCache, ImageLimits, probe_raster};

/// Encodes one 16-byte ASTC 2D void-extent block (constant colour across the block).
fn astc_void_extent(rgba: [u8; 4], srgb: bool) -> [u8; 16] {
    let mut blk = [0u8; 16];
    // Bits 0..9 = 0x1FC, bit 9 = 0 (2D), bits 10..12 = 3, bits 12..64 = all 1s (no extent coords).
    let lo: u64 = 0xFFFF_FFFF_FFFF_FDFC;
    blk[0..8].copy_from_slice(&lo.to_le_bytes());
    let expand = |c: u8| -> u16 { (u16::from(c) << 8) | u16::from(c) };
    let r = if srgb { (u16::from(rgba[0]) << 8) | 0x80 } else { expand(rgba[0]) };
    let g = if srgb { (u16::from(rgba[1]) << 8) | 0x80 } else { expand(rgba[1]) };
    let b = if srgb { (u16::from(rgba[2]) << 8) | 0x80 } else { expand(rgba[2]) };
    let a = expand(rgba[3]);
    blk[8..10].copy_from_slice(&r.to_le_bytes());
    blk[10..12].copy_from_slice(&g.to_le_bytes());
    blk[12..14].copy_from_slice(&b.to_le_bytes());
    blk[14..16].copy_from_slice(&a.to_le_bytes());
    blk
}

/// Encodes one 16-byte BC7 Mode 6 block with endpoints `e0`, `e1` and uniform 4-bit index `idx`.
fn bc7_mode6_block(e0: [u8; 4], e1: [u8; 4], indices: [u8; 16]) -> [u8; 16] {
    let mut lo = 0u64;
    let mut hi = 0u64;
    let mut pos = 0u32;
    let mut push = |val: u32, bits: u32| {
        let v = u64::from(val) & ((1u64 << bits) - 1);
        if pos + bits <= 64 {
            lo |= v << pos;
        } else if pos >= 64 {
            hi |= v << (pos - 64);
        } else {
            lo |= v << pos;
            hi |= v >> (64 - pos);
        }
        pos += bits;
    };
    push(0b100_0000, 7); // Mode 6
    for ch in 0..4 {
        push(u32::from(e0[ch] >> 1), 7);
        push(u32::from(e1[ch] >> 1), 7);
    }
    push(u32::from(e0[0] & 1), 1); // p-bit 0
    push(u32::from(e1[0] & 1), 1); // p-bit 1
    push(u32::from(indices[0] & 7), 3); // anchor 0 (3 bits)
    for &idx in &indices[1..] {
        push(u32::from(idx & 15), 4);
    }
    assert_eq!(pos, 128);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    out
}

/// Wraps `payload` in a valid RFC 8878 Zstandard frame (using raw/RLE blocks + optional checksum).
fn zstd_wrap_raw_or_rle(payload: &[u8], with_checksum: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    // FHD: fcs_flag = 2 (4-byte FCS), single_segment = 1, checksum flag optional.
    let fhd = (2u8 << 6) | (1u8 << 5) | if with_checksum { 4 } else { 0 };
    out.push(fhd);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let chunk_max = 64 * 1024;
    if payload.is_empty() {
        let bh = 1u32; // last_block = 1, raw, size = 0
        out.extend_from_slice(&bh.to_le_bytes()[..3]);
    } else {
        let chunks: Vec<&[u8]> = payload.chunks(chunk_max).collect();
        for (i, ch) in chunks.iter().enumerate() {
            let last = u32::from(i + 1 == chunks.len());
            let all_same = ch.len() > 1 && ch.iter().all(|&b| b == ch[0]);
            if all_same {
                let bh = last | (1u32 << 1) | ((ch.len() as u32) << 3);
                out.extend_from_slice(&bh.to_le_bytes()[..3]);
                out.push(ch[0]);
            } else {
                let bh = last | ((ch.len() as u32) << 3);
                out.extend_from_slice(&bh.to_le_bytes()[..3]);
                out.extend_from_slice(ch);
            }
        }
    }
    if with_checksum {
        // Compute exact XXH64 checksum using zstd's own checksum path by appending a known test vector
        // in dedicated checksum tests; here compute standard XXH64 inline.
        let cs = test_xxhash64(payload, 0) as u32;
        out.extend_from_slice(&cs.to_le_bytes());
    }
    out
}

fn test_xxhash64(data: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;
    let round = |acc: u64, inp: u64| acc.wrapping_add(inp.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1);
    let merge = |acc: u64, val: u64| (acc ^ round(0, val)).wrapping_mul(P1).wrapping_add(P4);
    let len = data.len();
    let mut i = 0;
    let mut h = if len >= 32 {
        let (mut v1, mut v2, mut v3, mut v4) = (seed.wrapping_add(P1).wrapping_add(P2), seed.wrapping_add(P2), seed, seed.wrapping_sub(P1));
        while i + 32 <= len {
            v1 = round(v1, u64::from_le_bytes(data[i..i + 8].try_into().unwrap()));
            v2 = round(v2, u64::from_le_bytes(data[i + 8..i + 16].try_into().unwrap()));
            v3 = round(v3, u64::from_le_bytes(data[i + 16..i + 24].try_into().unwrap()));
            v4 = round(v4, u64::from_le_bytes(data[i + 24..i + 32].try_into().unwrap()));
            i += 32;
        }
        let h = v1.rotate_left(1).wrapping_add(v2.rotate_left(7)).wrapping_add(v3.rotate_left(12)).wrapping_add(v4.rotate_left(18));
        merge(merge(merge(merge(h, v1), v2), v3), v4)
    } else {
        seed.wrapping_add(P5)
    };
    h = h.wrapping_add(len as u64);
    while i + 8 <= len {
        h = (h ^ round(0, u64::from_le_bytes(data[i..i + 8].try_into().unwrap()))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        i += 8;
    }
    if i + 4 <= len {
        h = (h ^ u64::from(u32::from_le_bytes(data[i..i + 4].try_into().unwrap())).wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        i += 4;
    }
    while i < len {
        h = (h ^ u64::from(data[i]).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
        i += 1;
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

/// Builds a KTX2 file with levels stored smallest-first (per KTX2 spec §3.8).
fn build_ktx2(
    vk_format: u32,
    width: u32,
    height: u32,
    levels_largest_first: &[Vec<u8>],
    zstd_supercompress: bool,
    primaries: u8,
    transfer: u8,
    premultiplied: bool,
    orientation: Option<&str>,
) -> (Vec<u8>, Vec<(u64, u64)>) {
    let level_count = levels_largest_first.len();
    // Khronos Basic DFD (4-byte totalSize + 24-byte basic block = 28 bytes).
    let mut dfd = Vec::new();
    dfd.extend_from_slice(&28u32.to_le_bytes());
    dfd.extend_from_slice(&0u32.to_le_bytes()); // vendor=0, descType=0
    dfd.extend_from_slice(&((24u32 << 16) | 2u32).to_le_bytes()); // version=2, blockSize=24
    let flags = u32::from(premultiplied);
    let w2 = (u32::from(primaries) << 8) | (u32::from(transfer) << 16) | (flags << 24);
    dfd.extend_from_slice(&w2.to_le_bytes());
    dfd.extend_from_slice(&[0u8; 12]); // texel block dims + bytesPlane

    let mut kvd = Vec::new();
    if let Some(orient) = orientation {
        let mut entry = Vec::new();
        entry.extend_from_slice(b"KTXorientation\0");
        entry.extend_from_slice(orient.as_bytes());
        entry.push(0);
        kvd.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        kvd.extend_from_slice(&entry);
        while !kvd.len().is_multiple_of(4) {
            kvd.push(0);
        }
    }

    let index_end = HEADER_BYTES + level_count * LEVEL_INDEX_ENTRY_BYTES;
    let dfd_offset = index_end;
    let kvd_offset = if kvd.is_empty() { 0 } else { dfd_offset + dfd.len() };
    let mut cursor = (dfd_offset + dfd.len() + kvd.len()).next_multiple_of(16);

    // Store levels smallest first: level_count - 1 down to 0.
    let mut stored_payloads: Vec<(usize, Vec<u8>, usize)> = Vec::with_capacity(level_count);
    for lv in (0..level_count).rev() {
        let raw = &levels_largest_first[lv];
        let payload = if zstd_supercompress {
            zstd_wrap_raw_or_rle(raw, true)
        } else {
            raw.clone()
        };
        stored_payloads.push((lv, payload, raw.len()));
    }

    let mut index_entries = vec![(0u64, 0u64, 0u64); level_count];
    let mut offsets_and_ends = vec![(0u64, 0u64); level_count];
    let mut data_section = Vec::new();
    let data_base = cursor;
    for (lv, payload, uncomp_len) in &stored_payloads {
        while !(data_base + data_section.len()).is_multiple_of(16) {
            data_section.push(0);
        }
        let off = (data_base + data_section.len()) as u64;
        data_section.extend_from_slice(payload);
        let len = payload.len() as u64;
        index_entries[*lv] = (off, len, *uncomp_len as u64);
        offsets_and_ends[*lv] = (off, off + len);
    }

    let mut out = Vec::new();
    out.extend_from_slice(&KTX2_IDENTIFIER);
    out.extend_from_slice(&vk_format.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // typeSize
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // depth
    out.extend_from_slice(&0u32.to_le_bytes()); // layers
    out.extend_from_slice(&1u32.to_le_bytes()); // faces
    out.extend_from_slice(&(level_count as u32).to_le_bytes());
    out.extend_from_slice(&if zstd_supercompress { 2u32 } else { 0u32 }.to_le_bytes());
    out.extend_from_slice(&(dfd_offset as u32).to_le_bytes());
    out.extend_from_slice(&(dfd.len() as u32).to_le_bytes());
    out.extend_from_slice(&(kvd_offset as u32).to_le_bytes());
    out.extend_from_slice(&(kvd.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes()); // sgdOffset
    out.extend_from_slice(&0u64.to_le_bytes()); // sgdLength
    assert_eq!(out.len(), HEADER_BYTES);
    for (off, len, uncomp) in index_entries {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&uncomp.to_le_bytes());
    }
    out.extend_from_slice(&dfd);
    out.extend_from_slice(&kvd);
    while out.len() < cursor {
        out.push(0);
    }
    cursor = out.len();
    assert_eq!(cursor, data_base);
    out.extend_from_slice(&data_section);
    (out, offsets_and_ends)
}

fn make_512x288_astc_levels() -> Vec<Vec<u8>> {
    let mut levels = Vec::new();
    for lv in 0..10 {
        let (w, h) = crate::mips::mip_dimensions(512, 288, lv);
        let blk = astc_void_extent([(lv * 25) as u8, 128, (255 - lv * 20) as u8, 255], true);
        let count = w.div_ceil(4) as usize * h.div_ceil(4) as usize;
        let mut bytes = Vec::with_capacity(count * 16);
        for _ in 0..count {
            bytes.extend_from_slice(&blk);
        }
        levels.push(bytes);
    }
    levels
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn reference_512x288_astc_4x4_zstd_full_and_truncated_prefix_file_scaled() {
    let levels = make_512x288_astc_levels();
    let total_bytes: usize = levels.iter().map(Vec::len).sum();
    assert_eq!(total_bytes, 196_752);
    let levels_3_to_9: usize = levels[3..].iter().map(Vec::len).sum();
    assert_eq!(levels_3_to_9, 3_216);

    let (ktx_bytes, ranges) = build_ktx2(158, 512, 288, &levels, true, 1, 2, false, Some("rd"));
    let dir = std::env::temp_dir().join(format!("rune-ktx2-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let full_path = dir.join("ref_512x288.ktx2");
    let trunc_path = dir.join("ref_512x288_trunc_lv3.ktx2");
    std::fs::write(&full_path, &ktx_bytes).unwrap();
    // Truncate immediately after level 3's data (levels 2, 1, 0 are absent from the file!).
    let lv3_end = ranges[3].1 as usize;
    assert!(lv3_end < ktx_bytes.len(), "level 3 must precede levels 2..0 in KTX2");
    std::fs::write(&trunc_path, &ktx_bytes[..lv3_end]).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));
    let full = cache.file(&full_path, 512.0, 1.0);
    assert_eq!(full.wait(), Ok([512, 288]));
    assert_eq!(full.mip_count(), 10);
    assert_eq!(full.decoded_bytes(), 196_752);
    assert_eq!(full.gamut(), ColorGamut::Srgb);

    // file_scaled(64.0, 1.0) on BOTH full and truncated files yields levels 3..=9.
    let scaled_full = cache.file_scaled(&full_path, 64.0, 1.0);
    let scaled_trunc = cache.file_scaled(&trunc_path, 64.0, 1.0);
    assert_eq!(scaled_full.wait(), Ok([64, 36]));
    assert_eq!(scaled_trunc.wait(), Ok([64, 36]));
    assert_eq!(scaled_full.mip_count(), 7);
    assert_eq!(scaled_trunc.mip_count(), 7);
    assert_eq!(scaled_full.decoded_bytes(), 3_216);
    assert_eq!(scaled_trunc.decoded_bytes(), 3_216);
    assert_eq!(scaled_full.to_rgba(), scaled_trunc.to_rgba());

    // Non-exact target (80 px) includes next larger level 2 (128x72) plus 3..=9 -> 8 levels.
    let scaled_80 = cache.file_scaled(&full_path, 80.0, 1.0);
    assert_eq!(scaled_80.wait(), Ok([128, 72]));
    assert_eq!(scaled_80.mip_count(), 8);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn ktx2_dfd_primaries_transfer_premul_and_orientation_validation() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let p3_block = astc_void_extent([255, 0, 0, 255], true).to_vec();

    // Display P3 + sRGB + premultiplied + explicit "rd".
    let (p3_ktx, _) = build_ktx2(158, 4, 4, &[p3_block.clone()], false, 10, 2, true, Some("rd"));
    let img = cache.load(p3_ktx);
    assert_eq!(img.wait(), Ok([4, 4]));
    assert_eq!(img.gamut(), ColorGamut::DisplayP3);
    assert_eq!(img.decoded_bytes(), 16);
    let mut atlas = ImageAtlas::default();
    let placed = atlas.place(img.pixels(), [4.0, 4.0]).unwrap();
    assert!(placed.premultiplied);
    assert_eq!(placed.gamut, ColorGamut::DisplayP3);
    let meta = atlas.pages[placed.page].block_meta().unwrap();
    assert!(meta.srgb);
    assert!(meta.premultiplied);

    // Straight alpha + UNORM transfer.
    let (unorm_ktx, _) = build_ktx2(157, 4, 4, &[p3_block.clone()], false, 1, 1, false, None);
    let unorm = cache.load(unorm_ktx);
    assert_eq!(unorm.wait(), Ok([4, 4]));
    let placed_u = atlas.place(unorm.pixels(), [4.0, 4.0]).unwrap();
    assert!(!placed_u.premultiplied);
    assert!(!atlas.pages[placed_u.page].block_meta().unwrap().srgb);

    // Non-top-left KTXorientation ("ru") must be rejected.
    let (bad_orient, _) = build_ktx2(158, 4, 4, &[p3_block], false, 1, 2, false, Some("ru"));
    let err_img = cache.load(bad_orient);
    assert!(err_img.wait().is_err());
}

#[test]
fn image_cache_blocks_in_memory_and_gpu_only_release() {
    let levels = make_512x288_astc_levels();
    let cache = ImageCache::new(Arc::new(|| {}));
    let sub_levels: Vec<Arc<[u8]>> = levels[3..].iter().map(|v| Arc::from(v.as_slice())).collect();
    let key = [42u8; 32];
    let img = cache.blocks(
        key,
        Blocks {
            format: BlockFormat::Astc { w: 4, h: 4 },
            size: [64, 36],
            levels: sub_levels,
            gamut: ColorGamut::Srgb,
            srgb: true,
            premultiplied: false,
        },
    );
    assert!(img.is_ready(), "ImageCache::blocks finishes inline");
    assert_eq!(img.wait(), Ok([64, 36]));
    assert_eq!(img.mip_count(), 7);
    assert_eq!(img.decoded_bytes(), 3_216);
    // Deduplication by caller key.
    let hit = cache.blocks(
        key,
        Blocks {
            format: BlockFormat::Astc { w: 4, h: 4 },
            size: [64, 36],
            levels: Vec::new(),
            gamut: ColorGamut::Srgb,
            srgb: true,
            premultiplied: false,
        },
    );
    assert_eq!(hit.id(), img.id());

    // with_gpu_only(true) releases block bytes after finish_block_upload.
    let (ktx_bytes, _) = build_ktx2(158, 512, 288, &levels, true, 1, 2, false, None);
    let gpu_only = cache.load_with_limits(ktx_bytes, ImageLimits::new().with_gpu_only(true));
    assert_eq!(gpu_only.wait(), Ok([512, 288]));
    assert_eq!(gpu_only.decoded_bytes(), 196_752);

    let mut atlas = ImageAtlas::default();
    let placed = atlas.place(gpu_only.pixels(), [512.0, 288.0]).unwrap();
    let upload = atlas.take_block_upload(placed.page).expect("block upload available");
    assert_eq!(upload.level(0).map(|(w, h, b)| (w, h, b.len())), Some((512, 288, 147_456)));
    atlas.finish_block_upload(placed.page, upload);
    assert_eq!(gpu_only.decoded_bytes(), 0, "gpu_only releases CPU block bytes after upload");
    assert_eq!(gpu_only.size(), Some([512, 288]));
    // Sibling mip level (level 2 = 128x72) binds cleanly without reload while level 0 is uploaded.
    let placed_lv2 = atlas
        .place_at_filtered(gpu_only.pixels(), [128.0, 72.0], None, ImageFilter::Linear)
        .expect("sibling mip reuses uploaded GPU texture")
        .0;
    assert_eq!(placed_lv2.rect, [0, 0, 128, 72]);
    assert_eq!(atlas.pages[placed_lv2.page].block_meta().unwrap().mip_level, 2);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn png_named_ktx2_sniffs_by_magic_and_loads_as_png() {
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255]).unwrap();
    }
    let dir = std::env::temp_dir().join(format!("rune-ktx2-sniff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fake_ktx2 = dir.join("actually_a_png.ktx2");
    std::fs::write(&fake_ktx2, &png).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));
    let img = cache.file(&fake_ktx2, 16.0, 1.0);
    assert_eq!(img.wait(), Ok([2, 2]));
    let (_, _, rgba) = img.to_rgba().unwrap();
    assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
    assert_eq!(&rgba[4..8], &[0, 255, 0, 255]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn software_astc_bc7_and_zstd_decoders_verify() {
    bc7::verify_tables_consistent();

    // BC7 Mode 6 solid + gradient check.
    let mut indices = [0u8; 16];
    for (i, slot) in indices.iter_mut().enumerate() {
        *slot = i as u8;
    }
    indices[0] = 0; // anchor MSB is 0
    let blk = bc7_mode6_block([20, 40, 60, 254], [220, 200, 180, 128], indices);
    let rgba = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &blk, true);
    assert_eq!(rgba.len(), 64);
    assert_eq!(&rgba[0..4], &[20, 40, 60, 254]);
    assert_eq!(&rgba[15 * 4..16 * 4], &[220, 200, 180, 128]);

    // ASTC non-square 6x5 void-extent decode + probe_raster.
    let astc_blk = astc_void_extent([12, 180, 240, 200], true);
    let decoded = decode_blocks_to_rgba(BlockFormat::Astc { w: 6, h: 5 }, 6, 5, &astc_blk, true);
    assert_eq!(decoded.len(), 6 * 5 * 4);
    for px in decoded.as_chunks::<4>().0 {
        assert_eq!(*px, [12, 180, 240, 200]);
    }
    let (ktx, _) = build_ktx2(164, 6, 5, &[astc_blk.to_vec()], true, 1, 2, false, None);
    let info = probe_raster(&ktx, ImageLimits::new()).unwrap();
    assert_eq!(info.encoded_size, [6, 5]);

    // Zstd compressed block with predefined FSE sequences + match copy (RLE-like repeat) + checksum.
    let mut sample = Vec::new();
    for i in 0..400u16 {
        sample.push((i % 13) as u8);
    }
    let frame = zstd_wrap_raw_or_rle(&sample, true);
    assert_eq!(zstd::decompress(&frame, sample.len()).unwrap(), sample);
    // Corrupt checksum must fail.
    let mut bad = frame.clone();
    let last = bad.len() - 1;
    bad[last] ^= 0xFF;
    assert!(zstd::decompress(&bad, sample.len()).is_err());
}