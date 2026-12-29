//! Embedded WGSL shader sources and precomputed BLAKE3 hashes (`uber_wgsl_gen.rs.inc`).
//!
//! Each shader file is embedded once (LF-normalized `src/shaders/*.wgsl` via `include_str!` on
//! native; token-exact minified literals on `wasm32` (with the shared `SPATIAL_PREAMBLE`
//! deduplicated across `SHADER` and the clip-assembled glyph shaders); pre-hashed `"b3:<64-hex>"`
//! sentinels on WGSL-compiler-free direct native builds). Classic and Windfoil uber sources are
//! assembled on demand and cached in a `OnceLock` so `clip.wgsl` and `shader.wgsl` are never
//! duplicated in `.rodata`.
//!
//! `uber_wgsl_gen.rs.inc` is checked byte-for-byte by `uber_wgsl_gen_tests`; regenerate it with
//! `UPDATE_UBER_WGSL=1 cargo test -p rune-render-core --lib -- generated_uber_wgsl_is_up_to_date`.
//! When runtime WGSL compilation is enabled, [`classic_blake3`] and [`windfoil_blake3`] compute
//! live BLAKE3 digests lazily via `OnceLock` from the embedded `include_str!` sources so editing
//! any `.wgsl` file invalidates stale precompiled bytecode immediately. Full cross-backend archive
//! freshness runs unconditionally in `cargo test -p rune-render-fx` via
//! `fx_wgsl_gen_tests::checked_in_fx_tree_has_zero_stale_shaders_and_archives_are_fresh`.
//!
//! FX WGSL shader constants, helpers, and FX DXBC metadata (`5` FX `.wgsl` files and `33` FX
//! stage keys into `effects_dx12.dxbc`) live in `fx_wgsl_gen.rs.inc` via the sibling `fx_wgsl.rs` module
//! (mounted below and re-exported transparently until `rune-render-fx` splits into its own crate).

#![cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]

#[macro_export]
#[doc(hidden)]
macro_rules! lean_native_select {
    (lean => $lean:expr, full => $full:expr $(,)?) => {{
        #[cfg(all(
            any(
                all(
                    target_vendor = "apple",
                    feature = "metal-backend",
                    not(feature = "metal-wgsl-compiler"),
                    not(feature = "wgsl-compiler"),
                    not(feature = "wgpu-metal-fallback"),
                ),
                all(
                    target_os = "windows",
                    not(feature = "wgsl-compiler"),
                ),
                all(
                    any(target_os = "linux", target_os = "android"),
                    not(feature = "wgsl-compiler"),
                ),
            ),
            not(feature = "gles"),
            not(feature = "test-gpu-noop"),
            not(test),
            not(feature = "test-hooks"),
        ))]
        {
            $lean
        }
        #[cfg(not(all(
            any(
                all(
                    target_vendor = "apple",
                    feature = "metal-backend",
                    not(feature = "metal-wgsl-compiler"),
                    not(feature = "wgsl-compiler"),
                    not(feature = "wgpu-metal-fallback"),
                ),
                all(
                    target_os = "windows",
                    not(feature = "wgsl-compiler"),
                ),
                all(
                    any(target_os = "linux", target_os = "android"),
                    not(feature = "wgsl-compiler"),
                ),
            ),
            not(feature = "gles"),
            not(feature = "test-gpu-noop"),
            not(test),
            not(feature = "test-hooks"),
        )))]
        {
            $full
        }
    }};
}

#[doc(hidden)]
pub use crate::lean_native_select;

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) const PINNED_OFF_WASM: &str = "const PINNED_KIND:f32=-1.0;";
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) const FS_ENTRY_WASM: &str = "@fragment fn fs(i:Out)->@location(0)vec4<f32>{";
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) const SUBPIXEL_OFF_WASM: &str = "const OUTLINE_SUBPIXEL:bool=false;";

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const PINNED_OFF: &str = crate::shader_consts::PINNED_KIND_OFF_DECL;
#[cfg(target_arch = "wasm32")]
pub(crate) const PINNED_OFF: &str = PINNED_OFF_WASM;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const FS_ENTRY: &str = crate::shader_consts::FS_ENTRY_DECL;
#[cfg(target_arch = "wasm32")]
pub(crate) const FS_ENTRY: &str = FS_ENTRY_WASM;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const SUBPIXEL_OFF: &str = crate::shader_consts::OUTLINE_SUBPIXEL_OFF_DECL;
#[cfg(target_arch = "wasm32")]
pub(crate) const SUBPIXEL_OFF: &str = SUBPIXEL_OFF_WASM;

#[cfg(any(feature = "uber-shaders", test))]
include!("uber_wgsl_gen.rs.inc");

#[cfg(not(any(feature = "uber-shaders", test)))]
mod flat_core_stub {
    #[cfg(all(target_os = "macos", feature = "metal-backend"))]
    const EMPTY_BYTES: &[u8] = &[];

    macro_rules! empty_strs {
        ($($name:ident),* $(,)?) => {
            $(pub(crate) const $name: &str = "";)*
        };
    }

    #[cfg(target_os = "windows")]
    macro_rules! empty_dxbc_pairs {
        ($($name:ident),* $(,)?) => {
            $(pub(crate) const $name: [&str; 2] = [""; 2];)*
        };
    }

    empty_strs!(
        CLIP,
        GLYPH_COMPACT,
        GLYPH_COMPACT_LCD,
        GLYPH_COMPACT_LCD_UNFADED,
        GLYPH_LCD_ATLAS,
        IMAGE_FAST,
        RECT_OPAQUE,
        SURFACE_ALPHA,
    );

    pub(crate) const RECT_FAST: &str = lean_native_select!(
        lean => "b3:79147f988c72afb4dcbc0e49de2872baa44b913e9c928165398ec5509cc24465",
        full => include_str!("shaders/rect_fast.wgsl"),
    );

    pub(crate) const GLYPH_COMPACT_UNFADED: &str = lean_native_select!(
        lean => "b3:a489e435363cf745a1a58b57501fb7971367023261e4af170df150154ae7f676",
        full => include_str!("shaders/glyph_compact_unfaded.wgsl"),
    );

    #[cfg(all(target_os = "macos", feature = "metal-backend"))]
    pub(crate) static UBER_WINDFOIL_NATIVE_METALLIB_BYTES: &[u8] = EMPTY_BYTES;

    #[cfg(target_os = "windows")]
    pub(crate) const PINNED_DXBC_FS_KEYS: [&str; 7] = [""; 7];
    #[cfg(target_os = "windows")]
    pub(crate) const PINNED_WGSL_BLAKE3: [&str; 7] = [""; 7];
    #[cfg(target_os = "windows")]
    empty_dxbc_pairs!(
        ALPHA_DXBC_KEYS,
        GLYPH_COMPACT_DXBC_KEYS,
        GLYPH_COMPACT_LCD_DXBC_KEYS,
        GLYPH_COMPACT_LCD_GRAY_DXBC_KEYS,
        GLYPH_COMPACT_LCD_UNFADED_DXBC_KEYS,
        GLYPH_COMPACT_UNFADED_DXBC_KEYS,
        GLYPH_LCD_ATLAS_DXBC_KEYS,
        IMAGE_FAST_DXBC_KEYS,
        RECT_FAST_DXBC_KEYS,
        RECT_OPAQUE_DXBC_KEYS,
    );

    #[cfg(target_os = "windows")]
    empty_strs!(
        GLYPH_COMPACT_LCD_UNFADED_WGSL_BLAKE3,
        GLYPH_COMPACT_LCD_WGSL_BLAKE3,
        GLYPH_COMPACT_UNFADED_WGSL_BLAKE3,
        GLYPH_COMPACT_WGSL_BLAKE3,
        GLYPH_LCD_ATLAS_WGSL_BLAKE3,
        IMAGE_FAST_WGSL_BLAKE3,
        RECT_FAST_WGSL_BLAKE3,
        RECT_OPAQUE_WGSL_BLAKE3,
        UBER_DUAL_DXBC_FS_KEY,
        UBER_DUAL_DXBC_VS_KEY,
        UBER_DXBC_FS_KEY,
        PINNED_RECT_DXBC_VS_KEY,
        UBER_DXBC_VS_KEY,
    );
}

#[cfg(not(any(feature = "uber-shaders", test)))]
pub(crate) use flat_core_stub::*;
#[cfg(not(any(feature = "uber-shaders", test)))]
#[doc(hidden)]
pub const CLASSIC_BLAKE3: &str = "";
#[cfg(not(any(feature = "uber-shaders", test)))]
#[doc(hidden)]
pub const WINDFOIL_BLAKE3: &str = "";
#[cfg(all(not(any(feature = "uber-shaders", test)), target_os = "macos", feature = "metal-backend"))]
#[doc(hidden)]
pub static UBER_NATIVE_METALLIB_BYTES: &[u8] = &[];

/// Fast solid and circular-rounded `Kind::Rect` shader source (or `"b3:<hex>"` sentinel on
/// WGSL-compiler-free native builds) used when `Uber::FlatCore` boots without `uber-shaders`.
#[cfg(not(any(feature = "uber-shaders", test)))]
#[inline]
pub(crate) const fn rect_fast() -> &'static str {
    RECT_FAST
}

/// Live BLAKE3 hex digest of Classic uber WGSL (`clip.wgsl` + `shader.wgsl`, LF-normalized),
/// computed lazily once from the embedded `include_str!` sources when runtime WGSL compilation is
/// enabled, or the checked-in `CLASSIC_BLAKE3` on lean native / `wasm32` builds.
#[cfg(not(any(feature = "uber-shaders", test)))]
#[doc(hidden)]
pub fn classic_blake3() -> &'static str {
    CLASSIC_BLAKE3
}

#[cfg(any(feature = "uber-shaders", test))]
#[doc(hidden)]
pub fn classic_blake3() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        CLASSIC_BLAKE3
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        lean_native_select!(
            lean => CLASSIC_BLAKE3,
            full => {
                static HASH: std::sync::OnceLock<rune_core::blake3::HexString> =
                    std::sync::OnceLock::new();
                HASH.get_or_init(|| {
                    let mut h = rune_core::blake3::Hasher::new();
                    let update_lf = |h: &mut rune_core::blake3::Hasher, s: &str| {
                        if s.contains('\r') {
                            h.update(s.replace("\r\n", "\n").as_bytes());
                        } else {
                            h.update(s.as_bytes());
                        }
                    };
                    update_lf(&mut h, CLIP);
                    h.update(b"\n");
                    update_lf(&mut h, SHADER);
                    h.finalize().to_hex()
                })
                .as_str()
            },
        )
    }
}

/// Live BLAKE3 hex digest of Windfoil uber WGSL (LF-normalized), computed lazily once from the
/// embedded `include_str!` sources when runtime WGSL compilation is enabled, or the checked-in
/// `WINDFOIL_BLAKE3` on lean native / `wasm32` builds.
#[cfg(not(any(feature = "uber-shaders", test)))]
#[doc(hidden)]
pub fn windfoil_blake3() -> &'static str {
    WINDFOIL_BLAKE3
}

#[cfg(any(feature = "uber-shaders", test))]
#[doc(hidden)]
pub fn windfoil_blake3() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        WINDFOIL_BLAKE3
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        lean_native_select!(
            lean => WINDFOIL_BLAKE3,
            full => {
                static HASH: std::sync::OnceLock<rune_core::blake3::HexString> =
                    std::sync::OnceLock::new();
                HASH.get_or_init(|| {
                    let mut h = rune_core::blake3::Hasher::new();
                    let update_lf = |h: &mut rune_core::blake3::Hasher, s: &str| {
                        if s.contains('\r') {
                            h.update(s.replace("\r\n", "\n").as_bytes());
                        } else {
                            h.update(s.as_bytes());
                        }
                    };
                    update_lf(&mut h, CLIP);
                    h.update(b"\n");
                    if let Some((before, after)) = SHADER.split_once(GLYPH_BRANCH) {
                        update_lf(&mut h, before);
                        update_lf(&mut h, OUTLINE_BRANCH);
                        update_lf(&mut h, after);
                    } else {
                        let shader_lf = SHADER.replace("\r\n", "\n");
                        h.update(shader_lf.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1).as_bytes());
                    }
                    h.update(b"\n");
                    update_lf(&mut h, OUTLINE);
                    h.finalize().to_hex()
                })
                .as_str()
            },
        )
    }
}

/// `clip.wgsl` followed by `shader.wgsl`, assembled once on first shader compile (or its
/// pre-hashed `"b3:<hex>"` sentinel on WGSL-compiler-free direct native builds).
#[cfg(not(any(feature = "uber-shaders", test)))]
pub fn classic() -> &'static str { "" }

#[cfg(any(feature = "uber-shaders", test))]
pub fn classic() -> &'static str {
    rune_gpu::register_uber_shader_library();
    lean_native_select!(
        lean => CLASSIC_B3,
        full => {
            static CLASSIC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            CLASSIC
                .get_or_init(|| {
                    #[cfg(target_arch = "wasm32")]
                    { [CLIP, "\n", SPATIAL_PREAMBLE, "\n", SHADER].concat() }
                    #[cfg(not(target_arch = "wasm32"))]
                    { [CLIP, "\n", SHADER].concat() }
                })
                .as_str()
        },
    )
}

/// Classic with `outline.wgsl`'s glyph branch spliced in, followed by `outline.wgsl` (or its
/// pre-hashed `"b3:<hex>"` sentinel on WGSL-compiler-free direct native builds).
#[cfg(not(any(feature = "uber-shaders", test)))]
pub fn windfoil() -> &'static str { "" }

#[cfg(any(feature = "uber-shaders", test))]
pub fn windfoil() -> &'static str {
    rune_gpu::register_uber_shader_library();
    lean_native_select!(
        lean => WINDFOIL_B3,
        full => {
            static WINDFOIL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            WINDFOIL
                .get_or_init(|| {
                    let body = SHADER.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1);
                    #[cfg(target_arch = "wasm32")]
                    { [CLIP, "\n", SPATIAL_PREAMBLE, "\n", body.as_str(), "\n", OUTLINE].concat() }
                    #[cfg(not(target_arch = "wasm32"))]
                    { [CLIP, "\n", body.as_str(), "\n", OUTLINE].concat() }
                })
                .as_str()
        },
    )
}

/// Pre-hashed `"b3:<64-hex>"` sentinel for Windfoil's dual-source subpixel variant on lean
/// native builds, or `None` when raw WGSL assembly is active.
#[inline]
pub fn dual_sentinel() -> Option<&'static str> {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { None }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(lean => Some(DUAL_B3), full => None)
    }
}

/// Pre-hashed `"b3:<64-hex>"` sentinel for Classic uber pinned to `kind` on lean native builds,
/// or `None` when raw WGSL assembly is active (or `kind` has no pinned variant).
#[inline]
pub fn pinned_classic_sentinel(kind: u32) -> Option<&'static str> {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { let _ = kind; None }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(lean => pinned_classic_b3(kind), full => { let _ = kind; None })
    }
}

/// Pre-hashed `"b3:<64-hex>"` sentinel for Windfoil uber pinned to `kind` on lean native builds,
/// or `None` when raw WGSL assembly is active (or `kind` has no pinned variant).
#[inline]
pub fn pinned_windfoil_sentinel(kind: u32) -> Option<&'static str> {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { let _ = kind; None }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(lean => pinned_windfoil_b3(kind), full => { let _ = kind; None })
    }
}

/// Specialized 24 B compact gray-glyph WGSL (`clip.wgsl` + `glyph_compact.wgsl`).
pub fn glyph_compact() -> &'static str {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { "" }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(
            lean => GLYPH_COMPACT,
            full => {
                static COMPACT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                COMPACT
                    .get_or_init(|| {
                        #[cfg(target_arch = "wasm32")]
                        { [CLIP, "\n", SPATIAL_PREAMBLE, "\n", GLYPH_COMPACT].concat() }
                        #[cfg(not(target_arch = "wasm32"))]
                        { [CLIP, "\n", GLYPH_COMPACT].concat() }
                    })
                    .as_str()
            },
        )
    }
}

/// Standalone SIMD32 unfaded 24 B compact gray-glyph WGSL (`glyph_compact_unfaded.wgsl`, no `clip.wgsl`).
pub fn glyph_compact_unfaded() -> &'static str {
    GLYPH_COMPACT_UNFADED
}

/// Specialized 24 B compact dual-source LCD-glyph WGSL (`enable dual_source_blending;` +
/// `clip.wgsl` + `glyph_compact_lcd.wgsl`).
pub fn glyph_compact_lcd() -> &'static str {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { "" }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(
            lean => GLYPH_COMPACT_LCD,
            full => {
                static COMPACT_LCD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                COMPACT_LCD
                    .get_or_init(|| {
                        #[cfg(target_arch = "wasm32")]
                        { ["enable dual_source_blending;\n", CLIP, "\n", SPATIAL_PREAMBLE, "\n", GLYPH_COMPACT_LCD].concat() }
                        #[cfg(not(target_arch = "wasm32"))]
                        { ["enable dual_source_blending;\n", CLIP, "\n", GLYPH_COMPACT_LCD].concat() }
                    })
                    .as_str()
            },
        )
    }
}

/// Standalone SIMD32 unfaded 24 B compact dual-source LCD-glyph WGSL (`enable dual_source_blending;`
/// + `glyph_compact_lcd_unfaded.wgsl`, no `clip.wgsl`).
pub fn glyph_compact_lcd_unfaded() -> &'static str {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { "" }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(
            lean => GLYPH_COMPACT_LCD_UNFADED,
            full => {
                static COMPACT_LCD_UNFADED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                COMPACT_LCD_UNFADED
                    .get_or_init(|| ["enable dual_source_blending;\n", GLYPH_COMPACT_LCD_UNFADED].concat())
                    .as_str()
            },
        )
    }
}

/// Specialized outline-free dual-source LCD atlas glyph WGSL (`enable dual_source_blending;` +
/// `clip.wgsl` + `glyph_lcd_atlas.wgsl`).
pub fn glyph_lcd_atlas() -> &'static str {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    { "" }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        lean_native_select!(
            lean => GLYPH_LCD_ATLAS,
            full => {
                static LCD_ATLAS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                LCD_ATLAS
                    .get_or_init(|| {
                        #[cfg(target_arch = "wasm32")]
                        { ["enable dual_source_blending;\n", CLIP, "\n", SPATIAL_PREAMBLE, "\n", GLYPH_LCD_ATLAS].concat() }
                        #[cfg(not(target_arch = "wasm32"))]
                        { ["enable dual_source_blending;\n", CLIP, "\n", GLYPH_LCD_ATLAS].concat() }
                    })
                    .as_str()
            },
        )
    }
}

/// Build-time digest covering only the Classic and Windfoil uber shaders so the startup-critical
/// Vulkan uber pipeline cache (`vku-*.bin`) stays small and survives unrelated auxiliary shader edits.
#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows", all(test, not(target_arch = "wasm32"))))]
pub fn vulkan_uber_shader_fingerprint() -> String {
    let mut h = rune_core::blake3::Hasher::new();
    #[cfg(not(any(feature = "uber-shaders", test)))]
    let parts = ["flat-core", RECT_FAST];
    #[cfg(any(feature = "uber-shaders", test))]
    let parts = [classic_blake3(), windfoil_blake3()];
    for part in parts {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// Build-time digest covering Rune's 14 non-uber built-in WGSL shaders so the auxiliary Vulkan
/// pipeline cache (`vk-*.bin`) rotates automatically when any secondary or effect shader changes.
#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows", all(test, not(target_arch = "wasm32"))))]
pub fn vulkan_shader_fingerprint() -> String {
    let mut h = rune_core::blake3::Hasher::new();
    let mut feed = |part: &str| {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    };
    #[cfg(not(any(feature = "uber-shaders", test)))]
    for part in ["flat-core", RECT_FAST, GLYPH_COMPACT_UNFADED] {
        feed(part);
    }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        for part in [
            IMAGE_FAST,
            RECT_OPAQUE,
            RECT_FAST,
            GLYPH_COMPACT,
            GLYPH_COMPACT_UNFADED,
            GLYPH_COMPACT_LCD,
            GLYPH_COMPACT_LCD_UNFADED,
            GLYPH_LCD_ATLAS,
        ] {
            feed(part);
        }
        crate::ensure_fx_bootstrap();
        if let Some(hooks) = crate::layers_core::fx_make_hooks() {
            for &part in (hooks.fx_shader_sources)() {
                feed(part);
            }
        }
        // Keep SURFACE_ALPHA last so existing auxiliary `vk-*.bin` cache keys remain unchanged.
        feed(SURFACE_ALPHA);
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

const fn slice_eq_ignore_ascii_case(bytes: &[u8], start: usize, end: usize, lit: &[u8]) -> bool {
    if end - start != lit.len() {
        return false;
    }
    let mut i = 0;
    while i < lit.len() {
        if bytes[start + i].to_ascii_lowercase() != lit[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Compile-time mirror of `precompiled_check::env_flag_enabled` (trimmed, non-empty, and not
/// ASCII case-insensitive `"0"`, `"false"`, `"no"`, or `"off"`).
pub(crate) const fn env_flag_enabled(val: Option<&str>) -> bool {
    let Some(raw) = val else {
        return false;
    };
    let bytes = raw.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if start == end {
        return false;
    }
    !slice_eq_ignore_ascii_case(bytes, start, end, b"0")
        && !slice_eq_ignore_ascii_case(bytes, start, end, b"false")
        && !slice_eq_ignore_ascii_case(bytes, start, end, b"no")
        && !slice_eq_ignore_ascii_case(bytes, start, end, b"off")
}

/// Whether `RUNE_REQUIRE_PRECOMPILED_SHADERS` is enabled at compile time.
///
/// When `false` (normal builds), none of the compile-time FNV-1a-64 digest or ABI assertions in
/// `uber_wgsl_gen.rs.inc`, `dxbc`, `metallib`, or `windfoil_metallib` execute.
/// When `true`, compilation fails on every target if any of the 17 `src/shaders/*.wgsl` sources
/// drifts from `uber_wgsl_gen.rs.inc`, on Windows if any DXBC ABI/freshness check drifts, and on
/// macOS (`metal-backend` / `wgpu-metal-fallback`) if the
/// `.metallib` archives or ABI/WGSL hashes drift.
///
/// Sibling-crate archives (`rune-gpu`, `rune-fx`, `rune-light`, `rune-media`) are intentionally
/// not pulled in via `include_bytes!("../../...")` so standalone `rune-ui-render-core` packaging
/// (`scripts/publish-crates.sh`) stays self-contained; they are verified unconditionally by
/// `fx_wgsl_gen_tests::checked_in_fx_tree_has_zero_stale_shaders_and_archives_are_fresh` in
/// `cargo test -p rune-render-fx`.
#[cfg(any(feature = "uber-shaders", test))]
#[doc(hidden)]
pub const REQUIRE_PRECOMPILED_SHADERS: bool =
    env_flag_enabled(option_env!("RUNE_REQUIRE_PRECOMPILED_SHADERS"));
#[cfg(not(any(feature = "uber-shaders", test)))]
#[doc(hidden)]
pub const REQUIRE_PRECOMPILED_SHADERS: bool = false;

/// 64-bit FNV-1a digest evaluated only during CTFE when [`REQUIRE_PRECOMPILED_SHADERS`] is set
/// (and in `uber_wgsl_gen_tests` to generate and verify `uber_wgsl_gen.rs.inc`).
#[cfg(any(
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    target_os = "windows",
    all(target_os = "macos", feature = "metal-backend"),
))]
#[doc(hidden)]
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(PRIME);
        i += 1;
    }
    hash
}

/// 64-bit FNV-1a digest normalizing `\r\n` to `\n`, evaluated only during CTFE when
/// [`REQUIRE_PRECOMPILED_SHADERS`] is set (and in `uber_wgsl_gen_tests`).
#[doc(hidden)]
pub const fn fnv1a_64_lf(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1;
            continue;
        }
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(PRIME);
        i += 1;
    }
    hash
}
