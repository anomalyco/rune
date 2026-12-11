//! Embedded WGSL shader sources and build-time BLAKE3 hashes (`build.rs`).
//!
//! Each shader file is embedded once (normalized LF on native; comment- and whitespace-stripped
//! on `wasm32`). Classic and Windfoil uber sources are assembled on demand and cached in a
//! `OnceLock` so `clip.wgsl` and `shader.wgsl` are never duplicated in `.rodata`.

use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/uber_wgsl.rs"));

/// `clip.wgsl` followed by `shader.wgsl`, assembled once on first shader compile.
pub fn classic() -> &'static str {
    static CLASSIC: OnceLock<String> = OnceLock::new();
    CLASSIC.get_or_init(|| [CLIP, "\n", SHADER].concat()).as_str()
}

/// Classic with `outline.wgsl`'s glyph branch spliced in, followed by `outline.wgsl`.
pub fn windfoil() -> &'static str {
    static WINDFOIL: OnceLock<String> = OnceLock::new();
    WINDFOIL
        .get_or_init(|| [CLIP, "\n", SHADER.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1).as_str(), "\n", OUTLINE].concat())
        .as_str()
}

/// Specialized 24 B compact gray-glyph WGSL (`src/shaders/glyph_compact.wgsl`).
pub fn glyph_compact() -> &'static str {
    GLYPH_COMPACT
}

/// Build-time digest covering Rune's built-in WGSL shaders so persisted Vulkan pipeline caches
/// rotate automatically when any built-in shader changes.
#[cfg(any(target_os = "android", target_os = "linux"))]
pub fn vulkan_shader_fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    for part in [
        WINDFOIL_BLAKE3,
        CLASSIC_BLAKE3,
        IMAGE_FAST,
        RECT_OPAQUE,
        RECT_FAST,
        GLYPH_COMPACT,
        LAYER_BLUR,
        BACKDROP_BLUR,
        BACKDROP_COMPOSITE,
        SURFACE_ALPHA,
    ] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// Whether two strings are equal, for constants.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() { return false; }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    true
}
