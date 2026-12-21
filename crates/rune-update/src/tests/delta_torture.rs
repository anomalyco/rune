//! Torture and fuzz suite for `rune_update::delta`:
//! - Dual-magic (`rnpatch-v1`/`RNPATCH1` + `ocpatch-v1`/`OCPTCH01`) parity & mismatch rejection
//! - `128` seeded bundle-tree mutations applied both non-CoW and CoW
//! - `>= 2 MiB` shifted Gear-anchor binary diff/apply parity
//! - Adversarial corrupted headers, offsets, trailers, and tampered base detection
//! - `PageCache == 2 MiB` ceiling lock
//! - `CloneFileFn` `EOPNOTSUPP` 1-shot latch + `ENOSPC`/`EIO` fault injection leaving `base_dir`
//!   bit-identical and `0` leftover temp files.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::delta::{
    self, ApplyHooks, DiffOptions, PAGE_CACHE_BYTES, apply_patch, apply_patch_reader_with,
    create_patch, inspect_patch_with_format, reheader_patch,
};
use crate::model::PatchFormat;
use crate::tests::rng::{SplitMix64, TempDir, fuzz_iters, fuzz_seed};

#[derive(Debug, PartialEq, Eq)]
enum TreeEntry {
    Dir,
    File { bytes: Vec<u8>, exec: bool },
    Symlink(String),
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, TreeEntry> {
    let mut out = BTreeMap::new();
    collect_tree(root, "", &mut out);
    out
}

fn collect_tree(dir: &Path, prefix: &str, out: &mut BTreeMap<String, TreeEntry>) {
    let mut items: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        let name = entry.file_name().to_str().unwrap().to_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).unwrap().to_str().unwrap().to_owned();
            out.insert(rel, TreeEntry::Symlink(target));
        } else if meta.is_dir() {
            out.insert(rel.clone(), TreeEntry::Dir);
            collect_tree(&path, &rel, out);
        } else {
            let bytes = fs::read(&path).unwrap();
            #[cfg(unix)]
            let exec = {
                use std::os::unix::fs::PermissionsExt as _;
                (meta.permissions().mode() & 0o111) != 0
            };
            #[cfg(not(unix))]
            let exec = false;
            out.insert(rel, TreeEntry::File { bytes, exec });
        }
    }
}

fn write_file(root: &Path, rel: &str, bytes: &[u8], exec: bool) {
    let path = root.join(rel);
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(&path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if exec { 0o755 } else { 0o644 };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = exec;
}

/// Simulated CoW clone hook (copies `src` bytes into `dst` and returns an open RW `File`).
fn simulated_cow_clone(src: &File, dst: &Path, mode: u32) -> io::Result<Option<File>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut src_dup = src.try_clone()?;
    src_dup.seek(SeekFrom::Start(0))?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut out = opts.open(dst)?;
    let mut buf = Vec::new();
    src_dup.read_to_end(&mut buf)?;
    out.write_all(&buf)?;
    out.flush()?;
    Ok(Some(out))
}

#[test]
fn delta_dual_magic_roundtrip_mismatch_rejection_and_reheader() {
    assert_eq!(delta::format::safe_file_mode(0o700), 0o755);
    assert_eq!(delta::format::safe_file_mode(0o4777), 0o755);
    assert_eq!(delta::format::safe_file_mode(0o0666), 0o644);
    assert_eq!(delta::format::safe_file_mode(0o0600), 0o644);
    let ws = TempDir::new("delta-magic");
    let old_dir = ws.join("old");
    let new_dir = ws.join("new");
    fs::create_dir_all(&old_dir).unwrap();
    fs::create_dir_all(&new_dir).unwrap();

    let mut base_blob = vec![0x22u8; 16 * 1024];
    for (i, b) in base_blob.iter_mut().enumerate() {
        *b = (i.wrapping_mul(31) & 0xff) as u8;
    }
    let mut next_blob = base_blob.clone();
    next_blob[4096..4128].fill(0xEE);

    write_file(&old_dir, "bin/app", &base_blob, true);
    write_file(&old_dir, "same.txt", b"unchanged content", false);
    write_file(&new_dir, "bin/app", &next_blob, true);
    write_file(&new_dir, "same.txt", b"unchanged content", false);
    write_file(&new_dir, "added.txt", b"brand new", false);

    let sha_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let sha_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let sha_c = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    let sha_d = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

    for fmt in [PatchFormat::RunePatchV1, PatchFormat::OcPatchV1] {
        let patch_path = ws.join(&format!("patch-{}.bin", fmt.as_str()));
        let opts = DiffOptions {
            format: fmt,
            zstd_level: 1,
            zstd_threads: Some(1),
            from_sha256: Some(sha_a.into()),
            to_sha256: Some(sha_b.into()),
            ..DiffOptions::default()
        };
        let stats = create_patch(&old_dir, &new_dir, &patch_path, &opts).unwrap();
        assert_eq!(stats.copied_files, 1);
        assert_eq!(stats.patched_files, 1);
        assert_eq!(stats.replaced_files, 1);

        let (detected_fmt, manifest) = inspect_patch_with_format(&patch_path).unwrap();
        assert_eq!(detected_fmt, fmt);
        assert_eq!(manifest.format, fmt.as_str());

        let out = ws.join(&format!("out-{}", fmt.as_str()));
        apply_patch(&old_dir, &patch_path, &out, Some(sha_a), Some(sha_b), None).unwrap();
        assert_eq!(snapshot_tree(&out), snapshot_tree(&new_dir));

        // Cross-mismatched magic vs manifest.format MUST be rejected!
        let mut raw = fs::read(&patch_path).unwrap();
        let other_magic = match fmt {
            PatchFormat::RunePatchV1 => PatchFormat::OcPatchV1.magic(),
            PatchFormat::OcPatchV1 => PatchFormat::RunePatchV1.magic(),
        };
        raw[..8].copy_from_slice(other_magic);
        let err = apply_patch_reader_with(
            &old_dir,
            raw.as_slice(),
            &ws.join(&format!("bad-{}", fmt.as_str())),
            None,
            None,
            ApplyHooks::default(),
        )
        .expect_err("mismatched magic/format must be rejected");
        assert!(
            err.contains("does not match header magic"),
            "unexpected err: {err}"
        );

        // reheader_patch preserves wire format and updates from/to sha256 with 0 temp files left.
        let rehdr = ws.join(&format!("rehdr-{}.bin", fmt.as_str()));
        reheader_patch(&patch_path, &rehdr, sha_c.into(), sha_d.into()).unwrap();
        let (rfmt, rm) = inspect_patch_with_format(&rehdr).unwrap();
        assert_eq!(rfmt, fmt);
        assert_eq!(rm.from_sha256.as_deref(), Some(sha_c));
        assert_eq!(rm.to_sha256.as_deref(), Some(sha_d));
        let out_rehdr = ws.join(&format!("out-rehdr-{}", fmt.as_str()));
        apply_patch(&old_dir, &rehdr, &out_rehdr, Some(sha_c), Some(sha_d), None).unwrap();
        assert_eq!(snapshot_tree(&out_rehdr), snapshot_tree(&new_dir));
    }

    // Confirm zero leftover `.tmp` files in workspace.
    for entry in fs::read_dir(ws.path()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp"), "leftover temp file: {name}");
    }
}

#[test]
fn delta_128_seeded_bundle_mutations_non_cow_and_cow_parity() {
    let seed = fuzz_seed(0x5255_4e45_0005_b105);
    let iters = fuzz_iters(128);
    let mut rng = SplitMix64::new(seed);
    let ws = TempDir::new("delta-128");

    let paths = [
        "bin/app",
        "lib/core.dat",
        "assets/日本語/ファイル.txt",
        "assets/🚀/data.bin",
        "config/settings.json",
        "nested/deep/moved.bin",
        "toggle/slot",
    ];

    for iter in 0..iters {
        let old_dir = ws.join(&format!("old-{iter}"));
        let new_dir = ws.join(&format!("new-{iter}"));
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();

        let mut moved_blob = vec![0u8; 6 * 1024];
        rng.fill_bytes(&mut moved_blob);

        // Populate old_dir.
        for (idx, &p) in paths.iter().enumerate() {
            if rng.next_usize(4) == 0 {
                continue;
            }
            if idx == 5 {
                write_file(&old_dir, p, &moved_blob, false);
                continue;
            }
            #[cfg(unix)]
            if idx == 6 && rng.next_bool() {
                fs::create_dir_all(old_dir.join("toggle")).unwrap();
                std::os::unix::fs::symlink("../bin/app", old_dir.join(p)).unwrap();
                continue;
            }
            let len = if idx <= 1 {
                8 * 1024 + rng.next_usize(12 * 1024)
            } else {
                rng.next_usize(2048)
            };
            let mut buf = vec![0u8; len];
            rng.fill_bytes(&mut buf);
            write_file(&old_dir, p, &buf, rng.next_bool());
        }

        // Mutate into new_dir: keep, edit, flip mode, delete, insert, rename, file<->symlink.
        for (idx, &p) in paths.iter().enumerate() {
            let old_path = old_dir.join(p);
            let exists_file = fs::symlink_metadata(&old_path)
                .map(|m| m.is_file() && !m.file_type().is_symlink())
                .unwrap_or(false);

            if idx == 5 && rng.next_bool() {
                // Rename identical file to trigger Copy from different source path.
                write_file(
                    &new_dir,
                    "renamed/moved_copy.bin",
                    &moved_blob,
                    rng.next_bool(),
                );
                continue;
            }
            #[cfg(unix)]
            if idx == 6 && rng.next_bool() {
                fs::create_dir_all(new_dir.join("toggle")).unwrap();
                std::os::unix::fs::symlink("../bin/app", new_dir.join(p)).unwrap();
                continue;
            }

            match rng.next_usize(5) {
                0 => {} // delete / omit
                1 if exists_file => {
                    // Unchanged bytes, possibly flipped mode.
                    let bytes = fs::read(&old_path).unwrap();
                    write_file(&new_dir, p, &bytes, rng.next_bool());
                }
                2 if exists_file => {
                    // Patchable small edit inside existing file.
                    let mut bytes = fs::read(&old_path).unwrap();
                    if bytes.len() > 64 {
                        let off = rng.next_usize(bytes.len() - 32);
                        for b in &mut bytes[off..off + 32] {
                            *b ^= 0x5A;
                        }
                    } else {
                        bytes.extend_from_slice(b"tail");
                    }
                    write_file(&new_dir, p, &bytes, rng.next_bool());
                }
                _ => {
                    // Brand-new or replaced file.
                    let len = if idx == 0 {
                        9 * 1024
                    } else {
                        rng.next_usize(4096)
                    };
                    let mut buf = vec![0u8; len];
                    rng.fill_bytes(&mut buf);
                    write_file(&new_dir, p, &buf, rng.next_bool());
                }
            }
        }

        let fmt = if iter % 2 == 0 {
            PatchFormat::RunePatchV1
        } else {
            PatchFormat::OcPatchV1
        };
        let patch_path = ws.join(&format!("p-{iter}.patch"));
        let opts = DiffOptions {
            format: fmt,
            zstd_level: 1,
            zstd_threads: Some(1),
            ..DiffOptions::default()
        };
        create_patch(&old_dir, &new_dir, &patch_path, &opts).unwrap();
        let expected_snap = snapshot_tree(&new_dir);

        // Apply non-CoW.
        let out_plain = ws.join(&format!("out-plain-{iter}"));
        apply_patch(&old_dir, &patch_path, &out_plain, None, None, None).unwrap();
        assert_eq!(
            snapshot_tree(&out_plain),
            expected_snap,
            "plain mismatch at iter {iter}"
        );

        // Apply with CoW hook.
        let out_cow = ws.join(&format!("out-cow-{iter}"));
        let f = File::open(&patch_path).unwrap();
        apply_patch_reader_with(
            &old_dir,
            f,
            &out_cow,
            None,
            None,
            ApplyHooks {
                on_progress: None,
                clone_file: Some(&simulated_cow_clone),
            },
        )
        .unwrap();
        assert_eq!(
            snapshot_tree(&out_cow),
            expected_snap,
            "CoW mismatch at iter {iter}"
        );

        // Clean per-iteration dirs immediately so disk usage stays tiny.
        fs::remove_dir_all(&old_dir).ok();
        fs::remove_dir_all(&new_dir).ok();
        fs::remove_dir_all(&out_plain).ok();
        fs::remove_dir_all(&out_cow).ok();
        fs::remove_file(&patch_path).ok();
    }
}

#[test]
fn delta_gear_anchor_2mib_shifted_blob_and_page_cache_ceiling() {
    // Lock PageCache strictly at 2 MiB.
    assert_eq!(PAGE_CACHE_BYTES, 2 * 1024 * 1024);
    let cache = delta::cow::PageCache::new();
    assert_eq!(cache.capacity_bytes(), 2 * 1024 * 1024);

    let ws = TempDir::new("delta-gear");
    let old_dir = ws.join("old");
    let new_dir = ws.join("new");
    fs::create_dir_all(&old_dir).unwrap();
    fs::create_dir_all(&new_dir).unwrap();

    // Build a 2.5 MiB incompressible body, then shift it by +137 bytes with fresh head & tail.
    let mut rng = SplitMix64::new(0x6eae_a4c4_2222);
    let mut shared_body = vec![0u8; 2_621_440]; // 2.5 MiB
    rng.fill_bytes(&mut shared_body);

    let mut old_blob = Vec::with_capacity(shared_body.len() + 2048);
    old_blob.extend_from_slice(&[0x11u8; 1024]);
    old_blob.extend_from_slice(&shared_body);
    old_blob.extend_from_slice(&[0xAAu8; 1024]);

    let mut new_blob = Vec::with_capacity(shared_body.len() + 2500);
    new_blob.extend_from_slice(&[0x22u8; 1024 + 137]); // shifted +137 bytes!
    new_blob.extend_from_slice(&shared_body);
    new_blob.extend_from_slice(&[0xBBu8; 1024]); // fresh trailing signature

    write_file(&old_dir, "app.bin", &old_blob, true);
    write_file(&new_dir, "app.bin", &new_blob, true);

    let patch_path = ws.join("gear.rnpatch");
    let opts = DiffOptions {
        format: PatchFormat::RunePatchV1,
        zstd_level: 1,
        zstd_threads: Some(1),
        ..DiffOptions::default()
    };
    let diff_stats = create_patch(&old_dir, &new_dir, &patch_path, &opts).unwrap();
    assert_eq!(diff_stats.patched_files, 1);
    assert!(
        diff_stats.patch_file_bytes < 64 * 1024,
        "Gear-anchor skip should compress 2.5 MiB shifted binary to < 64 KiB, got {}",
        diff_stats.patch_file_bytes
    );

    let out_dir = ws.join("out");
    let mut progress_calls = 0usize;
    let mut cb = |done: u64, total: u64| {
        assert!(done <= total);
        progress_calls += 1;
    };
    let apply_stats =
        apply_patch(&old_dir, &patch_path, &out_dir, None, None, Some(&mut cb)).unwrap();
    assert_eq!(apply_stats.patched_files, 1);
    assert!(progress_calls > 0);
    assert_eq!(fs::read(out_dir.join("app.bin")).unwrap(), new_blob);
}

#[test]
fn delta_adversarial_corruption_tampered_base_and_cow_fault_injection() {
    let ws = TempDir::new("delta-faults");
    let old_dir = ws.join("old");
    let new_dir = ws.join("new");
    fs::create_dir_all(&old_dir).unwrap();
    fs::create_dir_all(&new_dir).unwrap();

    let mut base = vec![0u8; 64 * 1024];
    for (i, b) in base.iter_mut().enumerate() {
        *b = (i.wrapping_mul(17) & 0xff) as u8;
    }
    let mut target = base.clone();
    // Modify only the second 16 KiB block so CoW reuses the clean blocks!
    target[16 * 1024..20 * 1024].fill(0xCD);

    write_file(&old_dir, "a.bin", &base, false);
    write_file(&old_dir, "b.txt", b"identical copy 1", false);
    write_file(&old_dir, "c.txt", b"identical copy 2", false);
    write_file(&new_dir, "a.bin", &target, false);
    write_file(&new_dir, "b.txt", b"identical copy 1", false);
    write_file(&new_dir, "c.txt", b"identical copy 2", false);

    let patch_path = ws.join("valid.rnpatch");
    let opts = DiffOptions {
        zstd_level: 1,
        zstd_threads: Some(1),
        ..DiffOptions::default()
    };
    create_patch(&old_dir, &new_dir, &patch_path, &opts).unwrap();
    let valid_bytes = fs::read(&patch_path).unwrap();
    let base_snap = snapshot_tree(&old_dir);

    // 1. Bad magic, zero/oversized manifest length, trailing bytes after zstd frame.
    let mut bad_magic = valid_bytes.clone();
    bad_magic[0] = b'X';
    assert!(
        apply_patch_reader_with(
            &old_dir,
            bad_magic.as_slice(),
            &ws.join("e1"),
            None,
            None,
            ApplyHooks::default()
        )
        .is_err()
    );
    let mut bad_len = valid_bytes.clone();
    bad_len[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert!(
        apply_patch_reader_with(
            &old_dir,
            bad_len.as_slice(),
            &ws.join("e2"),
            None,
            None,
            ApplyHooks::default()
        )
        .is_err()
    );
    let mut trailing = valid_bytes.clone();
    trailing.push(0x99);
    let err_trail = apply_patch_reader_with(
        &old_dir,
        trailing.as_slice(),
        &ws.join("e3"),
        None,
        None,
        ApplyHooks::default(),
    )
    .expect_err("trailing bytes after zstd frame must fail");
    assert!(
        err_trail.contains("trailing bytes"),
        "unexpected err: {err_trail}"
    );

    // 2. Truncated patch payload.
    assert!(
        apply_patch_reader_with(
            &old_dir,
            &valid_bytes[..valid_bytes.len() - 4],
            &ws.join("e4"),
            None,
            None,
            ApplyHooks::default(),
        )
        .is_err()
    );

    // 3. Tampered base file surfaces distinct base SHA-256 mismatch error.
    let tampered_base = ws.join("tampered_base");
    fs::create_dir_all(&tampered_base).unwrap();
    let mut corrupt_a = base.clone();
    corrupt_a[0] ^= 0xff;
    write_file(&tampered_base, "a.bin", &corrupt_a, false);
    write_file(&tampered_base, "b.txt", b"identical copy 1", false);
    write_file(&tampered_base, "c.txt", b"identical copy 2", false);
    let err_tamper = apply_patch(
        &tampered_base,
        &patch_path,
        &ws.join("e5"),
        None,
        None,
        None,
    )
    .expect_err("tampered base must fail");
    assert!(
        err_tamper.contains("does not match expected SHA-256"),
        "expected tampered-base diagnosis, got: {err_tamper}"
    );

    // 4. CloneFileFn EOPNOTSUPP 1-shot latch: called EXACTLY ONCE across 3 files, fallback succeeds!
    let clone_calls = AtomicUsize::new(0);
    let eopnotsupp = |_src: &File, _dst: &Path, _mode: u32| -> io::Result<Option<File>> {
        clone_calls.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    };
    let out_latch = ws.join("out-latch");
    let stats_latch = apply_patch_reader_with(
        &old_dir,
        valid_bytes.as_slice(),
        &out_latch,
        None,
        None,
        ApplyHooks {
            on_progress: None,
            clone_file: Some(&eopnotsupp),
        },
    )
    .unwrap();
    assert_eq!(
        clone_calls.load(Ordering::Relaxed),
        1,
        "EOPNOTSUPP must latch off after 1 call"
    );
    assert_eq!(stats_latch.cloned_files, 0);
    assert_eq!(snapshot_tree(&out_latch), snapshot_tree(&new_dir));

    // 5. CloneFileFn ENOSPC & EIO fault injection: fails cleanly, base_dir stays bit-identical!
    for kind in [io::ErrorKind::StorageFull, io::ErrorKind::Other] {
        let inject = |_src: &File, _dst: &Path, _mode: u32| -> io::Result<Option<File>> {
            Err(io::Error::new(kind, "injected clone fault"))
        };
        let res = apply_patch_reader_with(
            &old_dir,
            valid_bytes.as_slice(),
            &ws.join(&format!("out-fault-{kind:?}")),
            None,
            None,
            ApplyHooks {
                on_progress: None,
                clone_file: Some(&inject),
            },
        );
        assert!(res.is_err(), "injected {kind:?} must fail apply");
    }

    // Verify base_dir is 100% bit-identical after all attacks & fault injections!
    assert_eq!(
        snapshot_tree(&old_dir),
        base_snap,
        "base_dir must remain bit-identical"
    );

    // On Unix, verify CoW patch actually reuses clean 16 KiB sub-blocks!
    #[cfg(unix)]
    {
        let out_cow = ws.join("out-cow-reuse");
        let cow_stats = apply_patch_reader_with(
            &old_dir,
            valid_bytes.as_slice(),
            &out_cow,
            None,
            None,
            ApplyHooks {
                on_progress: None,
                clone_file: Some(&simulated_cow_clone),
            },
        )
        .unwrap();
        assert!(cow_stats.cloned_files >= 1);
        assert!(
            cow_stats.cow_reused_bytes >= 48 * 1024,
            "expected >= 48 KiB CoW reuse, got {}",
            cow_stats.cow_reused_bytes
        );
        assert_eq!(snapshot_tree(&out_cow), snapshot_tree(&new_dir));
    }
}

#[cfg(feature = "fast-diff")]
#[test]
fn fast_diff_cross_codec_parity_with_pure_rust_apply() {
    let ws = TempDir::new("fast-diff-parity");
    let old_dir = ws.join("old");
    let new_dir = ws.join("new");
    fs::create_dir_all(&old_dir).unwrap();
    fs::create_dir_all(&new_dir).unwrap();

    // Skewed 256 KiB payload with a >160 KiB back-reference so libzstd -19 exercises Huffman
    // literals, custom FSE tables, and match offsets beyond rune-zstd's 64 KiB encoder window.
    let mut rng = SplitMix64::new(0xfa57_d1ff_0001);
    let mut base_blob = vec![0u8; 256 * 1024];
    for (i, b) in base_blob.iter_mut().enumerate() {
        let r = rng.next_u64();
        *b = if (r & 3) != 0 {
            ((i / 7) & 0x0f) as u8
        } else {
            (r >> 8) as u8
        };
    }
    let anchor_block = base_blob[16 * 1024..16 * 1024 + 128].to_vec();
    let mut next_blob = Vec::with_capacity(base_blob.len() + 512);
    next_blob.extend((0..384u16).map(|i| (i.wrapping_mul(17) ^ 0x5a) as u8));
    next_blob.extend_from_slice(&base_blob);
    for off in [2048usize, 70_000, 145_000, 220_000] {
        for b in &mut next_blob[off..off + 24] {
            *b ^= 0xa5;
        }
    }
    next_blob.extend_from_slice(&anchor_block);

    // Unpatched Replace payload with a 4 KiB high-entropy block repeated past a 176 KiB gap so
    // libzstd -19 emits a back-reference beyond rune-zstd's 64 KiB encoder window (window_log > 16)
    // without bidiff absorbing the match.
    let mut long_ref = vec![0u8; 4 * 1024];
    rng.fill_bytes(&mut long_ref);
    let mut added_blob = Vec::with_capacity(184 * 1024);
    added_blob.extend_from_slice(&long_ref);
    for i in 0..176 * 1024usize {
        added_blob.push(if (i & 3) == 0 {
            b"alpha-beta-gamma-0123\n"[(i + (i / 1024)) % 22]
        } else {
            (rng.next_u64() & 0xff) as u8
        });
    }
    added_blob.extend_from_slice(&long_ref);
    let same_blob = b"unchanged sibling payload across versions\n";

    write_file(&old_dir, "bin/shifted.bin", &base_blob, true);
    write_file(&old_dir, "bin/same.bin", same_blob, false);
    write_file(&new_dir, "bin/shifted.bin", &next_blob, true);
    write_file(&new_dir, "bin/same.bin", same_blob, false);
    write_file(&new_dir, "assets/new.txt", &added_blob, false);

    let sha_from = "1111111111111111111111111111111111111111111111111111111111111111";
    let sha_to = "2222222222222222222222222222222222222222222222222222222222222222";

    for fmt in [PatchFormat::OcPatchV1, PatchFormat::RunePatchV1] {
        let tag = fmt.as_str();
        let patch_path = ws.join(&format!("fast-{tag}.patch"));
        let opts = DiffOptions {
            format: fmt,
            zstd_level: 19,
            zstd_threads: Some(2),
            sort_partitions: 2,
            from_sha256: Some(sha_from.into()),
            to_sha256: Some(sha_to.into()),
            ..DiffOptions::default()
        };
        let stats = create_patch(&old_dir, &new_dir, &patch_path, &opts).unwrap();
        assert_eq!(
            (
                stats.copied_files,
                stats.patched_files,
                stats.replaced_files
            ),
            (1, 1, 1)
        );

        let raw = fs::read(&patch_path).unwrap();
        assert_eq!(&raw[..8], fmt.magic());
        let manifest_len = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
        let frame = &raw[12 + manifest_len..];
        assert_eq!(&frame[..4], &rune_zstd::ZSTD_MAGIC_BYTES);
        assert_ne!(
            frame[4] & 0x04,
            0,
            "expected RFC 8878 content checksum flag"
        );

        let (detected, manifest) = inspect_patch_with_format(&patch_path).unwrap();
        assert_eq!(detected, fmt);
        assert_eq!(manifest.format, tag);
        assert_eq!(manifest.from_sha256.as_deref(), Some(sha_from));
        assert_eq!(manifest.to_sha256.as_deref(), Some(sha_to));

        let out_dir = ws.join(&format!("out-{tag}"));
        let applied = apply_patch(
            &old_dir,
            &patch_path,
            &out_dir,
            Some(sha_from),
            Some(sha_to),
            None,
        )
        .unwrap();
        assert_eq!(
            (
                applied.copied_files,
                applied.patched_files,
                applied.replaced_files
            ),
            (1, 1, 1)
        );
        assert_eq!(snapshot_tree(&out_dir), snapshot_tree(&new_dir));

        let mut bad_crc = raw;
        *bad_crc.last_mut().unwrap() ^= 0x01;
        assert!(
            apply_patch_reader_with(
                &old_dir,
                bad_crc.as_slice(),
                &ws.join(&format!("bad-crc-{tag}")),
                None,
                None,
                ApplyHooks::default(),
            )
            .is_err(),
            "corrupted zstd checksum trailer must be rejected by pure-Rust apply"
        );
    }
}

#[test]
fn delta_parallel_matches_single_worker_byte_for_byte() {
    let ws = TempDir::new("delta-par-det");
    let old_dir = ws.join("old");
    let new_dir = ws.join("new");
    fs::create_dir_all(old_dir.join("empty-dir")).unwrap();
    fs::create_dir_all(new_dir.join("empty-dir")).unwrap();
    let mut rng = SplitMix64::new(0x7061_7261_6c6c_656c);

    for (idx, &size) in [8 * 1024, 28 * 1024, 6 * 1024, 40 * 1024, 12 * 1024, 20 * 1024]
        .iter()
        .enumerate()
    {
        let mut base = vec![0u8; size];
        rng.fill_bytes(&mut base);
        let mut next = base.clone();
        let off = (idx * 997) % (size - 64);
        for b in &mut next[off..off + 48] {
            *b ^= 0x3c;
        }
        if idx % 2 == 1 {
            next.extend_from_slice(b"extra-tail-bytes");
        }
        let rel = format!("mod/f{idx:02}.bin");
        write_file(&old_dir, &rel, &base, idx == 0);
        write_file(&new_dir, &rel, &next, idx == 0);
    }
    for idx in 0..2 {
        let (mut base, mut next) = (vec![0u8; 8 * 1024], vec![0u8; 8 * 1024]);
        rng.fill_bytes(&mut base);
        rng.fill_bytes(&mut next);
        let rel = format!("mod/r{idx:02}.bin");
        write_file(&old_dir, &rel, &base, false);
        write_file(&new_dir, &rel, &next, false);
    }
    for (rel, body) in [
        ("same/a.txt", b"unchanged-alpha".as_slice()),
        ("same/b.bin", b"unchanged-beta-0123456789".as_slice()),
        ("same/empty.bin", b"".as_slice()),
    ] {
        write_file(&old_dir, rel, body, false);
        write_file(&new_dir, rel, body, false);
    }
    let mut moved = vec![0u8; 5 * 1024];
    rng.fill_bytes(&mut moved);
    write_file(&old_dir, "moved/orig.bin", &moved, false);
    write_file(&new_dir, "mod/z-moved.bin", &moved, false);
    write_file(&old_dir, "mod/a-tiny.txt", b"before", false);
    write_file(&new_dir, "mod/a-tiny.txt", b"after!", false);
    write_file(&new_dir, "added/small.txt", b"brand new", false);
    write_file(&new_dir, "mod/m-added.bin", &[0x5au8; 10 * 1024], false);
    write_file(&old_dir, "removed.txt", b"gone", false);
    #[cfg(unix)]
    {
        fs::create_dir_all(old_dir.join("mod/links")).unwrap();
        fs::create_dir_all(new_dir.join("mod/links")).unwrap();
        std::os::unix::fs::symlink("../f00.bin", old_dir.join("mod/links/cur")).unwrap();
        std::os::unix::fs::symlink("../f01.bin", new_dir.join("mod/links/cur")).unwrap();
        std::os::unix::fs::symlink("../../same/a.txt", new_dir.join("mod/links/same")).unwrap();
    }

    let opts = DiffOptions {
        zstd_level: 1,
        zstd_threads: Some(1),
        ..DiffOptions::default()
    };
    let (seq_path, par_path) = (ws.join("seq.rnpatch"), ws.join("par.rnpatch"));
    let seq =
        delta::diff::create_patch_with_workers(&old_dir, &new_dir, &seq_path, &opts, 1).unwrap();
    let par =
        delta::diff::create_patch_with_workers(&old_dir, &new_dir, &par_path, &opts, 4).unwrap();
    assert!(seq.patched_files >= 6, "expected >= 6 patched: {seq:?}");
    assert_eq!(seq.copied_files, 4);
    assert!(seq.replaced_files >= 4, "expected >= 4 replaced: {seq:?}");
    #[cfg(unix)]
    assert_eq!(seq.symlinks, 2);
    assert_eq!(par, seq);
    assert_eq!(par.patch_sha256, seq.patch_sha256);
    assert_eq!(fs::read(&par_path).unwrap(), fs::read(&seq_path).unwrap());

    let out_dir = ws.join("out");
    apply_patch(&old_dir, &par_path, &out_dir, None, None, None).unwrap();
    assert_eq!(snapshot_tree(&out_dir), snapshot_tree(&new_dir));
}

#[test]
fn delta_diff_workers_bounded_by_zstd_threads() {
    assert_eq!(delta::diff::resolve_diff_workers(Some(0)), 1);
    assert_eq!(delta::diff::resolve_diff_workers(Some(1)), 1);
    assert_eq!(delta::diff::resolve_diff_workers(Some(4)), 4);
    assert_eq!(delta::diff::resolve_diff_workers(Some(5)), 5);
    assert_eq!(delta::diff::resolve_diff_workers(Some(99)), 8);
    let auto = delta::diff::resolve_diff_workers(None);
    assert!((1..=8).contains(&auto), "unexpected auto workers: {auto}");
}

#[test]
fn delta_select_zstdmt_params_scales_and_clamps() {
    const MIB_U64: u64 = 1024 * 1024;
    const MIB_U32: u32 = 1024 * 1024;
    let cases = [
        (0, 0, 4),
        (0, 1, 4),
        (0, 4, 4),
        (32 * MIB_U64 + 512 * 1024, 1, 11),
        (32 * MIB_U64 + 512 * 1024, 2, 5),
        (32 * MIB_U64 + 512 * 1024, 4, 4),
        (32 * MIB_U64 + 512 * 1024, 5, 4),
        (128 * MIB_U64, 2, 21),
        (128 * MIB_U64, 4, 11),
        (128 * MIB_U64, 5, 9),
        (128 * MIB_U64, 8, 5),
        (225 * MIB_U64, 5, 15),
        (240 * MIB_U64, 5, 16),
        (443 * MIB_U64, 1, 32),
        (443 * MIB_U64, 4, 32),
        (443 * MIB_U64, 5, 30),
        (443 * MIB_U64, 8, 18),
        (491 * MIB_U64, 5, 32),
        (u64::MAX, 0, 32),
        (u64::MAX, 8, 32),
        (u64::MAX, u32::MAX, 32),
    ];
    for (payload, workers, expected_mib) in cases {
        let expected_overlap = if expected_mib >= 16 { 7 } else { 8 };
        assert_eq!(
            delta::diff::select_zstdmt_params(payload, workers),
            (expected_mib * MIB_U32, expected_overlap),
            "payload={payload}, workers={workers}"
        );
    }
}

#[test]
fn delta_effective_sort_partitions_scales_and_preserves_overrides() {
    const MIB_U64: u64 = 1024 * 1024;
    // (requested, max_workers, batch_len, old_bytes, expected)
    let cases = [
        (1, 8, 1, 194 * MIB_U64, 8), (1, 5, 1, 194 * MIB_U64, 5), (1, 8, 1, MIB_U64, 8),
        (1, 8, 2, 64 * MIB_U64, 4), (1, 5, 2, 64 * MIB_U64, 2), (1, 8, 3, 64 * MIB_U64, 2),
        (1, 8, 8, 16 * MIB_U64, 1), (1, 8, 12, 16 * MIB_U64, 1), (1, 8, 0, 16 * MIB_U64, 8),
        (1, 1, 1, 194 * MIB_U64, 1), (1, 0, 1, 194 * MIB_U64, 1), (1, 8, 1, 0, 1),
        (1, 8, 1, MIB_U64 - 1, 1), (1, 8, 1, 64 * 1024, 1), (2, 8, 1, 194 * MIB_U64, 2),
        (2, 1, 1, 194 * MIB_U64, 2), (4, 8, 8, 16 * MIB_U64, 4), (2, 2, 1, 256 * 1024, 2),
    ];
    for (req, workers, batch, old_bytes, expected) in cases {
        assert_eq!(
            delta::diff::effective_sort_partitions(req, workers, batch, old_bytes),
            expected,
            "req={req}, workers={workers}, batch={batch}, old_bytes={old_bytes}"
        );
    }
    let bad = DiffOptions { sort_partitions: 0, ..DiffOptions::default() };
    let unused = Path::new("unused");
    let err = create_patch(unused, unused, unused, &bad).unwrap_err();
    assert!(err.contains("invalid bidiff params"), "unexpected error: {err}");
}

#[cfg(feature = "fast-diff")]
#[test]
fn fast_diff_multi_job_zstdmt_roundtrip_and_single_thread_determinism() {
    const TILE_BYTES: usize = 64 * 1024;
    const LARGE_BYTES: usize = 10 * 1024 * 1024;
    const PATCHED_BYTES: usize = 64 * 1024;

    let ws = TempDir::new("fast-diff-zstdmt-jobs");
    let old_dir = ws.join("old");
    let new_dir = ws.join("new");
    fs::create_dir_all(&old_dir).unwrap();
    fs::create_dir_all(&new_dir).unwrap();

    let mut rng = SplitMix64::new(0x5730_b200_0001);
    let mut tile = vec![0u8; TILE_BYTES];
    rng.fill_bytes(&mut tile);
    // 10 MiB Replace file built from a 64 KiB random tile with per-tile index stamps so the raw
    // stream crosses multiple 4 MiB zstdmt jobs and exercises cross-job overlap matches without
    // collapsing to a pure-RLE frame.
    let mut large = vec![0u8; LARGE_BYTES];
    for (idx, chunk) in large.chunks_exact_mut(TILE_BYTES).enumerate() {
        chunk.copy_from_slice(&tile);
        chunk[..8].copy_from_slice(&(idx as u64).to_le_bytes());
    }
    let mut base_small = vec![0u8; PATCHED_BYTES];
    rng.fill_bytes(&mut base_small);
    let mut next_small = base_small.clone();
    for b in &mut next_small[12_345..12_409] {
        *b ^= 0x5a;
    }
    write_file(&old_dir, "bin/app.bin", &base_small, true);
    write_file(&new_dir, "bin/app.bin", &next_small, true);
    write_file(&new_dir, "assets/blob.bin", &large, false);

    let run = |tag: &str, level: i32, threads: u32| {
        let patch_path = ws.join(&format!("{tag}.rnpatch"));
        let opts = DiffOptions {
            zstd_level: level,
            zstd_threads: Some(threads),
            ..DiffOptions::default()
        };
        let stats = create_patch(&old_dir, &new_dir, &patch_path, &opts).unwrap();
        assert_eq!((stats.patched_files, stats.replaced_files), (1, 1));
        assert!(
            stats.raw_payload_bytes >= LARGE_BYTES as u64,
            "expected >= 10 MiB raw payload, got {}",
            stats.raw_payload_bytes
        );
        assert!(
            stats.patch_file_bytes < stats.raw_payload_bytes / 10,
            "expected compressed patch well below raw size for {tag}: {stats:?}"
        );
        let out_dir = ws.join(&format!("out-{tag}"));
        apply_patch(&old_dir, &patch_path, &out_dir, None, None, None).unwrap();
        assert_eq!(fs::read(out_dir.join("bin/app.bin")).unwrap(), next_small);
        assert_eq!(fs::read(out_dir.join("assets/blob.bin")).unwrap(), large);
        fs::remove_dir_all(&out_dir).unwrap();
        (stats, fs::read(&patch_path).unwrap())
    };

    let (st_a, bytes_a) = run("l19-t1-a", 19, 1);
    let (st_b, bytes_b) = run("l19-t1-b", 19, 1);
    assert_eq!(st_a.patch_sha256, st_b.patch_sha256);
    assert_eq!(bytes_a, bytes_b, "zstd_threads=1 output must stay bit-identical");

    for (tag, level, threads) in [
        ("l3-t2", 3, 2),
        ("l3-t4", 3, 4),
        ("l19-t2", 19, 2),
        ("l19-t4", 19, 4),
    ] {
        let (stats, raw) = run(tag, level, threads);
        let manifest_len = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
        let frame = &raw[12 + manifest_len..];
        assert_eq!(&frame[..4], &rune_zstd::ZSTD_MAGIC_BYTES);
        assert_ne!(frame[4] & 0x04, 0, "expected content checksum flag for {tag}");
        if level == 19 {
            assert!(
                stats.patch_file_bytes <= st_a.patch_file_bytes + TILE_BYTES as u64,
                "expected {tag} ({}) to stay close to single-thread ({})",
                stats.patch_file_bytes,
                st_a.patch_file_bytes
            );
        }
    }
}
