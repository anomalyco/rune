#![forbid(unsafe_code)]

//! Explicit delivery state machine for static-first story preview bundles.

use std::fmt;

use super::manifest::InteractiveSpec;

/// Why a preview bundle stays in static comparison mode instead of mounting an interactive scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    NoInteractiveBundle,
    JavaScriptDisabled,
    FileOriginBlocked,
    NoWebAssembly,
    MissingJspi,
    MissingGraphicsBackend,
    LoadFailed,
}

impl FallbackReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoInteractiveBundle => "no-interactive-bundle",
            Self::JavaScriptDisabled => "javascript-disabled",
            Self::FileOriginBlocked => "file-origin-blocked",
            Self::NoWebAssembly => "no-webassembly",
            Self::MissingJspi => "missing-jspi",
            Self::MissingGraphicsBackend => "missing-graphics-backend",
            Self::LoadFailed => "load-failed",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::NoInteractiveBundle => {
                "Static-only preview bundle; no interactive story WASM artifact is attached."
            }
            Self::JavaScriptDisabled => {
                "JavaScript is disabled; showing the static before/after comparison and recorded action trace."
            }
            Self::FileOriginBlocked => {
                "Browser file:// origins block ES module and WASM fetches; serve this folder over local HTTP to try interactive mode."
            }
            Self::NoWebAssembly => {
                "WebAssembly is unavailable in this browser; retaining the static comparison and recorded action trace."
            }
            Self::MissingJspi => {
                "This story build declares JSPI (WebAssembly.Suspending / WebAssembly.promising; Chrome/Edge 137+, Firefox 153+, Safari/iOS 27+). Retaining the static before/after comparison and recorded action trace."
            }
            Self::MissingGraphicsBackend => {
                "Neither WebGPU nor a declared WebGL2 fallback is available in this browser; retaining the static comparison."
            }
            Self::LoadFailed => {
                "Interactive story failed to load; restored the static before/after comparison and recorded action trace."
            }
        }
    }
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// Detected browser runtime capabilities evaluated before allowing on-demand WASM activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserCapabilities {
    pub javascript_enabled: bool,
    pub is_file_origin: bool,
    pub webassembly: bool,
    pub jspi: bool,
    pub webgpu: bool,
    pub webgl2: bool,
}

/// Explicit delivery state machine for a story preview page.
///
/// Mirrors the browser loader's activation phases so illegal states (such as loading WASM when
/// JSPI is absent or without an attached interactive entry) cannot be constructed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewMode {
    /// Zero-JS static comparison (baseline vs head, or head-only when no baseline is supplied).
    StaticComparison { has_baseline: bool },
    /// Static view active with an eligible interactive story waiting behind explicit click.
    InteractiveReady {
        entry_asset: String,
        total_bytes: u64,
        requires_jspi: bool,
    },
    /// Static view retained because a required capability is missing or activation failed.
    StaticFallback { reason: FallbackReason },
    /// Reviewer clicked "Try interactive"; downloading and initializing the story artifact.
    InteractiveLoading { entry_asset: String },
    /// Interactive story canvas presented and active.
    InteractiveActive {
        entry_asset: String,
        handoff_ms: Option<u32>,
    },
}

/// Input events driving [`step_preview_mode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEvent {
    ProbeCapabilities(BrowserCapabilities),
    RequestInteractive,
    InteractiveLoaded { handoff_ms: Option<u32> },
    InteractiveFailed,
    ReturnToStatic,
}

/// Caller-executed effects returned by [`step_preview_mode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEffect {
    RenderStatic,
    ShowFallbackBanner(FallbackReason),
    FetchInteractiveEntry(String),
    MountInteractiveCanvas,
    DisposeInteractiveCanvas,
}

/// Evaluates whether `caps` satisfy `spec`, returning the first blocking [`FallbackReason`].
pub fn check_interactive_capabilities(
    spec: &InteractiveSpec,
    caps: BrowserCapabilities,
) -> Result<(), FallbackReason> {
    if !caps.javascript_enabled {
        return Err(FallbackReason::JavaScriptDisabled);
    }
    if caps.is_file_origin {
        return Err(FallbackReason::FileOriginBlocked);
    }
    if !caps.webassembly {
        return Err(FallbackReason::NoWebAssembly);
    }
    if spec.requires_jspi && !caps.jspi {
        return Err(FallbackReason::MissingJspi);
    }
    let has_gfx = if spec.requires_webgpu {
        caps.webgpu || (spec.supports_webgl2 && caps.webgl2)
    } else {
        caps.webgpu || caps.webgl2
    };
    if !has_gfx {
        return Err(FallbackReason::MissingGraphicsBackend);
    }
    Ok(())
}

/// Pure state transition function for [`PreviewMode`].
///
/// Probing capabilities never fetches WASM; [`PreviewEffect::FetchInteractiveEntry`] is emitted
/// strictly when [`PreviewEvent::RequestInteractive`] arrives in [`PreviewMode::InteractiveReady`].
pub fn step_preview_mode(
    state: &mut PreviewMode,
    spec: Option<&InteractiveSpec>,
    has_baseline: bool,
    event: PreviewEvent,
) -> Vec<PreviewEffect> {
    match event {
        PreviewEvent::ProbeCapabilities(caps) => {
            if !caps.javascript_enabled {
                *state = PreviewMode::StaticFallback {
                    reason: FallbackReason::JavaScriptDisabled,
                };
                return vec![
                    PreviewEffect::RenderStatic,
                    PreviewEffect::ShowFallbackBanner(FallbackReason::JavaScriptDisabled),
                ];
            }
            let Some(spec) = spec else {
                *state = PreviewMode::StaticComparison { has_baseline };
                return vec![PreviewEffect::RenderStatic];
            };
            match check_interactive_capabilities(spec, caps) {
                Ok(()) => {
                    *state = PreviewMode::InteractiveReady {
                        entry_asset: spec.entry_js.clone(),
                        total_bytes: spec.total_bytes,
                        requires_jspi: spec.requires_jspi,
                    };
                    vec![PreviewEffect::RenderStatic]
                }
                Err(reason) => {
                    *state = PreviewMode::StaticFallback { reason };
                    vec![
                        PreviewEffect::RenderStatic,
                        PreviewEffect::ShowFallbackBanner(reason),
                    ]
                }
            }
        }
        PreviewEvent::RequestInteractive => match state {
            PreviewMode::InteractiveReady { entry_asset, .. } => {
                // Moved out of the state it replaces: one copy (for the effect), not two.
                let entry = std::mem::take(entry_asset);
                *state = PreviewMode::InteractiveLoading {
                    entry_asset: entry.clone(),
                };
                vec![PreviewEffect::FetchInteractiveEntry(entry)]
            }
            PreviewMode::StaticComparison { .. } if spec.is_none() => {
                *state = PreviewMode::StaticFallback {
                    reason: FallbackReason::NoInteractiveBundle,
                };
                vec![PreviewEffect::ShowFallbackBanner(
                    FallbackReason::NoInteractiveBundle,
                )]
            }
            PreviewMode::StaticFallback { reason } => {
                vec![PreviewEffect::ShowFallbackBanner(*reason)]
            }
            PreviewMode::StaticComparison { .. }
            | PreviewMode::InteractiveLoading { .. }
            | PreviewMode::InteractiveActive { .. } => Vec::new(),
        },
        PreviewEvent::InteractiveLoaded { handoff_ms } => {
            if let PreviewMode::InteractiveLoading { entry_asset } = state {
                // Moved out of the state it replaces: no copy.
                let entry = std::mem::take(entry_asset);
                *state = PreviewMode::InteractiveActive {
                    entry_asset: entry,
                    handoff_ms,
                };
                vec![PreviewEffect::MountInteractiveCanvas]
            } else {
                Vec::new()
            }
        }
        PreviewEvent::InteractiveFailed => match state {
            PreviewMode::InteractiveLoading { .. } => {
                *state = PreviewMode::StaticFallback {
                    reason: FallbackReason::LoadFailed,
                };
                vec![
                    PreviewEffect::RenderStatic,
                    PreviewEffect::ShowFallbackBanner(FallbackReason::LoadFailed),
                ]
            }
            PreviewMode::InteractiveActive { .. } => {
                *state = PreviewMode::StaticFallback {
                    reason: FallbackReason::LoadFailed,
                };
                vec![
                    PreviewEffect::DisposeInteractiveCanvas,
                    PreviewEffect::RenderStatic,
                    PreviewEffect::ShowFallbackBanner(FallbackReason::LoadFailed),
                ]
            }
            PreviewMode::StaticComparison { .. }
            | PreviewMode::InteractiveReady { .. }
            | PreviewMode::StaticFallback { .. } => Vec::new(),
        },
        PreviewEvent::ReturnToStatic => match state {
            PreviewMode::InteractiveLoading { .. } | PreviewMode::InteractiveActive { .. } => {
                if let Some(spec) = spec {
                    *state = PreviewMode::InteractiveReady {
                        entry_asset: spec.entry_js.clone(),
                        total_bytes: spec.total_bytes,
                        requires_jspi: spec.requires_jspi,
                    };
                } else {
                    *state = PreviewMode::StaticComparison { has_baseline };
                }
                vec![
                    PreviewEffect::DisposeInteractiveCanvas,
                    PreviewEffect::RenderStatic,
                ]
            }
            PreviewMode::StaticComparison { .. }
            | PreviewMode::InteractiveReady { .. }
            | PreviewMode::StaticFallback { .. } => Vec::new(),
        },
    }
}
