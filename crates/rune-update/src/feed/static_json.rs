//! Static JSON release feed supporting canonical Rune/Anomaly `schema: 1` manifests and Tauri
//! flat JSON shorthand manifests.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::sync::Arc;

use serde_json::Value;

use crate::model::{
    BuildChannel, Checksum, DeliveryMode, DeltaPatch, InstallKind, LinuxPkgKind, PatchFormat,
    Payload, TargetArch, TargetOs, UpdateError, UpdateOffer,
};

use super::{
    CheckCtx, Feed, FeedCandidate, FeedOutcome, compare_semver, infer_payload_format,
    resolve_asset_url,
};

/// Optional request hook allowing callers to inject custom HTTP headers (e.g. authorization or
/// user-agent headers) before manifest fetches.
pub type RequestHook = Arc<dyn Fn(&mut Vec<(String, String)>) + Send + Sync>;

/// How a feed decides whether a manifest version is newer than the currently running build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VersionPolicy {
    /// Update only when the offered version is strictly newer by SemVer 2.0.0 comparison.
    #[default]
    SemverNewer,
    /// Update whenever the channel's current release differs from the running build (supports
    /// rollbacks and non-semver channel release names).
    Different,
}

/// Static JSON feed fetching a single manifest URL.
#[derive(Clone)]
pub struct StaticJsonFeed {
    id: String,
    manifest_url: String,
    version_policy: VersionPolicy,
    allow_origin_absolute: bool,
    require_rollout_percent: bool,
    expected_app: Option<String>,
    expected_artifact: Option<String>,
    expected_channel: Option<String>,
    preferred_targets: Vec<String>,
    request_hook: Option<RequestHook>,
}

impl std::fmt::Debug for StaticJsonFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticJsonFeed")
            .field("id", &self.id)
            .field("manifest_url", &self.manifest_url)
            .field("version_policy", &self.version_policy)
            .field("allow_origin_absolute", &self.allow_origin_absolute)
            .finish()
    }
}

impl StaticJsonFeed {
    pub fn new(manifest_url: impl Into<String>) -> Self {
        Self {
            id: "static-json".to_owned(),
            manifest_url: manifest_url.into(),
            version_policy: VersionPolicy::SemverNewer,
            allow_origin_absolute: false,
            require_rollout_percent: false,
            expected_app: None,
            expected_artifact: None,
            expected_channel: None,
            preferred_targets: Vec::new(),
            request_hook: None,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    pub fn with_version_policy(mut self, policy: VersionPolicy) -> Self {
        self.version_policy = policy;
        self
    }

    pub fn with_allow_origin_absolute_paths(mut self, allow: bool) -> Self {
        self.allow_origin_absolute = allow;
        self
    }

    /// When `true`, `schema: 1` manifests missing `release.rollout_percent` fail closed.
    pub fn with_require_rollout_percent(mut self, require: bool) -> Self {
        self.require_rollout_percent = require;
        self
    }

    pub fn with_expected_identity(
        mut self,
        app: impl Into<String>,
        artifact: impl Into<String>,
        channel: impl Into<String>,
    ) -> Self {
        self.expected_app = Some(app.into());
        self.expected_artifact = Some(artifact.into());
        self.expected_channel = Some(channel.into());
        self
    }

    pub fn with_preferred_targets(mut self, targets: Vec<String>) -> Self {
        self.preferred_targets = targets;
        self
    }

    pub fn with_request_hook(
        mut self,
        hook: impl Fn(&mut Vec<(String, String)>) + Send + Sync + 'static,
    ) -> Self {
        self.request_hook = Some(Arc::new(hook));
        self
    }

    pub fn manifest_url(&self) -> &str {
        &self.manifest_url
    }

    /// Parses a fetched JSON manifest body against `ctx`.
    pub fn parse_body(
        &self,
        body: &str,
        ctx: &CheckCtx<'_>,
        from_cache: bool,
    ) -> Result<FeedOutcome, UpdateError> {
        let v: Value = serde_json::from_str(body)
            .map_err(|e| UpdateError::format(format!("malformed JSON manifest: {e}")))?;
        let outcome = if v.get("schema").is_some() {
            self.parse_schema_v1(&v, ctx)?
        } else if self.require_rollout_percent {
            return Err(UpdateError::format(
                "manifest missing required schema: 1 field",
            ));
        } else {
            self.parse_tauri_flat(&v, ctx)?
        };
        if from_cache && matches!(outcome, FeedOutcome::UpToDate) {
            return Ok(FeedOutcome::NotModified);
        }
        Ok(outcome)
    }

    fn target_candidates<'a>(&'a self, ctx: &'a CheckCtx<'a>) -> Vec<&'a str> {
        if !self.preferred_targets.is_empty() {
            return self.preferred_targets.iter().map(String::as_str).collect();
        }
        if !ctx.preferred_targets.is_empty() {
            return ctx.preferred_targets.to_vec();
        }
        // Prefer canonical and legacy-arch AppImage keys before the legacy bare Linux key when
        // callers omit `preferred_targets` on AppImage or unspecified Linux layouts, keeping
        // explicit non-AppImage layouts (`Unpacked`, `Deb`, `Rpm`, `Flatpak`) on `target_key()`.
        match (ctx.platform.os, ctx.platform.arch, ctx.platform.install) {
            (
                TargetOs::Linux,
                TargetArch::X86_64,
                InstallKind::Linux(LinuxPkgKind::AppImage | LinuxPkgKind::Unknown),
            ) => vec![
                "linux-x64-appimage",
                "linux-x86_64-appimage",
                "linux-x86_64",
            ],
            (
                TargetOs::Linux,
                TargetArch::Aarch64,
                InstallKind::Linux(LinuxPkgKind::AppImage | LinuxPkgKind::Unknown),
            ) => vec![
                "linux-arm64-appimage",
                "linux-aarch64-appimage",
                "linux-aarch64",
            ],
            _ => vec![ctx.platform.target_key()],
        }
    }

    fn parse_schema_v1(&self, v: &Value, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        if v.get("schema").and_then(Value::as_u64) != Some(1) {
            return Err(UpdateError::format("unsupported manifest schema version"));
        }
        let app = req_str(v, "app")?;
        let artifact = req_str(v, "artifact")?;
        let channel = req_str(v, "channel")?;
        let sequence = v
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or_else(|| UpdateError::format("manifest missing sequence"))?;

        if let Some(ref exp) = self.expected_app
            && app != *exp
        {
            return Err(UpdateError::verification(format!(
                "wrong app in manifest: expected {exp}, got {app}"
            )));
        }
        if let Some(ref exp) = self.expected_artifact
            && artifact != *exp
        {
            return Err(UpdateError::verification(format!(
                "wrong artifact in manifest: expected {exp}, got {artifact}"
            )));
        }
        if let Some(ref exp) = self.expected_channel
            && channel != *exp
        {
            return Err(UpdateError::verification(format!(
                "wrong channel in manifest: expected {exp}, got {channel}"
            )));
        }

        let rel = v
            .get("release")
            .ok_or_else(|| UpdateError::format("manifest missing release"))?;
        let version = req_str(rel, "version")?;
        let rollout_u64 = match rel.get("rollout_percent") {
            None if self.require_rollout_percent => {
                return Err(UpdateError::format("manifest missing rollout_percent"));
            }
            None => 100,
            Some(val) => val.as_u64().ok_or_else(|| {
                UpdateError::format("manifest rollout_percent must be an integer in 0..=100")
            })?,
        };
        let rollout_percent = u8::try_from(rollout_u64)
            .ok()
            .filter(|p| *p <= 100)
            .ok_or_else(|| UpdateError::format("manifest rollout_percent out of range"))?;
        let required = match rel.get("required") {
            None => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Err(UpdateError::format(
                    "manifest release.required must be boolean",
                ));
            }
        };
        let notes = rel
            .get("notes")
            .or_else(|| rel.get("notes_url"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let candidates = self.target_candidates(ctx);
        let mut selected: Option<(String, Payload)> = None;
        let mut fallback: Option<(String, Payload)> = None;
        let mut alternate_sha256s = Vec::new();

        if let Some(targets) = rel.get("targets").and_then(Value::as_object) {
            for &cand in &candidates {
                let Some(t) = targets.get(cand) else {
                    continue;
                };
                if selected.is_none() {
                    let payload = self.parse_target_payload(cand, t)?;
                    selected = Some((cand.to_owned(), payload));
                } else if fallback.is_none()
                    && let Ok(fb) = self.parse_target_payload(cand, t)
                {
                    if let Checksum::Sha256(_) = fb.checksum {
                        alternate_sha256s.push(fb.checksum.to_hex());
                    }
                    fallback = Some((cand.to_owned(), fb));
                } else if let Some(sha) = t.get("sha256").and_then(Value::as_str)
                    && Checksum::from_hex_sha256(sha).is_ok()
                {
                    alternate_sha256s.push(sha.to_ascii_lowercase());
                }
            }
        }

        let Some((target_key, payload)) = selected else {
            return Ok(FeedOutcome::NoTarget);
        };

        if self.is_up_to_date(
            &version,
            &payload.checksum,
            &alternate_sha256s,
            ctx.current_version,
            ctx.installed_sha256,
        ) {
            return Ok(FeedOutcome::UpToDate);
        }

        if !required && (rollout_percent == 0 || ctx.rollout_bucket >= rollout_percent) {
            return Ok(FeedOutcome::RolloutDeferred { version });
        }

        let (fallback_target_key, fallback_payload) = match fallback {
            Some((key, pl)) => (Some(key), Some(pl)),
            None => (None, None),
        };
        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version,
                channel: BuildChannel::parse(&channel),
                sequence: Some(sequence),
                notes,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(payload),
            },
            app,
            artifact,
            channel,
            target_key,
            fallback: fallback_payload,
            fallback_target_key,
            alternate_sha256s,
            required,
            rollout_percent,
        })))
    }

    fn parse_tauri_flat(&self, v: &Value, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        let version = req_str(v, "version")?;
        let notes = v.get("notes").and_then(Value::as_str).map(str::to_owned);
        let sequence = v.get("sequence").and_then(Value::as_u64);
        let platforms = v
            .get("platforms")
            .and_then(Value::as_object)
            .ok_or_else(|| UpdateError::format("flat JSON manifest missing platforms object"))?;

        let candidates = self.target_candidates(ctx);
        let mut chosen = None;
        for &cand in &candidates {
            if let Some(entry) = platforms.get(cand) {
                chosen = Some((cand, entry));
                break;
            }
        }
        let Some((target_key, entry)) = chosen else {
            return Ok(FeedOutcome::NoTarget);
        };

        let payload = self.parse_target_payload(target_key, entry)?;
        if self.is_up_to_date(
            &version,
            &payload.checksum,
            &[],
            ctx.current_version,
            ctx.installed_sha256,
        ) {
            return Ok(FeedOutcome::UpToDate);
        }

        let channel = ctx.feed_channel.to_owned();
        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version,
                channel: ctx.build_channel,
                sequence,
                notes,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(payload),
            },
            app: self.expected_app.clone().unwrap_or_default(),
            artifact: self.expected_artifact.clone().unwrap_or_default(),
            channel,
            target_key: target_key.to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        })))
    }

    fn parse_target_payload(&self, target_key: &str, t: &Value) -> Result<Payload, UpdateError> {
        parse_target_payload_with(
            &self.manifest_url,
            self.allow_origin_absolute,
            target_key,
            t,
        )
    }

    fn is_up_to_date(
        &self,
        offered: &str,
        checksum: &Checksum,
        alternates: &[String],
        current_version: &str,
        installed_sha256: Option<&str>,
    ) -> bool {
        is_up_to_date_for(
            self.version_policy,
            offered,
            checksum,
            alternates,
            current_version,
            installed_sha256,
        )
    }
    /// Resolves an external download URL for `target_slug` (e.g. `"windows-x64-setup"`) from a
    /// fetched JSON manifest body (`release.targets[slug].url` for `schema: 1`, or flat
    /// `platforms[slug].url`), with architecture alias fallback for Windows setup
    /// (`windows-x64-setup` <-> `windows-x86_64-setup`, `windows-arm64-setup` <->
    /// `windows-aarch64-setup`) and Linux AppImage/`.deb` targets (`linux-x64-appimage` <->
    /// `linux-x86_64-appimage`, `linux-arm64-appimage` <-> `linux-aarch64-appimage`,
    /// `linux-x64-deb` <-> `linux-x86_64-deb`, `linux-arm64-deb` <-> `linux-aarch64-deb`).
    pub fn external_artifact_url_from_body(&self, body: &str, target_slug: &str) -> Option<String> {
        let v: Value = serde_json::from_str(body).ok()?;
        let entries = if v.get("schema").is_some() {
            if v.get("schema").and_then(Value::as_u64) != Some(1) {
                return None;
            }
            if let Some(ref exp) = self.expected_app
                && v.get("app").and_then(Value::as_str) != Some(exp.as_str())
            {
                return None;
            }
            if let Some(ref exp) = self.expected_artifact
                && v.get("artifact").and_then(Value::as_str) != Some(exp.as_str())
            {
                return None;
            }
            if let Some(ref exp) = self.expected_channel
                && v.get("channel").and_then(Value::as_str) != Some(exp.as_str())
            {
                return None;
            }
            v.get("release")?.get("targets")?.as_object()?
        } else {
            v.get("platforms")?.as_object()?
        };

        for cand in external_target_slug_candidates(target_slug) {
            if let Some(raw_url) = entries
                .get(cand)
                .and_then(|t| t.get("url"))
                .and_then(Value::as_str)
            {
                return resolve_asset_url(&self.manifest_url, raw_url, self.allow_origin_absolute)
                    .ok();
            }
        }
        None
    }

    fn fetch_manifest_body(&self, ctx: &CheckCtx<'_>) -> Result<super::ManifestFetch, UpdateError> {
        let mut headers = Vec::new();
        if let Some(ref hook) = self.request_hook {
            hook(&mut headers);
        }
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("accept"))
        {
            headers.push(("Accept".to_owned(), "application/json".to_owned()));
        }
        ctx.fetch_manifest_cached(&self.manifest_url, &headers)
    }
}

fn external_target_slug_candidates(target_slug: &str) -> Vec<&str> {
    let mut out = vec![target_slug];
    let alias = match target_slug {
        "windows-x64-setup" => Some("windows-x86_64-setup"),
        "windows-x86_64-setup" => Some("windows-x64-setup"),
        "windows-arm64-setup" => Some("windows-aarch64-setup"),
        "windows-aarch64-setup" => Some("windows-arm64-setup"),
        "linux-x64-appimage" => Some("linux-x86_64-appimage"),
        "linux-x86_64-appimage" => Some("linux-x64-appimage"),
        "linux-arm64-appimage" => Some("linux-aarch64-appimage"),
        "linux-aarch64-appimage" => Some("linux-arm64-appimage"),
        "linux-x64-deb" => Some("linux-x86_64-deb"),
        "linux-x86_64-deb" => Some("linux-x64-deb"),
        "linux-arm64-deb" => Some("linux-aarch64-deb"),
        "linux-aarch64-deb" => Some("linux-arm64-deb"),
        _ => None,
    };
    if let Some(alt) = alias {
        out.push(alt);
    }
    out
}

impl Feed for StaticJsonFeed {
    fn id(&self) -> &str {
        &self.id
    }

    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        let fetched = self.fetch_manifest_body(ctx)?;
        self.parse_body(&fetched.body, ctx, fetched.from_cache)
    }

    fn external_artifact_url(&self, ctx: &CheckCtx<'_>, target_slug: &str) -> Option<String> {
        let body = if let Some(cached) = ctx.cache.and_then(|c| c.get(&self.manifest_url)) {
            cached.body
        } else {
            self.fetch_manifest_body(ctx).ok()?.body
        };
        self.external_artifact_url_from_body(&body, target_slug)
    }
}

pub(super) fn parse_target_payload_with(
    manifest_url: &str,
    allow_origin_absolute: bool,
    target_key: &str,
    t: &Value,
) -> Result<Payload, UpdateError> {
    let raw_url = req_str(t, "url")?;
    let url = resolve_asset_url(manifest_url, &raw_url, allow_origin_absolute)?;
    let size = t
        .get("size")
        .and_then(Value::as_u64)
        .filter(|&s| s > 0)
        .ok_or_else(|| UpdateError::format("target missing non-zero size"))?;
    let checksum = parse_target_checksum(t)?;
    let signature = t
        .get("signature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let format = infer_payload_format(target_key, &url);
    let target_sha256 = match checksum {
        Checksum::Sha256(_) => Some(checksum.to_hex()),
        Checksum::Sha512(_) => None,
    };
    let deltas = parse_deltas(
        t.get("patches"),
        manifest_url,
        allow_origin_absolute,
        target_sha256.as_deref(),
        size,
    );
    Ok(Payload {
        format,
        url,
        size,
        checksum,
        signature,
        deltas,
    })
}

pub(super) fn is_up_to_date_for(
    version_policy: VersionPolicy,
    offered: &str,
    checksum: &Checksum,
    alternates: &[String],
    current_version: &str,
    installed_sha256: Option<&str>,
) -> bool {
    if let Some(sha) = installed_sha256.filter(|s| !s.is_empty()) {
        let matches_primary =
            matches!(checksum, Checksum::Sha256(_)) && checksum.to_hex().eq_ignore_ascii_case(sha);
        let matches_alt = alternates.iter().any(|alt| alt.eq_ignore_ascii_case(sha));
        if matches_primary || matches_alt {
            return true;
        }
        if version_policy == VersionPolicy::Different {
            return false;
        }
    }
    match version_policy {
        VersionPolicy::Different => offered == current_version,
        VersionPolicy::SemverNewer => match compare_semver(offered, current_version) {
            Some(Ordering::Greater) => false,
            Some(Ordering::Equal | Ordering::Less) => true,
            None => offered == current_version,
        },
    }
}

pub(super) fn req_str(obj: &Value, key: &str) -> Result<String, UpdateError> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| UpdateError::format(format!("manifest missing {key}")))
}

fn parse_target_checksum(obj: &Value) -> Result<Checksum, UpdateError> {
    if let Some(tagged) = obj.get("checksum").and_then(Value::as_str) {
        return Checksum::parse_tagged(tagged);
    }
    if let Some(sha256) = obj.get("sha256").and_then(Value::as_str) {
        return Checksum::from_hex_sha256(sha256);
    }
    if let Some(sha512) = obj.get("sha512").and_then(Value::as_str) {
        return Checksum::from_hex_sha512(sha512);
    }
    Err(UpdateError::format("target missing sha256/sha512 checksum"))
}

fn parse_deltas(
    value: Option<&Value>,
    manifest_url: &str,
    allow_origin_absolute: bool,
    target_sha256: Option<&str>,
    target_size: u64,
) -> Vec<DeltaPatch> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let Some(to_sha) = target_sha256 else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let from_sha = item.get("from_sha256").and_then(Value::as_str)?;
            let from_parsed = Checksum::from_hex_sha256(from_sha).ok()?;
            let from_hex = from_parsed.to_hex();
            let patch_checksum = parse_target_checksum(item).ok()?;
            let patch_hex = patch_checksum.to_hex();
            if from_hex == to_sha || patch_hex == to_sha || patch_hex == from_hex {
                return None;
            }
            let fmt_name = item.get("format").and_then(Value::as_str)?;
            let format = PatchFormat::from_format_name(fmt_name)?;
            let raw_url = item.get("url").and_then(Value::as_str)?;
            let url = resolve_asset_url(manifest_url, raw_url, allow_origin_absolute).ok()?;
            let size = item
                .get("size")
                .and_then(Value::as_u64)
                .filter(|&s| s > 0 && s < target_size)?;
            let from_version = item
                .get("from_version")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let signature = item
                .get("signature")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some(DeltaPatch {
                format,
                url,
                size,
                checksum: patch_checksum,
                from_sha256: from_hex,
                to_sha256: to_sha.to_owned(),
                from_version,
                signature,
            })
        })
        .collect()
}
