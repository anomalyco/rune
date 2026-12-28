//! Zero-temp streaming `.tar.zst` and binary delta staging, staged-base `DeltaBase` chaining,
//! `.zip` (`ditto`) fallback, and `staged-bundle.json` adoption for macOS `.app` bundles.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::engine::{DeltaBase, UpdateEngine};
use crate::feed::FeedCandidate;
use crate::model::{DeltaPatch, Payload, UpdateError};
use crate::platform::{Report, StageStep};

use super::{MacPlatform, Staged, bundle, receipt};

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

impl MacPlatform {
    /// Stages a local `.zip` archive directly (useful for local installers and tests).
    pub fn stage_local_zip(
        &self,
        version: &str,
        sha256: &str,
        zip_path: &Path,
    ) -> Result<(), String> {
        bundle::check_replaceable(&self.bundle.path, &self.config.app_name)?;
        let active_ch = self.active_feed_channel();
        let staged = self
            .stage_in_dir(version, sha256, Some(&active_ch), |_dir, unpacked| {
                bundle::unpack_zip(zip_path, unpacked).map_err(UpdateError::io)?;
                let app = bundle::find_app_bundle(unpacked).map_err(UpdateError::verification)?;
                self.verify_full_with_version(&app, version, self.check_gatekeeper())?;
                Ok(app)
            })
            .map_err(|e| e.to_string())?;
        self.install_staged_slot(staged);
        Ok(())
    }

    /// Attempts to adopt a verified `staged-bundle.json` already on disk for `(version, sha256)`.
    pub fn adopt_persisted_stage(&self, version: &str, sha256: &str) -> Result<bool, String> {
        let Some(r) = receipt::read_staged_receipt(&self.updates_dir) else {
            return Ok(false);
        };
        let active_ch = self.active_feed_channel();
        if !r.matches_channel(&active_ch) {
            return Ok(false);
        }
        let Some(ready_dir) = r.ready_dir(&self.updates_dir) else {
            receipt::clear_staged_receipt(&self.updates_dir);
            return Ok(false);
        };
        #[cfg(feature = "privileged-helper")]
        if self.uses_privileged_helper()
            && !ready_dir.join(super::privileged::ARCHIVE_FILE_NAME).is_file()
        {
            return Ok(false);
        }
        let verified_app = bundle::find_app_bundle(&ready_dir.join("unpacked"))
            .ok()
            .filter(|app| {
                receipt::file_id(&app.join(&self.exe_rel)) == Some((r.exe_dev, r.exe_ino))
                    && bundle::verify_bundle(
                        app,
                        &self.bundle.id,
                        &self.config.trust.mac_team,
                        self.check_gatekeeper(),
                    )
                    .is_ok()
                    && bundle::bundle_info_with_key(app, &self.mac_config.version_key)
                        .is_ok_and(|info| info.version == r.version)
            });
        match verified_app {
            Some(app) if r.version == version && r.sha256 == sha256 => {
                let meta = receipt::ensure_private_dir(&ready_dir)
                    .ok()
                    .and_then(|()| receipt::staged_meta(&app, &app.join(&self.exe_rel)))
                    .or_else(|| r.meta());
                if self.config.prewarm {
                    let (warm_app, warm_exe_rel, extras) = (
                        app.clone(),
                        self.exe_rel.clone(),
                        self.config.extra_warm_binaries.clone(),
                    );
                    std::thread::Builder::new()
                        .name("updater-adopt-warm".into())
                        .spawn(move || {
                            bundle::warm_staged_bundle(&warm_app, &warm_exe_rel, &extras)
                        })
                        .ok();
                }
                self.install_staged_slot(Staged {
                    version: version.to_owned(),
                    dir: ready_dir,
                    app,
                    sha256: r.sha256,
                    meta,
                    channel: r.channel,
                });
                Ok(true)
            }
            Some(_) => Ok(false),
            None => {
                receipt::clear_staged_receipt(&self.updates_dir);
                std::fs::remove_dir_all(&ready_dir).ok();
                Ok(false)
            }
        }
    }

    pub(super) fn discard_mismatched_stage(&self, previous: &str, next: &str) {
        let switched = previous.trim() != next.trim();
        let prev = self.staged.lock().ok().and_then(|mut slot| {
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
            std::fs::remove_dir_all(&st.dir).ok();
        }
        if let Some(r) = receipt::read_staged_receipt(&self.updates_dir)
            && (switched || !r.matches_channel(next))
        {
            receipt::clear_staged_receipt(&self.updates_dir);
            if let Some(dir) = r.ready_dir(&self.updates_dir) {
                std::fs::remove_dir_all(&dir).ok();
            }
        }
    }

    pub(super) fn install_staged_slot(&self, staged: Staged) {
        let keep_dir = staged.dir.clone();
        let stage_root = keep_dir.parent().map(Path::to_path_buf);
        let prev = self
            .staged
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(staged));
        if let Some(prev) = prev
            && prev.dir != keep_dir
        {
            std::fs::remove_dir_all(prev.dir).ok();
        }
        receipt::sweep_old_stages(&self.updates_dir, &self.updates_dir);
        if let Some(root) = stage_root
            && !receipt::same_dir(&root, &self.updates_dir)
        {
            receipt::sweep_old_stages(&root, &self.updates_dir);
        }
    }

    pub(super) fn stage_candidate_impl(
        &self,
        engine: &UpdateEngine,
        cand: &FeedCandidate,
        report: Report<'_>,
    ) -> Result<(), String> {
        let payload = cand
            .offer
            .payload
            .as_ref()
            .ok_or_else(|| "Update offer has no downloadable payload".to_owned())?;
        let target_sha = payload.checksum.to_hex();
        let verified_fallback_sha = || -> Option<String> {
            let fb = cand.fallback.as_ref()?;
            let fallback_key = cand
                .fallback_target_key
                .as_deref()
                .unwrap_or(&cand.target_key);
            engine
                .verify_fallback_payload(cand, fallback_key, fb)
                .ok()
                .map(|()| fb.checksum.to_hex())
        };

        let is_quarantined_sha = |sha: &str| {
            self.store
                .load()
                .ok()
                .is_some_and(|d| d.is_quarantined(&cand.offer.version, Some(sha)))
        };
        let active_ch = self.active_feed_channel();
        if let Ok(slot) = self.staged.lock()
            && let Some(st) = slot.as_ref()
            && st.version == cand.offer.version
            && st.channel.as_deref().is_none_or(|ch| ch == active_ch)
            && st.app.exists()
        {
            let primary_hit = st.sha256.eq_ignore_ascii_case(&target_sha);
            let fallback_hit = !primary_hit
                && !is_quarantined_sha(&st.sha256)
                && verified_fallback_sha().is_some_and(|fb| st.sha256.eq_ignore_ascii_case(&fb));
            if primary_hit || fallback_hit {
                return Ok(());
            }
        }
        if target_sha.len() == 64 && self.adopt_persisted_stage(&cand.offer.version, &target_sha)? {
            return Ok(());
        }
        if let Some(fb_sha) = verified_fallback_sha()
            && fb_sha.len() == 64
            && !is_quarantined_sha(&fb_sha)
            && self.adopt_persisted_stage(&cand.offer.version, &fb_sha)?
        {
            return Ok(());
        }
        let use_privileged = match bundle::check_replaceable_reason(&self.bundle.path, &self.config.app_name) {
            Ok(()) => false,
            Err(ref why) if self.can_use_privileged_for(why) => true,
            Err(why) => return Err(why.to_string()),
        };

        let staged_base = if use_privileged { None } else { self.current_delta_base() };
        let delta_base = staged_base.as_ref().map(|(sha, ver, root)| DeltaBase {
            sha256: sha.as_str(),
            version: ver.as_str(),
            root: root.as_path(),
        });
        let installed_base = (!use_privileged).then_some(self.bundle.path.as_path());
        let staged = engine
            .stage_candidate(
                cand,
                installed_base,
                delta_base,
                |used_payload, delta| {
                    self.stage_one_payload(engine, cand, used_payload, delta, use_privileged, report)
                },
            )
            .map_err(|e| {
                self.last_stage_allows_fallback.store(
                    crate::platform::stage_error_allows_fallback(&e),
                    Ordering::Release,
                );
                e.to_string()
            })?;
        self.install_staged_slot(staged);
        Ok(())
    }

    fn current_delta_base(&self) -> Option<(String, String, PathBuf)> {
        if let Ok(slot) = self.staged.lock()
            && let Some(prev) = slot.as_ref()
            && prev.sha256.len() == 64
            && prev.app.is_dir()
        {
            return Some((prev.sha256.clone(), prev.version.clone(), prev.app.clone()));
        }
        let r = receipt::read_staged_receipt(&self.updates_dir)?;
        let ready_dir = r.ready_dir(&self.updates_dir)?;
        let app = bundle::find_app_bundle(&ready_dir.join("unpacked")).ok()?;
        (receipt::file_id(&app.join(&self.exe_rel)) == Some((r.exe_dev, r.exe_ino)))
            .then_some((r.sha256, r.version, app))
    }

    fn stage_one_payload(
        &self,
        engine: &UpdateEngine,
        cand: &FeedCandidate,
        used_payload: &Payload,
        delta: Option<(&DeltaPatch, &Path)>,
        use_privileged: bool,
        report: Report<'_>,
    ) -> Result<Staged, UpdateError> {
        let used_sha = used_payload.checksum.to_hex();
        let stage_ch = if cand.channel.trim().is_empty() {
            self.active_feed_channel()
        } else {
            cand.channel.clone()
        };
        self.stage_in_dir(&cand.offer.version, &used_sha, Some(&stage_ch), |dir, unpacked| {
            let _ = (dir, use_privileged);
            #[cfg(feature = "privileged-helper")]
            if use_privileged {
                let app = super::privileged::stage_privileged_archive(
                    engine, cand, used_payload, dir, unpacked, report,
                )?;
                report(StageStep::Verifying, 0, 0);
                self.verify_full_with_version(&app, &cand.offer.version, self.check_gatekeeper())?;
                return Ok(app);
            }
            let app = if let Some((patch, base_root)) = delta {
                #[cfg(feature = "delta")]
                {
                    let app_name = self
                        .bundle
                        .path
                        .file_name()
                        .ok_or_else(|| UpdateError::io("running app bundle has no name"))?;
                    let app = unpacked.join(app_name);
                    let clone_hook: crate::delta::CloneFileFn<'_> =
                        &super::clone::try_clone_regular_file;
                    engine.stream_and_apply_delta(
                        base_root,
                        patch,
                        &app,
                        Some(clone_hook),
                        report,
                    )?;
                    app
                }
                #[cfg(not(feature = "delta"))]
                {
                    let _ = (patch, base_root);
                    return Err(UpdateError::unsupported(
                        "delta patching is disabled in this build",
                    ));
                }
            } else {
                #[cfg(feature = "tar-zst")]
                {
                    let policy = crate::tar_zst::Policy {
                        symlinks: true,
                        portable_names: false,
                        ..crate::tar_zst::Policy::default()
                    };
                    engine.stream_or_unpack_archive(
                        used_payload,
                        unpacked,
                        policy,
                        |zip_path, out| bundle::unpack_zip(zip_path, out).map_err(UpdateError::io),
                        report,
                    )?;
                }
                #[cfg(not(feature = "tar-zst"))]
                {
                    use crate::model::{PayloadFormat, StagePhase};

                    if used_payload.format != PayloadFormat::Zip {
                        return Err(UpdateError::unsupported(
                            "tar.zst unpacking is disabled in this build",
                        ));
                    }
                    let archive = engine.download_verified_payload(
                        used_payload,
                        dir,
                        "update.zip",
                        |ph| {
                            if let StagePhase::Downloading { downloaded, total } = ph {
                                report(
                                    StageStep::Downloading { delta: false },
                                    downloaded,
                                    total.unwrap_or(used_payload.size),
                                );
                            }
                        },
                    )?;
                    report(StageStep::Unpacking, 0, 0);
                    let res = bundle::unpack_zip(&archive, unpacked).map_err(UpdateError::io);
                    std::fs::remove_file(&archive).ok();
                    res?;
                }
                bundle::find_app_bundle(unpacked).map_err(UpdateError::verification)?
            };
            report(StageStep::Verifying, 0, 0);
            self.verify_full_with_version(&app, &cand.offer.version, self.check_gatekeeper())?;
            Ok(app)
        })
    }

    fn stage_in_dir(
        &self,
        version: &str,
        sha256: &str,
        channel: Option<&str>,
        build: impl FnOnce(&Path, &Path) -> Result<PathBuf, UpdateError>,
    ) -> Result<Staged, UpdateError> {
        let cancel_gen = self.engine.as_ref().map(|e| e.cancellation_generation());
        let root = self.stage_root();
        std::fs::create_dir_all(&root)
            .map_err(|e| UpdateError::io(format!("could not create update dir: {e}")))?;
        let pid = std::process::id();
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("stage-{pid}-{seq}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir)
            .map_err(|e| UpdateError::io(format!("could not create stage dir: {e}")))?;
        receipt::ensure_private_dir(&dir).map_err(UpdateError::io)?;
        let ready_name = format!("ready-{sha256}-{pid}-{seq}");
        let ready_dir = root.join(&ready_name);
        let mut promoted = false;
        let result = (|| -> Result<Staged, UpdateError> {
            let unpacked = dir.join("unpacked");
            std::fs::create_dir_all(&unpacked)
                .map_err(|e| UpdateError::io(format!("could not create unpack dir: {e}")))?;
            let app = build(&dir, &unpacked)?;
            if self.config.prewarm {
                bundle::warm_staged_bundle(&app, &self.exe_rel, &self.config.extra_warm_binaries);
            }
            let app_rel = app
                .strip_prefix(&dir)
                .map_err(|_| {
                    UpdateError::verification("staged app bundle escaped stage directory")
                })?
                .to_path_buf();
            if let (Some(engine), Some(expected_gen)) = (self.engine.as_ref(), cancel_gen) {
                engine.check_cancelled(expected_gen)?;
            }
            if std::fs::symlink_metadata(&ready_dir).is_ok() {
                return Err(UpdateError::io(format!(
                    "could not promote staged bundle: {} already exists",
                    ready_dir.display()
                )));
            }
            std::fs::rename(&dir, &ready_dir)
                .map_err(|e| UpdateError::io(format!("could not promote staged bundle: {e}")))?;
            promoted = true;
            receipt::ensure_private_dir(&ready_dir).map_err(UpdateError::io)?;
            let ready_app = ready_dir.join(app_rel);
            let meta = receipt::staged_meta(&ready_app, &ready_app.join(&self.exe_rel))
                .ok_or_else(|| {
                    UpdateError::io(format!(
                        "could not inspect staged bundle {}",
                        ready_app.display()
                    ))
                })?;
            receipt::write_staged_receipt_with_channel(
                &self.updates_dir,
                &root,
                &ready_name,
                meta,
                version,
                sha256,
                channel,
            )
            .map_err(UpdateError::io)?;
            Ok(Staged {
                version: version.to_owned(),
                dir: ready_dir.clone(),
                app: ready_app,
                sha256: sha256.to_owned(),
                meta: Some(meta),
                channel: channel
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        })();
        if result.is_err() {
            std::fs::remove_dir_all(if promoted { &ready_dir } else { &dir }).ok();
        }
        result
    }
}
