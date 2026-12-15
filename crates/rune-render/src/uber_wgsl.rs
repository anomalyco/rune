//! Embedded WGSL shader sources and build-time BLAKE3 hashes (`build.rs`).
//!
//! Each shader file is embedded once (normalized LF on native; comment- and whitespace-stripped
//! on `wasm32`). Classic and Windfoil uber sources are assembled on demand and cached in a
//! `OnceLock` so `clip.wgsl` and `shader.wgsl` are never duplicated in `.rodata`.

#[cfg(not(all(
    target_vendor = "apple",
    feature = "metal-backend",
    not(feature = "metal-wgsl-compiler"),
    not(feature = "wgpu-metal-fallback"),
    not(feature = "gles"),
    not(feature = "test-gpu-noop"),
    not(test),
    not(feature = "test-hooks"),
)))]
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/uber_wgsl.rs"));

/// `clip.wgsl` followed by `shader.wgsl`, assembled once on first shader compile (or its
/// pre-hashed `"b3:<hex>"` sentinel on WGSL-compiler-free Apple builds).
pub fn classic() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        CLASSIC_B3
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static CLASSIC: OnceLock<String> = OnceLock::new();
        CLASSIC.get_or_init(|| [CLIP, "\n", SHADER].concat()).as_str()
    }
}

/// Classic with `outline.wgsl`'s glyph branch spliced in, followed by `outline.wgsl` (or its
/// pre-hashed `"b3:<hex>"` sentinel on WGSL-compiler-free Apple builds).
pub fn windfoil() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        WINDFOIL_B3
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static WINDFOIL: OnceLock<String> = OnceLock::new();
        WINDFOIL
            .get_or_init(|| {
                [
                    CLIP,
                    "\n",
                    SHADER.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1).as_str(),
                    "\n",
                    OUTLINE,
                ]
                .concat()
            })
            .as_str()
    }
}

/// Specialized 24 B compact gray-glyph WGSL (`clip.wgsl` + `glyph_compact.wgsl`).
pub fn glyph_compact() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        GLYPH_COMPACT
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static COMPACT: OnceLock<String> = OnceLock::new();
        COMPACT.get_or_init(|| [CLIP, "\n", GLYPH_COMPACT].concat()).as_str()
    }
}

/// Standalone SIMD32 unfaded 24 B compact gray-glyph WGSL (`glyph_compact_unfaded.wgsl`, no `clip.wgsl`).
pub fn glyph_compact_unfaded() -> &'static str {
    GLYPH_COMPACT_UNFADED
}

/// Specialized 24 B compact dual-source LCD-glyph WGSL (`enable dual_source_blending;` +
/// `clip.wgsl` + `glyph_compact_lcd.wgsl`).
pub fn glyph_compact_lcd() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        GLYPH_COMPACT_LCD
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static COMPACT_LCD: OnceLock<String> = OnceLock::new();
        COMPACT_LCD
            .get_or_init(|| ["enable dual_source_blending;\n", CLIP, "\n", GLYPH_COMPACT_LCD].concat())
            .as_str()
    }
}

/// Standalone SIMD32 unfaded 24 B compact dual-source LCD-glyph WGSL (`enable dual_source_blending;`
/// + `glyph_compact_lcd_unfaded.wgsl`, no `clip.wgsl`).
pub fn glyph_compact_lcd_unfaded() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        GLYPH_COMPACT_LCD_UNFADED
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static COMPACT_LCD_UNFADED: OnceLock<String> = OnceLock::new();
        COMPACT_LCD_UNFADED
            .get_or_init(|| ["enable dual_source_blending;\n", GLYPH_COMPACT_LCD_UNFADED].concat())
            .as_str()
    }
}

/// Specialized outline-free dual-source LCD atlas glyph WGSL (`enable dual_source_blending;` +
/// `clip.wgsl` + `glyph_lcd_atlas.wgsl`).
pub fn glyph_lcd_atlas() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        GLYPH_LCD_ATLAS
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static LCD_ATLAS: OnceLock<String> = OnceLock::new();
        LCD_ATLAS
            .get_or_init(|| ["enable dual_source_blending;\n", CLIP, "\n", GLYPH_LCD_ATLAS].concat())
            .as_str()
    }
}

/// Batched blur-atlas pass WGSL (`blur_atlas.wgsl`).
pub fn blur_atlas() -> &'static str {
    BLUR_ATLAS
}

/// Batched blur-atlas composite WGSL (`clip.wgsl` + `blur_atlas_composite.wgsl`).
pub fn blur_atlas_composite() -> &'static str {
    #[cfg(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    ))]
    {
        BLUR_ATLAS_COMPOSITE
    }
    #[cfg(not(all(
        target_vendor = "apple",
        feature = "metal-backend",
        not(feature = "metal-wgsl-compiler"),
        not(feature = "wgpu-metal-fallback"),
        not(feature = "gles"),
        not(feature = "test-gpu-noop"),
        not(test),
        not(feature = "test-hooks"),
    )))]
    {
        static BLUR_ATLAS_COMP: OnceLock<String> = OnceLock::new();
        BLUR_ATLAS_COMP
            .get_or_init(|| [CLIP, "\n", BLUR_ATLAS_COMPOSITE].concat())
            .as_str()
    }
}

/// Build-time digest covering Rune's built-in WGSL shaders so persisted Vulkan pipeline caches
/// rotate automatically when any built-in shader changes.
#[cfg(any(target_os = "android", target_os = "linux"))]
pub fn vulkan_shader_fingerprint() -> String {
    let mut h = rune_core::blake3::Hasher::new();
    for part in [
        WINDFOIL_BLAKE3,
        CLASSIC_BLAKE3,
        IMAGE_FAST,
        RECT_OPAQUE,
        RECT_FAST,
        GLYPH_COMPACT,
        GLYPH_COMPACT_UNFADED,
        GLYPH_COMPACT_LCD,
        GLYPH_COMPACT_LCD_UNFADED,
        GLYPH_LCD_ATLAS,
        LAYER_BLUR,
        BLUR_ATLAS,
        BLUR_ATLAS_COMPOSITE,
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
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}