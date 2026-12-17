#![forbid(unsafe_code)]

//! Fixture-backed, static-first story preview bundle schema, fixed-point HTML/SVG sanitizer,
//! deterministic renderer, per-viewport diff engine, delivery state machine, and symlink-safe
//! `blake3` content-addressed disk format (`rune preview --story <name>`).
//!
//! Shared directly by `rune` (`rune::tooling::preview`) and `rune-cli` (`rune_cli::preview`)
//! with no GPU, windowing, or runtime dependencies.

pub mod assets;
mod blake3;
pub mod bundle;
pub mod codec;
pub mod diff;
pub mod fs_safe;
pub mod manifest;
pub mod mode;
pub mod render;
pub mod sanitize;
pub mod script_summary;
pub mod validate;

pub use bundle::{
    InteractiveInput, NamedBytes, PreviewBuildInput, RenderedBundle, ViewportInput, build_bundle,
    load_manifest, parse_action_script_json, verify_bundle_assets, write_bundle,
};
pub use diff::{
    ViewportDiffInput, compute_viewport_diff, count_html_elements, extract_visible_text_tokens,
    split_exported_html, strip_script_tags,
};
pub use fs_safe::ByteBudget;
pub use manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, FORMAT_ID, GitMetadata,
    HandoffMeasurement, HashedAsset, InteractiveSpec, JSPI_MIN_BROWSERS, MAX_ACTIONS,
    MAX_ASSET_DEPTH, MAX_ASSET_PATH_BYTES, MAX_ASSETS, MAX_MANIFEST_BYTES, MAX_NOTES,
    MAX_RECOMMENDED_HEADERS, MAX_SAMPLE_CHANGES, MAX_SINGLE_ASSET_BYTES, MAX_TOTAL_BUNDLE_BYTES,
    MAX_VIEWPORTS, PreviewManifest, PreviewTheme, RECOMMENDED_INTERACTIVE_WARN_BYTES,
    SCHEMA_VERSION, ScenarioMetadata, SecurityPolicy, ViewportAssets, ViewportDiffStats,
    canonical_security_policy, content_hash, hashed_asset_rel_path, is_safe_path_segment,
    is_safe_relative_asset_path, is_safe_relative_subpath, is_valid_blake3_hex,
    is_windows_reserved_device_name, sanitize_slug,
};
pub use mode::{
    BrowserCapabilities, FallbackReason, PreviewEffect, PreviewEvent, PreviewMode,
    check_interactive_capabilities, step_preview_mode,
};
pub use render::{
    build_security_policy, escape_html, format_bytes, render_chrome_css, render_index_html,
    render_interactive_loader_js, render_snapshot_frame_html,
};
pub use sanitize::{escape_style_text, sanitize_html_fragment, validate_svg_still};

/// Rune git revision captured at compile time (empty when built outside a git or Cargo git
/// checkout), re-exported for `rune::tooling::inspect_socket` so lean builds without `devtools`
/// skip compiling a build script.
#[doc(hidden)]
pub const RUNE_BUILD_REV: &str = env!("RUNE_BUILD_REV");

/// Compile-time compiler, target, and profile fingerprint captured by `build.rs` (`"hot-disabled"`
/// unless the `hot` feature is enabled on a native target), re-exported for `rune::hot`.
#[doc(hidden)]
pub const RUNE_DYLIB_ABI_FINGERPRINT: &str = env!("RUNE_DYLIB_ABI_FINGERPRINT");

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests;
