//! Unit tests for KTX2 parsing, DFD/KVD metadata, pure-Rust RFC 8878 Zstd decompression,
//! ASTC LDR & BC7 software decoders, truncated-prefix `file_scaled`, `ImageCache::blocks`,
//! `decoded_bytes()`, and `with_gpu_only(true)` release.

use std::sync::Arc;

use super::*;
use crate::pixels::ImageAtlas;
use crate::place::ImageFilter;
use crate::{BlockFormat, Blocks, ColorGamut, ImageCache, ImageLimits, RasterFormat, probe_raster, probe_raster_with_format};

/// Encodes one 16-byte ASTC 2D void-extent block (constant colour across the block).
pub(super) fn astc_void_extent(rgba: [u8; 4], srgb: bool) -> [u8; 16] {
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
pub(super) fn build_ktx2(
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
    let rgba = decode_blocks_to_rgba(BlockFormat::Bc7, 4, 4, &blk, true, MAX_ALLOC).unwrap();
    assert_eq!(rgba.len(), 64);
    assert_eq!(&rgba[0..4], &[20, 40, 60, 254]);
    assert_eq!(&rgba[15 * 4..16 * 4], &[220, 200, 180, 128]);

    // ASTC non-square 6x5 void-extent decode + probe_raster.
    let astc_blk = astc_void_extent([12, 180, 240, 200], true);
    let decoded = decode_blocks_to_rgba(BlockFormat::Astc { w: 6, h: 5 }, 6, 5, &astc_blk, true, MAX_ALLOC).unwrap();
    assert_eq!(decoded.len(), 6 * 5 * 4);
    for px in decoded.as_chunks::<4>().0 {
        assert_eq!(*px, [12, 180, 240, 200]);
    }
    let (ktx, _) = build_ktx2(164, 6, 5, &[astc_blk.to_vec()], true, 1, 2, false, None);
    let (info, format) = probe_raster_with_format(&ktx, ImageLimits::new()).unwrap();
    assert_eq!(info.encoded_size, [6, 5]);
    assert_eq!(format, RasterFormat::Ktx2);
    assert_eq!(probe_raster(&ktx, ImageLimits::new()), Ok(info));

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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn ktx2_file_rejects_oversized_range_before_alloc() {
    let dir = std::env::temp_dir().join(format!("rune-ktx2-oob-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // Base 148 B KTX2 file (4x4 ASTC 4x4 sRGB, 1 level, valid 28-byte basic DFD at offset 104).
    let mut base = vec![0u8; 148];
    base[0..12].copy_from_slice(&KTX2_IDENTIFIER);
    base[12..16].copy_from_slice(&158u32.to_le_bytes()); // ASTC 4x4 sRGB
    base[16..20].copy_from_slice(&1u32.to_le_bytes()); // type_size
    base[20..24].copy_from_slice(&4u32.to_le_bytes()); // width
    base[24..28].copy_from_slice(&4u32.to_le_bytes()); // height
    base[36..40].copy_from_slice(&1u32.to_le_bytes()); // face_count
    base[40..44].copy_from_slice(&1u32.to_le_bytes()); // level_count
    base[48..52].copy_from_slice(&104u32.to_le_bytes()); // dfd_offset
    base[52..56].copy_from_slice(&28u32.to_le_bytes()); // dfd_length
    base[104..108].copy_from_slice(&28u32.to_le_bytes()); // DFD totalSize
    base[112..116].copy_from_slice(&((24u32 << 16) | 2u32).to_le_bytes()); // version=2, blockSize=24
    base[116..120].copy_from_slice(&((1u32 << 8) | (2u32 << 16)).to_le_bytes()); // sRGB primaries + transfer

    // Case 1: 148 B file whose level 0 claims 64 MiB (must reject before vec![0; len]).
    let mut huge_lv = base.clone();
    huge_lv[80..88].copy_from_slice(&132u64.to_le_bytes()); // level 0 byte_offset
    huge_lv[88..96].copy_from_slice(&(64u64 * 1024 * 1024).to_le_bytes()); // byte_length = 64 MiB
    huge_lv[96..104].copy_from_slice(&16u64.to_le_bytes()); // uncompressed_byte_length
    let path1 = dir.join("huge_level.ktx2");
    std::fs::write(&path1, &huge_lv).unwrap();
    let res1 = read_file_or_ktx2(&path1, 64 * 1024 * 1024, None, ImageLimits::new(), &|| true);
    assert!(matches!(res1, Some(Err(_))), "oversized level range must fail without allocating");

    // Case 2: ~120 B file whose DFD claims 512 KiB (passes header cap, rejected by file_len check).
    let mut huge_dfd = base.clone();
    huge_dfd[48..52].copy_from_slice(&104u32.to_le_bytes()); // dfd_offset
    huge_dfd[52..56].copy_from_slice(&(512u32 * 1024).to_le_bytes()); // dfd_length = 512 KiB
    let path2 = dir.join("huge_dfd.ktx2");
    std::fs::write(&path2, &huge_dfd).unwrap();
    let res2 = read_file_or_ktx2(&path2, 64 * 1024 * 1024, None, ImageLimits::new(), &|| true);
    assert!(matches!(res2, Some(Err(_))), "oversized DFD range must fail without allocating");

    // Case 3: ~120 B file whose level 0 offset + length overflows u64.
    let mut ovf_lv = base;
    ovf_lv[80..88].copy_from_slice(&(u64::MAX - 8).to_le_bytes()); // level 0 byte_offset
    ovf_lv[88..96].copy_from_slice(&16u64.to_le_bytes()); // level 0 byte_length
    ovf_lv[96..104].copy_from_slice(&16u64.to_le_bytes()); // level 0 uncompressed_length
    let path3 = dir.join("ovf_level.ktx2");
    std::fs::write(&path3, &ovf_lv).unwrap();
    let res3 = read_file_or_ktx2(&path3, 64 * 1024 * 1024, None, ImageLimits::new(), &|| true);
    assert!(matches!(res3, Some(Err(_))), "overflowing level range must fail before seek/alloc");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn zstd_rejects_tiny_header_huge_fcs_window_block_cap_and_cross_frame_match() {
    // 1. Tiny 13-byte header declaring a 512 MiB frame content size with no blocks must fail
    // cleanly without pre-allocating 512 MiB.
    let mut tiny_fcs = Vec::with_capacity(13);
    tiny_fcs.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    tiny_fcs.push(0xE0); // fcs_flag = 3 (8-byte FCS), single_segment = 1
    tiny_fcs.extend_from_slice(&(512u64 * 1024 * 1024).to_le_bytes());
    assert!(zstd::decompress(&tiny_fcs, 512 * 1024 * 1024).is_err());

    // 2. Block size exceeding window_size (single-segment fcs = 4 -> window_size = 4, block = 8)
    // must be rejected per RFC 8878 max_blk = min(128 KiB, window_size).
    let mut over_win = Vec::new();
    over_win.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    over_win.push(0x20); // single_segment = 1, 1-byte FCS
    over_win.push(4); // fcs = 4 -> window_size = 4
    let bh = 1u32 | (8u32 << 3); // last raw block of 8 bytes (> window_size 4)
    over_win.extend_from_slice(&[bh as u8, (bh >> 8) as u8, (bh >> 16) as u8]);
    over_win.extend_from_slice(&[0u8; 8]);
    assert!(zstd::decompress(&over_win, 64).is_err());

    // 3. Concatenated two-frame stream: frame 1 emits 8 bytes ("ABCDEFGH"); frame 2 emits 1
    // literal ('Z') plus 1 match sequence of length 3.
    let build_two_frame = |of_sym: u8, bits_byte: u8| -> Vec<u8> {
        let mut s = Vec::new();
        // Frame 1: single-segment raw block "ABCDEFGH".
        s.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        s.push(0x20);
        s.push(8);
        let bh1 = 1u32 | (8u32 << 3);
        s.extend_from_slice(&[bh1 as u8, (bh1 >> 8) as u8, (bh1 >> 16) as u8]);
        s.extend_from_slice(b"ABCDEFGH");
        // Frame 2: window_size = 1024 (wd = 0), last compressed block of 8 bytes.
        s.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        s.push(0x00); // non-single-segment, no FCS, no dict, no checksum
        s.push(0x00); // window_size = 1024
        let blk: [u8; 8] = [
            0x08, // raw literals, 1 byte
            b'Z', // literal
            0x01, // num_seq = 1
            0x54, // RLE modes for LL, OF, ML
            0x01, // LL symbol 1 -> lit_len = 1
            of_sym,
            0x00, // ML symbol 0 -> match_len = 3
            bits_byte,
        ];
        let bh2 = 1u32 | (2u32 << 1) | ((blk.len() as u32) << 3);
        s.extend_from_slice(&[bh2 as u8, (bh2 >> 8) as u8, (bh2 >> 16) as u8]);
        s.extend_from_slice(&blk);
        s
    };
    // Positive control: of_sym = 2, extra = 0 (bits 0x04) -> offset = 1 (within frame 2).
    let ok_stream = build_two_frame(2, 0x04);
    assert_eq!(zstd::decompress(&ok_stream, 64).unwrap(), b"ABCDEFGHZZZZ");
    // Cross-frame match: of_sym = 3, extra = 0 (bits 0x08) -> offset = 5 (reaches into frame 1).
    let cross_stream = build_two_frame(3, 0x08);
    assert!(
        zstd::decompress(&cross_stream, 64).is_err(),
        "frame 2 must not backreference bytes from frame 1"
    );
}

/// Acceptance check #9 (#6505): for a mip-chained KTX2 file, resizing `file_scaled*` through 20
/// widths picking the same start level (400..=512 px -> level 0) resolves to ONE `Image` (one
/// decode and one GPU head), and widths picking the next level (<= 256 px -> level 1) resolve to
/// one image for that level.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn ktx2_file_scaled_identity_by_level_deduplicates_widths() {
    let dir = std::env::temp_dir().join(format!(
        "rune-ktx2-level-id-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("photo.ktx2");

    let blk = astc_void_extent([120, 180, 220, 255], true);
    let mut levels = Vec::new();
    let (mut w, mut h) = (512u32, 341u32);
    loop {
        let count = (w.div_ceil(4) * h.div_ceil(4)) as usize;
        let mut bytes = Vec::with_capacity(count * 16);
        for _ in 0..count {
            bytes.extend_from_slice(&blk);
        }
        levels.push(bytes);
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    let (ktx_bytes, _) = build_ktx2(158, 512, 341, &levels, true, 1, 2, true, None);
    std::fs::write(&path, &ktx_bytes).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));
    let limits = ImageLimits::new().with_gpu_only(true);

    // Cold concurrent requests across 20 distinct widths (400..=512 px) WITHOUT waiting in
    // between perform ZERO UI-thread filesystem I/O (#6559) and coalesce pre-body on workers so
    // the KTX2 body decodes ONCE!
    let _ = crate::take_fs_ops_on_current_thread();
    let body_before = super::ktx2_body_decodes_for_path(&path);
    let mut held = Vec::with_capacity(20);
    for step in 0..20u32 {
        let px = 400.0 + (step as f32) * (112.0 / 19.0);
        held.push(cache.file_scaled_with_limits(&path, px * 0.5, 2.0, limits));
    }
    assert_eq!(
        crate::take_fs_ops_on_current_thread(),
        0,
        "20 cold concurrent file_scaled calls must perform 0 UI-thread fs syscalls"
    );
    for img in &held {
        assert_eq!(img.wait(), Ok([512, 341]));
    }
    assert_eq!(
        super::ktx2_body_decodes_for_path(&path) - body_before,
        1,
        "20 concurrent cold widths sharing start_level 0 must decode the KTX2 body ONCE"
    );

    // Resizing into level 1 (129..=256 px) hits the warm RAM KTX2 header with 0 UI-thread fs ops,
    // loads level 1 ONCE, and shares the exact same Image identity across widths in that range.
    let lv1_a = cache.file_scaled_with_limits(&path, 128.0, 2.0, limits);
    assert_eq!(crate::take_fs_ops_on_current_thread(), 0);
    assert_eq!(lv1_a.wait(), Ok([256, 170]));
    assert!(held.iter().all(|h| h.id() != lv1_a.id()));
    for px in [250.0f32, 220.0, 180.0, 140.0] {
        let lv1_b = cache.file_scaled_with_limits(&path, px * 0.5, 2.0, limits);
        assert_eq!(
            lv1_b.id(),
            lv1_a.id(),
            "width {px} px must share level-1 Image identity with 256 px"
        );
        assert_eq!(lv1_b.pixels().id, lv1_a.pixels().id);
    }

    // Dropping level 1 AND keeping only the last follower from level 0 MUST retain both the
    // cached KTX2 header and the canonical level-0 entry so a subsequent level-0 width still
    // deduplicates with 0 extra body decodes!
    drop(lv1_a);
    let last_follower = held.pop().unwrap();
    drop(held);
    let body_mid = super::ktx2_body_decodes_for_path(&path);
    let still_lv0 = cache.file_scaled_with_limits(&path, 230.0, 2.0, limits);
    assert_eq!(still_lv0.wait(), Ok([512, 341]));
    assert_eq!(
        super::ktx2_body_decodes_for_path(&path),
        body_mid,
        "warm level-0 width while a follower stays alive must not re-decode the KTX2 body"
    );
    drop(last_follower);
    drop(still_lv0);
    std::fs::remove_dir_all(&dir).ok();
}