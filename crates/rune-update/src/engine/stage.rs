//! Unified zero-temp-file streaming staging pipeline on [`UpdateEngine`]:
//! staged-base delta chaining, running-install delta fallback, `.tar.zst` streaming unpack, and
//! Ed25519-verified secondary archive fallback.

#![forbid(unsafe_code)]

use std::path::Path;

use crate::feed::FeedCandidate;
use crate::model::{DeltaPatch, Payload, PayloadFormat, UpdateError, UpdateErrorKind};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

use super::UpdateEngine;

/// Previously staged bundle usable as a delta base for `v1 -> v2 -> v3` delta chaining.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeltaBase<'a> {
    pub sha256: &'a str,
    pub version: &'a str,
    pub root: &'a Path,
}

impl UpdateEngine {
    pub(crate) fn send_download_request(
        &self,
        transport: &dyn Transport,
        req: &HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        match self.config.effective_download_idle_timeout() {
            Some(idle) => transport.get_with_idle_timeout(req, Some(idle)),
            None => transport.get(req),
        }
    }

    pub(crate) fn get_download(&self, url: &str) -> Result<HttpResponse, TransportError> {
        self.get_download_with(self.transport.as_ref(), url)
    }

    pub(crate) fn get_download_with(
        &self,
        transport: &dyn Transport,
        url: &str,
    ) -> Result<HttpResponse, TransportError> {
        let req = self.download_request(url);
        self.send_download_request(transport, &req)
    }

    /// Orchestrates staging a verified [`FeedCandidate`] with three-tier fallback:
    /// 1. Delta patch chained from `staged_base` (if present, smaller than full payload, and
    ///    passing `verify_delta`).
    /// 2. Delta patch from `running_root` matching `installed_sha256_for(current_version)` or
    ///    `from_version == current_version` (passing `verify_delta`), falling back to the full
    ///    primary payload.
    /// 3. If the primary `PayloadFormat::TarZst` fails and `cand.fallback` is present, verifies
    ///    `cand.fallback`'s Ed25519 signature against `TrustPolicy` before retrying `stage_one`.
    pub fn stage_candidate<T>(
        &self,
        cand: &FeedCandidate,
        running_root: Option<&Path>,
        staged_base: Option<DeltaBase<'_>>,
        mut stage_one: impl FnMut(&Payload, Option<(&DeltaPatch, &Path)>) -> Result<T, UpdateError>,
    ) -> Result<T, UpdateError> {
        let mut out = None;
        self.stage_candidate_inner(cand, running_root, staged_base, &mut |payload, delta| {
            out = Some(stage_one(payload, delta)?);
            Ok(())
        })?;
        Ok(out.expect("stage_candidate_inner returns Ok only after stage_one succeeds"))
    }

    #[inline(never)]
    fn stage_candidate_inner(
        &self,
        cand: &FeedCandidate,
        running_root: Option<&Path>,
        staged_base: Option<DeltaBase<'_>>,
        stage_one: &mut dyn FnMut(&Payload, Option<(&DeltaPatch, &Path)>) -> Result<(), UpdateError>,
    ) -> Result<(), UpdateError> {
        let cancel_gen = self.cancellation_generation();
        self.check_cancelled(cancel_gen)?;
        let primary =
            cand.offer.payload.as_ref().ok_or_else(|| {
                UpdateError::format("update candidate has no downloadable payload")
            })?;
        self.prune_partials_for_candidate(cand);

        // Step 1: Delta chaining from an already-staged bundle.
        if let Some(base) = staged_base
            && let Some(patch) = primary.select_delta(Some(base.sha256), base.version)
            && self.verify_delta(cand, patch).is_ok()
        {
            match stage_one(primary, Some((patch, base.root))) {
                Ok(()) => {
                    self.check_cancelled(cancel_gen)?;
                    return Ok(());
                }
                Err(err) => {
                    if matches!(err.kind(), UpdateErrorKind::Cancelled(_))
                        || self.is_cancelled(cancel_gen)
                    {
                        return Err(UpdateError::cancelled("update operation cancelled"));
                    }
                    eprintln!(
                        "updater: staged-base delta from {} failed ({err}); continuing",
                        base.version
                    );
                }
            }
        }
        self.check_cancelled(cancel_gen)?;

        // Step 2: Delta from the currently running installation, then primary full archive.
        let installed_sha256 = self.store.load().ok().and_then(|d| {
            d.installed_sha256_for(&self.config.current_version)
                .map(str::to_owned)
        });
        if let Some(root) = running_root
            && let Some(patch) =
                primary.select_delta(installed_sha256.as_deref(), &self.config.current_version)
        {
            let same_as_staged = staged_base.is_some_and(|b| {
                b.root == root && b.sha256.eq_ignore_ascii_case(&patch.from_sha256)
            });
            if !same_as_staged && self.verify_delta(cand, patch).is_ok() {
                match stage_one(primary, Some((patch, root))) {
                    Ok(()) => {
                        self.check_cancelled(cancel_gen)?;
                        return Ok(());
                    }
                    Err(err) => {
                        if matches!(err.kind(), UpdateErrorKind::Cancelled(_))
                            || self.is_cancelled(cancel_gen)
                        {
                            return Err(UpdateError::cancelled("update operation cancelled"));
                        }
                        eprintln!(
                            "updater: running-install delta from {} failed ({err}); falling back to full archive",
                            self.config.current_version
                        );
                    }
                }
            }
        }
        self.check_cancelled(cancel_gen)?;

        match stage_one(primary, None) {
            Ok(()) => {
                self.check_cancelled(cancel_gen)?;
                Ok(())
            }
            Err(primary_err) => {
                if matches!(primary_err.kind(), UpdateErrorKind::Cancelled(_))
                    || self.is_cancelled(cancel_gen)
                {
                    return Err(UpdateError::cancelled("update operation cancelled"));
                }
                // Step 3: `.tar.zst` runtime fallback to Ed25519-verified `cand.fallback`.
                if primary.format == PayloadFormat::TarZst
                    && let Some(ref fallback) = cand.fallback
                {
                    let fallback_key = cand
                        .fallback_target_key
                        .as_deref()
                        .unwrap_or(&cand.target_key);
                    let fb_sha = fallback.checksum.to_hex();
                    if self
                        .store
                        .load()
                        .ok()
                        .is_some_and(|d| d.is_quarantined(&cand.offer.version, Some(&fb_sha)))
                    {
                        return Err(UpdateError::verification(format!(
                            "refusing quarantined fallback payload {} ({fallback_key}) after primary staging failure: {primary_err}",
                            cand.offer.version
                        )));
                    }
                    self.verify_fallback_payload(cand, fallback_key, fallback)?;
                    eprintln!(
                        "updater: primary .tar.zst staging failed ({primary_err}); retrying verified fallback target {fallback_key}"
                    );
                    stage_one(fallback, None)
                } else {
                    Err(primary_err)
                }
            }
        }
    }

    /// Streams a verified binary delta patch directly from HTTP into `out_dir` without writing a
    /// temporary patch file on disk.
    ///
    /// Emits `StageStep::Downloading { delta: true }` as network bytes stream in, transitions to
    /// `StageStep::Patching` once network bytes complete, enforces `from_sha256` + `to_sha256`
    /// inside `delta::apply_patch_reader_with`, and calls `verified.finish()?` before returning.
    #[cfg(all(
        feature = "delta",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    pub fn stream_and_apply_delta(
        &self,
        base_dir: &Path,
        patch: &DeltaPatch,
        out_dir: &Path,
        clone_file: Option<crate::delta::CloneFileFn<'_>>,
        report: crate::platform::Report<'_>,
    ) -> Result<crate::delta::ApplyStats, UpdateError> {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::platform::StageStep;
        use crate::transport::{VerifiedBodyReader, map_verified_io_err};

        let cancel_gen = self.cancellation_generation();
        self.check_cancelled(cancel_gen)?;
        let resp = self.get_download(&patch.url).map_err(UpdateError::from)?;
        self.check_cancelled(cancel_gen)?;
        if resp.status != 200 {
            return Err(UpdateError::io(format!(
                "delta patch download failed with HTTP status {}",
                resp.status
            )));
        }

        let download_done = AtomicBool::new(false);
        let body = self.wrap_cancellable(resp.body, cancel_gen);
        let digest = self.digest_provider().as_ref();
        let mut verified = VerifiedBodyReader::with_progress_and_digest(
            body,
            patch.size,
            patch.checksum,
            |done, tot| {
                report(StageStep::Downloading { delta: true }, done, tot);
                if tot > 0 && done >= tot {
                    download_done.store(true, Ordering::Release);
                }
            },
            digest,
        );

        let mut on_patch_progress = |written: u64, total: u64| {
            if download_done.load(Ordering::Acquire) {
                report(StageStep::Patching, written, total);
            }
        };

        let stats = crate::delta::apply_patch_reader_with_digest(
            base_dir,
            &mut verified,
            out_dir,
            Some(&patch.from_sha256),
            Some(&patch.to_sha256),
            crate::delta::ApplyHooks {
                on_progress: Some(&mut on_patch_progress),
                clone_file,
            },
            digest,
        )
        .map_err(|e| {
            if self.is_cancelled(cancel_gen) {
                UpdateError::cancelled("update operation cancelled")
            } else {
                UpdateError::verification(e)
            }
        })?;
        self.check_cancelled(cancel_gen)?;

        verified.finish().map_err(map_verified_io_err)?;
        report(StageStep::Patching, stats.total_bytes, stats.total_bytes);
        Ok(stats)
    }

    /// Streams a `.tar.zst` archive directly from HTTP into `out_dir` with zero temp files on
    /// disk (enforcing `verified.finish()?` before returning), or downloads a verified `.zip`
    /// payload and delegates extraction to `unpack_zip` before deleting the temporary archive.
    #[cfg(all(
        feature = "tar-zst",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    pub fn stream_or_unpack_archive(
        &self,
        payload: &Payload,
        out_dir: &Path,
        policy: crate::tar_zst::Policy<'_>,
        unpack_zip: impl FnOnce(&Path, &Path) -> Result<(), UpdateError>,
        report: crate::platform::Report<'_>,
    ) -> Result<(), UpdateError> {
        let mut unpack_zip = Some(unpack_zip);
        self.stream_or_unpack_archive_inner(
            payload,
            out_dir,
            policy,
            &mut |src, dst| unpack_zip.take().expect("unpack_zip called once")(src, dst),
            report,
        )
    }

    #[cfg(all(
        feature = "tar-zst",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    #[inline(never)]
    fn stream_or_unpack_archive_inner(
        &self,
        payload: &Payload,
        out_dir: &Path,
        policy: crate::tar_zst::Policy<'_>,
        unpack_zip: &mut dyn FnMut(&Path, &Path) -> Result<(), UpdateError>,
        report: crate::platform::Report<'_>,
    ) -> Result<(), UpdateError> {
        use crate::model::StagePhase;
        use crate::platform::StageStep;
        use crate::transport::{VerifiedBodyReader, map_verified_io_err};

        std::fs::create_dir_all(out_dir).map_err(|e| {
            UpdateError::io(format!("creating unpack dir {}: {e}", out_dir.display()))
        })?;
        match payload.format {
            PayloadFormat::TarZst if self.config.resume_downloads => {
                let cancel_gen = self.cancellation_generation();
                self.check_cancelled(cancel_gen)?;
                let fallback_dir = out_dir.parent().unwrap_or(out_dir);
                let resume_dir = self
                    .resolved_resume_dir()
                    .unwrap_or_else(|| fallback_dir.to_path_buf());
                let part_path =
                    self.download_resumable_part(payload, &resume_dir, &mut |phase| {
                        if let StagePhase::Downloading { downloaded, total } = phase {
                            report(
                                StageStep::Downloading { delta: false },
                                downloaded,
                                total.unwrap_or(payload.size),
                            );
                        }
                    })?;
                let _part_guard = super::resume::TempFileGuard::new(part_path.clone());
                self.check_cancelled(cancel_gen)?;
                let file = super::resume::open_existing_regular(&part_path, false).map_err(|e| {
                    UpdateError::io(format!(
                        "opening verified archive {}: {e}",
                        part_path.display()
                    ))
                })?;
                let mut reader = self.wrap_cancellable(file, cancel_gen);
                let mut on_unpack_progress = |read_bytes: u64| {
                    report(StageStep::Unpacking, read_bytes, payload.size);
                };
                let unpack_res = crate::tar_zst::unpack_reader_with(
                    &mut reader,
                    out_dir,
                    policy,
                    crate::tar_zst::Hooks {
                        on_progress: Some(&mut on_unpack_progress),
                        ..crate::tar_zst::Hooks::default()
                    },
                );
                self.check_cancelled(cancel_gen)?;
                unpack_res.map_err(|e| UpdateError::verification(e.to_string()))?;
                self.check_cancelled(cancel_gen)?;
                report(StageStep::Unpacking, payload.size, payload.size);
                Ok(())
            }
            PayloadFormat::TarZst => {
                use std::sync::atomic::{AtomicBool, Ordering};

                let cancel_gen = self.cancellation_generation();
                self.check_cancelled(cancel_gen)?;
                let resp = self.get_download(&payload.url).map_err(UpdateError::from)?;
                self.check_cancelled(cancel_gen)?;
                if resp.status != 200 {
                    return Err(UpdateError::io(format!(
                        "archive download failed with HTTP status {}",
                        resp.status
                    )));
                }
                let download_done = AtomicBool::new(false);
                let body = self.wrap_cancellable(resp.body, cancel_gen);
                let mut verified = VerifiedBodyReader::with_progress_and_digest(
                    body,
                    payload.size,
                    payload.checksum,
                    |done, total| {
                        report(StageStep::Downloading { delta: false }, done, total);
                        if total > 0 && done >= total {
                            download_done.store(true, Ordering::Release);
                        }
                    },
                    self.digest_provider().as_ref(),
                );
                let mut on_unpack_progress = |read_bytes: u64| {
                    if download_done.load(Ordering::Acquire) {
                        report(StageStep::Unpacking, read_bytes, payload.size);
                    }
                };
                let unpack_res = crate::tar_zst::unpack_reader_with(
                    &mut verified,
                    out_dir,
                    policy,
                    crate::tar_zst::Hooks {
                        on_progress: Some(&mut on_unpack_progress),
                        ..crate::tar_zst::Hooks::default()
                    },
                );
                self.check_cancelled(cancel_gen)?;
                let verify_res = verified.finish().map_err(map_verified_io_err);
                // Prefer surfacing verification/digest errors over downstream decode noise when
                // the wire stream itself was truncated, over-length, or bit-flipped.
                verify_res?;
                unpack_res.map_err(|e| UpdateError::verification(e.to_string()))?;
                self.check_cancelled(cancel_gen)?;
                report(StageStep::Unpacking, payload.size, payload.size);
                Ok(())
            }
            PayloadFormat::Zip => {
                let dl_dir = out_dir.parent().unwrap_or(out_dir);
                let zip_guard =
                    self.download_verified_temp_payload(payload, dl_dir, "zip-stage", |phase| {
                        if let StagePhase::Downloading { downloaded, total } = phase {
                            report(
                                StageStep::Downloading { delta: false },
                                downloaded,
                                total.unwrap_or(payload.size),
                            );
                        }
                    })?;
                report(StageStep::Unpacking, 0, 0);
                unpack_zip(zip_guard.path(), out_dir)
            }
            other => Err(UpdateError::unsupported(format!(
                "unsupported archive payload format for streaming unpack: {other:?}"
            ))),
        }
    }
}
