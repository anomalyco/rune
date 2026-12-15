//! Anomaly Release feed supporting both Release v1 manifests
//! (`{base}/{app}/{artifact}/{channel}.json`) and the Unified Update API
//! (`{base}/api/{latest|beta|dev}/{artifact}/{app}?current=<ver>`).

#![forbid(unsafe_code)]

use std::sync::Arc;

use serde_json::Value;

use crate::model::{
    BuildChannel, Checksum, DeliveryMode, Payload, TargetArch, TargetOs, TargetPlatform,
    UpdateError, UpdateOffer,
};

use super::static_json::{is_up_to_date_for, parse_target_payload_with, req_str};
use super::{
    CheckCtx, Feed, FeedCandidate, FeedOutcome, RequestHook, StaticJsonFeed, VersionPolicy,
    is_valid_channel_segment,
};

/// Default base URL for Anomaly Release manifests.
pub const DEFAULT_SERVICE_URL: &str = "https://anoma.ly/release";

/// Wire protocol used by [`AnomalyFeed`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnomalyProtocol {
    /// Static signed `schema: 1` manifest at `{base}/{app}/{artifact}/{channel}.json`.
    ReleaseV1,
    /// Dynamic update service at `{base}/api/{wire_channel}/{artifact}/{app}?current=<ver>`.
    UnifiedApi,
    /// Picks [`Self::UnifiedApi`] when `service_base`'s path ends in `/update` or `/api`, else
    /// [`Self::ReleaseV1`].
    #[default]
    Auto,
}

/// Built-in Anomaly Release feed supporting `ReleaseV1`, `UnifiedApi`, and `Auto` detection.
#[derive(Clone)]
pub struct AnomalyFeed {
    service_base: String,
    app: String,
    artifact: String,
    channel: String,
    protocol: AnomalyProtocol,
    version_policy: VersionPolicy,
    preferred_targets: Vec<String>,
    request_hook: Option<RequestHook>,
    release_v1: StaticJsonFeed,
}

impl std::fmt::Debug for AnomalyFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnomalyFeed")
            .field("service_base", &self.service_base)
            .field("app", &self.app)
            .field("artifact", &self.artifact)
            .field("channel", &self.channel)
            .field("protocol", &self.effective_protocol())
            .finish()
    }
}

impl AnomalyFeed {
    pub fn new(
        service_base: impl AsRef<str>,
        app: impl Into<String>,
        artifact: impl Into<String>,
        channel: impl Into<String>,
    ) -> Self {
        let base = service_base
            .as_ref()
            .trim()
            .trim_end_matches('/')
            .to_owned();
        let app = app.into();
        let artifact = artifact.into();
        let channel = channel.into();
        let url = format!("{base}/{app}/{artifact}/{channel}.json");
        let release_v1 = StaticJsonFeed::new(url)
            .with_id("anomaly")
            .with_version_policy(VersionPolicy::Different)
            .with_allow_origin_absolute_paths(true)
            .with_require_rollout_percent(true)
            .with_expected_identity(app.clone(), artifact.clone(), channel.clone());
        Self {
            service_base: base,
            app,
            artifact,
            channel,
            protocol: AnomalyProtocol::Auto,
            version_policy: VersionPolicy::Different,
            preferred_targets: Vec::new(),
            request_hook: None,
            release_v1,
        }
    }

    pub fn with_protocol(mut self, protocol: AnomalyProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    pub fn with_version_policy(mut self, policy: VersionPolicy) -> Self {
        self.version_policy = policy;
        self.release_v1 = self.release_v1.with_version_policy(policy);
        self
    }

    pub fn with_preferred_targets(mut self, targets: Vec<String>) -> Self {
        self.preferred_targets = targets.clone();
        self.release_v1 = self.release_v1.with_preferred_targets(targets);
        self
    }

    pub fn with_request_hook(
        self,
        hook: impl Fn(&mut Vec<(String, String)>) + Send + Sync + 'static,
    ) -> Self {
        let arc: RequestHook = std::sync::Arc::new(hook);
        self.with_request_hook_arc(arc)
    }

    pub fn with_request_hook_arc(mut self, hook: RequestHook) -> Self {
        let clone = hook.clone();
        self.request_hook = Some(hook);
        self.release_v1 = self.release_v1.with_request_hook(move |h| clone(h));
        self
    }

    /// Returns the resolved wire protocol (`ReleaseV1` or `UnifiedApi`).
    pub fn effective_protocol(&self) -> AnomalyProtocol {
        match self.protocol {
            AnomalyProtocol::ReleaseV1 => AnomalyProtocol::ReleaseV1,
            AnomalyProtocol::UnifiedApi => AnomalyProtocol::UnifiedApi,
            AnomalyProtocol::Auto => {
                if base_prefers_unified_api(&self.service_base) {
                    AnomalyProtocol::UnifiedApi
                } else {
                    AnomalyProtocol::ReleaseV1
                }
            }
        }
    }

    pub fn manifest_url(&self) -> &str {
        self.release_v1.manifest_url()
    }

    /// Computes the full manifest URL for `current_version` under the active protocol.
    pub fn manifest_url_for(&self, current_version: &str) -> String {
        match self.effective_protocol() {
            AnomalyProtocol::ReleaseV1 | AnomalyProtocol::Auto => {
                self.release_v1.manifest_url().to_owned()
            }
            AnomalyProtocol::UnifiedApi => {
                let api_root = unified_api_root(&self.service_base);
                let wire = unified_wire_channel(&self.channel);
                let base = format!("{api_root}/{wire}/{}/{}", self.artifact, self.app);
                append_current_query(base, current_version)
            }
        }
    }

    /// Preferred Anomaly target keys in priority order (`.tar.zst` first, legacy archive second).
    pub const fn preferred_targets(platform: TargetPlatform) -> &'static [&'static str] {
        match (platform.os, platform.arch) {
            (TargetOs::Macos, TargetArch::Aarch64) => &["macos-arm64-zst", "macos-arm64"],
            (TargetOs::Macos, TargetArch::X86_64) => &["macos-x64-zst", "macos-x64"],
            (TargetOs::Windows, TargetArch::Aarch64) => &["windows-arm64-zst", "windows-arm64"],
            (TargetOs::Windows, TargetArch::X86_64) => &["windows-x64-zst", "windows-x64"],
            (TargetOs::Linux, TargetArch::Aarch64) => &["linux-arm64-zst", "linux-arm64"],
            (TargetOs::Linux, TargetArch::X86_64) => &["linux-x64-zst", "linux-x64"],
        }
    }

    fn target_candidates<'a>(&'a self, ctx: &'a CheckCtx<'a>) -> Vec<&'a str> {
        if !self.preferred_targets.is_empty() {
            return self.preferred_targets.iter().map(String::as_str).collect();
        }
        if !ctx.preferred_targets.is_empty() {
            return ctx.preferred_targets.to_vec();
        }
        Self::preferred_targets(ctx.platform).to_vec()
    }

    fn check_unified(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        let url = self.manifest_url_for(ctx.current_version);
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
        let fetched = ctx.fetch_manifest_cached(&url, &headers)?;
        let outcome = self.parse_unified_body(&fetched.body, &url, ctx)?;
        if fetched.from_cache && matches!(outcome, FeedOutcome::UpToDate) {
            return Ok(FeedOutcome::NotModified);
        }
        Ok(outcome)
    }

    fn parse_unified_body(
        &self,
        body: &str,
        manifest_url: &str,
        ctx: &CheckCtx<'_>,
    ) -> Result<FeedOutcome, UpdateError> {
        let v: Value = serde_json::from_str(body)
            .map_err(|e| UpdateError::format(format!("malformed unified API JSON: {e}")))?;

        let ch = req_str(&v, "channel")?;
        let wire_channel = unified_wire_channel(&self.channel);
        if ch != self.channel && ch != wire_channel {
            return Err(UpdateError::verification(format!(
                "wrong channel in unified manifest: expected {} (or {wire_channel}), got {ch}",
                self.channel
            )));
        }
        // Unified API wire schema: `name` is the artifact/product name (URL segment 3) and
        // `distribution` is the app/distribution slug (URL segment 4).
        let name = req_str(&v, "name")?;
        if name != self.artifact {
            return Err(UpdateError::verification(format!(
                "wrong name in unified manifest: expected {}, got {name}",
                self.artifact
            )));
        }
        let dist = req_str(&v, "distribution")?;
        if dist != self.app {
            return Err(UpdateError::verification(format!(
                "wrong distribution in unified manifest: expected {}, got {dist}",
                self.app
            )));
        }

        let version = req_str(&v, "version")?;
        let minimum = match v.get("minimum") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Err(UpdateError::format(
                    "unified manifest minimum must be boolean",
                ));
            }
        };
        let meta = Some(
            v.get("metadata")
                .filter(|m| m.is_object())
                .ok_or_else(|| UpdateError::format("unified manifest missing metadata object"))?,
        );
        let meta_required = match meta.and_then(|m| m.get("required")) {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Err(UpdateError::format(
                    "unified manifest metadata.required must be boolean",
                ));
            }
        };
        let required = minimum || meta_required;
        let sequence = v
            .get("sequence")
            .or_else(|| meta.and_then(|m| m.get("sequence")))
            .and_then(Value::as_u64);

        let rollout_val = meta
            .and_then(|m| m.get("rollout_percent"))
            .or_else(|| v.get("rollout_percent"));
        let rollout_u64 = match rollout_val {
            None => 100,
            Some(val) => val.as_u64().ok_or_else(|| {
                UpdateError::format(
                    "unified manifest rollout_percent must be an integer in 0..=100",
                )
            })?,
        };
        let rollout_percent = u8::try_from(rollout_u64)
            .ok()
            .filter(|p| *p <= 100)
            .ok_or_else(|| UpdateError::format("unified manifest rollout_percent out of range"))?;

        let notes = meta
            .and_then(|m| m.get("notes").or_else(|| m.get("notes_url")))
            .or_else(|| v.get("notes").or_else(|| v.get("notes_url")))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let candidates = self.target_candidates(ctx);
        let mut selected: Option<(String, Payload)> = None;
        let mut fallback: Option<(String, Payload)> = None;
        let mut alternate_sha256s = Vec::new();

        let targets_obj = meta
            .and_then(|m| m.get("targets"))
            .or_else(|| v.get("targets"))
            .and_then(Value::as_object);

        if let Some(targets) = targets_obj {
            for &cand in &candidates {
                let Some(t) = targets.get(cand) else {
                    continue;
                };
                if selected.is_none() {
                    let payload = parse_target_payload_with(manifest_url, true, cand, t)?;
                    selected = Some((cand.to_owned(), payload));
                } else if fallback.is_none()
                    && let Ok(fb) = parse_target_payload_with(manifest_url, true, cand, t)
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

        if is_up_to_date_for(
            self.version_policy,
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
                channel: BuildChannel::parse(&self.channel),
                sequence,
                notes,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(payload),
            },
            app: self.app.clone(),
            artifact: self.artifact.clone(),
            channel: self.channel.clone(),
            target_key,
            fallback: fallback_payload,
            fallback_target_key,
            alternate_sha256s,
            required,
            rollout_percent,
        })))
    }
}

impl Feed for AnomalyFeed {
    fn id(&self) -> &str {
        self.release_v1.id()
    }

    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        match self.effective_protocol() {
            AnomalyProtocol::UnifiedApi => self.check_unified(ctx),
            AnomalyProtocol::ReleaseV1 | AnomalyProtocol::Auto => {
                if ctx.preferred_targets.is_empty() {
                    let defaults = Self::preferred_targets(ctx.platform);
                    let ctx_with_targets = CheckCtx {
                        preferred_targets: defaults,
                        ..*ctx
                    };
                    self.release_v1.check(&ctx_with_targets)
                } else {
                    self.release_v1.check(ctx)
                }
            }
        }
    }

    fn external_artifact_url(&self, ctx: &CheckCtx<'_>, target_slug: &str) -> Option<String> {
        let slug = target_slug.trim();
        if slug.is_empty()
            || slug.contains(['/', '\\', '?', '#'])
            || slug == "."
            || slug == ".."
            || slug.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return None;
        }
        match self.effective_protocol() {
            AnomalyProtocol::ReleaseV1 | AnomalyProtocol::Auto => Some(format!(
                "{}/{}/{}/{}/{slug}",
                self.service_base, self.app, self.artifact, self.channel
            )),
            AnomalyProtocol::UnifiedApi => {
                let api_root = unified_api_root(&self.service_base);
                let wire = unified_wire_channel(&self.channel);
                let base = format!("{api_root}/{wire}/{}/{}/{slug}", self.artifact, self.app);
                Some(append_current_query(base, ctx.current_version))
            }
        }
    }

    fn with_channel(&self, channel: &str, version_policy: VersionPolicy) -> Option<Arc<dyn Feed>> {
        if !is_valid_channel_segment(channel) {
            return None;
        }
        let mut next = Self::new(&self.service_base, &self.app, &self.artifact, channel.trim())
            .with_protocol(self.protocol)
            .with_version_policy(version_policy);
        if !self.preferred_targets.is_empty() {
            next = next.with_preferred_targets(self.preferred_targets.clone());
        }
        if let Some(ref hook) = self.request_hook {
            next = next.with_request_hook_arc(hook.clone());
        }
        Some(Arc::new(next))
    }
}

fn base_prefers_unified_api(service_base: &str) -> bool {
    let without_query = service_base
        .split(['?', '#'])
        .next()
        .unwrap_or(service_base)
        .trim_end_matches('/');
    let path = without_query
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, p)| p))
        .unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    matches!(last, "update" | "api")
}

fn unified_api_root(service_base: &str) -> String {
    let trimmed = service_base.trim_end_matches('/');
    let path = trimmed
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, p)| p))
        .unwrap_or("");
    if path.rsplit('/').next() == Some("api") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/api")
    }
}

fn unified_wire_channel(channel: &str) -> &str {
    match channel {
        "stable" => "latest",
        other => other,
    }
}

fn append_current_query(mut base: String, current_version: &str) -> String {
    let trimmed = current_version.trim();
    if trimmed.is_empty() {
        return base;
    }
    base.push_str("?current=");
    for b in trimmed.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            base.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            base.push('%');
            base.push(HEX[(b >> 4) as usize] as char);
            base.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    base
}
