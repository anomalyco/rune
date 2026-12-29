//! Privileged archive staging, Ed25519 sidecar codec, and supervisor XPC handoff.

use super::*;

struct SigEnvelope(Ed25519ArchiveSig);

impl JsonEncode for SigEnvelope {
    fn encode(&self, w: &mut rune_json::JsonWriter<'_, dyn rune_json::JsonSink>) -> Result<(), String> {
        w.begin_object().map_err(json::jerr)?;
        json::field(w, "app", &self.0.app)?;
        json::field(w, "artifact", &self.0.artifact)?;
        json::field(w, "channel", &self.0.channel)?;
        json::field(w, "sequence", &self.0.sequence)?;
        json::field(w, "target_key", &self.0.target_key)?;
        json::field(w, "signature_b64", &self.0.signature_b64)?;
        w.end_object().map_err(json::jerr)
    }
}

impl JsonDecode for SigEnvelope {
    fn decode(node: rune_json::Node<'_>) -> Result<Self, String> {
        let obj = Obj::from_node(node, "Ed25519ArchiveSig")?;
        let sig = Ed25519ArchiveSig {
            app: obj.req_str("app")?.to_owned(),
            artifact: obj.req_str("artifact")?.to_owned(),
            channel: obj.req_str("channel")?.to_owned(),
            sequence: obj.req("sequence")?,
            target_key: obj.req_str("target_key")?.to_owned(),
            signature_b64: obj.req_str("signature_b64")?.to_owned(),
        };
        sig.validate().map_err(|e| e.to_string())?;
        Ok(Self(sig))
    }
}

pub(in crate::macos) fn write_sig_sidecar(
    dir: &Path,
    cand: &FeedCandidate,
    payload: &Payload,
    target_key: &str,
) -> Result<(), UpdateError> {
    let Some(ref signature_b64) = payload.signature else {
        return Ok(());
    };
    let sig = Ed25519ArchiveSig {
        app: cand.app.clone(),
        artifact: cand.artifact.clone(),
        channel: cand.channel.clone(),
        sequence: cand.offer.sequence.unwrap_or(0),
        target_key: target_key.to_owned(),
        signature_b64: signature_b64.trim().to_owned(),
    };
    sig.validate()
        .map_err(|e| UpdateError::verification(e.to_string()))?;
    let bytes = json::to_vec(&SigEnvelope(sig)).map_err(UpdateError::io)?;
    std::fs::write(dir.join(SIG_FILE_NAME), bytes)
        .map_err(|e| UpdateError::io(format!("could not write privileged signature sidecar: {e}")))
}

fn read_sig_sidecar(path: &Path) -> Result<Ed25519ArchiveSig, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading signature sidecar: {e}"))?;
    if bytes.len() > 16 * 1024 {
        return Err("signature sidecar exceeds 16 KiB".to_owned());
    }
    json::from_slice::<SigEnvelope>(&bytes).map(|e| e.0)
}

pub(in crate::macos) fn stage_privileged_archive(
    engine: &UpdateEngine,
    cand: &FeedCandidate,
    used_payload: &Payload,
    dir: &Path,
    unpacked: &Path,
    report: Report<'_>,
) -> Result<PathBuf, UpdateError> {
    if used_payload.format != PayloadFormat::TarZst {
        return Err(UpdateError::unsupported(
            "privileged macOS updates require a .tar.zst payload",
        ));
    }
    let archive = engine.download_verified_payload(
        used_payload,
        dir,
        ARCHIVE_FILE_NAME,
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
    let target_key = if cand
        .fallback
        .as_ref()
        .is_some_and(|fb| fb.checksum == used_payload.checksum)
    {
        cand.fallback_target_key
            .as_deref()
            .unwrap_or(&cand.target_key)
    } else {
        &cand.target_key
    };
    write_sig_sidecar(dir, cand, used_payload, target_key)?;
    report(StageStep::Unpacking, 0, 0);
    let policy = crate::tar_zst::Policy {
        symlinks: true,
        portable_names: false,
        ..crate::tar_zst::Policy::default()
    };
    crate::tar_zst::unpack_file(&archive, unpacked, policy).map_err(UpdateError::io)?;
    bundle::find_app_bundle(unpacked).map_err(UpdateError::verification)
}

#[allow(unsafe_code)]
fn open_readonly_nofollow(path: &Path) -> Result<File, String> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "archive path contains NUL".to_owned())?;
    // SAFETY: `c_path` is NUL-terminated; `O_RDONLY | O_NOFOLLOW | O_CLOEXEC` takes no mode.
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(format!(
            "could not open staged archive {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `raw >= 0` is freshly opened and uniquely owned here.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }))
}

/// Out-of-band privileged handoff parameters read by the `--apply-update` supervisor.
pub(in crate::macos) struct PrivilegedHandoff {
    helper_id: String,
    peer_requirement: String,
    archive: PathBuf,
    sig_path: Option<PathBuf>,
    prepare_timeout: Duration,
    control_timeout: Duration,
}

/// Active remote swap held by the `--apply-update` supervisor until `commit` or `rollback`.
pub(in crate::macos) struct PrivilegedSwap {
    client: XpcClient,
    token: TxToken,
}

impl PrivilegedHandoff {
    pub(in crate::macos) fn from_env() -> Option<Result<Self, String>> {
        let helper_id = rune_core::env::var(ENV_PRIVILEGED_HELPER)?;
        let parse = || -> Result<Self, String> {
            validate_mac_identifier(&helper_id)?;
            let peer_requirement = rune_core::env::var(ENV_PRIVILEGED_REQ)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing privileged helper peer requirement".to_owned())?;
            let archive = rune_core::env::var_os(ENV_PRIVILEGED_ARCHIVE)
                .map(PathBuf::from)
                .ok_or_else(|| "missing privileged helper archive path".to_owned())?;
            let sig_path = rune_core::env::var_os(ENV_PRIVILEGED_SIG).map(PathBuf::from);
            let prepare_secs = rune_core::env::var(ENV_PRIVILEGED_PREPARE_SECS)
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(120);
            let control_secs = rune_core::env::var(ENV_PRIVILEGED_CONTROL_SECS)
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(30);
            Ok(Self {
                helper_id,
                peer_requirement,
                archive,
                sig_path,
                prepare_timeout: Duration::from_secs(prepare_secs),
                control_timeout: Duration::from_secs(control_secs),
            })
        };
        Some(parse())
    }

    pub(in crate::macos) fn prepare_and_swap(
        &self,
        version: &str,
    ) -> Result<PrivilegedSwap, (ApplyFailureKind, bool, String)> {
        let sig = match self.sig_path.as_deref() {
            Some(p) if p.is_file() => Some(read_sig_sidecar(p).map_err(|e| {
                (ApplyFailureKind::VerificationFailed, false, e)
            })?),
            _ => None,
        };
        let file = open_readonly_nofollow(&self.archive)
            .map_err(|e| (ApplyFailureKind::MechanismBlocked, false, e))?;
        let client = XpcClient::connect(
            &self.helper_id,
            &self.peer_requirement,
            self.prepare_timeout,
            self.control_timeout,
        )
        .map_err(|e| map_helper_err(&e))?;
        let token = client
            .prepare(file.as_raw_fd(), version, sig)
            .map_err(|e| map_helper_err(&e))?;
        drop(file);
        if let Err(err) = client.swap(token) {
            client.cancel(token).ok();
            return Err(map_helper_err(&err));
        }
        Ok(PrivilegedSwap { client, token })
    }
}

impl PrivilegedSwap {
    pub(in crate::macos) fn commit(&self) -> Result<(), String> {
        self.client.commit(self.token).map_err(|e| e.to_string())
    }

    pub(in crate::macos) fn rollback(&self) -> Result<(), String> {
        self.client.rollback(self.token).map_err(|e| e.to_string())
    }
}

fn map_helper_err(err: &crate::privileged::HelperError) -> (ApplyFailureKind, bool, String) {
    let (kind, suppress_record) = match err.code {
        HelperErrorCode::VerificationFailed | HelperErrorCode::DowngradeRejected => {
            (ApplyFailureKind::VerificationFailed, false)
        }
        HelperErrorCode::Busy | HelperErrorCode::Unauthorized => {
            (ApplyFailureKind::MechanismBlocked, true)
        }
        _ => (ApplyFailureKind::MechanismBlocked, false),
    };
    (kind, suppress_record, err.to_string())
}
