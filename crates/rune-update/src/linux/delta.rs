//! Streaming single-file `ocpatch-v1`/`rnpatch-v1` delta support for Linux `AppImageInPlace`
//! updates, plus full streaming verified AppImage download with 4 MiB `sync_file_range` writeback.
//!
//! Builds an ephemeral `0700` base view (`delta-base`) via [`LinuxCloner::copy_path_or_reflink`]
//! (O(1) CoW reflink on Btrfs/XFS, `copy_file_range` on ext4/tmpfs — never mutating a verified
//! `ready-*` or running AppImage inode's `st_nlink` or `st_ctime`).

#![forbid(unsafe_code)]

use std::ffi::OsStr;
#[cfg(feature = "delta")]
use std::fs::DirBuilder;
use std::fs::{self, File, Permissions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
#[cfg(feature = "delta")]
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::Path;
#[cfg(feature = "delta")]
use std::path::PathBuf;
#[cfg(feature = "delta")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::retry_on_intr;
use sha2::{Digest as _, Sha256};

use crate::engine::UpdateEngine;
use crate::feed::FeedCandidate;
use crate::model::{DeltaPatch, Payload, UpdateError};
use crate::platform::{Report, StageStep};
use crate::store::UpdateStore;
use crate::transport::{Transport, VerifiedBodyReader, map_verified_io_err};

use super::appimage;
#[cfg(feature = "delta")]
use super::appimage::RemoveDirGuard;
#[cfg(feature = "delta")]
use super::clone::LinuxCloner;
use super::dirfd::{self, VerifiedDir};
use super::receipt::{self, StagedKind, StagedLinux};
#[cfg(any(feature = "delta", feature = "tar-zst"))]
use super::unpacked;
use super::{LinuxUpdateConfig, PAYLOAD_NAME, STAGE_SEQ, SYNC_RANGE_STEP, Staged};

pub const APPIMAGE_DELTA_ENTRY: &str = "update.AppImage";
#[cfg(feature = "delta")]
const APPIMAGE_DELTA_ALIAS: &str = "app.AppImage";
const HASH_BUF_BYTES: usize = 64 * 1024;

/// Computes `(size, lowercase_sha256)` of a regular non-symlink file opened strictly with
/// `O_RDONLY | O_NOFOLLOW | O_CLOEXEC`.
pub fn sha256_regular_file(path: &Path) -> Result<(u64, String), String> {
    let fd = retry_on_intr(|| {
        rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(|e| format!("could not open {} for SHA-256: {e}", path.display()))?;
    let mut file = File::from(fd);
    let st =
        rustix::fs::fstat(&file).map_err(|e| format!("could not stat {}: {e}", path.display()))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(format!(
                    "could not read {} for SHA-256: {e}",
                    path.display()
                ));
            }
        };
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, encode_hex(&hasher.finalize())))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Selects a matching delta patch from `payload.deltas` for `from_sha256` that is strictly
/// smaller than the full payload.
pub fn select_patch_for_sha<'a>(payload: &'a Payload, from_sha256: &str) -> Option<&'a DeltaPatch> {
    payload.deltas.iter().find(|p| {
        p.size > 0 && p.size < payload.size && p.from_sha256.eq_ignore_ascii_case(from_sha256)
    })
}

/// Selects a matching `ocpatch-v1`/`rnpatch-v1` delta patch against the currently running
/// AppImage, preferring `store.installed_sha256_for(running_version)`, falling back to hashing
/// `appimage_path` directly, and finally matching `from_version == Some(running_version)`.
pub fn select_running_appimage_patch(
    payload: &Payload,
    appimage_path: &Path,
    store: &dyn UpdateStore,
    running_version: &str,
) -> Option<DeltaPatch> {
    if payload.deltas.is_empty() {
        return None;
    }
    if let Ok(data) = store.load()
        && let Some(sha) = data.installed_sha256_for(running_version)
        && let Some(p) = select_patch_for_sha(payload, sha)
    {
        return Some(p.clone());
    }
    if let Ok((_, running_sha)) = sha256_regular_file(appimage_path)
        && let Some(p) = select_patch_for_sha(payload, &running_sha)
    {
        return Some(p.clone());
    }
    payload.select_delta(None, running_version).cloned()
}

#[cfg(feature = "delta")]
fn create_private_subdir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = parent.join(name);
    let mut b = DirBuilder::new();
    b.mode(0o700);
    b.create(&dir)
        .map_err(|e| format!("could not create {name}: {e}"))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure {name}: {e}"))?;
    Ok(dir)
}

#[cfg(feature = "delta")]
fn find_single_appimage_output(out_dir: &Path) -> Result<PathBuf, String> {
    let mut found: Option<PathBuf> = None;
    let entries = fs::read_dir(out_dir)
        .map_err(|e| format!("could not inspect AppImage delta output: {e}"))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("could not read AppImage delta output entry: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("AppImage delta produced non-UTF-8 entry".into());
        };
        if name_str != APPIMAGE_DELTA_ENTRY && name_str != APPIMAGE_DELTA_ALIAS {
            return Err(format!(
                "AppImage delta produced unexpected entry '{name_str}'"
            ));
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("could not stat AppImage delta output: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("AppImage delta output is not a regular file".into());
        }
        if found.replace(path).is_some() {
            return Err("AppImage delta produced multiple output files".into());
        }
    }
    found.ok_or_else(|| "AppImage delta produced no AppImage file".to_owned())
}

/// Streams an `ocpatch-v1` / `rnpatch-v1` AppImage delta from HTTP directly into `staged_path`
/// with zero temporary patch file on disk, verifies exact output byte size and SHA-256 against
/// `payload.checksum`, applies `target_mode`, and flushes via `sync_file_range` + `fdatasync`.
#[cfg(feature = "delta")]
pub fn apply_appimage_delta(
    engine: &UpdateEngine,
    transport: &dyn Transport,
    cand: &FeedCandidate,
    patch: &DeltaPatch,
    payload: &Payload,
    base_appimage: &Path,
    stage_dir: &Path,
    staged_path: &Path,
    target_mode: u32,
    report: Report<'_>,
) -> Result<(crate::delta::ApplyStats, bool), String> {
    engine
        .verify_delta(cand, patch)
        .map_err(|e| e.to_string())?;
    if !crate::feed::allowed_update_url(&patch.url) {
        return Err(format!("refusing insecure delta URL: {}", patch.url));
    }

    let base_dir = create_private_subdir(stage_dir, "delta-base")?;
    let _base_guard = RemoveDirGuard(base_dir.clone());
    let out_dir = create_private_subdir(stage_dir, "delta-out")?;
    let _out_guard = RemoveDirGuard(out_dir.clone());

    let cloner = LinuxCloner::new();
    // Populate the ephemeral delta base view via CoW reflink or copy_file_range (never hardlinking
    // `base_appimage`, so `ready-*` / running AppImage `st_nlink` and `st_ctime` are untouched).
    let primary_base = base_dir.join(APPIMAGE_DELTA_ENTRY);
    cloner
        .copy_path_or_reflink(base_appimage, &primary_base, Some(0o600))
        .map_err(|e| format!("could not prepare AppImage delta base: {e}"))?;
    fs::hard_link(&primary_base, base_dir.join(APPIMAGE_DELTA_ALIAS)).ok();

    let resp = transport
        .get(&engine.download_request(&patch.url))
        .map_err(|e| format!("AppImage delta download failed: {e}"))?;
    if resp.status != 200 {
        return Err(format!(
            "AppImage delta download returned HTTP {}",
            resp.status
        ));
    }

    let download_done = AtomicBool::new(false);
    let mut verified_reader =
        VerifiedBodyReader::with_progress(resp.body, patch.size, patch.checksum, |done, tot| {
            report(StageStep::Downloading { delta: true }, done, tot);
            if tot > 0 && done >= tot {
                download_done.store(true, Ordering::Release);
            }
        });
    let clone_hook: crate::delta::CloneFileFn<'_> =
        &|src, dst, mode| cloner.try_clone_for_delta(src, dst, mode);
    let mut on_progress = |done: u64, total: u64| {
        if download_done.load(Ordering::Acquire) {
            report(StageStep::Patching, done, total);
        }
    };
    let hooks = crate::delta::ApplyHooks {
        on_progress: Some(&mut on_progress),
        clone_file: Some(clone_hook),
    };

    let target_sha = payload.checksum.to_hex();
    let stats = crate::delta::apply_patch_reader_with(
        &base_dir,
        &mut verified_reader,
        &out_dir,
        Some(&patch.from_sha256),
        Some(&patch.to_sha256),
        hooks,
    )?;
    verified_reader
        .finish()
        .map_err(|e| format!("AppImage delta stream verification failed: {e}"))?;
    report(StageStep::Patching, stats.total_bytes, stats.total_bytes);

    if stats.symlinks != 0
        || stats.copied_files + stats.patched_files + stats.replaced_files != 1
        || stats.total_bytes != payload.size
    {
        return Err("AppImage delta manifest did not describe a single target file".into());
    }

    report(StageStep::Verifying, 0, 0);
    let reconstructed = find_single_appimage_output(&out_dir)?;
    let (actual_size, actual_sha) = sha256_regular_file(&reconstructed)?;
    if actual_size != payload.size {
        return Err(format!(
            "AppImage delta reconstructed {actual_size} bytes, expected {}",
            payload.size
        ));
    }
    if !actual_sha.eq_ignore_ascii_case(&target_sha) {
        return Err("AppImage delta reconstructed file SHA-256 mismatch".into());
    }
    fs::rename(&reconstructed, staged_path)
        .map_err(|e| format!("could not move reconstructed AppImage into stage: {e}"))?;
    fs::set_permissions(staged_path, Permissions::from_mode(target_mode))
        .map_err(|e| format!("could not mark reconstructed AppImage executable: {e}"))?;
    let f = File::open(staged_path)
        .map_err(|e| format!("could not open reconstructed AppImage for sync: {e}"))?;
    let len = f.metadata().map(|m| m.size()).unwrap_or(actual_size);
    appimage::sync_file_range_write(&f, 0, len);
    f.sync_data()
        .map_err(|e| format!("fdatasync failed for reconstructed AppImage: {e}"))?;

    Ok((stats, cloner.ficlone_disabled()))
}

/// Executes a single AppImage staging attempt (streaming delta or full streaming download),
/// verifies and warms it with `--version` + `RUNE_STAGE_WARM=1`, promotes `stage_dir -> ready_dir`,
/// and writes `staged-linux.json`. Cleans up unconditionally on error.
pub(super) fn stage_appimage_attempt(
    engine: &UpdateEngine,
    transport: &dyn Transport,
    cfg: &LinuxUpdateConfig,
    updates: &Path,
    stage_root: &Path,
    target_mode: u32,
    uid: u32,
    allow_any_channel: bool,
    cand: &FeedCandidate,
    payload: &Payload,
    delta: Option<(&DeltaPatch, &Path)>,
    report: Report<'_>,
) -> Result<Staged, UpdateError> {
    let target_sha = payload.checksum.to_hex();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir =
        receipt::create_stage_dir(stage_root, &cand.offer.version, seq).map_err(UpdateError::io)?;
    let ready_name = format!("ready-{target_sha}-{}-{seq}", std::process::id());
    let ready_dir = stage_root.join(&ready_name);
    let mut promoted = false;

    let attempt = (|| -> Result<Staged, UpdateError> {
        let stage_vdir =
            VerifiedDir::open_private_0700(&stage_dir, uid).map_err(UpdateError::io)?;
        let staged_path = stage_dir.join(PAYLOAD_NAME);

        if let Some((patch, base_appimage)) = delta {
            #[cfg(feature = "delta")]
            {
                let (stats, ficlone_disabled) = apply_appimage_delta(
                    engine,
                    transport,
                    cand,
                    patch,
                    payload,
                    base_appimage,
                    &stage_dir,
                    &staged_path,
                    target_mode,
                    report,
                )
                .map_err(UpdateError::io)?;
                stage_vdir.sync().ok();
                receipt::append_stage_log(
                    updates,
                    &format!(
                        "appimage delta {} ({} B patch vs {} B full; copied={} cloned={} patched={} replaced={} cow_reused={} B written={} B ficlone_disabled={ficlone_disabled})",
                        cand.offer.version,
                        patch.size,
                        payload.size,
                        stats.copied_files,
                        stats.cloned_files,
                        stats.patched_files,
                        stats.replaced_files,
                        stats.cow_reused_bytes,
                        stats.written_bytes,
                    ),
                );
            }
            #[cfg(not(feature = "delta"))]
            {
                let _ = (engine, patch, base_appimage);
                return Err(UpdateError::unsupported("delta feature is disabled"));
            }
        } else {
            if !crate::feed::allowed_update_url(&payload.url) {
                return Err(UpdateError::verification(format!(
                    "refusing insecure payload URL: {}",
                    payload.url
                )));
            }
            let payload_cname = dirfd::entry_name_cstring(OsStr::new(PAYLOAD_NAME), "payload")
                .map_err(UpdateError::io)?;
            let mut file = stage_vdir
                .create_new_file(&payload_cname, 0o600)
                .map_err(|e| UpdateError::io(format!("could not create staged AppImage: {e}")))?;
            let resp = transport
                .get(&engine.download_request(&payload.url))
                .map_err(|e| UpdateError::io(format!("AppImage download failed: {e}")))?;
            if resp.status != 200 {
                return Err(UpdateError::io(format!(
                    "AppImage download returned HTTP {}",
                    resp.status
                )));
            }
            let mut reader = VerifiedBodyReader::new(resp.body, payload.size, payload.checksum);
            let mut buf = vec![0u8; 64 * 1024];
            let mut written: u64 = 0;
            let mut last_flushed: u64 = 0;
            loop {
                let n = reader.read(&mut buf).map_err(map_verified_io_err)?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n])
                    .map_err(|e| UpdateError::io(format!("writing staged AppImage failed: {e}")))?;
                written = written.saturating_add(n as u64);
                report(
                    StageStep::Downloading { delta: false },
                    written,
                    payload.size,
                );
                if written.saturating_sub(last_flushed) >= SYNC_RANGE_STEP {
                    appimage::sync_file_range_write(&file, last_flushed, written - last_flushed);
                    last_flushed = written;
                }
            }
            reader.finish().map_err(map_verified_io_err)?;
            if written > last_flushed {
                appimage::sync_file_range_write(&file, last_flushed, written - last_flushed);
            }
            file.sync_data()
                .map_err(|e| UpdateError::io(format!("fdatasync staged AppImage failed: {e}")))?;
            file.set_permissions(Permissions::from_mode(target_mode))
                .map_err(|e| {
                    UpdateError::io(format!("could not mark staged AppImage executable: {e}"))
                })?;
            drop(file);
            stage_vdir.sync().ok();
            receipt::append_stage_log(
                updates,
                &format!("appimage full {} ({} B)", cand.offer.version, payload.size),
            );
            report(StageStep::Verifying, 0, 0);
        }

        let needs_extract = appimage::verify_version(
            &staged_path,
            &stage_dir,
            cfg,
            &cand.offer.version,
            allow_any_channel,
        )
        .map_err(UpdateError::verification)?;

        if fs::symlink_metadata(&ready_dir).is_ok() {
            return Err(UpdateError::io(format!(
                "could not promote staged AppImage: {} exists",
                ready_dir.display()
            )));
        }
        fs::rename(&stage_dir, &ready_dir)
            .map_err(|e| UpdateError::io(format!("could not promote staged AppImage: {e}")))?;
        promoted = true;
        receipt::ensure_private_dir(&ready_dir, uid).map_err(UpdateError::io)?;
        let meta =
            receipt::stat_staged_payload(&ready_dir, PAYLOAD_NAME).map_err(UpdateError::io)?;
        let root = (stage_root != updates)
            .then(|| stage_root.to_str().map(str::to_owned))
            .flatten();
        let stage_channel = if cand.channel.trim().is_empty() {
            engine.feed_channel()
        } else {
            cand.channel.clone()
        };
        receipt::write_staged_receipt(
            updates,
            &StagedLinux {
                kind: StagedKind::AppImage,
                version: cand.offer.version.clone(),
                sha256: target_sha.clone(),
                dir: ready_name.clone(),
                payload: PAYLOAD_NAME.to_owned(),
                root,
                channel: Some(stage_channel.clone()),
                dev: meta.dev,
                ino: meta.ino,
                size: meta.size,
                ctime_nsec: meta.ctime_nsec,
                needs_extract_and_run: needs_extract,
            },
        )
        .map_err(UpdateError::io)?;
        Ok(Staged {
            kind: StagedKind::AppImage,
            version: cand.offer.version.clone(),
            dir: ready_dir.clone(),
            path: ready_dir.join(PAYLOAD_NAME),
            sha256: target_sha,
            meta,
            needs_extract_and_run: needs_extract,
            channel: Some(stage_channel),
        })
    })();
    if attempt.is_err() {
        fs::remove_dir_all(if promoted { &ready_dir } else { &stage_dir }).ok();
    }
    attempt
}

#[cfg(not(any(feature = "delta", feature = "tar-zst")))]
#[allow(clippy::too_many_arguments)]
pub(super) fn stage_unpacked_attempt(
    _engine: &UpdateEngine,
    _cfg: &LinuxUpdateConfig,
    _updates: &Path,
    _install_root: &Path,
    _stage_root: &Path,
    _uid: u32,
    _allow_any_channel: bool,
    _cand: &FeedCandidate,
    _payload: &Payload,
    _delta_opt: Option<(&DeltaPatch, &Path)>,
    _report: Report<'_>,
) -> Result<Staged, UpdateError> {
    Err(UpdateError::unsupported(
        "unpacked staging requires delta or tar-zst feature",
    ))
}

#[cfg(any(feature = "delta", feature = "tar-zst"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn stage_unpacked_attempt(
    engine: &UpdateEngine,
    cfg: &LinuxUpdateConfig,
    updates: &Path,
    install_root: &Path,
    stage_root: &Path,
    uid: u32,
    allow_any_channel: bool,
    cand: &FeedCandidate,
    payload: &Payload,
    delta_opt: Option<(&DeltaPatch, &Path)>,
    report: Report<'_>,
) -> Result<Staged, UpdateError> {
    let target_sha = payload.checksum.to_hex();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir =
        receipt::create_stage_dir(stage_root, &cand.offer.version, seq).map_err(UpdateError::io)?;
    let unpacked_dir = stage_dir.join(unpacked::UNPACKED_SUBDIR);
    let ready_name = format!("ready-{target_sha}-{}-{seq}", std::process::id());
    let ready_dir = stage_root.join(&ready_name);
    let mut promoted = false;

    let attempt = (|| -> Result<Staged, UpdateError> {
        let _stage_vdir =
            VerifiedDir::open_private_0700(&stage_dir, uid).map_err(UpdateError::io)?;
        if let Some((patch, source_dir)) = delta_opt {
            #[cfg(feature = "delta")]
            {
                engine.verify_delta(cand, patch)?;
                if !crate::feed::allowed_update_url(&patch.url) {
                    return Err(UpdateError::verification(format!(
                        "refusing insecure delta URL: {}",
                        patch.url
                    )));
                }
                let cloner = LinuxCloner::new();
                let clone_hook: crate::delta::CloneFileFn<'_> =
                    &|src, dst, mode| cloner.try_clone_for_delta(src, dst, mode);
                let stats = engine.stream_and_apply_delta(
                    source_dir,
                    patch,
                    &unpacked_dir,
                    Some(clone_hook),
                    report,
                )?;
                unpacked::carry_install_receipt(install_root, &unpacked_dir, cfg)
                    .map_err(UpdateError::verification)?;
                report(StageStep::Verifying, 0, 0);
                unpacked::verify_staged_tree(
                    &unpacked_dir,
                    &stage_dir,
                    cfg,
                    &cand.offer.version,
                    allow_any_channel,
                )
                .map_err(UpdateError::verification)?;
                unpacked::sync_tree_binaries(&unpacked_dir, cfg).map_err(UpdateError::io)?;
                receipt::append_stage_log(
                    updates,
                    &format!(
                        "delta {} ({} B patch vs {} B full; copied={} cloned={} patched={} replaced={} cow_reused={} B written={} B ficlone_disabled={})",
                        cand.offer.version,
                        patch.size,
                        payload.size,
                        stats.copied_files,
                        stats.cloned_files,
                        stats.patched_files,
                        stats.replaced_files,
                        stats.cow_reused_bytes,
                        stats.written_bytes,
                        cloner.ficlone_disabled(),
                    ),
                );
            }
            #[cfg(not(feature = "delta"))]
            {
                let _ = (engine, patch, source_dir);
                return Err(UpdateError::unsupported("delta feature is disabled"));
            }
        } else {
            #[cfg(feature = "tar-zst")]
            {
                if !crate::feed::allowed_update_url(&payload.url) {
                    return Err(UpdateError::verification(format!(
                        "refusing insecure payload URL: {}",
                        payload.url
                    )));
                }
                fs::create_dir(&unpacked_dir)
                    .map_err(|e| UpdateError::io(format!("could not create unpack dir: {e}")))?;
                fs::set_permissions(&unpacked_dir, Permissions::from_mode(0o755)).ok();
                let policy = crate::tar_zst::Policy {
                    symlinks: true,
                    portable_names: false,
                    ..crate::tar_zst::Policy::default()
                };
                engine.stream_or_unpack_archive(
                    payload,
                    &unpacked_dir,
                    policy,
                    |_, _| {
                        Err(UpdateError::unsupported(
                            "unpacked Linux updates require .tar.zst",
                        ))
                    },
                    report,
                )?;
                unpacked::carry_install_receipt(install_root, &unpacked_dir, cfg)
                    .map_err(UpdateError::verification)?;
                report(StageStep::Verifying, 0, 0);
                unpacked::verify_staged_tree(
                    &unpacked_dir,
                    &stage_dir,
                    cfg,
                    &cand.offer.version,
                    allow_any_channel,
                )
                .map_err(UpdateError::verification)?;
                unpacked::sync_tree_binaries(&unpacked_dir, cfg).map_err(UpdateError::io)?;
                receipt::append_stage_log(
                    updates,
                    &format!("full tar.zst {} ({} B)", cand.offer.version, payload.size),
                );
            }
            #[cfg(not(feature = "tar-zst"))]
            {
                return Err(UpdateError::unsupported("tar-zst feature is disabled"));
            }
        }

        if fs::symlink_metadata(&ready_dir).is_ok() {
            return Err(UpdateError::io(format!(
                "could not promote staged update: {} exists",
                ready_dir.display()
            )));
        }
        fs::rename(&stage_dir, &ready_dir)
            .map_err(|e| UpdateError::io(format!("could not promote staged update: {e}")))?;
        promoted = true;
        receipt::ensure_private_dir(&ready_dir, uid).map_err(UpdateError::io)?;
        let meta = receipt::stat_staged_unpacked_bin(
            &ready_dir,
            unpacked::UNPACKED_SUBDIR,
            &cfg.package_name,
        )
        .map_err(UpdateError::io)?;
        let root_opt = (stage_root != updates)
            .then(|| stage_root.to_str().map(str::to_owned))
            .flatten();
        let stage_channel = if cand.channel.trim().is_empty() {
            engine.feed_channel()
        } else {
            cand.channel.clone()
        };
        receipt::write_staged_receipt(
            updates,
            &StagedLinux {
                kind: StagedKind::Unpacked,
                version: cand.offer.version.clone(),
                sha256: target_sha.clone(),
                dir: ready_name.clone(),
                payload: unpacked::UNPACKED_SUBDIR.to_owned(),
                root: root_opt,
                channel: Some(stage_channel.clone()),
                dev: meta.dev,
                ino: meta.ino,
                size: meta.size,
                ctime_nsec: meta.ctime_nsec,
                needs_extract_and_run: false,
            },
        )
        .map_err(UpdateError::io)?;
        Ok(Staged {
            kind: StagedKind::Unpacked,
            version: cand.offer.version.clone(),
            dir: ready_dir.clone(),
            path: ready_dir.join(unpacked::UNPACKED_SUBDIR),
            sha256: target_sha,
            meta,
            needs_extract_and_run: false,
            channel: Some(stage_channel),
        })
    })();
    if attempt.is_err() {
        fs::remove_dir_all(if promoted { &ready_dir } else { &stage_dir }).ok();
    }
    attempt
}

pub(super) fn finalize_stage_result(
    updates: &Path,
    staged_slot: &std::sync::Mutex<Option<Staged>>,
    res: Result<Staged, String>,
    stage_root: &Path,
    persisted_ready_dir: Option<PathBuf>,
) -> Result<(), String> {
    let staged = res?;
    let keep_dir = staged.dir.clone();
    let prev = staged_slot.lock().ok().and_then(|mut s| s.replace(staged));
    if let Some(prev) = prev
        && prev.dir != keep_dir
    {
        fs::remove_dir_all(prev.dir).ok();
    }
    if let Some(old_dir) = persisted_ready_dir
        && old_dir != keep_dir
    {
        fs::remove_dir_all(old_dir).ok();
    }
    receipt::sweep_old_stages(updates, updates);
    if stage_root != updates {
        receipt::sweep_old_stages(stage_root, updates);
    }
    Ok(())
}

pub(super) fn verify_staged_channel(
    updates: &Path,
    staged: &Staged,
    staged_slot: &std::sync::Mutex<Option<Staged>>,
    active_channel: &str,
) -> Result<(), String> {
    let in_mem_mismatch = staged
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|ch| ch != active_channel.trim());
    let disk_mismatch =
        receipt::read_staged_receipt(updates).is_some_and(|r| !r.matches_channel(active_channel));
    if in_mem_mismatch || disk_mismatch {
        receipt::clear_staged_receipt(updates);
        fs::remove_dir_all(&staged.dir).ok();
        if let Ok(mut slot) = staged_slot.lock() {
            *slot = None;
        }
        return Err(format!(
            "refusing to apply staged update from a different channel (active channel: '{active_channel}')"
        ));
    }
    Ok(())
}

pub(super) fn switch_feed_channel(
    engine: &UpdateEngine,
    updates: &Path,
    last_candidate: &std::sync::Mutex<Option<FeedCandidate>>,
    staged_slot: &std::sync::Mutex<Option<Staged>>,
    channel: &str,
    switch: crate::feed::ChannelSwitch,
    feed: Option<std::sync::Arc<dyn crate::feed::Feed>>,
) -> Result<(), String> {
    let previous = engine.feed_channel();
    engine
        .set_feed_channel(channel, switch, feed)
        .map_err(|e| e.to_string())?;
    let next = engine.feed_channel();
    if let Ok(mut slot) = last_candidate.lock() {
        *slot = None;
    }
    let switched = previous.trim() != next.trim();
    let prev = staged_slot.lock().ok().and_then(|mut slot| {
        let drop_it = slot.as_ref().is_some_and(|st| {
            switched
                || st
                    .channel
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|ch| ch != next.trim())
        });
        drop_it.then(|| slot.take()).flatten()
    });
    if let Some(st) = prev {
        fs::remove_dir_all(&st.dir).ok();
    }
    if let Some(r) = receipt::read_staged_receipt(updates)
        && (switched || !r.matches_channel(&next))
    {
        receipt::clear_staged_receipt(updates);
        if let Some(dir) = r.ready_dir(updates) {
            fs::remove_dir_all(&dir).ok();
        }
    }
    Ok(())
}
