//! Cross-platform `JsonEncode` / `JsonDecode` implementations for `rune-update` wire types.

#![forbid(unsafe_code)]

#[cfg(feature = "runtime")]
mod trust_and_store {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::store::{ApplyFailureKind, FailedApply, InstalledRelease, StoreData};
    use crate::trust::{
        MacCertificate, MacTeamPolicy, SequenceState, SignatureMode, TrustPolicy,
        WindowsPublisherPolicy,
    };

    use crate::json::{
        JsonDecode, JsonEncode, Obj, encode_tagged_newtype, field, field_map, field_opt, jerr,
    };

    impl JsonEncode for SignatureMode {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            let s = match self {
                Self::Required => "required",
                Self::WhenPresent => "when-present",
                Self::Disabled => "disabled",
            };
            w.str(s).map_err(jerr)
        }
    }

    impl JsonDecode for SignatureMode {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            match node.as_str() {
                Some("required") => Ok(Self::Required),
                Some("when-present") => Ok(Self::WhenPresent),
                Some("disabled") => Ok(Self::Disabled),
                Some(other) => Err(format!("unknown SignatureMode '{other}'")),
                None => Err("expected SignatureMode string".to_owned()),
            }
        }
    }

    impl JsonEncode for MacCertificate {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            let s = match self {
                Self::DeveloperId => "developer-id",
                Self::AppleDevelopment => "apple-development",
                Self::AnyApple => "any-apple",
            };
            w.str(s).map_err(jerr)
        }
    }

    impl JsonDecode for MacCertificate {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            match node.as_str() {
                Some("developer-id") => Ok(Self::DeveloperId),
                Some("apple-development") => Ok(Self::AppleDevelopment),
                Some("any-apple") => Ok(Self::AnyApple),
                Some(other) => Err(format!("unknown MacCertificate '{other}'")),
                None => Err("expected MacCertificate string".to_owned()),
            }
        }
    }

    impl JsonEncode for MacTeamPolicy {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            match self {
                Self::Disabled => w.str("Disabled").map_err(jerr),
                Self::TeamId(team) => encode_tagged_newtype(w, "TeamId", team),
                Self::AnyOf(teams) => encode_tagged_newtype(w, "AnyOf", teams),
                Self::WithCertificate { teams, certificate } => {
                    w.begin_object().map_err(jerr)?;
                    w.key("WithCertificate").map_err(jerr)?;
                    w.begin_object().map_err(jerr)?;
                    field(w, "teams", teams)?;
                    field(w, "certificate", certificate)?;
                    w.end_object().map_err(jerr)?;
                    w.end_object().map_err(jerr)
                }
                Self::Requirement { teams, requirement } => {
                    w.begin_object().map_err(jerr)?;
                    w.key("Requirement").map_err(jerr)?;
                    w.begin_object().map_err(jerr)?;
                    field(w, "teams", teams)?;
                    field(w, "requirement", requirement)?;
                    w.end_object().map_err(jerr)?;
                    w.end_object().map_err(jerr)
                }
            }
        }
    }

    impl JsonDecode for MacTeamPolicy {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            if let Some(tag) = node.as_str() {
                return match tag {
                    "Disabled" => Ok(Self::Disabled),
                    other => Err(format!("unknown MacTeamPolicy variant '{other}'")),
                };
            }
            let obj = Obj::from_node(node, "MacTeamPolicy")?;
            let (tag, val) = obj.single_entry()?;
            match tag {
                "TeamId" => Ok(Self::TeamId(String::decode(val)?)),
                "AnyOf" => Ok(Self::AnyOf(Vec::<String>::decode(val)?)),
                "WithCertificate" => {
                    let inner = Obj::from_node(val, "MacTeamPolicy::WithCertificate")?;
                    Ok(Self::WithCertificate {
                        teams: inner.req("teams")?,
                        certificate: inner.def("certificate")?,
                    })
                }
                "Requirement" => {
                    let inner = Obj::from_node(val, "MacTeamPolicy::Requirement")?;
                    Ok(Self::Requirement {
                        teams: inner.req("teams")?,
                        requirement: inner.req("requirement")?,
                    })
                }
                other => Err(format!("unknown MacTeamPolicy variant '{other}'")),
            }
        }
    }

    impl JsonEncode for WindowsPublisherPolicy {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            match self {
                Self::Disabled => w.str("Disabled").map_err(jerr),
                Self::AnyOf(names) => encode_tagged_newtype(w, "AnyOf", names),
            }
        }
    }

    impl JsonDecode for WindowsPublisherPolicy {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            if let Some(tag) = node.as_str() {
                return match tag {
                    "Disabled" => Ok(Self::Disabled),
                    other => Err(format!("unknown WindowsPublisherPolicy variant '{other}'")),
                };
            }
            let obj = Obj::from_node(node, "WindowsPublisherPolicy")?;
            let (tag, val) = obj.single_entry()?;
            match tag {
                "AnyOf" => Ok(Self::AnyOf(Vec::<String>::decode(val)?)),
                other => Err(format!("unknown WindowsPublisherPolicy variant '{other}'")),
            }
        }
    }

    impl JsonEncode for SequenceState {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "last_sequence", &self.last_sequence)?;
            field(w, "last_digest", &self.last_digest)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for SequenceState {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "SequenceState")?;
            Ok(Self {
                last_sequence: obj.req("last_sequence")?,
                last_digest: obj.req("last_digest")?,
            })
        }
    }

    impl JsonEncode for TrustPolicy {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "ed25519_public_keys", &self.ed25519_public_keys)?;
            field(w, "signature_mode", &self.signature_mode)?;
            field(
                w,
                "enforce_monotonic_sequence",
                &self.enforce_monotonic_sequence,
            )?;
            field(w, "mac_team", &self.mac_team)?;
            field(w, "windows_publisher", &self.windows_publisher)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for TrustPolicy {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "TrustPolicy")?;
            Ok(Self {
                ed25519_public_keys: obj.req("ed25519_public_keys")?,
                signature_mode: obj.req("signature_mode")?,
                enforce_monotonic_sequence: obj.req("enforce_monotonic_sequence")?,
                mac_team: obj.req("mac_team")?,
                windows_publisher: obj.req("windows_publisher")?,
            })
        }
    }

    impl JsonEncode for ApplyFailureKind {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            let s = match self {
                Self::MechanismBlocked => "mechanism_blocked",
                Self::ReplacementCrashed => "replacement_crashed",
                Self::VerificationFailed => "verification_failed",
                Self::RollbackFailed => "rollback_failed",
            };
            w.str(s).map_err(jerr)
        }
    }

    impl JsonDecode for ApplyFailureKind {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            match node.as_str() {
                Some("mechanism_blocked") => Ok(Self::MechanismBlocked),
                Some("replacement_crashed") => Ok(Self::ReplacementCrashed),
                Some("verification_failed") => Ok(Self::VerificationFailed),
                Some("rollback_failed") => Ok(Self::RollbackFailed),
                Some(other) => Err(format!("unknown ApplyFailureKind '{other}'")),
                None => Err("expected ApplyFailureKind string".to_owned()),
            }
        }
    }

    impl JsonEncode for FailedApply {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field_opt(w, "digest", &self.digest)?;
            field(w, "count", &self.count)?;
            field(w, "kind", &self.kind)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for FailedApply {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "FailedApply")?;
            Ok(Self {
                version: obj.req("version")?,
                digest: obj.opt("digest")?,
                count: obj.req("count")?,
                kind: obj.def("kind")?,
            })
        }
    }

    impl JsonEncode for InstalledRelease {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "version", &self.version)?;
            field(w, "sha256", &self.sha256)?;
            field_opt(w, "sequence", &self.sequence)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for InstalledRelease {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "InstalledRelease")?;
            Ok(Self {
                version: obj.req("version")?,
                sha256: obj.req("sha256")?,
                sequence: obj.opt("sequence")?,
            })
        }
    }

    impl JsonEncode for StoreData {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field_opt(w, "ready_version", &self.ready_version)?;
            field_opt(w, "rollout_bucket", &self.rollout_bucket)?;
            field_opt(w, "installed_release", &self.installed_release)?;
            field_opt(w, "last_sequence", &self.last_sequence)?;
            field_map(w, "sequences_by_channel", &self.sequences_by_channel)?;
            field_opt(w, "staged_bundle", &self.staged_bundle)?;
            field_opt(w, "installed_bundle", &self.installed_bundle)?;
            field_opt(w, "failed_apply", &self.failed_apply)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for StoreData {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "StoreData")?;
            Ok(Self {
                ready_version: obj.opt("ready_version")?,
                rollout_bucket: obj.opt("rollout_bucket")?,
                installed_release: obj.opt("installed_release")?,
                last_sequence: obj.opt("last_sequence")?,
                sequences_by_channel: obj.def("sequences_by_channel")?,
                staged_bundle: obj.opt("staged_bundle")?,
                installed_bundle: obj.opt("installed_bundle")?,
                failed_apply: obj.opt("failed_apply")?,
            })
        }
    }
}

#[cfg(all(feature = "runtime", any(test, feature = "test-hooks")))]
mod fault_codecs {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::fault::{FaultAction, FaultPlan, FaultRule, FaultSite, LedgerEntry, Timeouts};

    use crate::json::{JsonDecode, JsonEncode, Obj, encode_tagged_newtype, field, field_opt, jerr};

    impl JsonEncode for FaultSite {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            let unit = match self {
                Self::BeforeSwap => "before_swap",
                Self::AfterSwapBeforeSpawn => "after_swap_before_spawn",
                Self::BeforeM => "before_m",
                Self::AfterMBeforeG => "after_m_before_g",
                Self::AfterGBeforeR => "after_g_before_r",
                Self::AfterRBeforeCleanup => "after_r_before_cleanup",
                Self::SharingViolation => "sharing_violation",
                Self::DiskFull => "disk_full",
                Self::FuseMountFail => "fuse_mount_fail",
                Self::RollbackFail => "rollback_fail",
                Self::Custom(name) => return encode_tagged_newtype(w, "custom", name),
            };
            w.str(unit).map_err(jerr)
        }
    }

    impl JsonDecode for FaultSite {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            if let Some(tag) = node.as_str() {
                return match tag {
                    "before_swap" => Ok(Self::BeforeSwap),
                    "after_swap_before_spawn" => Ok(Self::AfterSwapBeforeSpawn),
                    "before_m" => Ok(Self::BeforeM),
                    "after_m_before_g" => Ok(Self::AfterMBeforeG),
                    "after_g_before_r" => Ok(Self::AfterGBeforeR),
                    "after_r_before_cleanup" => Ok(Self::AfterRBeforeCleanup),
                    "sharing_violation" => Ok(Self::SharingViolation),
                    "disk_full" => Ok(Self::DiskFull),
                    "fuse_mount_fail" => Ok(Self::FuseMountFail),
                    "rollback_fail" => Ok(Self::RollbackFail),
                    other => Err(format!("unknown FaultSite variant '{other}'")),
                };
            }
            let obj = Obj::from_node(node, "FaultSite")?;
            let (tag, val) = obj.single_entry()?;
            match tag {
                "custom" => Ok(Self::Custom(String::decode(val)?)),
                other => Err(format!("unknown FaultSite variant '{other}'")),
            }
        }
    }

    impl JsonEncode for FaultAction {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            match self {
                Self::Crash(code) => encode_tagged_newtype(w, "crash", code),
                Self::HangMs(ms) => encode_tagged_newtype(w, "hang_ms", ms),
                Self::Fail(msg) => encode_tagged_newtype(w, "fail", msg),
                Self::RetryThenSucceed { attempts } => {
                    w.begin_object().map_err(jerr)?;
                    w.key("retry_then_succeed").map_err(jerr)?;
                    w.begin_object().map_err(jerr)?;
                    field(w, "attempts", attempts)?;
                    w.end_object().map_err(jerr)?;
                    w.end_object().map_err(jerr)
                }
                Self::IgnoreSigterm => w.str("ignore_sigterm").map_err(jerr),
            }
        }
    }

    impl JsonDecode for FaultAction {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            if let Some(tag) = node.as_str() {
                return match tag {
                    "ignore_sigterm" => Ok(Self::IgnoreSigterm),
                    other => Err(format!("unknown FaultAction variant '{other}'")),
                };
            }
            let obj = Obj::from_node(node, "FaultAction")?;
            let (tag, val) = obj.single_entry()?;
            match tag {
                "crash" => Ok(Self::Crash(i32::decode(val)?)),
                "hang_ms" => Ok(Self::HangMs(u64::decode(val)?)),
                "fail" => Ok(Self::Fail(String::decode(val)?)),
                "retry_then_succeed" => {
                    let inner = Obj::from_node(val, "FaultAction::RetryThenSucceed")?;
                    Ok(Self::RetryThenSucceed {
                        attempts: inner.req("attempts")?,
                    })
                }
                other => Err(format!("unknown FaultAction variant '{other}'")),
            }
        }
    }

    impl JsonEncode for Timeouts {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "exit_wait_ms", &self.exit_wait_ms)?;
            field(w, "main_timeout_ms", &self.main_timeout_ms)?;
            field(w, "first_frame_ms", &self.first_frame_ms)?;
            field(w, "fallback_survival_ms", &self.fallback_survival_ms)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for Timeouts {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "Timeouts")?;
            Ok(Self {
                exit_wait_ms: obj.req("exit_wait_ms")?,
                main_timeout_ms: obj.req("main_timeout_ms")?,
                first_frame_ms: obj.req("first_frame_ms")?,
                fallback_survival_ms: obj.req("fallback_survival_ms")?,
            })
        }
    }

    impl JsonEncode for FaultRule {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "site", &self.site)?;
            field(w, "action", &self.action)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for FaultRule {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "FaultRule")?;
            Ok(Self {
                site: obj.req("site")?,
                action: obj.req("action")?,
            })
        }
    }

    impl JsonEncode for FaultPlan {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "rules", &self.rules)?;
            field(w, "timeouts", &self.timeouts)?;
            field_opt(w, "ledger_path", &self.ledger_path)?;
            field(w, "slow_parent_exit_ms", &self.slow_parent_exit_ms)?;
            field_opt(w, "mode", &self.mode)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for FaultPlan {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "FaultPlan")?;
            Ok(Self {
                rules: obj.def("rules")?,
                timeouts: obj.def("timeouts")?,
                ledger_path: obj.opt("ledger_path")?,
                slow_parent_exit_ms: obj.def("slow_parent_exit_ms")?,
                mode: obj.opt("mode")?,
            })
        }
    }

    impl JsonEncode for LedgerEntry {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "pid", &self.pid)?;
            field(w, "site", &self.site)?;
            field(w, "detail", &self.detail)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for LedgerEntry {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "LedgerEntry")?;
            Ok(Self {
                pid: obj.req("pid")?,
                site: obj.req("site")?,
                detail: obj.req("detail")?,
            })
        }
    }
}

#[cfg(all(
    feature = "delta",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod delta_codecs {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::delta::format::{DEFAULT_FILE_MODE, Entry, PatchManifest};

    use crate::json::{JsonDecode, JsonEncode, Obj, field, field_opt, field_slice, jerr};

    const fn default_mode() -> u32 {
        DEFAULT_FILE_MODE
    }

    impl JsonEncode for PatchManifest {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "format", &self.format)?;
            field_opt(w, "from_sha256", &self.from_sha256)?;
            field_opt(w, "to_sha256", &self.to_sha256)?;
            field_slice(w, "dirs", &self.dirs)?;
            field(w, "entries", &self.entries)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for PatchManifest {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "PatchManifest")?;
            Ok(Self {
                format: obj.req("format")?,
                from_sha256: obj.opt("from_sha256")?,
                to_sha256: obj.opt("to_sha256")?,
                dirs: obj.def("dirs")?,
                entries: obj.req("entries")?,
            })
        }
    }

    impl JsonEncode for Entry {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            match self {
                Self::Copy {
                    path,
                    source,
                    size,
                    sha256,
                    mode,
                } => {
                    field(w, "op", "copy")?;
                    field(w, "path", path)?;
                    field(w, "source", source)?;
                    field(w, "size", size)?;
                    field(w, "sha256", sha256)?;
                    field(w, "mode", mode)?;
                }
                Self::Patch {
                    path,
                    source,
                    base_size,
                    base_sha256,
                    size,
                    sha256,
                    payload_size,
                    mode,
                } => {
                    field(w, "op", "patch")?;
                    field(w, "path", path)?;
                    field(w, "source", source)?;
                    field(w, "base_size", base_size)?;
                    field(w, "base_sha256", base_sha256)?;
                    field(w, "size", size)?;
                    field(w, "sha256", sha256)?;
                    field(w, "payload_size", payload_size)?;
                    field(w, "mode", mode)?;
                }
                Self::Replace {
                    path,
                    size,
                    sha256,
                    mode,
                } => {
                    field(w, "op", "replace")?;
                    field(w, "path", path)?;
                    field(w, "size", size)?;
                    field(w, "sha256", sha256)?;
                    field(w, "mode", mode)?;
                }
                Self::Symlink { path, target } => {
                    field(w, "op", "symlink")?;
                    field(w, "path", path)?;
                    field(w, "target", target)?;
                }
            }
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for Entry {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "Entry")?;
            match obj.req_str("op")? {
                "copy" => Ok(Self::Copy {
                    path: obj.req("path")?,
                    source: obj.req("source")?,
                    size: obj.req("size")?,
                    sha256: obj.req("sha256")?,
                    mode: obj.def_with("mode", default_mode)?,
                }),
                "patch" => Ok(Self::Patch {
                    path: obj.req("path")?,
                    source: obj.req("source")?,
                    base_size: obj.req("base_size")?,
                    base_sha256: obj.req("base_sha256")?,
                    size: obj.req("size")?,
                    sha256: obj.req("sha256")?,
                    payload_size: obj.req("payload_size")?,
                    mode: obj.def_with("mode", default_mode)?,
                }),
                "replace" => Ok(Self::Replace {
                    path: obj.req("path")?,
                    size: obj.req("size")?,
                    sha256: obj.req("sha256")?,
                    mode: obj.def_with("mode", default_mode)?,
                }),
                "symlink" => Ok(Self::Symlink {
                    path: obj.req("path")?,
                    target: obj.req("target")?,
                }),
                other => Err(format!("Entry: unknown op '{other}'")),
            }
        }
    }
}

#[cfg(all(
    feature = "manifest-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod packaging_codecs {
    use rune_json::Node;

    use crate::packaging::bundle_receipt::{
        BundleReceiptArtifact, BundleReceiptDoc, BundleReceiptPatch,
    };

    use crate::json::{JsonDecode, Obj};

    impl JsonDecode for BundleReceiptDoc {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "BundleReceiptDoc")?;
            Ok(Self {
                schema: obj.req("schema")?,
                app_id: obj.def("app_id")?,
                name: obj.def("name")?,
                executable: obj.def("executable")?,
                version: obj.def("version")?,
                build_version: obj.def("build_version")?,
                target: obj.req("target")?,
                signed: obj.def("signed")?,
                notarized: obj.def("notarized")?,
                artifacts: obj.def("artifacts")?,
            })
        }
    }

    impl JsonDecode for BundleReceiptArtifact {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "BundleReceiptArtifact")?;
            Ok(Self {
                format: obj.req("format")?,
                path: obj.req("path")?,
                bytes: obj.def("bytes")?,
                sha256: obj.opt("sha256")?,
                blake3: obj.opt("blake3")?,
                target_key: obj.opt("target_key")?,
                patches: obj.def("patches")?,
            })
        }
    }

    impl JsonDecode for BundleReceiptPatch {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "BundleReceiptPatch")?;
            Ok(Self {
                format: obj.req("format")?,
                path: obj.req("path")?,
                bytes: obj.def("bytes")?,
                sha256: obj.opt("sha256")?,
                from_sha256: obj.req("from_sha256")?,
                to_sha256: obj.opt("to_sha256")?,
            })
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
mod win_assoc_codec {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::win_install::product::WinFileAssoc;

    use crate::json::{JsonDecode, JsonEncode, Obj, field, jerr};

    impl JsonEncode for WinFileAssoc {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "ext", &self.ext)?;
            field(w, "mime", &self.mime)?;
            field(w, "prog_id", &self.prog_id)?;
            field(w, "description", &self.description)?;
            field(w, "role", &self.role)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for WinFileAssoc {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "WinFileAssoc")?;
            Ok(Self {
                ext: obj.req("ext")?,
                mime: obj.def("mime")?,
                prog_id: obj.def("prog_id")?,
                description: obj.def("description")?,
                role: obj.def("role")?,
            })
        }
    }
}

#[cfg(all(
    feature = "win-install",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod win_overlay_codec {
    use rune_json::{JsonSink, JsonWriter, Node};

    use crate::win_install::overlay::SetupMeta;

    use crate::json::{JsonDecode, JsonEncode, Obj, field, field_opt, jerr};

    impl JsonEncode for SetupMeta {
        fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
            w.begin_object().map_err(jerr)?;
            field(w, "name", &self.name)?;
            field_opt(w, "shortcut_basename", &self.shortcut_basename)?;
            field(w, "folder", &self.folder)?;
            field(w, "app_id", &self.app_id)?;
            field(w, "family_prefix", &self.family_prefix)?;
            field(w, "family_ids", &self.family_ids)?;
            field(w, "scheme", &self.scheme)?;
            field(w, "extra_schemes", &self.extra_schemes)?;
            field(w, "file_types", &self.file_types)?;
            field(w, "version", &self.version)?;
            field(w, "exe", &self.exe)?;
            field_opt(w, "companion_dll", &self.companion_dll)?;
            field(w, "app", &self.app)?;
            field(w, "artifact", &self.artifact)?;
            field(w, "feed_channel", &self.feed_channel)?;
            field(w, "build_channel", &self.build_channel)?;
            field(w, "publisher", &self.publisher)?;
            field(w, "homepage", &self.homepage)?;
            field(w, "notification_icon", &self.notification_icon)?;
            field(w, "accepted_artifacts", &self.accepted_artifacts)?;
            field(w, "allowed_existing_exes", &self.allowed_existing_exes)?;
            field_opt(w, "payload_format", &self.payload_format)?;
            w.end_object().map_err(jerr)
        }
    }

    impl JsonDecode for SetupMeta {
        fn decode(node: Node<'_>) -> Result<Self, String> {
            let obj = Obj::from_node(node, "SetupMeta")?;
            Ok(Self {
                name: obj.req("name")?,
                shortcut_basename: obj.opt("shortcut_basename")?,
                folder: obj.def("folder")?,
                app_id: obj.req("app_id")?,
                family_prefix: obj.def("family_prefix")?,
                family_ids: obj.def("family_ids")?,
                scheme: obj.def("scheme")?,
                extra_schemes: obj.def("extra_schemes")?,
                file_types: obj.def("file_types")?,
                version: obj.req("version")?,
                exe: obj.req("exe")?,
                companion_dll: obj.opt("companion_dll")?,
                app: obj.def("app")?,
                artifact: obj.def("artifact")?,
                feed_channel: obj.def("feed_channel")?,
                build_channel: obj.def("build_channel")?,
                publisher: obj.def("publisher")?,
                homepage: obj.def("homepage")?,
                notification_icon: obj.def("notification_icon")?,
                accepted_artifacts: obj.def("accepted_artifacts")?,
                allowed_existing_exes: obj.def("allowed_existing_exes")?,
                payload_format: obj.opt("payload_format")?,
            })
        }
    }
}
