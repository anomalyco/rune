//! High-level feed check, cryptographic trust verification, verified payload download, and
//! zero-temp-file streaming staging engine.

#![forbid(unsafe_code)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::{DEFAULT_DOWNLOAD_TIMEOUT, DEFAULT_MANIFEST_TIMEOUT, UpdaterConfig};
use crate::feed::{
    ChannelSwitch, CheckCtx, Feed, FeedCandidate, FeedOutcome, ManifestCache, VersionPolicy,
};
use crate::model::{
    DeltaPatch, InstallKind, LinuxPkgKind, Payload, StagePhase, TargetArch, TargetOs,
    TargetPlatform, UpdateError,
};
use crate::store::{StoreData, UpdateStore};
use crate::crypto::{
    DigestProvider, Ed25519Verifier, SignatureVerifier, SigningKeySet, default_digest_provider,
};
use crate::transport::{
    HttpRequest, HttpResponse, Transport, TransportError, copy_verified_with_digest,
};
use crate::trust::{PatchSigningMeta, TargetSigningMeta};

pub mod stage;

pub use stage::DeltaBase;

/// Default timeout for release manifest HTTP checks (60 seconds).
pub const MANIFEST_TIMEOUT: Duration = DEFAULT_MANIFEST_TIMEOUT;

/// Default timeout for full or delta payload streaming downloads (1 hour).
pub const DOWNLOAD_TIMEOUT: Duration = DEFAULT_DOWNLOAD_TIMEOUT;

/// Internal transport adapter ensuring every feed request carries the configured `User-Agent` and
/// manifest timeout without altering caller-supplied headers.
struct ConfiguredTransport<'a> {
    inner: &'a dyn Transport,
    user_agent: String,
    default_timeout: Duration,
}

impl Transport for ConfiguredTransport<'_> {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut headers = req.headers.clone();
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        {
            headers.push(("User-Agent".to_owned(), self.user_agent.clone()));
        }
        let configured = HttpRequest {
            url: req.url.clone(),
            headers,
            timeout: Some(req.timeout.unwrap_or(self.default_timeout)),
        };
        self.inner.get(&configured)
    }
}

struct ActiveFeed {
    channel: String,
    feed: Arc<dyn Feed>,
    switch_policy: Option<VersionPolicy>,
}

/// Reader wrapper aborting in-flight streaming reads as soon as `cancel_gen` advances past
/// `expected_gen`.
pub(crate) struct CancelReader<R> {
    inner: R,
    cancel_gen: Arc<AtomicU64>,
    expected_gen: u64,
}

impl<R: std::io::Read> std::io::Read for CancelReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel_gen.load(Ordering::Acquire) != self.expected_gen {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "update operation cancelled",
            ));
        }
        self.inner.read(buf)
    }
}

/// Coordinates feed checks, Ed25519 + monotonic-sequence validation, and streaming verified
/// payload downloads/staging without owning any UI or OS-specific bundle layout logic.
pub struct UpdateEngine {
    config: UpdaterConfig,
    active: RwLock<ActiveFeed>,
    cancel_gen: Arc<AtomicU64>,
    transport: Arc<dyn Transport>,
    store: Arc<dyn UpdateStore>,
    cache: ManifestCache,
    verifier: Arc<dyn SignatureVerifier>,
    signing_keys: Option<SigningKeySet>,
    digest: Arc<dyn DigestProvider>,
}

impl UpdateEngine {
    pub fn new(
        config: UpdaterConfig,
        feed: Arc<dyn Feed>,
        transport: Arc<dyn Transport>,
        store: Arc<dyn UpdateStore>,
    ) -> Self {
        // Eagerly migrate legacy top-level `last_sequence` into `sequences_by_channel` for the
        // startup channel so switching channels and hitting `UpToDate` before restart never causes
        // the new channel to inherit the old channel's high-water mark.
        store.modify(&mut |data| data.seed_legacy_sequence(&config.feed_channel)).ok();
        let verifier: Arc<dyn SignatureVerifier> = Arc::new(Ed25519Verifier);
        let active = RwLock::new(ActiveFeed {
            channel: config.feed_channel.clone(),
            feed,
            switch_policy: None,
        });
        Self {
            config,
            active,
            cancel_gen: Arc::new(AtomicU64::new(0)),
            transport,
            store,
            cache: ManifestCache::new(),
            verifier,
            signing_keys: None,
            digest: default_digest_provider(),
        }
    }

    /// Replaces the default [`Ed25519Verifier`] while keeping [`crate::trust::TrustPolicy`] mode,
    /// active-key/revocation filtering, 1-of-N threshold, and monotonic-sequence checks in the
    /// engine. RFC 8032 Ed25519's internal SHA-512 hash is intrinsic to `Ed25519Verifier`, so
    /// OS/FIPS manifest verification must replace `SignatureVerifier` here.
    pub fn with_signature_verifier(mut self, verifier: Arc<dyn SignatureVerifier>) -> Self {
        self.verifier = verifier; self
    }
    /// Installs a sidecar [`SigningKeySet`] for revocation filtering before calling `verifier`
    /// (when unset, `TrustPolicy::ed25519_public_keys` is resolved instead).
    pub fn with_signing_keys(mut self, keys: SigningKeySet) -> Self {
        self.signing_keys = Some(keys); self
    }
    /// Replaces the default SHA-256/SHA-512 [`DigestProvider`] for payload, artifact, delta, and
    /// rollout-bucket hashing (does not replace `Ed25519Verifier`'s internal RFC 8032 SHA-512).
    pub fn with_digest_provider(mut self, digest: Arc<dyn DigestProvider>) -> Self {
        self.digest = digest; self
    }
    pub fn signature_verifier(&self) -> &Arc<dyn SignatureVerifier> { &self.verifier }
    pub fn signing_keys(&self) -> Option<&SigningKeySet> { self.signing_keys.as_ref() }
    pub fn digest_provider(&self) -> &Arc<dyn DigestProvider> { &self.digest }

    pub fn config(&self) -> &UpdaterConfig {
        &self.config
    }

    pub fn cache(&self) -> &ManifestCache {
        &self.cache
    }

    /// Returns the shared [`UpdateStore`] handle owned by this engine so platform backends can
    /// persist installed-release digests and receipts in the same store.
    pub fn store(&self) -> &Arc<dyn UpdateStore> {
        &self.store
    }

    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    /// Returns the currently active feed handle.
    pub fn feed(&self) -> Arc<dyn Feed> {
        self.active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .feed
            .clone()
    }

    /// Returns the currently active feed channel name.
    pub fn feed_channel(&self) -> String {
        self.active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .channel
            .clone()
    }

    /// Advances the cancellation generation so any in-flight check, download, or staging work
    /// aborts before committing stale artifacts or receipts to disk.
    pub fn cancel_in_flight(&self) -> u64 {
        self.cancel_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Returns the current cancellation generation snapshot.
    pub fn cancellation_generation(&self) -> u64 {
        self.cancel_gen.load(Ordering::Acquire)
    }

    /// Returns `true` when `expected_gen` was superseded by [`Self::cancel_in_flight`] or
    /// [`Self::set_feed_channel`].
    pub fn is_cancelled(&self, expected_gen: u64) -> bool {
        self.cancel_gen.load(Ordering::Acquire) != expected_gen
    }

    pub(crate) fn check_cancelled(&self, expected_gen: u64) -> Result<(), UpdateError> {
        if self.is_cancelled(expected_gen) {
            return Err(UpdateError::cancelled("update operation cancelled"));
        }
        Ok(())
    }

    pub(crate) fn wrap_cancellable<R>(&self, inner: R, expected_gen: u64) -> CancelReader<R> {
        CancelReader {
            inner,
            cancel_gen: self.cancel_gen.clone(),
            expected_gen,
        }
    }

    fn active_snapshot(&self) -> (String, Arc<dyn Feed>, Option<VersionPolicy>) {
        let guard = self.active.read().unwrap_or_else(|e| e.into_inner());
        (guard.channel.clone(), guard.feed.clone(), guard.switch_policy)
    }

    /// Validates `channel` and resolves the replacement [`Feed`] without mutating active state.
    pub fn resolve_feed_channel(
        &self,
        channel: impl AsRef<str>,
        switch: ChannelSwitch,
        replacement: Option<&Arc<dyn Feed>>,
    ) -> Result<Arc<dyn Feed>, UpdateError> {
        self.resolve_feed_channel_inner(channel.as_ref(), switch, replacement)
    }

    #[inline(never)]
    fn resolve_feed_channel_inner(
        &self,
        next_channel: &str,
        switch: ChannelSwitch,
        replacement: Option<&Arc<dyn Feed>>,
    ) -> Result<Arc<dyn Feed>, UpdateError> {
        if !crate::feed::is_valid_channel_segment(next_channel) {
            return Err(UpdateError::format(format!(
                "invalid feed channel: {next_channel:?}"
            )));
        }
        match replacement {
            Some(feed) => Ok(feed.clone()),
            None => {
                let guard = self.active.read().unwrap_or_else(|e| e.into_inner());
                guard
                    .feed
                    .with_channel(next_channel, switch.version_policy())
                    .ok_or_else(|| {
                        UpdateError::unsupported(format!(
                            "feed '{}' does not support runtime channel switching to '{next_channel}'",
                            guard.feed.id()
                        ))
                    })
            }
        }
    }

    /// Atomically switches this engine's active feed channel and underlying [`Feed`].
    ///
    /// Uses `replacement` when supplied; otherwise derives a replacement feed via
    /// [`Feed::with_channel`] using `switch.version_policy()`. Seeds any legacy `last_sequence`
    /// into `sequences_by_channel`, bumps the cancellation generation, clears the ETag manifest
    /// cache, and fails closed without mutating state if `channel` is invalid or neither
    /// `replacement` nor [`Feed::with_channel`] produces a feed.
    pub fn set_feed_channel(
        &self,
        channel: impl AsRef<str>,
        switch: ChannelSwitch,
        replacement: Option<Arc<dyn Feed>>,
    ) -> Result<(), UpdateError> {
        self.set_feed_channel_inner(channel.as_ref(), switch, replacement)
    }

    #[inline(never)]
    fn set_feed_channel_inner(
        &self,
        next_channel: &str,
        switch: ChannelSwitch,
        replacement: Option<Arc<dyn Feed>>,
    ) -> Result<(), UpdateError> {
        if !crate::feed::is_valid_channel_segment(next_channel) {
            return Err(UpdateError::format(format!(
                "invalid feed channel: {next_channel:?}"
            )));
        }
        let mut guard = self.active.write().unwrap_or_else(|e| e.into_inner());
        let new_feed = match replacement {
            Some(feed) => feed,
            None => guard
                .feed
                .with_channel(next_channel, switch.version_policy())
                .ok_or_else(|| {
                    UpdateError::unsupported(format!(
                        "feed '{}' does not support runtime channel switching to '{next_channel}'",
                        guard.feed.id()
                    ))
                })?,
        };
        self.store
            .modify(&mut |data| data.seed_legacy_sequence(&self.config.feed_channel))
            .ok();
        guard.channel = next_channel.to_owned();
        guard.feed = new_feed;
        guard.switch_policy = Some(switch.version_policy());
        drop(guard);
        self.cancel_in_flight();
        self.cache.clear();
        Ok(())
    }

    pub(crate) fn download_request(&self, url: &str) -> HttpRequest {
        HttpRequest {
            url: url.to_owned(),
            headers: vec![("User-Agent".to_owned(), self.config.effective_user_agent())],
            timeout: Some(self.config.effective_download_timeout()),
        }
    }

    /// Returns the installation's persisted rollout bucket (`0..100`), deriving and persisting a
    /// uniform bucket on first run so fresh installs never default to `0` (100% canary enrollment).
    fn get_or_init_rollout_bucket(&self) -> Result<(StoreData, u8), UpdateError> {
        let mut snapshot = StoreData::default();
        let mut chosen = 0_u8;
        self.store.modify(&mut |data| {
            let seeded = data.seed_legacy_sequence(&self.config.feed_channel);
            let bucket_dirty = if let Some(bucket) = data.rollout_bucket
                && bucket < 100
            {
                chosen = bucket;
                false
            } else {
                let bucket = derive_rollout_bucket(
                    &self.config.app_slug,
                    &self.config.bundle_id,
                    self.digest.as_ref(),
                );
                data.rollout_bucket = Some(bucket);
                chosen = bucket;
                true
            };
            snapshot = data.clone();
            seeded || bucket_dirty
        })?;
        Ok((snapshot, chosen))
    }

    /// Queries the configured [`Feed`] and validates any returned payload against
    /// [`crate::trust::TrustPolicy`] (Ed25519 signatures + monotonic `sequence`).
    pub fn check_feed(
        &self,
        platform: TargetPlatform,
        preferred_targets: &[&str],
    ) -> Result<FeedOutcome, UpdateError> {
        let (store_data, rollout_bucket) = self.get_or_init_rollout_bucket()?;
        let installed_sha256 = store_data.installed_sha256_for(&self.config.current_version);
        let configured_transport = ConfiguredTransport {
            inner: self.transport.as_ref(),
            user_agent: self.config.effective_user_agent(),
            default_timeout: self.config.effective_manifest_timeout(),
        };

        let cancel_gen = self.cancellation_generation();
        let (active_channel, active_feed, switch_policy) = self.active_snapshot();
        let ctx = CheckCtx {
            transport: &configured_transport,
            platform,
            current_version: &self.config.current_version,
            installed_sha256,
            build_channel: self.config.build_channel,
            feed_channel: &active_channel,
            rollout_bucket,
            preferred_targets,
            cache: Some(&self.cache),
        };

        let outcome = active_feed.check(&ctx)?;
        self.check_cancelled(cancel_gen)?;
        if let FeedOutcome::Available(ref cand) = outcome {
            let cand_ch = cand.channel.trim();
            if let Some(policy) = switch_policy {
                if cand_ch != active_channel {
                    return Err(UpdateError::verification(format!(
                        "feed candidate channel '{cand_ch}' does not match active feed channel '{active_channel}'"
                    )));
                }
                let blocked_by_policy = match policy {
                    VersionPolicy::Different => cand.offer.version == self.config.current_version,
                    VersionPolicy::SemverNewer => match crate::feed::compare_semver(
                        &cand.offer.version,
                        &self.config.current_version,
                    ) {
                        Some(std::cmp::Ordering::Greater) => false,
                        Some(std::cmp::Ordering::Equal | std::cmp::Ordering::Less) => true,
                        None => cand.offer.version == self.config.current_version,
                    },
                };
                if blocked_by_policy {
                    return Ok(FeedOutcome::UpToDate);
                }
            }
            let seq_channel = if cand_ch.is_empty() {
                active_channel.as_str()
            } else {
                cand_ch
            };
            let prev_seq =
                store_data.sequence_for_channel(seq_channel, &self.config.feed_channel);
            self.verify_candidate(cand, prev_seq)?;
        }
        Ok(outcome)
    }

    /// Queries the configured [`Feed`] and treats [`FeedOutcome::NoTarget`] as an explicit error
    /// instead of silently reporting up-to-date.
    pub fn check_feed_required(
        &self,
        platform: TargetPlatform,
        preferred_targets: &[&str],
    ) -> Result<FeedOutcome, UpdateError> {
        let outcome = self.check_feed(platform, preferred_targets)?;
        if matches!(outcome, FeedOutcome::NoTarget) {
            return Err(UpdateError::format(format!(
                "manifest for channel '{}' has no target for {}",
                self.feed_channel(),
                platform.target_key()
            )));
        }
        Ok(outcome)
    }

    /// Resolves an external manual-download URL for `target_slug` from the configured [`Feed`].
    pub fn external_download_url(&self, target_slug: &str) -> Option<String> {
        let (active_channel, active_feed, _) = self.active_snapshot();
        let os = TargetOs::current().unwrap_or(TargetOs::Linux);
        let arch = TargetArch::current().unwrap_or(TargetArch::X86_64);
        let install = match os {
            TargetOs::Macos => InstallKind::MacosApp,
            TargetOs::Windows => InstallKind::WindowsBundle,
            TargetOs::Linux => InstallKind::Linux(LinuxPkgKind::Unknown),
        };
        let ctx = CheckCtx {
            transport: self.transport.as_ref(),
            platform: TargetPlatform { os, arch, install },
            current_version: &self.config.current_version,
            installed_sha256: None,
            build_channel: self.config.build_channel,
            feed_channel: &active_channel,
            rollout_bucket: 0,
            preferred_targets: &[],
            cache: Some(&self.cache),
        };
        active_feed.external_artifact_url(&ctx, target_slug)
    }

    /// Resolves **strictly** the canonical manual installer download URL for `installer_slug`
    /// (for example `windows-x64-setup`, `macos-arm64-dmg`, or `linux-x64-appimage`) via
    /// [`Feed::external_artifact_url`], never substituting an in-app `.tar.zst` archive or
    /// fallback payload URL. Returns `None` when absent or blank.
    pub fn external_installer_url_strict(&self, installer_slug: &str) -> Option<String> {
        self.external_download_url(installer_slug)
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty())
    }

    /// Resolves an external download URL, preferring [`Feed::external_artifact_url`] for
    /// `target_slug` and falling back to the candidate's fallback or primary payload URL.
    pub fn external_download_url_for(
        &self,
        cand: Option<&FeedCandidate>,
        target_slug: &str,
        prefer_fallback: bool,
    ) -> Option<String> {
        if let Some(url) = self.external_download_url(target_slug) {
            return Some(url);
        }
        let c = cand?;
        if prefer_fallback
            && let Some(ref fb) = c.fallback
            && !fb.url.is_empty()
        {
            return Some(fb.url.clone());
        }
        c.offer
            .payload
            .as_ref()
            .map(|p| p.url.clone())
            .filter(|u| !u.is_empty())
    }

    fn verify_target_policy(
        &self, meta: TargetSigningMeta<'_>, sig: Option<&str>,
        prev: Option<&crate::trust::SequenceState>,
    ) -> Result<Option<crate::trust::SequenceState>, UpdateError> {
        match &self.signing_keys {
            Some(keys) => self.config.trust.verify_target_with_keys(meta, None, sig, prev, keys, self.verifier.as_ref()),
            None => self.config.trust.verify_target_with(meta, sig, prev, self.verifier.as_ref()),
        }
    }

    /// Verifies a candidate's target signature and monotonic `sequence` against `TrustPolicy`,
    /// persisting the new sequence high-water mark only *after* verification passes and skipping
    /// redundant disk writes when `prev_seq` matches. `schema: 1` manifests carry no `key_id`
    /// field, so `key_id` is `None`; `self.digest` is unused here (replace `SignatureVerifier` for
    /// OS/FIPS manifest signing).
    pub fn verify_candidate(
        &self, cand: &FeedCandidate, prev_seq: Option<&crate::trust::SequenceState>,
    ) -> Result<(), UpdateError> {
        let Some(ref payload) = cand.offer.payload else { return Ok(()); };
        let meta = TargetSigningMeta {
            app: &cand.app, artifact: &cand.artifact, channel: &cand.channel,
            sequence: cand.offer.sequence.unwrap_or(0), version: &cand.offer.version,
            target_key: &cand.target_key, size: payload.size, checksum: payload.checksum,
        };
        let next_seq = self.verify_target_policy(meta, payload.signature.as_deref(), prev_seq)?;

        if let Some(seq_state) = next_seq && prev_seq != Some(&seq_state) {
            let seq_channel = if cand.channel.trim().is_empty() {
                self.feed_channel()
            } else {
                cand.channel.clone()
            };
            self.store.modify(&mut |data| {
                data.record_channel_sequence(
                    &seq_channel, &self.config.feed_channel, seq_state.clone(),
                )
            })?;
        }
        Ok(())
    }

    /// Verifies a fallback payload's target signature against `TrustPolicy` without re-checking
    /// monotonic sequence against the primary payload's digest from the same release.
    pub fn verify_fallback_payload(
        &self, cand: &FeedCandidate, fallback_target_key: &str, payload: &Payload,
    ) -> Result<(), UpdateError> {
        let meta = TargetSigningMeta {
            app: &cand.app, artifact: &cand.artifact, channel: &cand.channel,
            sequence: cand.offer.sequence.unwrap_or(0), version: &cand.offer.version,
            target_key: fallback_target_key, size: payload.size, checksum: payload.checksum,
        };
        self.verify_target_policy(meta, payload.signature.as_deref(), None)?;
        Ok(())
    }

    /// Verifies a delta patch's 11-field signature against `TrustPolicy`.
    pub fn verify_delta(&self, cand: &FeedCandidate, patch: &DeltaPatch) -> Result<(), UpdateError> {
        let meta = PatchSigningMeta {
            app: &cand.app, artifact: &cand.artifact, channel: &cand.channel,
            sequence: cand.offer.sequence.unwrap_or(0), version: &cand.offer.version,
            target_key: &cand.target_key, patch_format: patch.format,
            from_sha256: &patch.from_sha256, target_sha256: &patch.to_sha256,
            patch_size: patch.size, patch_checksum: patch.checksum,
        };
        match &self.signing_keys {
            Some(keys) => self.config.trust.verify_patch_with_keys(meta, None, patch.signature.as_deref(), keys, self.verifier.as_ref()),
            None => self.config.trust.verify_patch_with(meta, patch.signature.as_deref(), self.verifier.as_ref()),
        }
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
        self.download_verified_payload_inner(payload, dest_dir, filename, &mut on_phase)
    }

    #[inline(never)]
    fn download_verified_payload_inner(
        &self,
        payload: &Payload,
        dest_dir: &Path,
        filename: &str,
        on_phase: &mut dyn FnMut(StagePhase),
    ) -> Result<PathBuf, UpdateError> {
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
        std::fs::create_dir_all(dest_dir)
            .map_err(|e| UpdateError::io(format!("creating download dir: {e}")))?;
        let resp = self
            .transport
            .get(&self.download_request(&payload.url))
            .map_err(UpdateError::from)?;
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
    /// that unlinks the file on any subsequent error, panic, or drop.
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
        self.fetch_verified_into(
            payload,
            dest_dir,
            &mut |dir| {
                static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
                let pid = std::process::id();
                for _ in 0..32 {
                    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    let candidate = dir.join(format!(".{prefix}-{pid}-{seq}.tmp"));
                    let mut opts = std::fs::OpenOptions::new();
                    opts.write(true).create_new(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt as _;
                        opts.mode(0o600);
                    }
                    match opts.open(&candidate) {
                        Ok(f) => return Ok((f, TempFileGuard::new(candidate))),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => {
                            return Err(UpdateError::io(format!(
                                "creating temporary download file {}: {e}",
                                candidate.display()
                            )));
                        }
                    }
                }
                Err(UpdateError::io(
                    "could not allocate unique temporary download file after 32 tries",
                ))
            },
            on_phase,
        )
    }
}

/// RAII temporary file guard that unlinks the file on drop unless disarmed.
pub(crate) struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    #[cfg(all(
        feature = "tar-zst",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    pub(crate) fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or(Path::new(""))
    }

    fn disarm(&mut self) -> PathBuf {
        self.path.take().unwrap_or_default()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            std::fs::remove_file(path).ok();
        }
    }
}

/// Derives a uniform rollout bucket in `0..100` from wall-clock nanos, process ID, an atomic
/// monotonic salt, stack address, and app identity, routing SHA-256 through `digest` when
/// available and falling back to FNV-1a otherwise (e.g. `wasm32` / mobile).
fn derive_rollout_bucket(app_slug: &str, bundle_id: &str, digest: &dyn DigestProvider) -> u8 {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SALT: AtomicU64 = AtomicU64::new(0);
    let salt = SALT.fetch_add(1, Ordering::Relaxed);
    let nanos = rune_core::time::system_now()
        .duration_since(rune_core::time::UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let pid = std::process::id();
    let stack_anchor = std::ptr::from_ref(&salt) as usize as u64;

    if let Ok(mut h) = digest.sha256() {
        h.update(&nanos.to_le_bytes());
        h.update(&pid.to_le_bytes());
        h.update(&salt.to_le_bytes());
        h.update(&stack_anchor.to_le_bytes());
        h.update(app_slug.as_bytes());
        h.update(b"\0");
        h.update(bundle_id.as_bytes());
        if let Ok(crate::model::Checksum::Sha256(sum)) = h.finalize() {
            let mut word = [0u8; 8];
            word.copy_from_slice(&sum[..8]);
            return (u64::from_le_bytes(word) % 100) as u8;
        }
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&mut hash, &nanos.to_le_bytes());
    mix(&mut hash, &pid.to_le_bytes());
    mix(&mut hash, &salt.to_le_bytes());
    mix(&mut hash, &stack_anchor.to_le_bytes());
    mix(&mut hash, app_slug.as_bytes());
    mix(&mut hash, bundle_id.as_bytes());
    (hash % 100) as u8
}
