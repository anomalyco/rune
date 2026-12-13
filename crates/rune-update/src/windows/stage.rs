//! Streaming payload staging helpers for [`WindowsPlatform`]: zero-temp-file `.tar.zst` and binary
//! delta staging via [`crate::engine::UpdateEngine`], `.zip` extraction via `System32\tar.exe`,
//! `DeltaBase` chaining, and staged receipt finalization.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::config::UpdaterConfig;
use crate::feed::FeedCandidate;
use crate::model::{DeltaPatch, Payload, PayloadFormat, TargetArch, UpdateError};
use crate::platform::{Report, StageStep};

use super::{
    SEQ, Staged, WindowsOptions, WindowsPlatform, beside, bundle, first_start, flush, plain,
    receipt, verify_publisher_policy_supported,
};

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

        let had_companion_dll = verify_companion_dll_if_needed(
            &app,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            false,
        )
        .map_err(UpdateError::verification)?;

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
            had_companion_dll,
        })
    }

    pub(super) fn verify_dir(&self, app: &Path) -> Result<(), String> {
        if !app.join(&self.exe_name).is_file() {
            return Err(format!("the update has no {}", self.exe_name));
        }
        verify_publisher_policy_supported(&self.config.trust.windows_publisher)
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "authenticode")]
        if !matches!(
            self.config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        ) {
            let mut files = Vec::new();
            bundle::binaries(app, &mut files);
            for file in &files {
                crate::authenticode::verify_file(file, &self.config.trust.windows_publisher)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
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

pub(super) fn verify_companion_dll_if_needed(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    require_companion_dll: bool,
) -> Result<bool, String> {
    let exe = dir.join(exe_name);
    let exe_meta = std::fs::symlink_metadata(&exe)
        .ok()
        .filter(|m| m.file_type().is_file())
        .ok_or_else(|| format!("the staged update lost {}", exe.display()))?;
    let Some(dll_name) = companion_dll else {
        return Ok(false);
    };
    let dll = dir.join(dll_name);
    let meta = std::fs::symlink_metadata(&dll).ok();
    if meta.as_ref().is_some_and(|m| m.file_type().is_file()) {
        Ok(true)
    } else if meta.is_some()
        || require_companion_dll
        || exe_meta.len() < super::THIN_LAUNCHER_MAX_BYTES
    {
        Err(format!("the staged update lost {}", dll.display()))
    } else {
        Ok(false)
    }
}

pub(super) fn resolve_owned(root: &Path, config: &UpdaterConfig, opts: &WindowsOptions) -> bool {
    if opts.force_owned
        || matches!(
            config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        )
    {
        return true;
    }
    #[cfg(feature = "win-install")]
    if let Some(ref spec) = opts.product {
        if crate::win_install::has_receipt(spec, root) {
            return true;
        }
        if crate::win_install::installed_by_setup(spec, root) {
            return crate::win_install::write_receipt(spec, root).is_ok();
        }
        return false;
    }
    let _ = root;
    false
}

pub(super) fn windows_target_prefix() -> &'static str {
    match TargetArch::current() {
        Some(TargetArch::Aarch64) => "windows-arm64",
        _ => "windows-x64",
    }
}

pub(super) fn default_windows_targets() -> Vec<String> {
    let keys: &[&str] = match TargetArch::current() {
        Some(TargetArch::Aarch64) => &["windows-arm64-zst", "windows-aarch64", "windows-arm64"],
        _ => &["windows-x64-zst", "windows-x86_64", "windows-x64"],
    };
    keys.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(all(test, feature = "ed25519-sign"))]
mod tests {
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::sync::Arc;

    use sha2::{Digest as _, Sha256};

    use crate::config::UpdaterConfig;
    use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
    use crate::machine::Target;
    use crate::model::{
        BuildChannel, Checksum, DeliveryMode, Payload, PayloadFormat, UpdateError, UpdateOffer,
    };
    use crate::platform::Platform;
    use crate::store::MemoryUpdateStore;
    use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
    use crate::trust::{
        SignatureMode, TargetSigningMeta, TrustPolicy, WindowsPublisherPolicy,
        public_key_from_secret, sign_target,
    };
    use crate::windows::{WindowsOptions, WindowsPlatform, beside, receipt};

    struct StaticTransport(HashMap<String, Vec<u8>>);
    impl Transport for StaticTransport {
        fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            let (status, body) = self
                .0
                .get(&req.url)
                .map_or((404, Vec::new()), |b| (200, b.clone()));
            Ok(HttpResponse {
                status,
                headers: Vec::new(),
                body: Box::new(Cursor::new(body)),
            })
        }
    }

    struct FixedFeed(FeedCandidate);
    impl Feed for FixedFeed {
        fn id(&self) -> &str {
            "fixed"
        }
        fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
            Ok(FeedOutcome::Available(Box::new(self.0.clone())))
        }
    }

    fn sha256_of(bytes: &[u8]) -> Checksum {
        let mut h = Sha256::new();
        h.update(bytes);
        Checksum::Sha256(h.finalize().into())
    }

    #[test]
    fn cached_fallback_adoption_enforces_verify_fallback_payload_in_mem_and_persisted() {
        let sb =
            std::env::temp_dir().join(format!("rune-update-fallback-sig-{}", std::process::id()));
        std::fs::remove_dir_all(&sb).ok();
        let (root, updates) = (sb.join("App"), sb.join("updates"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&updates).unwrap();
        let exe = "app.exe";
        std::fs::write(root.join(exe), b"MZ-v1").unwrap();

        let secret = [7u8; 32];
        let pub_key = public_key_from_secret(&secret);
        let primary_bytes = b"primary-tar-zst-corrupt-bytes".to_vec();
        let fb_bytes = b"fallback-zip-bytes".to_vec();
        let (arch_zst, arch_zip) = if cfg!(target_arch = "aarch64") {
            ("windows-arm64-zst", "windows-arm64")
        } else {
            ("windows-x64-zst", "windows-x64")
        };

        let primary_sha = sha256_of(&primary_bytes);
        let signed_sig = sign_target(
            &secret,
            TargetSigningMeta {
                app: "demo",
                artifact: "desktop",
                channel: "dev",
                sequence: 2,
                version: "2.0.0",
                target_key: arch_zst,
                size: primary_bytes.len() as u64,
                checksum: primary_sha,
            },
        )
        .unwrap();

        let fb_sha = sha256_of(&fb_bytes);
        let fb_sha_hex = fb_sha.to_hex();
        let cand = FeedCandidate {
            offer: UpdateOffer {
                version: "2.0.0".to_owned(),
                channel: BuildChannel::Dev,
                sequence: Some(2),
                notes: None,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(Payload {
                    format: PayloadFormat::TarZst,
                    url: "https://updates.example/v2.tar.zst".to_owned(),
                    size: primary_bytes.len() as u64,
                    checksum: primary_sha,
                    signature: Some(signed_sig),
                    deltas: Vec::new(),
                }),
            },
            app: "demo".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "dev".to_owned(),
            target_key: arch_zst.to_owned(),
            fallback: Some(Payload {
                format: PayloadFormat::Zip,
                url: "https://updates.example/v2.zip".to_owned(),
                size: fb_bytes.len() as u64,
                checksum: fb_sha,
                signature: None, // unsigned fallback MUST fail closed under SignatureMode::Required!
                deltas: Vec::new(),
            }),
            fallback_target_key: Some(arch_zip.to_owned()),
            alternate_sha256s: vec![fb_sha_hex.clone()],
            required: false,
            rollout_percent: 100,
        };

        let store = Arc::new(MemoryUpdateStore::default());
        let cached_fb_dir = beside(&root, &format!("ready-{fb_sha_hex}-1-1"));
        std::fs::create_dir_all(&cached_fb_dir).unwrap();
        std::fs::write(cached_fb_dir.join(exe), b"MZ-unverified-fallback").unwrap();
        receipt::stage(
            &root,
            &cached_fb_dir,
            exe,
            None,
            "2.0.0",
            &fb_sha_hex,
            store.as_ref(),
        )
        .unwrap();

        let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
        cfg.app_slug = "demo".into();
        cfg.feed_channel = "dev".into();
        cfg.build_channel = BuildChannel::Dev;
        cfg.updates_dir = Some(updates);
        cfg.prewarm = false;
        cfg.trust = TrustPolicy {
            ed25519_public_keys: vec![pub_key],
            signature_mode: SignatureMode::Required,
            windows_publisher: WindowsPublisherPolicy::Disabled,
            ..TrustPolicy::default()
        };
        let opts = WindowsOptions {
            force_owned: true,
            policy_key: Some(format!(
                r"SOFTWARE\RuneUpdateTest\fb-{}",
                std::process::id()
            )),
            ..WindowsOptions::default()
        };
        let tr = Arc::new(StaticTransport(HashMap::from([(
            "https://updates.example/v2.tar.zst".to_owned(),
            primary_bytes,
        )])));
        let plat = WindowsPlatform::build(
            &root.join(exe),
            cfg,
            Arc::new(FixedFeed(cand)),
            tr,
            Some(store),
            None,
            opts,
        )
        .unwrap();

        assert_eq!(plat.check().unwrap(), Some(Target::Restart("2.0.0".into())));
        // 1. Persisted cached fallback must NOT be adopted without a valid signature.
        assert!(
            plat.stage(&|_, _, _| {}).is_err(),
            "persisted unsigned fallback must fail closed under SignatureMode::Required"
        );
        // 2. In-memory cached fallback must ALSO fail closed without a valid signature.
        *plat.staged.lock().unwrap() = Some(crate::windows::Staged {
            version: "2.0.0".to_owned(),
            sha256: fb_sha_hex,
            dir: cached_fb_dir,
            had_companion_dll: false,
        });
        assert!(
            plat.stage(&|_, _, _| {}).is_err(),
            "in-memory unsigned fallback must fail closed under SignatureMode::Required"
        );

        std::fs::remove_dir_all(&sb).ok();
    }

    #[test]
    fn external_download_with_no_available_url_fails_closed_instead_of_empty_string() {
        let sb = std::env::temp_dir().join(format!("rune-update-empty-ext-{}", std::process::id()));
        std::fs::remove_dir_all(&sb).ok();
        let (root, updates) = (sb.join("App"), sb.join("updates"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&updates).unwrap();
        let exe = "app.exe";
        std::fs::write(root.join(exe), b"MZ-v1").unwrap();

        let cand = FeedCandidate {
            offer: UpdateOffer {
                version: "2.0.0".to_owned(),
                channel: BuildChannel::Dev,
                sequence: Some(2),
                notes: None,
                delivery: DeliveryMode::ExternalDownload { url: "   ".into() },
                payload: None,
            },
            app: "demo".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "dev".to_owned(),
            target_key: "windows-x64-zst".to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        };
        let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
        cfg.updates_dir = Some(updates);
        cfg.trust = TrustPolicy {
            signature_mode: SignatureMode::Disabled,
            windows_publisher: WindowsPublisherPolicy::Disabled,
            ..TrustPolicy::default()
        };
        let opts = WindowsOptions {
            force_owned: true,
            policy_key: Some(format!(
                r"SOFTWARE\RuneUpdateTest\ext-{}",
                std::process::id()
            )),
            ..WindowsOptions::default()
        };
        let plat = WindowsPlatform::build(
            &root.join(exe),
            cfg,
            Arc::new(FixedFeed(cand)),
            Arc::new(StaticTransport(HashMap::new())),
            None,
            None,
            opts,
        )
        .unwrap();
        let err = plat
            .check()
            .expect_err("empty external URL must fail closed instead of returning empty url");
        assert!(
            err.contains("no external installer download URL"),
            "got: {err}"
        );
        assert!(plat.fallback_download_url().is_none());
        std::fs::remove_dir_all(&sb).ok();
    }
}
