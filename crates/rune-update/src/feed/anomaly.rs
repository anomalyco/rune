//! Anomaly Release protocol v1 preset (`https://anoma.ly/release/<app>/<artifact>/<channel>.json`).

#![forbid(unsafe_code)]

use crate::model::{TargetArch, TargetOs, TargetPlatform, UpdateError};

use super::{CheckCtx, Feed, FeedOutcome, RequestHook, StaticJsonFeed, VersionPolicy};

/// Default base URL for Anomaly Release manifests.
pub const DEFAULT_SERVICE_URL: &str = "https://anoma.ly/release";

/// Built-in Anomaly Release feed preset wrapping [`StaticJsonFeed`] with origin-absolute asset
/// resolution and [`VersionPolicy::Different`].
#[derive(Clone, Debug)]
pub struct AnomalyFeed {
    inner: StaticJsonFeed,
}

impl AnomalyFeed {
    pub fn new(
        service_base: impl AsRef<str>,
        app: impl Into<String>,
        artifact: impl Into<String>,
        channel: impl Into<String>,
    ) -> Self {
        let app = app.into();
        let artifact = artifact.into();
        let channel = channel.into();
        let url = format!(
            "{}/{app}/{artifact}/{channel}.json",
            service_base.as_ref().trim_end_matches('/')
        );
        let inner = StaticJsonFeed::new(url)
            .with_id("anomaly")
            .with_version_policy(VersionPolicy::Different)
            .with_allow_origin_absolute_paths(true)
            .with_expected_identity(app, artifact, channel);
        Self { inner }
    }

    pub fn with_preferred_targets(mut self, targets: Vec<String>) -> Self {
        self.inner = self.inner.with_preferred_targets(targets);
        self
    }

    pub fn with_request_hook(
        mut self,
        hook: impl Fn(&mut Vec<(String, String)>) + Send + Sync + 'static,
    ) -> Self {
        self.inner = self.inner.with_request_hook(hook);
        self
    }

    pub fn with_request_hook_arc(mut self, hook: RequestHook) -> Self {
        self.inner = self.inner.with_request_hook(move |h| hook(h));
        self
    }

    pub fn manifest_url(&self) -> &str {
        self.inner.manifest_url()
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
}

impl Feed for AnomalyFeed {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        if ctx.preferred_targets.is_empty() {
            let defaults = Self::preferred_targets(ctx.platform);
            let ctx_with_targets = CheckCtx {
                preferred_targets: defaults,
                ..*ctx
            };
            self.inner.check(&ctx_with_targets)
        } else {
            self.inner.check(ctx)
        }
    }
}
