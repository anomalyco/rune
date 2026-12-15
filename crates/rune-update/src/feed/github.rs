//! GitHub Releases update feed with zero-rate-limit CDN `releases/latest/download/latest.json`
//! mode and optional ETag-cached GitHub REST API mode.

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use serde_json::Value;

use crate::model::{DeliveryMode, UpdateError, UpdateOffer};

use super::{
    CheckCtx, Feed, FeedCandidate, FeedOutcome, StaticJsonFeed, VersionPolicy, compare_semver,
    resolve_asset_url,
};

/// Operating mode for [`GitHubReleasesFeed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHubMode {
    /// Zero-rate-limit CDN redirect to `https://github.com/{owner}/{repo}/releases/latest/download/{asset_name}`.
    LatestDownload { asset_name: String },
    /// ETag-cached GitHub REST API `GET {api_base}/repos/{owner}/{repo}/releases/latest`.
    RestApi {
        api_base: String,
        token: Option<String>,
        manifest_asset: String,
    },
}

/// Built-in GitHub Releases feed adapter.
#[derive(Clone, Debug)]
pub struct GitHubReleasesFeed {
    id: String,
    owner: String,
    repo: String,
    web_base: String,
    mode: GitHubMode,
    version_policy: VersionPolicy,
}

impl GitHubReleasesFeed {
    /// Default zero-rate-limit CDN feed reading `releases/latest/download/latest.json`.
    pub fn latest_download(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            id: "github-releases".to_owned(),
            owner: owner.into(),
            repo: repo.into(),
            web_base: "https://github.com".to_owned(),
            mode: GitHubMode::LatestDownload {
                asset_name: "latest.json".to_owned(),
            },
            version_policy: VersionPolicy::SemverNewer,
        }
    }

    /// ETag-cached GitHub REST API feed reading `/repos/{owner}/{repo}/releases/latest`.
    pub fn rest_api(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            id: "github-releases-api".to_owned(),
            owner: owner.into(),
            repo: repo.into(),
            web_base: "https://github.com".to_owned(),
            mode: GitHubMode::RestApi {
                api_base: "https://api.github.com".to_owned(),
                token: None,
                manifest_asset: "latest.json".to_owned(),
            },
            version_policy: VersionPolicy::SemverNewer,
        }
    }

    pub fn with_asset_name(mut self, asset_name: impl Into<String>) -> Self {
        let name = asset_name.into();
        match &mut self.mode {
            GitHubMode::LatestDownload { asset_name } => *asset_name = name,
            GitHubMode::RestApi { manifest_asset, .. } => *manifest_asset = name,
        }
        self
    }

    pub fn with_web_base(mut self, base: impl Into<String>) -> Self {
        self.web_base = base.into().trim_end_matches('/').to_owned();
        self
    }

    pub fn with_api_base(mut self, base: impl Into<String>) -> Self {
        if let GitHubMode::RestApi { api_base, .. } = &mut self.mode {
            *api_base = base.into().trim_end_matches('/').to_owned();
        }
        self
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        if let GitHubMode::RestApi { token: slot, .. } = &mut self.mode {
            *slot = Some(token.into());
        }
        self
    }

    pub fn with_version_policy(mut self, policy: VersionPolicy) -> Self {
        self.version_policy = policy;
        self
    }

    pub fn latest_download_url(&self) -> Option<String> {
        match &self.mode {
            GitHubMode::LatestDownload { asset_name } => Some(format!(
                "{}/{}/{}/releases/latest/download/{}",
                self.web_base, self.owner, self.repo, asset_name
            )),
            GitHubMode::RestApi { .. } => None,
        }
    }

    fn check_rest_api(
        &self,
        api_base: &str,
        token: Option<&str>,
        manifest_asset: &str,
        ctx: &CheckCtx<'_>,
    ) -> Result<FeedOutcome, UpdateError> {
        let api_url = format!(
            "{api_base}/repos/{}/{}/releases/latest",
            self.owner, self.repo
        );
        let mut headers = vec![
            (
                "Accept".to_owned(),
                "application/vnd.github+json".to_owned(),
            ),
            ("User-Agent".to_owned(), "rune-update/0.1".to_owned()),
        ];
        if let Some(tok) = token.filter(|t| !t.is_empty()) {
            headers.push(("Authorization".to_owned(), format!("Bearer {tok}")));
        }

        let fetched = ctx.fetch_manifest_cached(&api_url, &headers)?;
        let rel: Value = serde_json::from_str(&fetched.body)
            .map_err(|e| UpdateError::format(format!("malformed GitHub API release JSON: {e}")))?;

        let tag = rel
            .get("tag_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| UpdateError::format("GitHub release missing tag_name"))?;
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let notes = rel.get("body").and_then(Value::as_str).map(str::to_owned);

        // If the release attaches a manifest asset (default `latest.json`), fetch and parse it
        // with full checksum/signature metadata.
        if let Some(assets) = rel.get("assets").and_then(Value::as_array)
            && let Some(asset) = assets
                .iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(manifest_asset))
            && let Some(raw_dl) = asset.get("browser_download_url").and_then(Value::as_str)
        {
            let dl_url = resolve_asset_url(&api_url, raw_dl, false)?;
            let feed = StaticJsonFeed::new(dl_url)
                .with_id(self.id.clone())
                .with_version_policy(self.version_policy);
            return feed.check(ctx);
        }

        let is_current = match self.version_policy {
            VersionPolicy::Different => version == ctx.current_version,
            VersionPolicy::SemverNewer => match compare_semver(version, ctx.current_version) {
                Some(Ordering::Greater) => false,
                Some(Ordering::Equal | Ordering::Less) => true,
                None => version == ctx.current_version,
            },
        };
        if is_current {
            return Ok(if fetched.from_cache {
                FeedOutcome::NotModified
            } else {
                FeedOutcome::UpToDate
            });
        }

        let html_url = rel
            .get("html_url")
            .and_then(Value::as_str)
            .ok_or_else(|| UpdateError::format("GitHub release missing html_url"))?;
        let safe_html = resolve_asset_url(&api_url, html_url, false)?;

        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version: version.to_owned(),
                channel: ctx.build_channel,
                sequence: None,
                notes,
                delivery: DeliveryMode::ExternalDownload { url: safe_html },
                payload: None,
            },
            app: self.repo.clone(),
            artifact: String::new(),
            channel: ctx.feed_channel.to_owned(),
            target_key: ctx.platform.target_key().to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        })))
    }
    fn external_artifact_url_rest_api(
        &self,
        api_base: &str,
        token: Option<&str>,
        manifest_asset: &str,
        ctx: &CheckCtx<'_>,
        target_slug: &str,
    ) -> Option<String> {
        let api_url = format!(
            "{api_base}/repos/{}/{}/releases/latest",
            self.owner, self.repo
        );
        let body = if let Some(cached) = ctx.cache.and_then(|c| c.get(&api_url)) {
            cached.body
        } else {
            let mut headers = vec![
                (
                    "Accept".to_owned(),
                    "application/vnd.github+json".to_owned(),
                ),
                ("User-Agent".to_owned(), "rune-update/0.1".to_owned()),
            ];
            if let Some(tok) = token.filter(|t| !t.is_empty()) {
                headers.push(("Authorization".to_owned(), format!("Bearer {tok}")));
            }
            ctx.fetch_manifest_cached(&api_url, &headers).ok()?.body
        };
        let rel: Value = serde_json::from_str(&body).ok()?;
        let assets = rel.get("assets")?.as_array()?;
        let asset = assets
            .iter()
            .find(|a| a.get("name").and_then(Value::as_str) == Some(manifest_asset))?;
        let raw_dl = asset.get("browser_download_url")?.as_str()?;
        let dl_url = resolve_asset_url(&api_url, raw_dl, false).ok()?;
        let feed = StaticJsonFeed::new(dl_url)
            .with_id(self.id.clone())
            .with_version_policy(self.version_policy);
        feed.external_artifact_url(ctx, target_slug)
    }
}

impl Feed for GitHubReleasesFeed {
    fn id(&self) -> &str {
        &self.id
    }

    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        match &self.mode {
            GitHubMode::LatestDownload { asset_name } => {
                let url = format!(
                    "{}/{}/{}/releases/latest/download/{}",
                    self.web_base, self.owner, self.repo, asset_name
                );
                let feed = StaticJsonFeed::new(url)
                    .with_id(self.id.clone())
                    .with_version_policy(self.version_policy);
                feed.check(ctx)
            }
            GitHubMode::RestApi {
                api_base,
                token,
                manifest_asset,
            } => self.check_rest_api(api_base, token.as_deref(), manifest_asset, ctx),
        }
    }

    fn external_artifact_url(&self, ctx: &CheckCtx<'_>, target_slug: &str) -> Option<String> {
        match &self.mode {
            GitHubMode::LatestDownload { asset_name } => {
                let url = format!(
                    "{}/{}/{}/releases/latest/download/{}",
                    self.web_base, self.owner, self.repo, asset_name
                );
                let feed = StaticJsonFeed::new(url)
                    .with_id(self.id.clone())
                    .with_version_policy(self.version_policy);
                feed.external_artifact_url(ctx, target_slug)
            }
            GitHubMode::RestApi {
                api_base,
                token,
                manifest_asset,
            } => self.external_artifact_url_rest_api(
                api_base,
                token.as_deref(),
                manifest_asset,
                ctx,
                target_slug,
            ),
        }
    }
}
