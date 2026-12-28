//! Verified payload download helpers and opt-in HTTP `Range` / `If-Range` resumable downloads.
//!
//! When [`crate::config::UpdaterConfig::resume_downloads`] is enabled, payloads are staged into
//! `rune-dl-<key>.part` (with an optional `rune-dl-<key>.part.meta` sidecar holding a strong
//! `ETag` or `Last-Modified` validator) inside the resolved updates directory, hashed from byte 0,
//! resumed via `Range: bytes=<offset>-` and `If-Range`, and verified across the entire file
//! before being promoted or unpacked.

#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::crypto::{DigestHasher, ct_eq, for_checksum};
use crate::feed::{FeedCandidate, FeedOutcome};
use crate::model::{Checksum, Payload, StagePhase, UpdateError};
use crate::transport::copy_verified_with_digest;

use super::UpdateEngine;
#[cfg(all(
    feature = "tar-zst",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
use super::part_file::create_unique_temp_file;
use super::part_file::{
    META_SUFFIX, PART_PREFIX, PART_SUFFIX, extract_if_range_validator, is_valid_partial_response,
    open_fresh_part_with_meta, part_key, promote_verified_file, prune_partials_for_candidate_in,
    prune_partials_in, read_validator, remove_part_files, write_validator,
};
pub(super) use super::part_file::{TempFileGuard, open_existing_regular};

const IO_BUF_BYTES: usize = 64 * 1024;

enum StreamOutcome {
    Verified,
    /// Network interruption, EOF, or cancellation: keep `.part` so a later attempt can resume.
    Interrupted(UpdateError),
    /// Over-length body or digest mismatch: discard `.part` and retry once if resumed.
    Corrupt(UpdateError),
    /// Local disk write failure (file truncated back to last complete offset).
    Disk(UpdateError),
}

enum ExistingPart {
    None,
    /// Full-length file already on disk and verified against `payload.checksum`.
    AlreadyVerified,
    /// Partial file (`0 < offset < payload.size`) already hashed into `hasher`.
    Partial {
        file: File,
        offset: u64,
        hasher: Box<dyn DigestHasher>,
        validator: Option<String>,
    },
}

impl UpdateEngine {
    /// Records the platform backend's resolved persistent updates directory so resumable `.part`
    /// files survive ephemeral per-attempt staging directories and Windows install-root redirects.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn set_resume_dir(&self, dir: PathBuf) {
        *self.resume_dir.write().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    }

    pub(crate) fn resolved_resume_dir(&self) -> Option<PathBuf> {
        let override_dir = self
            .resume_dir
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        override_dir.or_else(|| self.config.updates_dir.clone())
    }

    /// Removes `.part` / `.part.meta` files belonging to releases no longer offered by `outcome`.
    pub(crate) fn prune_partials_for_outcome(&self, outcome: &FeedOutcome) {
        if !self.config.resume_downloads {
            return;
        }
        let Some(dir) = self.resolved_resume_dir() else {
            return;
        };
        match outcome {
            FeedOutcome::Available(cand) => {
                prune_partials_for_candidate_in(&dir, cand, self.digest.as_ref());
            }
            FeedOutcome::UpToDate => {
                prune_partials_in(&dir, &[]);
            }
            FeedOutcome::NotModified
            | FeedOutcome::NoTarget
            | FeedOutcome::RolloutDeferred { .. } => {}
        }
    }

    /// Removes `.part` / `.part.meta` files not belonging to `cand`'s primary or fallback payload.
    pub(crate) fn prune_partials_for_candidate(&self, cand: &FeedCandidate) {
        if !self.config.resume_downloads {
            return;
        }
        if let Some(dir) = self.resolved_resume_dir() {
            prune_partials_for_candidate_in(&dir, cand, self.digest.as_ref());
        }
    }

    #[inline(never)]
    pub(super) fn download_verified_payload_inner(
        &self,
        payload: &Payload,
        dest_dir: &Path,
        filename: &str,
        on_phase: &mut dyn FnMut(StagePhase),
    ) -> Result<PathBuf, UpdateError> {
        if self.config.resume_downloads {
            let resume_dir = self
                .resolved_resume_dir()
                .unwrap_or_else(|| dest_dir.to_path_buf());
            let part_path = self.download_resumable_part(payload, &resume_dir, on_phase)?;
            let mut part_guard = TempFileGuard::new(part_path);
            fs::create_dir_all(dest_dir)
                .map_err(|e| UpdateError::io(format!("creating download dir: {e}")))?;
            let dest = dest_dir.join(filename);
            if promote_verified_file(part_guard.path(), &dest)? {
                part_guard.disarm();
            }
            return Ok(dest);
        }
        let mut guard = self.fetch_verified_into(
            payload,
            dest_dir,
            &mut |dir| {
                let dest = dir.join(filename);
                let file = File::create(&dest).map_err(|e| {
                    UpdateError::io(format!("creating download file {}: {e}", dest.display()))
                })?;
                Ok((file, TempFileGuard::new(dest)))
            },
            on_phase,
        )?;
        Ok(guard.disarm())
    }

    #[inline(never)]
    fn fetch_verified_into(
        &self,
        payload: &Payload,
        dest_dir: &Path,
        create_file: &mut dyn FnMut(&Path) -> Result<(File, TempFileGuard), UpdateError>,
        on_phase: &mut dyn FnMut(StagePhase),
    ) -> Result<TempFileGuard, UpdateError> {
        let cancel_gen = self.cancellation_generation();
        self.check_cancelled(cancel_gen)?;
        fs::create_dir_all(dest_dir)
            .map_err(|e| UpdateError::io(format!("creating download dir: {e}")))?;
        let resp = self.get_download(&payload.url).map_err(UpdateError::from)?;
        self.check_cancelled(cancel_gen)?;
        if resp.status != 200 {
            return Err(UpdateError::io(format!(
                "payload download failed with HTTP status {}",
                resp.status
            )));
        }

        let (mut file, guard) = create_file(dest_dir)?;
        let reader = self.wrap_cancellable(resp.body, cancel_gen);
        let copy_res = copy_verified_with_digest(
            reader,
            &mut file,
            payload.size,
            payload.checksum,
            self.digest.as_ref(),
            |downloaded, total| {
                on_phase(StagePhase::Downloading {
                    downloaded,
                    total: Some(total),
                });
            },
        );
        self.check_cancelled(cancel_gen)?;
        copy_res?;
        file.sync_data()
            .map_err(|e| UpdateError::io(format!("syncing verified download: {e}")))?;
        drop(file);
        self.check_cancelled(cancel_gen)?;
        on_phase(StagePhase::Verifying);
        Ok(guard)
    }

    /// Exclusively creates a unique temporary file (`create_new(true)`, `0o600` on Unix) inside
    /// `dest_dir`, streams and verifies `payload` into it, and returns an RAII [`TempFileGuard`]
    /// that unlinks the file on any subsequent error, panic, or drop. When `resume_downloads` is
    /// enabled, downloads through the persistent `.part` file instead and removes it on drop.
    #[cfg(all(
        feature = "tar-zst",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    pub(crate) fn download_verified_temp_payload(
        &self,
        payload: &Payload,
        dest_dir: &Path,
        prefix: &str,
        mut on_phase: impl FnMut(StagePhase),
    ) -> Result<TempFileGuard, UpdateError> {
        self.download_verified_temp_payload_inner(payload, dest_dir, prefix, &mut on_phase)
    }

    #[cfg(all(
        feature = "tar-zst",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    #[inline(never)]
    fn download_verified_temp_payload_inner(
        &self,
        payload: &Payload,
        dest_dir: &Path,
        prefix: &str,
        on_phase: &mut dyn FnMut(StagePhase),
    ) -> Result<TempFileGuard, UpdateError> {
        if self.config.resume_downloads {
            let resume_dir = self
                .resolved_resume_dir()
                .unwrap_or_else(|| dest_dir.to_path_buf());
            let part_path = self.download_resumable_part(payload, &resume_dir, on_phase)?;
            return Ok(TempFileGuard::new(part_path));
        }
        self.fetch_verified_into(
            payload,
            dest_dir,
            &mut |dir| {
                let (file, path) = create_unique_temp_file(dir, prefix)?;
                Ok((file, TempFileGuard::new(path)))
            },
            on_phase,
        )
    }

    /// Downloads (or resumes) `payload` into a verified `.part` file inside `resume_dir`, then
    /// copies the verified bytes into `dest` and removes the `.part` file.
    #[cfg(target_os = "linux")]
    #[inline(never)]
    pub(crate) fn download_resumable_into(
        &self,
        payload: &Payload,
        fallback_dir: &Path,
        dest: &mut File,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), UpdateError> {
        let cancel_gen = self.cancellation_generation();
        let resume_dir = self
            .resolved_resume_dir()
            .unwrap_or_else(|| fallback_dir.to_path_buf());
        let part_path = self.download_resumable_part(payload, &resume_dir, &mut |phase| {
            if let StagePhase::Downloading { downloaded, total } = phase {
                on_progress(downloaded, total.unwrap_or(payload.size));
            }
        })?;
        let _guard = TempFileGuard::new(part_path.clone());
        self.check_cancelled(cancel_gen)?;
        let src = open_existing_regular(&part_path, false).map_err(|e| {
            UpdateError::io(format!(
                "opening verified download {}: {e}",
                part_path.display()
            ))
        })?;
        let mut reader = self.wrap_cancellable(src, cancel_gen);
        io::copy(&mut reader, dest).map_err(|e| {
            if self.is_cancelled(cancel_gen) {
                UpdateError::cancelled("update operation cancelled")
            } else {
                UpdateError::io(format!("copying verified payload: {e}"))
            }
        })?;
        self.check_cancelled(cancel_gen)?;
        Ok(())
    }

    /// Downloads `payload` into `resume_dir/rune-dl-<key>.part`, resuming any valid existing
    /// prefix with `Range` and `If-Range`, and verifies the exact byte count and full-file digest
    /// before returning the `.part` path (with `.part.meta` removed).
    #[inline(never)]
    pub(crate) fn download_resumable_part(
        &self,
        payload: &Payload,
        resume_dir: &Path,
        on_phase: &mut dyn FnMut(StagePhase),
    ) -> Result<PathBuf, UpdateError> {
        let cancel_gen = self.cancellation_generation();
        self.check_cancelled(cancel_gen)?;
        fs::create_dir_all(resume_dir)
            .map_err(|e| UpdateError::io(format!("creating download dir: {e}")))?;

        let key = part_key(payload, self.digest.as_ref());
        let part_path = resume_dir.join(format!("{PART_PREFIX}{key}{PART_SUFFIX}"));
        let meta_path = resume_dir.join(format!("{PART_PREFIX}{key}{META_SUFFIX}"));

        for attempt in 0..2u8 {
            self.check_cancelled(cancel_gen)?;
            let existing = if attempt == 0 && payload.size > 0 {
                self.inspect_existing_part(payload, &part_path, &meta_path, cancel_gen)?
            } else {
                ExistingPart::None
            };

            let partial = match existing {
                ExistingPart::AlreadyVerified => {
                    fs::remove_file(&meta_path).ok();
                    self.check_cancelled(cancel_gen)?;
                    on_phase(StagePhase::Downloading {
                        downloaded: payload.size,
                        total: Some(payload.size),
                    });
                    on_phase(StagePhase::Verifying);
                    return Ok(part_path);
                }
                ExistingPart::Partial {
                    file,
                    offset,
                    hasher,
                    validator,
                } => Some((file, offset, hasher, validator)),
                ExistingPart::None => None,
            };

            let mut req = self.download_request(&payload.url);
            if let Some((_, offset, _, ref validator)) = partial {
                req.headers
                    .push(("Range".to_owned(), format!("bytes={offset}-")));
                if let Some(v) = validator {
                    req.headers.push(("If-Range".to_owned(), v.clone()));
                }
            }

            let resp = self
                .send_download_request(self.transport.as_ref(), &req)
                .map_err(UpdateError::from)?;
            self.check_cancelled(cancel_gen)?;

            let (mut file, start_offset, hasher, resumed) = match partial {
                Some((mut file, offset, hasher, saved_validator)) => match resp.status {
                    206 => {
                        if !is_valid_partial_response(
                            &resp,
                            offset,
                            payload.size,
                            saved_validator.as_deref(),
                        ) {
                            drop(resp);
                            drop(file);
                            remove_part_files(&part_path, &meta_path);
                            if attempt == 0 {
                                continue;
                            }
                            return Err(UpdateError::verification(
                                "server returned mismatched Content-Range for resumed download",
                            ));
                        }
                        if saved_validator.is_none()
                            && let Some(v) = extract_if_range_validator(&resp)
                        {
                            write_validator(&meta_path, Some(&v));
                        }
                        file.seek(SeekFrom::Start(offset)).map_err(|e| {
                            UpdateError::io(format!(
                                "seeking partial download {}: {e}",
                                part_path.display()
                            ))
                        })?;
                        on_phase(StagePhase::Downloading {
                            downloaded: offset,
                            total: Some(payload.size),
                        });
                        (file, offset, hasher, true)
                    }
                    200 => {
                        drop(file);
                        let fresh =
                            open_fresh_part_with_meta(&part_path, &meta_path, &resp)?;
                        let hasher = for_checksum(self.digest.as_ref(), &payload.checksum)?;
                        (fresh, 0, hasher, false)
                    }
                    416 => {
                        drop(resp);
                        drop(file);
                        remove_part_files(&part_path, &meta_path);
                        if attempt == 0 {
                            continue;
                        }
                        return Err(UpdateError::io(
                            "payload download failed with HTTP status 416",
                        ));
                    }
                    status => {
                        return Err(UpdateError::io(format!(
                            "payload download failed with HTTP status {status}"
                        )));
                    }
                },
                None => {
                    if resp.status != 200 {
                        return Err(UpdateError::io(format!(
                            "payload download failed with HTTP status {}",
                            resp.status
                        )));
                    }
                    let fresh = open_fresh_part_with_meta(&part_path, &meta_path, &resp)?;
                    let hasher = for_checksum(self.digest.as_ref(), &payload.checksum)?;
                    (fresh, 0, hasher, false)
                }
            };

            let mut reader = self.wrap_cancellable(resp.body, cancel_gen);
            let outcome = stream_into_part(
                &mut reader,
                &mut file,
                start_offset,
                payload.size,
                payload.checksum,
                hasher,
                on_phase,
            );
            match outcome {
                StreamOutcome::Verified => {
                    self.check_cancelled(cancel_gen)?;
                    file.sync_data().map_err(|e| {
                        UpdateError::io(format!("syncing verified download: {e}"))
                    })?;
                    drop(file);
                    self.check_cancelled(cancel_gen)?;
                    fs::remove_file(&meta_path).ok();
                    on_phase(StagePhase::Verifying);
                    return Ok(part_path);
                }
                StreamOutcome::Interrupted(err) => {
                    file.flush().ok();
                    drop(file);
                    self.check_cancelled(cancel_gen)?;
                    return Err(err);
                }
                StreamOutcome::Disk(err) => {
                    drop(file);
                    self.check_cancelled(cancel_gen)?;
                    return Err(err);
                }
                StreamOutcome::Corrupt(err) => {
                    drop(file);
                    remove_part_files(&part_path, &meta_path);
                    self.check_cancelled(cancel_gen)?;
                    if resumed && attempt == 0 {
                        continue;
                    }
                    return Err(err);
                }
            }
        }

        Err(UpdateError::io(
            "payload download exceeded resume restart limit",
        ))
    }

    fn inspect_existing_part(
        &self,
        payload: &Payload,
        part_path: &Path,
        meta_path: &Path,
        cancel_gen: u64,
    ) -> Result<ExistingPart, UpdateError> {
        let mut file = match open_existing_regular(part_path, true) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ExistingPart::None),
            Err(_) => {
                remove_part_files(part_path, meta_path);
                return Ok(ExistingPart::None);
            }
        };
        let Ok(meta) = file.metadata() else {
            drop(file);
            remove_part_files(part_path, meta_path);
            return Ok(ExistingPart::None);
        };
        let len = meta.len();
        if len == 0 || len > payload.size {
            drop(file);
            remove_part_files(part_path, meta_path);
            return Ok(ExistingPart::None);
        }

        let mut hasher = for_checksum(self.digest.as_ref(), &payload.checksum)?;
        let mut buf = [0u8; IO_BUF_BYTES];
        let mut hashed = 0u64;
        while hashed < len {
            self.check_cancelled(cancel_gen)?;
            let want = (len - hashed).min(buf.len() as u64) as usize;
            match file.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    hashed += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    drop(file);
                    remove_part_files(part_path, meta_path);
                    return Ok(ExistingPart::None);
                }
            }
        }
        if hashed != len {
            drop(file);
            remove_part_files(part_path, meta_path);
            return Ok(ExistingPart::None);
        }

        if len == payload.size {
            let actual = hasher.finalize()?;
            if checksum_matches(&actual, &payload.checksum) {
                file.sync_data()
                    .map_err(|e| UpdateError::io(format!("syncing verified download: {e}")))?;
                return Ok(ExistingPart::AlreadyVerified);
            }
            drop(file);
            remove_part_files(part_path, meta_path);
            return Ok(ExistingPart::None);
        }

        let validator = read_validator(meta_path);
        Ok(ExistingPart::Partial {
            file,
            offset: len,
            hasher,
            validator,
        })
    }
}

fn stream_into_part(
    reader: &mut dyn Read,
    file: &mut File,
    mut written: u64,
    expected_size: u64,
    expected_checksum: Checksum,
    mut hasher: Box<dyn DigestHasher>,
    on_phase: &mut dyn FnMut(StagePhase),
) -> StreamOutcome {
    let mut buf = [0u8; IO_BUF_BYTES];
    while written < expected_size {
        let remaining = expected_size - written;
        let want = remaining.saturating_add(1).min(buf.len() as u64) as usize;
        let n = loop {
            match reader.read(&mut buf[..want]) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return StreamOutcome::Interrupted(UpdateError::io(e.to_string())),
            }
        };
        if n == 0 {
            return StreamOutcome::Interrupted(UpdateError::io(format!(
                "unexpected EOF after {written} of {expected_size} declared bytes"
            )));
        }
        if (n as u64) > remaining {
            return StreamOutcome::Corrupt(UpdateError::verification(format!(
                "response body exceeded declared size ({expected_size} bytes)"
            )));
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            file.set_len(written).ok();
            return StreamOutcome::Disk(UpdateError::io(format!("writing partial payload: {e}")));
        }
        hasher.update(&buf[..n]);
        written += n as u64;
        on_phase(StagePhase::Downloading {
            downloaded: written,
            total: Some(expected_size),
        });
    }

    // Probe for byte `expected_size + 1`: any trailing byte is an integrity violation.
    let mut probe = [0u8; 1];
    loop {
        match reader.read(&mut probe) {
            Ok(0) => break,
            Ok(_) => {
                return StreamOutcome::Corrupt(UpdateError::verification(format!(
                    "response body exceeded declared size ({expected_size} bytes)"
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return StreamOutcome::Interrupted(UpdateError::io(e.to_string())),
        }
    }

    let actual = match hasher.finalize() {
        Ok(cs) => cs,
        Err(e) => return StreamOutcome::Corrupt(e),
    };
    if !checksum_matches(&actual, &expected_checksum) {
        return StreamOutcome::Corrupt(UpdateError::verification(format!(
            "checksum mismatch (expected {})",
            expected_checksum.to_tagged_string()
        )));
    }
    StreamOutcome::Verified
}

fn checksum_matches(actual: &Checksum, expected: &Checksum) -> bool {
    match (actual, expected) {
        (Checksum::Sha256(a), Checksum::Sha256(b)) => ct_eq(a, b),
        (Checksum::Sha512(a), Checksum::Sha512(b)) => ct_eq(a, b),
        _ => false,
    }
}
