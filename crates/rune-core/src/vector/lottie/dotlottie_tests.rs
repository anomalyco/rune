use std::sync::Arc;

use super::dotlottie::{
    DotLottieArchive, DotLottieLimits, DotLottieVersion, is_dotlottie_bytes,
};
use super::limits::{LottieAnimation, LottieError, LottieLimits};
use super::deflate::crc32;

const ANIM_A_JSON: &str = r##"{
  "v": "5.12.2",
  "nm": "Anim A",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ind": 1,
      "ty": 4,
      "ip": 0,
      "op": 60,
      "ks": {
        "p": { "a": 1, "k": [{ "t": 0, "s": [10, 50] }, { "t": 60, "s": [90, 50] }] },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
        { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"##;

const ANIM_B_JSON: &str = r##"{
  "v": "5.12.2",
  "nm": "Anim B",
  "fr": 30,
  "ip": 0,
  "op": 30,
  "w": 200,
  "h": 120,
  "layers": [
    {
      "ind": 1,
      "ty": 4,
      "ip": 0,
      "op": 30,
      "ks": {
        "p": { "a": 0, "k": [100, 60] },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "el", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [40, 40] } },
        { "ty": "fl", "c": { "a": 0, "k": [0, 0, 1, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"##;

/// Minimal valid 1x1 red PNG (67 bytes).
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    len: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { out: Vec::new(), buf: 0, len: 0 }
    }

    fn write_lsb(&mut self, val: u32, bits: u32) {
        self.buf |= u64::from(val) << self.len;
        self.len += bits;
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
    }

    fn write_msb(&mut self, code: u32, bits: u32) {
        for i in (0..bits).rev() {
            let bit = (code >> i) & 1;
            self.write_lsb(bit, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
        }
        self.out
    }
}

/// Encodes arbitrary bytes using RFC 1951 fixed Huffman literal codes.
fn deflate_fixed_literals(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_lsb(1, 1); // BFINAL = 1
    w.write_lsb(1, 2); // BTYPE = 01 (fixed Huffman)
    for &b in data {
        let sym = u32::from(b);
        if sym <= 143 {
            w.write_msb(0x30 + sym, 8);
        } else {
            w.write_msb(0x190 + (sym - 144), 9);
        }
    }
    w.write_msb(0, 7); // End-of-block symbol 256
    w.finish()
}

/// Encodes `1 + repeats * 258` zero bytes into a tiny fixed-Huffman LZ77 DEFLATE bomb.
fn deflate_zero_bomb(repeats: usize) -> (Vec<u8>, usize) {
    let mut w = BitWriter::new();
    w.write_lsb(1, 1); // BFINAL = 1
    w.write_lsb(1, 2); // BTYPE = 01 (fixed Huffman)
    w.write_msb(0x30, 8); // literal 0x00
    for _ in 0..repeats {
        w.write_msb(0xc5, 8); // symbol 285 -> length 258, 0 extra bits
        w.write_msb(0, 5); // distance symbol 0 -> dist 1, 0 extra bits
    }
    w.write_msb(0, 7); // End-of-block symbol 256
    (w.finish(), 1 + repeats * 258)
}

#[derive(Clone)]
struct ZipSpec<'a> {
    name: &'a str,
    lfh_name: Option<&'a str>,
    method: u16,
    flags: u16,
    version_made: u16,
    ext_attr: u32,
    raw_data: Vec<u8>,
    uncomp_size: u32,
    crc: u32,
}

impl<'a> ZipSpec<'a> {
    fn stored(name: &'a str, data: &[u8]) -> Self {
        Self {
            name,
            lfh_name: None,
            method: 0,
            flags: 0,
            version_made: 20,
            ext_attr: 0,
            raw_data: data.to_vec(),
            uncomp_size: data.len() as u32,
            crc: crc32(data),
        }
    }

    fn deflated(name: &'a str, data: &[u8]) -> Self {
        Self {
            name,
            lfh_name: None,
            method: 8,
            flags: 0,
            version_made: 20,
            ext_attr: 0,
            raw_data: deflate_fixed_literals(data),
            uncomp_size: data.len() as u32,
            crc: crc32(data),
        }
    }
}

fn build_zip(specs: &[ZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offsets = Vec::with_capacity(specs.len());

    for s in specs {
        let off = out.len() as u32;
        offsets.push(off);
        let lfh_name = s.lfh_name.unwrap_or(s.name).as_bytes();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(&s.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&s.crc.to_le_bytes());
        out.extend_from_slice(&(s.raw_data.len() as u32).to_le_bytes());
        out.extend_from_slice(&s.uncomp_size.to_le_bytes());
        out.extend_from_slice(&(lfh_name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(lfh_name);
        out.extend_from_slice(&s.raw_data);
    }

    let cd_offset = out.len() as u32;
    for (s, &off) in specs.iter().zip(&offsets) {
        let name = s.name.as_bytes();
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&s.version_made.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(&s.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&s.crc.to_le_bytes());
        out.extend_from_slice(&(s.raw_data.len() as u32).to_le_bytes());
        out.extend_from_slice(&s.uncomp_size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&s.ext_attr.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(name);
    }
    let cd_size = (out.len() as u32) - cd_offset;

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[test]
fn dotlottie_v1_and_json_produce_identical_frames_and_support_deflate() {
    let manifest_v1 = r##"{"version":"1.0","generator":"test","animations":[{"id":"hero","speed":1.0,"loop":true}]}"##;
    let zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest_v1.as_bytes()),
        ZipSpec::deflated("animations/hero.json", ANIM_A_JSON.as_bytes()),
    ]);
    assert!(is_dotlottie_bytes(&zip));
    assert!(!is_dotlottie_bytes(ANIM_A_JSON.as_bytes()));

    let from_json = LottieAnimation::from_bytes(ANIM_A_JSON.as_bytes()).expect("json");
    let from_zip = LottieAnimation::from_bytes(&zip).expect("dotlottie v1");

    assert_eq!(from_json.name(), from_zip.name());
    assert_eq!(from_json.size(), from_zip.size());
    assert_eq!(from_json.frame_rate(), from_zip.frame_rate());

    for t in [0.0, 0.25, 0.5, 1.0] {
        let s_json = from_json.sample_shape(t);
        let s_zip = from_zip.sample_shape(t);
        assert_eq!(s_json, s_zip, "frames must match identically at t={t}");
    }

    // UTF-8 BOM prefixed JSON also parses cleanly.
    let mut bom_json = vec![0xef, 0xbb, 0xbf];
    bom_json.extend_from_slice(ANIM_A_JSON.as_bytes());
    let from_bom = LottieAnimation::from_bytes(&bom_json).expect("utf-8 bom json");
    assert_eq!(from_bom.sample_shape(0.5), from_json.sample_shape(0.5));
}

#[test]
fn dotlottie_v2_manifest_selection_initial_and_multi_animation() {
    let manifest_v2 = r##"{
      "version": "2",
      "generator": "rune-test",
      "initial": { "animation": "second", "stateMachine": "sm1" },
      "animations": [
        { "id": "first", "name": "First Anim", "themes": ["light"] },
        { "id": "second", "name": "Second Anim", "initialTheme": "dark" }
      ],
      "themes": [{ "id": "light" }, { "id": "dark" }],
      "stateMachines": [{ "id": "sm1" }]
    }"##;
    let zip = build_zip(&[
        ZipSpec::deflated("manifest.json", manifest_v2.as_bytes()),
        ZipSpec::deflated("a/first.json", ANIM_A_JSON.as_bytes()),
        ZipSpec::deflated("a/second.json", ANIM_B_JSON.as_bytes()),
    ]);

    let archive = DotLottieArchive::open(&zip).expect("open v2 archive");
    assert_eq!(archive.version(), DotLottieVersion::V2);
    assert_eq!(archive.animation_ids(), vec!["first", "second"]);
    assert_eq!(archive.default_animation_id(), Some("second"));
    assert_eq!(archive.manifest().themes, vec!["light", "dark"]);
    assert_eq!(archive.manifest().state_machines, vec!["sm1"]);

    // Default uses v2 `initial.animation` ("second").
    let default_anim = archive.load_default().expect("default anim");
    assert_eq!(default_anim.name(), Some("Anim B"));
    assert_eq!(default_anim.size(), [200.0, 120.0]);

    // Explicit id loads "first".
    let first_anim = LottieAnimation::from_dotlottie_id(&zip, "first").expect("first anim");
    assert_eq!(first_anim.name(), Some("Anim A"));
    assert_eq!(first_anim.size(), [100.0, 100.0]);

    // Missing id returns AnimationNotFound.
    assert!(matches!(
        archive.load_animation("does-not-exist"),
        Err(LottieError::AnimationNotFound(_))
    ));
    // Traversal in requested id is rejected.
    assert!(matches!(
        archive.load_animation("../secret"),
        Err(LottieError::ArchivePathTraversal(_))
    ));
}

#[test]
fn embedded_archive_inline_data_uri_and_external_image_assets_resolve() {
    let png_b64 = base64_encode(TINY_PNG);
    let json_with_assets = format!(
        r##"{{
          "v": "5.12.2",
          "nm": "Images",
          "fr": 60,
          "ip": 0,
          "op": 30,
          "w": 64,
          "h": 64,
          "assets": [
            {{ "id": "inline_0", "w": 1, "h": 1, "u": "", "p": "data:image/png;base64,{png_b64}", "e": 1 }},
            {{ "id": "packed_1", "w": 1, "h": 1, "u": "i/", "p": "badge.png", "e": 0 }},
            {{ "id": "ext_2", "w": 1, "h": 1, "u": "remote/", "p": "avatar.png", "e": 0 }}
          ],
          "layers": []
        }}"##
    );
    let manifest_v2 = r##"{"version":"2","animations":[{"id":"img"}]}"##;
    let zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest_v2.as_bytes()),
        ZipSpec::deflated("a/img.json", json_with_assets.as_bytes()),
        ZipSpec::stored("i/badge.png", TINY_PNG),
    ]);

    let archive = DotLottieArchive::open(&zip).expect("open archive");
    assert_eq!(archive.image_paths(), vec!["i/badge.png"]);
    assert_eq!(
        archive.image_bytes("badge.png").expect("lookup").as_deref(),
        Some(TINY_PNG)
    );

    let mut external_calls = Vec::new();
    let anim = archive
        .load_animation_with_resolver("img", &LottieLimits::default(), |asset| {
            external_calls.push(asset.relative_path().unwrap_or_default());
            if asset.id == "ext_2" {
                Some(Arc::from(TINY_PNG))
            } else {
                None
            }
        })
        .expect("load with resolver");

    assert_eq!(anim.image_assets().len(), 3);
    let inline = anim.image_asset("inline_0").expect("inline_0");
    assert!(inline.embedded);
    assert_eq!(inline.mime.as_deref(), Some("image/png"));
    assert_eq!(inline.bytes.as_deref(), Some(TINY_PNG));

    let packed = anim.image_asset("packed_1").expect("packed_1");
    assert_eq!(packed.bytes.as_deref(), Some(TINY_PNG));

    let ext = anim.image_asset("ext_2").expect("ext_2");
    assert_eq!(ext.bytes.as_deref(), Some(TINY_PNG));
    assert_eq!(external_calls, vec!["remote/avatar.png"]);
    assert!(anim.estimated_bytes() >= TINY_PNG.len() * 3);

    // Oversized inline base64 image rejected by max_image_bytes.
    let tiny_limits = DotLottieLimits { max_image_bytes: 16, ..DotLottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_bytes_with_limits(json_with_assets.as_bytes(), &tiny_limits),
        Err(LottieError::ImageAssetLimitExceeded { max: 16 })
    ));
}

#[test]
fn security_zip_bomb_ratio_and_size_and_entry_limits_rejected() {
    let manifest = r##"{"version":"2","animations":[{"id":"bomb"}]}"##;

    // 1. High compression-ratio DEFLATE bomb (25,801 zero bytes in ~165 bytes -> >150x ratio).
    let (bomb_deflate, bomb_uncomp) = deflate_zero_bomb(100);
    let bomb_crc = crc32(&vec![0u8; bomb_uncomp]);
    let ratio_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        ZipSpec {
            name: "a/bomb.json",
            lfh_name: None,
            method: 8,
            flags: 0,
            version_made: 20,
            ext_attr: 0,
            raw_data: bomb_deflate.clone(),
            uncomp_size: bomb_uncomp as u32,
            crc: bomb_crc,
        },
    ]);
    assert!(matches!(
        DotLottieArchive::open(&ratio_zip),
        Err(LottieError::ArchiveCompressionRatioExceeded { .. })
    ));

    // 2. Crafted ZIP lying about uncompressed size in headers (claims 100 bytes, inflates 25,801).
    let lying_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        ZipSpec {
            name: "a/bomb.json",
            lfh_name: None,
            method: 8,
            flags: 0,
            version_made: 20,
            ext_attr: 0,
            raw_data: bomb_deflate.clone(),
            uncomp_size: 100,
            crc: bomb_crc,
        },
    ]);
    assert!(matches!(
        DotLottieArchive::open(&lying_zip),
        Err(LottieError::ArchiveCompressionRatioExceeded { .. })
    ));

    // 3. Per-entry decompressed byte cap enforced mid-stream even when ratio check is disabled.
    let size_capped = DotLottieLimits {
        max_entry_bytes: 2048,
        max_compression_ratio: 0,
        ..DotLottieLimits::default()
    };
    assert!(matches!(
        DotLottieArchive::open_with_limits(&lying_zip, &size_capped),
        Err(LottieError::ArchiveSizeLimitExceeded { .. })
    ));

    // 4. Total decompressed bytes across multiple entries enforced.
    let multi_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        ZipSpec::stored("a/bomb.json", ANIM_A_JSON.as_bytes()),
        ZipSpec::stored("i/a.bin", &[1u8; 600]),
        ZipSpec::stored("i/b.bin", &[2u8; 600]),
    ]);
    let tight_total = DotLottieLimits {
        max_total_decompressed_bytes: 1024,
        ..DotLottieLimits::default()
    };
    assert!(matches!(
        DotLottieArchive::open_with_limits(&multi_zip, &tight_total),
        Err(LottieError::ArchiveSizeLimitExceeded { .. })
    ));

    // 5. Max entry count enforced before unpacking.
    let tight_entries = DotLottieLimits {
        max_entries: 2,
        ..DotLottieLimits::default()
    };
    assert!(matches!(
        DotLottieArchive::open_with_limits(&multi_zip, &tight_entries),
        Err(LottieError::ArchiveEntryLimitExceeded { count: 4, max: 2 })
    ));

    // 6. Max archive byte size enforced up front.
    let tight_archive = DotLottieLimits {
        max_archive_bytes: 64,
        ..DotLottieLimits::default()
    };
    assert!(matches!(
        DotLottieArchive::open_with_limits(&multi_zip, &tight_archive),
        Err(LottieError::ArchiveSizeLimitExceeded { .. })
    ));
}

#[test]
fn security_path_traversal_symlink_mismatch_and_corruption_rejected() {
    let manifest = r##"{"version":"1","animations":[{"id":"a"}]}"##;

    for bad_path in [
        "../evil.json",
        "animations/../../etc/passwd",
        "/abs/path.json",
        "animations\\evil.json",
        "C:/Windows/win.ini",
        "animations/./a.json",
        "animations//a.json",
        "animations/a\0.json",
        "animations/\x07bell.json",
    ] {
        let zip = build_zip(&[
            ZipSpec::stored("manifest.json", manifest.as_bytes()),
            ZipSpec::stored(bad_path, ANIM_A_JSON.as_bytes()),
        ]);
        assert!(
            matches!(
                DotLottieArchive::open(&zip),
                Err(LottieError::ArchivePathTraversal(_))
            ),
            "must reject unsafe path {bad_path:?}"
        );
    }

    // Unix (3) and Darwin/macOS (19) symlink external attributes (S_IFLNK = 0o120000 << 16).
    for host_os in [3u16, 19u16] {
        let mut symlink_entry = ZipSpec::stored("animations/a.json", b"/etc/passwd");
        symlink_entry.version_made = (host_os << 8) | 20;
        symlink_entry.ext_attr = 0o12_0777 << 16;
        let symlink_zip = build_zip(&[
            ZipSpec::stored("manifest.json", manifest.as_bytes()),
            symlink_entry,
        ]);
        assert!(
            matches!(
                DotLottieArchive::open(&symlink_zip),
                Err(LottieError::ArchivePathTraversal(_))
            ),
            "must reject symlink with host OS {host_os}"
        );
    }

    // Local vs Central Directory filename smuggling mismatch.
    let mut smuggled = ZipSpec::stored("animations/a.json", ANIM_A_JSON.as_bytes());
    smuggled.lfh_name = Some("animations/b.json");
    let smuggled_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        smuggled,
    ]);
    assert!(matches!(
        DotLottieArchive::open(&smuggled_zip),
        Err(LottieError::InvalidArchive(_))
    ));

    // Encrypted entry flag rejected.
    let mut encrypted = ZipSpec::stored("animations/a.json", ANIM_A_JSON.as_bytes());
    encrypted.flags = 0x01;
    let encrypted_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        encrypted,
    ]);
    assert!(matches!(
        DotLottieArchive::open(&encrypted_zip),
        Err(LottieError::InvalidArchive(_))
    ));

    // CRC-32 corruption rejected.
    let mut bad_crc = ZipSpec::stored("animations/a.json", ANIM_A_JSON.as_bytes());
    bad_crc.crc ^= 0xdead_beef;
    let bad_crc_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        bad_crc,
    ]);
    assert!(matches!(
        DotLottieArchive::open(&bad_crc_zip),
        Err(LottieError::InvalidArchive(_))
    ));

    // Duplicate entry path rejected.
    let dup_zip = build_zip(&[
        ZipSpec::stored("manifest.json", manifest.as_bytes()),
        ZipSpec::stored("animations/a.json", ANIM_A_JSON.as_bytes()),
        ZipSpec::stored("animations/a.json", ANIM_B_JSON.as_bytes()),
    ]);
    assert!(matches!(
        DotLottieArchive::open(&dup_zip),
        Err(LottieError::InvalidArchive(_))
    ));

    // Missing manifest.json rejected.
    let no_manifest = build_zip(&[ZipSpec::stored("animations/a.json", ANIM_A_JSON.as_bytes())]);
    assert!(matches!(
        DotLottieArchive::open(&no_manifest),
        Err(LottieError::InvalidManifest(_))
    ));
}

#[test]
fn multibyte_utf8_asset_path_does_not_panic() {
    // Multi-byte UTF-8 asset string `"ééé"` (6 bytes, byte 5 falls inside the 3rd char) must never
    // panic when checking for a `data:` prefix during JSON lowering or data-URI decoding.
    assert_eq!(
        super::dotlottie::decode_data_uri_image("ééé", 1024).expect("no error"),
        None
    );
    assert_eq!(
        super::dotlottie::decode_data_uri_image("  ééé,payload", 1024).expect("no error"),
        None
    );

    let png_b64 = base64_encode(TINY_PNG);
    let json = format!(
        r##"{{
          "v": "5.12.2",
          "nm": "Utf8 Assets",
          "fr": 60,
          "ip": 0,
          "op": 10,
          "w": 32,
          "h": 32,
          "assets": [
            {{ "id": "utf8_0", "w": 1, "h": 1, "u": "", "p": "ééé", "e": 0 }},
            {{ "id": "utf8_1", "w": 1, "h": 1, "u": "", "p": "ééé,abc", "e": 1 }},
            {{ "id": "upper_data", "w": 1, "h": 1, "u": "", "p": "DATA:image/png;base64,{png_b64}", "e": 1 }}
          ],
          "layers": []
        }}"##
    );
    let anim = LottieAnimation::from_bytes(json.as_bytes()).expect("parse utf-8 asset paths");
    assert_eq!(anim.image_assets().len(), 3);

    let utf8_0 = anim.image_asset("utf8_0").expect("utf8_0");
    assert!(!utf8_0.embedded);
    assert!(utf8_0.bytes.is_none());
    assert_eq!(utf8_0.relative_path().as_deref(), Some("ééé"));

    let utf8_1 = anim.image_asset("utf8_1").expect("utf8_1");
    assert!(utf8_1.embedded);
    assert!(utf8_1.bytes.is_none());

    let upper = anim.image_asset("upper_data").expect("upper_data");
    assert!(upper.embedded);
    assert_eq!(upper.relative_path(), None);
    assert_eq!(upper.mime.as_deref(), Some("image/png"));
    assert_eq!(upper.bytes.as_deref(), Some(TINY_PNG));
}

#[test]
fn security_overlapping_zip_entries_rejected() {
    let manifest = r##"{"version":"2","animations":[{"id":"a"}]}"##;
    let inner_name = b"a/inner.json";
    let inner_data = ANIM_A_JSON.as_bytes();
    let inner_crc = crc32(inner_data);

    let write_lfh = |buf: &mut Vec<u8>, name: &[u8], data: &[u8], crc: u32| -> u32 {
        let off = buf.len() as u32;
        buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(name);
        buf.extend_from_slice(data);
        off
    };

    // Build a complete valid LFH + stored payload for `a/inner.json` and embed it inside
    // `a/outer.bin`'s stored payload so both entries validate individually but overlap in bytes.
    let mut inner_record = Vec::new();
    let _ = write_lfh(&mut inner_record, inner_name, inner_data, inner_crc);

    let mut out = Vec::new();
    let manifest_bytes = manifest.as_bytes();
    let manifest_crc = crc32(manifest_bytes);
    let manifest_off = write_lfh(&mut out, b"manifest.json", manifest_bytes, manifest_crc);

    let outer_name = b"a/outer.bin";
    let outer_crc = crc32(&inner_record);
    let outer_off = write_lfh(&mut out, outer_name, &inner_record, outer_crc);
    let inner_off = outer_off + 30 + (outer_name.len() as u32);

    let cd_offset = out.len() as u32;
    let write_cd = |buf: &mut Vec<u8>, name: &[u8], data_len: u32, crc: u32, lfh_off: u32| {
        buf.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&lfh_off.to_le_bytes());
        buf.extend_from_slice(name);
    };

    write_cd(&mut out, b"manifest.json", manifest_bytes.len() as u32, manifest_crc, manifest_off);
    write_cd(&mut out, outer_name, inner_record.len() as u32, outer_crc, outer_off);
    write_cd(&mut out, inner_name, inner_data.len() as u32, inner_crc, inner_off);
    let cd_size = (out.len() as u32) - cd_offset;

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    assert!(matches!(
        DotLottieArchive::open(&out),
        Err(LottieError::InvalidArchive(_))
    ));
}

#[test]
fn security_empty_deflate_block_flood_and_total_image_bytes_rejected() {
    use super::deflate::{DeflateError, inflate_raw_stream};

    // Pack `count` empty fixed-Huffman blocks (10 bits each: bfinal=0, btype=01, EOB=0..0)
    // followed by one final empty fixed-Huffman block (bfinal=1, btype=01, EOB=0..0).
    let pack_empty_fixed_blocks = |count: usize| -> Vec<u8> {
        let mut out = Vec::new();
        let mut bitbuf: u64 = 0;
        let mut nbits: u32 = 0;
        let mut push_bits = |val: u64, n: u32| {
            bitbuf |= val << nbits;
            nbits += n;
            while nbits >= 8 {
                out.push((bitbuf & 0xff) as u8);
                bitbuf >>= 8;
                nbits -= 8;
            }
        };
        for _ in 0..count {
            push_bits(0b010, 10);
        }
        push_bits(0b011, 10);
        if nbits > 0 {
            out.push((bitbuf & 0xff) as u8);
        }
        out
    };

    // 1. Single valid empty fixed block inflates cleanly to 0 bytes.
    let valid_empty = pack_empty_fixed_blocks(0);
    let mut inflated = Vec::new();
    assert!(inflate_raw_stream(&valid_empty, 0, &mut inflated, 1024).is_ok());
    assert!(inflated.is_empty());

    // 2. Flood of empty fixed blocks is rejected immediately.
    let fixed_flood = pack_empty_fixed_blocks(256);
    inflated.clear();
    assert_eq!(
        inflate_raw_stream(&fixed_flood, 0, &mut inflated, 1024),
        Err(DeflateError::Malformed)
    );

    // 3. Flood of empty stored blocks is rejected immediately too.
    let mut stored_flood = Vec::with_capacity(257 * 5);
    for _ in 0..256 {
        stored_flood.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
    }
    stored_flood.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    inflated.clear();
    assert_eq!(
        inflate_raw_stream(&stored_flood, 0, &mut inflated, 1024),
        Err(DeflateError::Malformed)
    );

    // 4. Empty fixed-block flood inside a .lottie ZIP archive entry (declared size 0, CRC 0)
    //    must be rejected by DotLottieArchive::open.
    let manifest = r#"{"version":"2","animations":[{"id":"a"}]}"#;
    let empty_crc = crc32(&[]);
    let entries: Vec<(&str, u16, &[u8], u32, u32)> = vec![
        ("manifest.json", 0, manifest.as_bytes(), crc32(manifest.as_bytes()), manifest.len() as u32),
        ("a/a.json", 0, ANIM_A_JSON.as_bytes(), crc32(ANIM_A_JSON.as_bytes()), ANIM_A_JSON.len() as u32),
        ("i/bomb.bin", 8, &fixed_flood, empty_crc, 0),
    ];
    let mut zip = Vec::new();
    let mut offsets = Vec::with_capacity(entries.len());
    for &(name, method, comp, crc, uncomp) in &entries {
        offsets.push(zip.len() as u32);
        zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&uncomp.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(comp);
    }
    let cd_offset = zip.len() as u32;
    for (&(name, method, comp, crc, uncomp), &off) in entries.iter().zip(&offsets) {
        zip.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&uncomp.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&off.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
    }
    let cd_size = (zip.len() as u32) - cd_offset;
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    assert!(matches!(
        DotLottieArchive::open(&zip),
        Err(LottieError::InvalidArchive(_))
    ));

    // 5. Cumulative resolved image bytes across an animation are capped by max_total_decompressed_bytes.
    let multi_img_json = r#"{
      "w": 64, "h": 64, "fr": 30, "ip": 0, "op": 10,
      "assets": [
        { "id": "a", "u": "i/", "p": "a.png", "e": 0 },
        { "id": "b", "u": "i/", "p": "b.png", "e": 0 },
        { "id": "c", "u": "i/", "p": "c.png", "e": 0 }
      ],
      "layers": []
    }"#;
    let total_capped = DotLottieLimits {
        max_image_bytes: 200,
        max_total_decompressed_bytes: 250,
        ..DotLottieLimits::default()
    };
    let blob: Arc<[u8]> = Arc::from(vec![0u8; 100]);
    let res = LottieAnimation::from_bytes_with_resolver(
        multi_img_json.as_bytes(),
        &total_capped,
        None,
        |_| Some(Arc::clone(&blob)),
    );
    assert!(matches!(res, Err(LottieError::ImageAssetLimitExceeded { max: 250 })));
}
