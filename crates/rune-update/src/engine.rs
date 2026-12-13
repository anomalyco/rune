//! High-level feed check, cryptographic trust verification, and verified payload download engine.

#![forbid(unsafe_code)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::UpdaterConfig;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome, ManifestCache};
use crate::model::{DeltaPatch, Payload, StagePhase, TargetPlatform, UpdateError};
use crate::store::UpdateStore;
use crate::transport::{HttpRequest, Transport, copy_verified};
use crate::trust::{PatchSigningMeta, TargetSigningMeta};

/// Coordinates feed checks, Ed25519 + monotonic-sequence validation, and streaming verified
/// payload downloads without owning any UI or OS-specific bundle layout logic.
pub struct UpdateEngine {
    config: UpdaterConfig,
    feed: Arc<dyn Feed>,
    transport: Arc<dyn Transport>,
    store: Arc<dyn UpdateStore>,
    cache: ManifestCache,
}

impl UpdateEngine {
    pub fn new(
        config: UpdaterConfig,
        feed: Arc<dyn Feed>,
        transport: Arc<dyn Transport>,
        store: Arc<dyn UpdateStore>,
    ) -> Self {
        Self {
            config,
            feed,
            transport,
            store,
            cache: ManifestCache::new(),
        }
    }

    pub fn config(&self) -> &UpdaterConfig {
        &self.config
    }

    pub fn cache(&self) -> &ManifestCache {
        &self.cache
    }

    /// Queries the configured [`Feed`] and validates any returned payload against
    /// [`crate::trust::TrustPolicy`] (Ed25519 signatures + monotonic `sequence`).
    pub fn check_feed(
        &self,
        platform: TargetPlatform,
        preferred_targets: &[&str],
    ) -> Result<FeedOutcome, UpdateError> {
        let store_data = self.store.load().unwrap_or_default();
        let rollout_bucket = store_data.rollout_bucket.unwrap_or(0);
        let installed_sha256 = store_data
            .installed_release
            .as_ref()
            .map(|r| r.sha256.as_str());

        let ctx = CheckCtx {
            transport: self.transport.as_ref(),
            platform,
            current_version: &self.config.current_version,
            installed_sha256,
            build_channel: self.config.build_channel,
            feed_channel: &self.config.feed_channel,
            rollout_bucket,
            preferred_targets,
            cache: Some(&self.cache),
        };

        let outcome = self.feed.check(&ctx)?;
        if let FeedOutcome::Available(ref cand) = outcome {
            self.verify_candidate(cand, store_data.last_sequence.as_ref())?;
        }
        Ok(outcome)
    }

    /// Verifies a candidate's target signature and monotonic `sequence` against `TrustPolicy`,
    /// persisting the new sequence high-water mark only *after* cryptographic verification passes.
    pub fn verify_candidate(
        &self,
        cand: &FeedCandidate,
        prev_seq: Option<&crate::trust::SequenceState>,
    ) -> Result<(), UpdateError> {
        let Some(ref payload) = cand.offer.payload else {
            return Ok(());
        };
        let meta = TargetSigningMeta {
            app: &cand.app,
            artifact: &cand.artifact,
            channel: &cand.channel,
            sequence: cand.offer.sequence.unwrap_or(0),
            version: &cand.offer.version,
            target_key: &cand.target_key,
            size: payload.size,
            checksum: payload.checksum,
        };
        let next_seq =
            self.config
                .trust
                .verify_target(meta, payload.signature.as_deref(), prev_seq)?;

        if let Some(seq_state) = next_seq {
            let mut data = self.store.load().unwrap_or_default();
            data.last_sequence = Some(seq_state);
            self.store.save(&data)?;
        }
        Ok(())
    }

    /// Verifies a delta patch's 11-field Ed25519 signature against `TrustPolicy`.
    pub fn verify_delta(
        &self,
        cand: &FeedCandidate,
        patch: &DeltaPatch,
    ) -> Result<(), UpdateError> {
        let meta = PatchSigningMeta {
            app: &cand.app,
            artifact: &cand.artifact,
            channel: &cand.channel,
            sequence: cand.offer.sequence.unwrap_or(0),
            version: &cand.offer.version,
            target_key: &cand.target_key,
            patch_format: patch.format,
            from_sha256: &patch.from_sha256,
            target_sha256: &patch.to_sha256,
            patch_size: patch.size,
            patch_checksum: patch.checksum,
        };
        self.config
            .trust
            .verify_patch(meta, patch.signature.as_deref())
    }

    /// Downloads `payload` to a fresh non-executable file inside `dest_dir`, enforcing exact byte
    /// count and streaming cryptographic digest verification BEFORE returning the file path.
    /// Deletes the partial file on any transport, size, or checksum failure.
    pub fn download_verified_payload(
        &self,
        payload: &Payload,
        dest_dir: &Path,
        filename: &str,
        mut on_phase: impl FnMut(StagePhase),
    ) -> Result<PathBuf, UpdateError> {
        std::fs::create_dir_all(dest_dir)
            .map_err(|e| UpdateError::io(format!("creating download dir: {e}")))?;
        let dest = dest_dir.join(filename);
        let resp = self
            .transport
            .get(&HttpRequest {
                url: payload.url.clone(),
                headers: Vec::new(),
                timeout: None,
            })
            .map_err(UpdateError::from)?;
        if resp.status != 200 {
            return Err(UpdateError::io(format!(
                "payload download failed with HTTP status {}",
                resp.status
            )));
        }

        let mut file = File::create(&dest).map_err(|e| {
            UpdateError::io(format!("creating download file {}: {e}", dest.display()))
        })?;

        let res = copy_verified(
            resp.body,
            &mut file,
            payload.size,
            payload.checksum,
            |downloaded, total| {
                on_phase(StagePhase::Downloading {
                    downloaded,
                    total: Some(total),
                });
            },
        );

        match res {
            Ok(_) => {
                file.sync_data()
                    .map_err(|e| UpdateError::io(format!("syncing verified download: {e}")))?;
                on_phase(StagePhase::Verifying);
                Ok(dest)
            }
            Err(err) => {
                drop(file);
                std::fs::remove_file(&dest).ok();
                Err(err)
            }
        }
    }
}
