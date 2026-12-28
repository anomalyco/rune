//! Focused tests for `tar_zst::pack` determinism, `window_log` capping, `fast-diff` multi-worker
//! parity, and `rune-zstd` <-> `libzstd` RFC 8878 decode interoperability.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::tar_zst::{self, MAX_WINDOW_LOG, PackOptions, Policy};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-tz-pack-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn pack_dir_high_level_long_window_and_default_wlog_roundtrip() {
    let src = TempDir::new("src");
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let anchor: Vec<u8> = (0..8 * 1024).map(|_| (xorshift(&mut rng) >> 16) as u8).collect();
    let gap: Vec<u8> = (0..192 * 1024).map(|_| (xorshift(&mut rng) >> 16) as u8).collect();
    let mut blob = Vec::with_capacity(anchor.len() * 2 + gap.len());
    blob.extend_from_slice(&anchor);
    blob.extend_from_slice(&gap);
    blob.extend_from_slice(&anchor);
    fs::write(src.join("payload.bin"), &blob).unwrap();

    let text = "deterministic rune update payload line with repeated tokens\n".repeat(512);
    fs::write(src.join("notes.txt"), text.as_bytes()).unwrap();

    let opts = PackOptions {
        root_prefix: Some("App"),
        zstd_level: 19,
        window_log: MAX_WINDOW_LOG,
        symlinks: false,
        portable_names: true,
    };
    let mut a = Vec::new();
    let mut b = Vec::new();
    let st_a = tar_zst::pack_dir_to_writer(src.path(), &mut a, &opts).unwrap();
    let st_b = tar_zst::pack_dir_to_writer(src.path(), &mut b, &opts).unwrap();
    assert_eq!(st_a, st_b);
    assert_eq!(a, b, "pack_dir_to_writer must be deterministic at level 19");
    assert_eq!(&a[..4], &rune_zstd::ZSTD_MAGIC_BYTES);
    assert_ne!(a[4] & 0x04, 0, "expected RFC 8878 content checksum flag");
    // The repeated 8 KiB anchor past the 192 KiB gap must be matched, and the text must shrink.
    assert!(a.len() < blob.len(), "expected archive ({}) < blob ({})", a.len(), blob.len());

    let dst = TempDir::new("dst");
    let policy = Policy {
        required_root: Some("App"),
        ..Policy::default()
    };
    tar_zst::unpack_slice(&a, dst.path(), policy).unwrap();
    assert_eq!(fs::read(dst.join("App/payload.bin")).unwrap(), blob);
    assert_eq!(fs::read(dst.join("App/notes.txt")).unwrap(), text.as_bytes());

    // `window_log == 0` at level 22 must still stay within `MAX_WINDOW_LOG` (23) so installed
    // `tar_zst::unpack_*` callers accept the frame.
    let small = TempDir::new("small");
    fs::write(small.join("a.txt"), text.as_bytes()).unwrap();
    let opts_zero = PackOptions {
        zstd_level: 22,
        window_log: 0,
        ..PackOptions::default()
    };
    let mut z = Vec::new();
    tar_zst::pack_dir_to_writer(small.path(), &mut z, &opts_zero).unwrap();
    let dst_z = TempDir::new("dst-z");
    tar_zst::unpack_slice(&z, dst_z.path(), Policy::default()).unwrap();
    assert_eq!(fs::read(dst_z.join("a.txt")).unwrap(), text.as_bytes());
}

#[cfg(feature = "fast-diff")]
#[test]
fn fast_diff_pack_is_deterministic_across_worker_counts() {
    // 33 MiB crosses the fixed 32 MiB `zstdmt` job boundary.
    let src = TempDir::new("mt-src");
    let mut rng = 0xD1B5_4A32_D192_ED03u64;
    let mut tile = vec![0u8; 64 * 1024];
    for (i, byte) in tile.iter_mut().enumerate() {
        *byte = if i % 4 == 0 {
            (xorshift(&mut rng) >> 8) as u8
        } else {
            b"rune-update-pack-tile"[i % 21]
        };
    }
    let total = 33 * 1024 * 1024;
    let mut big = Vec::with_capacity(total);
    let mut idx = 0u8;
    while big.len() < total {
        let start = big.len();
        big.extend_from_slice(&tile);
        big[start] = idx;
        idx = idx.wrapping_add(1);
    }
    fs::write(src.join("big.bin"), &big).unwrap();

    let opts = PackOptions {
        zstd_level: 1,
        window_log: MAX_WINDOW_LOG,
        ..PackOptions::default()
    };
    let mut w1 = Vec::new();
    let mut w2 = Vec::new();
    let mut w4 = Vec::new();
    tar_zst::pack::pack_dir_to_writer_with_workers(src.path(), &mut w1, &opts, 1).unwrap();
    tar_zst::pack::pack_dir_to_writer_with_workers(src.path(), &mut w2, &opts, 2).unwrap();
    tar_zst::pack::pack_dir_to_writer_with_workers(src.path(), &mut w4, &opts, 4).unwrap();
    assert_eq!(w1, w2, "1-worker and 2-worker fast-diff packs must match byte-for-byte");
    assert_eq!(w2, w4, "2-worker and 4-worker fast-diff packs must match byte-for-byte");

    let dst = TempDir::new("mt-dst");
    tar_zst::unpack_slice(&w4, dst.path(), Policy::default()).unwrap();
    assert_eq!(fs::read(dst.join("big.bin")).unwrap(), big);
}

#[cfg(feature = "fast-diff")]
#[test]
fn rune_zstd_encoder_interop_with_libzstd_decoder() {
    use std::io::Write as _;

    let mut rng = 0xA5A5_5A5A_1234_5678u64;
    let mut cases: Vec<Vec<u8>> = Vec::new();

    // Skewed ASCII (1-stream and 4-stream Huffman).
    let alpha = b"eeeeaaaaiiiioooonnnrrrtttlssscdupmhbgfywk";
    for len in [200usize, 1024, 18_000] {
        cases.push((0..len).map(|_| alpha[(xorshift(&mut rng) as usize) % alpha.len()]).collect());
    }

    // Full-byte skewed binary (FSE-compressed Huffman weights, even and odd `max_sym > 128`).
    for max_sym in [129u8, 130, 199, 200, 254, 255] {
        let mut buf: Vec<u8> = (0..=max_sym).collect();
        while buf.len() < 8192 {
            let r = xorshift(&mut rng);
            let b = if (r & 3) != 0 {
                ((r >> 8) as u8) & 0x07
            } else {
                ((r >> 8) as usize % (usize::from(max_sym) + 1)) as u8
            };
            buf.push(b);
        }
        buf.push(max_sym);
        cases.push(buf);
    }

    // Fibonacci-skewed (forces >11-bit unconstrained Huffman depth).
    let mut fib = Vec::new();
    let (mut a, mut b) = (1usize, 1usize);
    for sym in 0u8..20 {
        fib.extend(std::iter::repeat_n(sym, a));
        let next = a + b;
        a = b;
        b = next;
    }
    for i in (1..fib.len()).rev() {
        let j = (xorshift(&mut rng) as usize) % (i + 1);
        fib.swap(i, j);
    }
    cases.push(fib);

    // Mixed binary with long-distance repeats and custom FSE sequence distributions.
    let mut mixed = Vec::with_capacity(260 * 1024);
    let seed_blk: Vec<u8> = (0..4096).map(|_| (xorshift(&mut rng) >> 8) as u8).collect();
    mixed.extend_from_slice(&seed_blk);
    for i in 0..240 * 1024usize {
        if i % 97 < 24 {
            mixed.push(b"0123456789abcdefABCDEF_-"[i % 24]);
        } else {
            mixed.push(((xorshift(&mut rng) >> 12) as u8) & 0x3F);
        }
    }
    mixed.extend_from_slice(&seed_blk);
    cases.push(mixed.clone());

    for (idx, input) in cases.iter().enumerate() {
        for level in [1, 3, 6, 19] {
            let opts = rune_zstd::EncodeOptions::new(level)
                .with_window_log(MAX_WINDOW_LOG)
                .with_checksum(true);
            let frame = rune_zstd::compress_with_options(input, opts);
            let decoded = zstd::stream::decode_all(frame.as_slice())
                .unwrap_or_else(|e| panic!("libzstd failed on case {idx} level {level}: {e}"));
            assert_eq!(&decoded, input, "mismatch on case {idx} level {level}");
        }
    }

    // Streaming `rune_zstd::Encoder` decoded by libzstd.
    let mut enc = rune_zstd::Encoder::new(Vec::new(), 19);
    enc.window_log(MAX_WINDOW_LOG).unwrap();
    enc.include_checksum(true).unwrap();
    for chunk in mixed.chunks(41 * 1024) {
        enc.write_all(chunk).unwrap();
    }
    let streamed = enc.finish().unwrap();
    assert_eq!(zstd::stream::decode_all(streamed.as_slice()).unwrap(), mixed);
}
