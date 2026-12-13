//! Streaming payload staging helpers for [`WindowsPlatform`]: zero-temp-file `.tar.zst` and binary
//! delta staging via [`crate::engine::UpdateEngine`], `.zip` extraction via `System32\tar.exe`,
//! `DeltaBase` chaining, and staged receipt finalization.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::feed::FeedCandidate;
use crate::model::{DeltaPatch, Payload, PayloadFormat, UpdateError};
use crate::platform::{Report, StageStep};

use super::{SEQ, Staged, WindowsPlatform, beside, bundle, first_start, flush, plain, receipt};

struct DirCleanupGuard(PathBuf);

impl Drop for DirCleanupGuard {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

impl WindowsPlatform {
    pub(super) fn current_delta_base(&self) -> Option<(String, String, PathBuf)> {
        if let Some(st) = self.staged.lock().ok().and_then(|s| s.clone())
            && st.dir.is_dir()
        {
            return Some((st.sha256, st.version, st.dir));
        }
        let r = receipt::staged(self.store.as_ref())?;
        let path = r.staged_path(&self.root);
        bundle::matches_id_for_version(
            &path,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &r.bundle,
            &r.version,
        )
        .then_some((r.sha256, r.version, path))
    }

    pub(super) fn stage_one(
        &self,
        cand: &FeedCandidate,
        payload: &Payload,
        delta: Option<(&DeltaPatch, &Path)>,
        report: Report<'_>,
    ) -> Result<Staged, UpdateError> {
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let unpack = beside(&self.root, &format!("staging-{pid}-{seq}"));
        let _unpack_guard = DirCleanupGuard(unpack.clone());
        std::fs::create_dir_all(&unpack)
            .map_err(|e| UpdateError::io(format!("could not create unpack dir: {e}")))?;

        let target_sha = payload.checksum.to_hex();
        let app = if let Some((patch, base_dir)) = delta {
            #[cfg(feature = "delta")]
            {
                self.engine
                    .stream_and_apply_delta(base_dir, patch, &unpack, None, report)?;
                report(StageStep::Verifying, 0, 0);
                self.verify_dir(&unpack)
                    .map_err(UpdateError::verification)?;
                let allow_any_channel = matches!(
                    self.config.trust.windows_publisher,
                    crate::trust::WindowsPublisherPolicy::Disabled
                );
                bundle::verify_version_banner_with_options(
                    &unpack.join(&self.exe_name),
                    &self.config.app_slug,
                    &self.config.app_name,
                    &cand.offer.version,
                    self.config.build_channel,
                    allow_any_channel,
                )
                .map_err(UpdateError::verification)?;
                unpack.clone()
            }
            #[cfg(not(feature = "delta"))]
            {
                let _ = (patch, base_dir);
                return Err(UpdateError::unsupported(
                    "binary delta support is disabled in this build",
                ));
            }
        } else {
            self.unpack_full_payload(payload, &unpack, pid, seq, report)?;
            let app = bundle::locate(&unpack, &self.exe_name).map_err(UpdateError::verification)?;
            report(StageStep::Verifying, 0, 0);
            self.verify_dir(&app).map_err(UpdateError::verification)?;
            app
        };

        let dest = beside(&self.root, &format!("ready-{target_sha}-{pid}-{seq}"));
        if std::fs::symlink_metadata(&dest).is_ok() {
            return Err(UpdateError::io(format!(
                "could not stage the update: {} already exists",
                dest.display()
            )));
        }
        std::fs::rename(&app, &dest)
            .map_err(|e| UpdateError::io(format!("could not stage the update: {e}")))?;
        if let Err(e) = receipt::stage(
            &self.root,
            &dest,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &cand.offer.version,
            &target_sha,
            self.store.as_ref(),
        ) {
            plain::retire_retrying(&dest, Some(&self.exe_name)).ok();
            return Err(UpdateError::io(e));
        }
        flush(&dest);
        if self.config.prewarm {
            first_start(&dest.join(&self.exe_name));
        }
        Ok(Staged {
            version: cand.offer.version.clone(),
            sha256: target_sha,
            dir: dest,
        })
    }

    fn unpack_full_payload(
        &self,
        payload: &Payload,
        unpack: &Path,
        pid: u32,
        seq: u64,
        report: Report<'_>,
    ) -> Result<(), UpdateError> {
        match payload.format {
            #[cfg(feature = "tar-zst")]
            PayloadFormat::TarZst | PayloadFormat::Zip => self.engine.stream_or_unpack_archive(
                payload,
                unpack,
                crate::tar_zst::Policy::default(),
                |zip, into| bundle::unpack_zip(zip, into).map_err(UpdateError::io),
                report,
            ),
            #[cfg(not(feature = "tar-zst"))]
            PayloadFormat::Zip => {
                let dl = self.updates_dir.join(format!("download-{pid}-{seq}"));
                let _dl_guard = DirCleanupGuard(dl.clone());
                let archive =
                    self.engine
                        .download_verified_payload(payload, &dl, "update.zip", |phase| {
                            if let crate::model::StagePhase::Downloading { downloaded, total } =
                                phase
                            {
                                report(
                                    StageStep::Downloading { delta: false },
                                    downloaded,
                                    total.unwrap_or(payload.size),
                                );
                            }
                        })?;
                report(StageStep::Unpacking, 0, 0);
                bundle::unpack_zip(&archive, unpack).map_err(UpdateError::io)
            }
            PayloadFormat::RawBinary => {
                let dl = self.updates_dir.join(format!("download-{pid}-{seq}"));
                let _dl_guard = DirCleanupGuard(dl.clone());
                let archive = self.engine.download_verified_payload(
                    payload,
                    &dl,
                    "payload.bin",
                    |phase| {
                        if let crate::model::StagePhase::Downloading { downloaded, total } = phase {
                            report(
                                StageStep::Downloading { delta: false },
                                downloaded,
                                total.unwrap_or(payload.size),
                            );
                        }
                    },
                )?;
                report(StageStep::Unpacking, 0, 0);
                std::fs::copy(&archive, unpack.join(&self.exe_name))
                    .map(|_| ())
                    .map_err(|e| UpdateError::io(format!("could not place raw binary: {e}")))
            }
            other => Err(UpdateError::unsupported(format!(
                "unsupported Windows payload format: {other:?}"
            ))),
        }
    }
}
