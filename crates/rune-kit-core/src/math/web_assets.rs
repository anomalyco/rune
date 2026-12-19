//! Explicit lazy-fetch state machine for browser `wasm32` math assets
//! (`ratex-math.wasm.deflate` and `katex-fonts.pack.deflate`).
//!
//! Plain data in and out so every transition, URL join, fencing token, and offline/404 failure
//! path is unit-tested on native targets; `web_worker` carries out the emitted [`AssetEffect`]s
//! in the browser.

use std::sync::Arc;

use rune::machine::{Attempt, Effects, Seq};

/// Default relative base URL for browser math assets (resolved against `document.baseURI`).
pub(super) const DEFAULT_BASE_URL: &str = "math/";
/// Filename of the raw-deflated `ratex-math.wasm` guest module.
pub(super) const WASM_ASSET_FILE: &str = "ratex-math.wasm.deflate";
/// Filename of the raw-deflated `KF01` KaTeX font pack.
pub(super) const FONTS_ASSET_FILE: &str = "katex-fonts.pack.deflate";
/// Hard byte cap per fetched compressed math asset (~270–300 KiB shipped).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) const MAX_ASSET_FETCH_BYTES: usize = 2 * 1024 * 1024;
/// Browser `fetch` timeout per math asset (milliseconds).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) const ASSET_FETCH_TIMEOUT_MS: i32 = 30_000;

/// The two browser math assets fetched lazily on the first math render.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MathAsset {
    Wasm,
    Fonts,
}

impl MathAsset {
    pub(super) const fn file_name(self) -> &'static str {
        match self {
            Self::Wasm => WASM_ASSET_FILE,
            Self::Fonts => FONTS_ASSET_FILE,
        }
    }

    pub(super) const fn index(self) -> usize {
        match self {
            Self::Wasm => 0,
            Self::Fonts => 1,
        }
    }

    pub(super) const fn expected_sha256(self) -> &'static str {
        match self {
            Self::Wasm => super::wasm_hash::WASM_DEFLATE_SHA256,
            Self::Fonts => super::wasm_hash::KATEX_FONTS_SHA256,
        }
    }
}

/// Returns `true` iff `bytes` matches the pinned 64-character lowercase SHA-256 digest for
/// `asset` in `wasm_hash.rs`, using constant-time byte comparison.
pub(super) fn verify_asset_sha256(asset: MathAsset, bytes: &[u8]) -> bool {
    matches_sha256_hex(bytes, asset.expected_sha256())
}

fn matches_sha256_hex(bytes: &[u8], expected_hex: &str) -> bool {
    let digest = rune_sha::sha256(bytes);
    let actual_hex = rune_sha::hex_lower_32(&digest);
    rune_sha::constant_time_eq(&actual_hex, expected_hex.as_bytes())
}

/// Explicit per-asset lazy-fetch state (`Unloaded | Loading | Ready | Failed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AssetState {
    Unloaded,
    Loading { attempt: Attempt },
    Ready(Arc<[u8]>),
    Failed,
}

/// Combined readiness of both required browser math assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BundleStatus {
    /// Neither asset has failed, and at least one is still unloaded or in flight.
    Pending,
    /// Both assets are fetched and ready to inflate/instantiate.
    Ready,
    /// At least one required asset failed to fetch or decode.
    Failed,
}

/// Input events to [`AssetMachine::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AssetEvent {
    /// A math render was requested; start fetching any `Unloaded` assets.
    EnsureLoaded,
    /// The caller configured a base URL for browser math assets.
    SetBaseUrl(String),
    /// An in-flight browser fetch for `asset` settled (`Some` on success, `None` on failure).
    Fetched { asset: MathAsset, attempt: Attempt, bytes: Option<Arc<[u8]>> },
    /// Previously fetched `Ready` bytes failed inflation or header validation (e.g. corrupt data).
    DecodeFailed { asset: MathAsset },
}

/// Effects returned by [`AssetMachine::step`] for the browser host to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AssetEffect {
    /// Fetch `asset` from `url` and feed the result back via [`AssetEvent::Fetched`].
    Fetch { asset: MathAsset, attempt: Attempt, url: String },
    /// Both assets are now `Ready`; wake Rune and start queued math renders.
    AssetsReady,
    /// The bundle just transitioned to `Failed`; fail queued renders to plain-text fallback.
    AssetsFailed,
}

fn join_asset_url(base_url: &str, asset: MathAsset) -> String {
    let file = asset.file_name();
    let mut url = String::with_capacity(base_url.len() + file.len());
    url.push_str(base_url);
    url.push_str(file);
    url
}

/// Normalizes a caller-supplied base URL: trims surrounding whitespace and ensures non-empty
/// paths end with `'/'` so asset filenames join cleanly.
pub(super) fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with('/') {
        trimmed.to_owned()
    } else {
        let mut out = String::with_capacity(trimmed.len() + 1);
        out.push_str(trimmed);
        out.push('/');
        out
    }
}

/// Explicit state machine coordinating lazy fetching of the browser math `.wasm` module and
/// KaTeX font pack.
#[derive(Clone, Debug)]
pub(super) struct AssetMachine {
    base_url: Box<str>,
    custom_base_url: bool,
    stamped_urls: [Option<Box<str>>; 2],
    wasm: AssetState,
    fonts: AssetState,
    seq: Seq,
}

impl Default for AssetMachine {
    fn default() -> Self {
        Self {
            base_url: Box::from(DEFAULT_BASE_URL),
            custom_base_url: false,
            stamped_urls: [None, None],
            wasm: AssetState::Unloaded,
            fonts: AssetState::Unloaded,
            seq: Seq::default(),
        }
    }
}

impl AssetMachine {
    #[cfg(test)]
    pub(super) fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns `true` iff configuring `normalized` as the explicit base URL changes either
    /// asset's effective fetch URL.
    pub(super) fn base_url_changes_effective_urls(&self, normalized: &str) -> bool {
        self.asset_url(MathAsset::Wasm) != join_asset_url(normalized, MathAsset::Wasm)
            || self.asset_url(MathAsset::Fonts) != join_asset_url(normalized, MathAsset::Fonts)
    }

    pub(super) fn can_apply_stamped_urls(&self) -> bool {
        !self.custom_base_url && self.is_unloaded()
    }

    pub(super) fn apply_stamped_urls(&mut self, wasm: Option<&str>, fonts: Option<&str>) -> bool {
        if !self.can_apply_stamped_urls() {
            return false;
        }
        let mut changed = false;
        for (idx, raw) in [(MathAsset::Wasm.index(), wasm), (MathAsset::Fonts.index(), fonts)] {
            if let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty())
                && self.stamped_urls[idx].as_deref() != Some(trimmed)
            {
                self.stamped_urls[idx] = Some(Box::from(trimmed));
                changed = true;
            }
        }
        changed
    }

    pub(super) fn asset_url(&self, asset: MathAsset) -> String {
        if !self.custom_base_url
            && let Some(stamped) = &self.stamped_urls[asset.index()]
        {
            return stamped.as_ref().to_owned();
        }
        join_asset_url(&self.base_url, asset)
    }

    #[cfg(test)]
    pub(super) fn state(&self, asset: MathAsset) -> &AssetState {
        match asset {
            MathAsset::Wasm => &self.wasm,
            MathAsset::Fonts => &self.fonts,
        }
    }

    pub(super) fn status(&self) -> BundleStatus {
        match (&self.wasm, &self.fonts) {
            (AssetState::Ready(_), AssetState::Ready(_)) => BundleStatus::Ready,
            (AssetState::Failed, _) | (_, AssetState::Failed) => BundleStatus::Failed,
            _ => BundleStatus::Pending,
        }
    }

    pub(super) fn is_unloaded(&self) -> bool {
        matches!(self.wasm, AssetState::Unloaded) && matches!(self.fonts, AssetState::Unloaded)
    }

    pub(super) fn is_failed(&self) -> bool {
        matches!(self.wasm, AssetState::Failed) || matches!(self.fonts, AssetState::Failed)
    }

    pub(super) fn wasm_bytes(&self) -> Option<Arc<[u8]>> {
        match &self.wasm {
            AssetState::Ready(bytes) => Some(Arc::clone(bytes)),
            _ => None,
        }
    }

    pub(super) fn fonts_bytes(&self) -> Option<Arc<[u8]>> {
        match &self.fonts {
            AssetState::Ready(bytes) => Some(Arc::clone(bytes)),
            _ => None,
        }
    }

    pub(super) fn loaded_bytes(&self) -> usize {
        let wasm = match &self.wasm {
            AssetState::Ready(bytes) => bytes.len(),
            _ => 0,
        };
        let fonts = match &self.fonts {
            AssetState::Ready(bytes) => bytes.len(),
            _ => 0,
        };
        wasm.saturating_add(fonts)
    }

    pub(super) fn step(&mut self, event: AssetEvent) -> Effects<AssetEffect> {
        let mut fx = Effects::none();
        match event {
            AssetEvent::EnsureLoaded => {
                if self.is_failed() {
                    return fx;
                }
                if matches!(self.wasm, AssetState::Unloaded) {
                    let attempt = self.seq.next();
                    self.wasm = AssetState::Loading { attempt };
                    fx.push(AssetEffect::Fetch {
                        asset: MathAsset::Wasm,
                        attempt,
                        url: self.asset_url(MathAsset::Wasm),
                    });
                }
                if matches!(self.fonts, AssetState::Unloaded) {
                    let attempt = self.seq.next();
                    self.fonts = AssetState::Loading { attempt };
                    fx.push(AssetEffect::Fetch {
                        asset: MathAsset::Fonts,
                        attempt,
                        url: self.asset_url(MathAsset::Fonts),
                    });
                }
            }
            AssetEvent::SetBaseUrl(raw) => {
                let normalized = normalize_base_url(&raw);
                let url_changed = self.base_url_changes_effective_urls(&normalized);
                self.base_url = normalized.into_boxed_str();
                self.custom_base_url = true;
                self.stamped_urls = [None, None];
                if !url_changed {
                    return fx;
                }
                let was_waiting_on_load = !self.is_failed()
                    && (matches!(self.wasm, AssetState::Loading { .. })
                        || matches!(self.fonts, AssetState::Loading { .. }));
                self.wasm = AssetState::Unloaded;
                self.fonts = AssetState::Unloaded;
                if was_waiting_on_load {
                    for asset in [MathAsset::Wasm, MathAsset::Fonts] {
                        let attempt = self.seq.next();
                        let slot = match asset {
                            MathAsset::Wasm => &mut self.wasm,
                            MathAsset::Fonts => &mut self.fonts,
                        };
                        *slot = AssetState::Loading { attempt };
                        fx.push(AssetEffect::Fetch { asset, attempt, url: self.asset_url(asset) });
                    }
                }
            }
            AssetEvent::Fetched { asset, attempt, bytes } => {
                let matches_inflight = match asset {
                    MathAsset::Wasm => {
                        matches!(self.wasm, AssetState::Loading { attempt: expected } if expected == attempt)
                    }
                    MathAsset::Fonts => {
                        matches!(self.fonts, AssetState::Loading { attempt: expected } if expected == attempt)
                    }
                };
                if !matches_inflight {
                    return fx;
                }
                let was_failed = self.is_failed();
                match bytes {
                    Some(data) if !data.is_empty() && !was_failed => {
                        match asset {
                            MathAsset::Wasm => self.wasm = AssetState::Ready(data),
                            MathAsset::Fonts => self.fonts = AssetState::Ready(data),
                        }
                        if matches!((&self.wasm, &self.fonts), (AssetState::Ready(_), AssetState::Ready(_))) {
                            fx.push(AssetEffect::AssetsReady);
                        }
                    }
                    _ => {
                        match asset {
                            MathAsset::Wasm => {
                                self.wasm = AssetState::Failed;
                                if matches!(self.fonts, AssetState::Ready(_)) {
                                    self.fonts = AssetState::Unloaded;
                                }
                            }
                            MathAsset::Fonts => {
                                self.fonts = AssetState::Failed;
                                if matches!(self.wasm, AssetState::Ready(_)) {
                                    self.wasm = AssetState::Unloaded;
                                }
                            }
                        }
                        if !was_failed {
                            fx.push(AssetEffect::AssetsFailed);
                        }
                    }
                }
            }
            AssetEvent::DecodeFailed { asset } => {
                let was_failed = self.is_failed();
                let was_ready = match asset {
                    MathAsset::Wasm => matches!(self.wasm, AssetState::Ready(_)),
                    MathAsset::Fonts => matches!(self.fonts, AssetState::Ready(_)),
                };
                if was_ready {
                    match asset {
                        MathAsset::Wasm => {
                            self.wasm = AssetState::Failed;
                            if matches!(self.fonts, AssetState::Ready(_)) {
                                self.fonts = AssetState::Unloaded;
                            }
                        }
                        MathAsset::Fonts => {
                            self.fonts = AssetState::Failed;
                            if matches!(self.wasm, AssetState::Ready(_)) {
                                self.wasm = AssetState::Unloaded;
                            }
                        }
                    }
                    if !was_failed {
                        fx.push(AssetEffect::AssetsFailed);
                    }
                }
            }
        }
        fx
    }
}

#[cfg(test)]
#[path = "web_assets_tests.rs"]
mod tests;
