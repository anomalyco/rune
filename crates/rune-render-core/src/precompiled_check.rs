//! Pure build-time helpers for target-gated precompiled shader checks (`build.rs`) and unit tests.
//!
//! Shared by `crates/rune-render/build.rs` (via `#[path = "src/precompiled_check.rs"]`) and
//! `crates/rune-render/src/lib.rs` (`#[cfg(test)]`) so target gating, `RUNE_REQUIRE_PRECOMPILED_SHADERS`
//! parsing, WGSL/hash extraction, BLAKE3 hashing, and DX12/Metal staleness checks have one
//! implementation and are directly unit-testable on every host platform.

#![allow(dead_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

/// `shader.wgsl`'s atlas glyph branch, which Windfoil puts the outline branch before.
pub const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
/// Windfoil's outline + LCD glyph branch spliced in ahead of [`GLYPH_BRANCH`].
pub const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";

/// Primitive fragments with dedicated precompiled DX12 bytecode in `variant::DXBC_PINNED` order:
/// `(kind, classic_outline_free, filename_tag)`.
pub const DXBC_PINNED_SPECS: [(u8, bool, &str); 7] = [
    (0, false, "k0"),
    (1, false, "k1"),
    (2, false, "k2"),
    (6, false, "k6"),
    (2, true, "k2-atlas"),
    (7, true, "k7"),
    (8, true, "k8"),
];

/// Collected staleness and missing-bytecode findings for the active compilation target.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StaleReport {
    pub messages: Vec<String>,
}

/// Returns `true` when an opt-in environment flag (such as `RUNE_REQUIRE_PRECOMPILED_SHADERS`)
/// is non-empty after trimming and not ASCII case-insensitive `"0"`, `"false"`, `"no"`, or `"off"`.
pub fn env_flag_enabled(val: Option<&str>) -> bool {
    let Some(raw) = val else {
        return false;
    };
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
        && !trimmed.eq_ignore_ascii_case("off")
}

/// Returns `true` when the build target uses precompiled DX12 `.dxbc` bytecode (`windows` only).
pub fn target_checks_dxbc(target_os: &str) -> bool {
    target_os == "windows"
}

/// Returns `true` when the build target uses precompiled Metal `.metallib` archives: strictly
/// `macos` (not `ios` or `target_vendor = "apple"`) with at least one Metal backend feature on.
pub fn target_checks_metallib(
    target_os: &str,
    has_metal_backend: bool,
    has_wgpu_metal_fallback: bool,
) -> bool {
    target_os == "macos" && (has_metal_backend || has_wgpu_metal_fallback)
}

/// Formats the failure message emitted when `RUNE_REQUIRE_PRECOMPILED_SHADERS` is enabled and one
/// or more precompiled shaders for the target are missing or stale.
pub fn format_require_error(messages: &[String]) -> String {
    let mut out = format!(
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and {} precompiled shader check(s) failed:",
        messages.len()
    );
    for msg in messages {
        out.push_str("\n  - ");
        out.push_str(msg);
    }
    out
}

/// Extracts the quoted value of `const <name>: &str = "..."` from a generated hash file.
pub fn recorded_in<'a>(file: &'a str, name: &str) -> &'a str {
    let at = file
        .find(&format!("const {name}: &str = \""))
        .unwrap_or_else(|| panic!("hash file records no {name}"));
    file[at..].split('"').nth(1).unwrap_or_default()
}

/// Extracts a `const <name>: u64 = 0x...;` (or decimal) layout/ABI hash from a hash file.
pub fn recorded_u64_in(file: &str, name: &str) -> Option<u64> {
    let needle = format!("const {name}: u64 = ");
    let at = file.find(&needle)?;
    let raw = file[at + needle.len()..].split(';').next()?.trim();
    let cleaned = raw.replace('_', "");
    if let Some(hex) = cleaned.strip_prefix("0x").or_else(|| cleaned.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        cleaned.parse::<u64>().ok()
    }
}

/// Extracts the quoted elements of `const <name>: [&str; N] = ["...", ...];` from a hash file.
pub fn recorded_list_in(file: &str, name: &str) -> Vec<String> {
    let at = file
        .find(&format!("const {name}: [&str; "))
        .unwrap_or_else(|| panic!("hash file records no {name}"));
    let list = &file[at..];
    let list = &list[list.find("= [").map_or(0, |i| i + 3)..list.find("];").unwrap_or(list.len())];
    list.split('"').skip(1).step_by(2).map(str::to_owned).collect()
}

pub use super::wgsl_const::extract_const;

/// Finds the unique top-level `const PINNED_KIND: f32 = ...;` declaration in `shader.wgsl`.
pub fn parse_pinned_kind_decl(src: &str) -> String {
    let mut found = Vec::new();
    for raw_line in src.lines() {
        let code = raw_line.split_once("//").map_or(raw_line, |(c, _)| c).trim();
        let Some(rest) = code.strip_prefix("const ") else { continue };
        let Some((lhs, rhs)) = rest.split_once(':') else { continue };
        if lhs.trim() != "PINNED_KIND" {
            continue;
        }
        let Some((ty, value_part)) = rhs.split_once('=') else {
            panic!("src/shaders/shader.wgsl: malformed `const PINNED_KIND` declaration: `{code}`");
        };
        assert_eq!(
            ty.trim(),
            "f32",
            "src/shaders/shader.wgsl: `const PINNED_KIND` must have type `f32`, found `{}`",
            ty.trim()
        );
        assert!(
            value_part.trim().ends_with(';'),
            "src/shaders/shader.wgsl: `const PINNED_KIND` missing trailing `;`: `{code}`"
        );
        found.push(code.to_owned());
    }
    assert_eq!(
        found.len(),
        1,
        "src/shaders/shader.wgsl: expected exactly one `const PINNED_KIND: f32 = ...;`, found {}",
        found.len()
    );
    let Some(val) = found.pop() else { unreachable!() };
    val
}

/// Asserts that `pinned_off` appears exactly once in both assembled Classic and Windfoil WGSL.
pub fn validate_pinned_marker(classic: &str, windfoil: &str, pinned_off: &str) {
    assert!(
        classic.matches(pinned_off).count() == 1,
        "src/shaders/shader.wgsl must hold `{pinned_off}` exactly once in assembled Classic WGSL"
    );
    assert!(
        windfoil.matches(pinned_off).count() == 1,
        "src/shaders/shader.wgsl must hold `{pinned_off}` exactly once in assembled Windfoil WGSL"
    );
}

/// Pure-Rust single-pass BLAKE3 implementation (standard 32-byte digest as 64 lowercase hex chars),
/// avoiding a `[build-dependencies] blake3` + host `cc` C/ASM build just to hash WGSL/DXBC files.
pub fn blake3_hex(input: &[u8]) -> String {
    const IV: [u32; 8] = [
        0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A,
        0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19,
    ];
    const MSG_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
    const CHUNK_START: u32 = 1 << 0;
    const CHUNK_END: u32 = 1 << 1;
    const PARENT: u32 = 1 << 2;
    const ROOT: u32 = 1 << 3;
    const BLOCK_LEN: usize = 64;
    const CHUNK_LEN: usize = 1024;

    fn g(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
        s[a] = s[a].wrapping_add(s[b]).wrapping_add(mx);
        s[d] = (s[d] ^ s[a]).rotate_right(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_right(12);
        s[a] = s[a].wrapping_add(s[b]).wrapping_add(my);
        s[d] = (s[d] ^ s[a]).rotate_right(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_right(7);
    }

    fn compress(cv: &[u32; 8], words: &[u32; 16], counter: u64, block_len: u32, flags: u32) -> [u32; 8] {
        let mut s = [
            cv[0], cv[1], cv[2], cv[3], cv[4], cv[5], cv[6], cv[7],
            IV[0], IV[1], IV[2], IV[3],
            counter as u32, (counter >> 32) as u32, block_len, flags,
        ];
        let mut m = *words;
        for r in 0..7 {
            g(&mut s, 0, 4, 8, 12, m[0], m[1]);
            g(&mut s, 1, 5, 9, 13, m[2], m[3]);
            g(&mut s, 2, 6, 10, 14, m[4], m[5]);
            g(&mut s, 3, 7, 11, 15, m[6], m[7]);
            g(&mut s, 0, 5, 10, 15, m[8], m[9]);
            g(&mut s, 1, 6, 11, 12, m[10], m[11]);
            g(&mut s, 2, 7, 8, 13, m[12], m[13]);
            g(&mut s, 3, 4, 9, 14, m[14], m[15]);
            if r < 6 {
                let mut next = [0u32; 16];
                for i in 0..16 {
                    next[i] = m[MSG_PERMUTATION[i]];
                }
                m = next;
            }
        }
        let mut out = [0u32; 8];
        for i in 0..8 {
            out[i] = s[i] ^ s[i + 8];
        }
        out
    }

    fn hash_chunk(chunk: &[u8], counter: u64, is_root: bool) -> [u32; 8] {
        let mut cv = IV;
        let mut pos = 0;
        loop {
            let end = (pos + BLOCK_LEN).min(chunk.len());
            let mut block = [0u8; BLOCK_LEN];
            block[..end - pos].copy_from_slice(&chunk[pos..end]);
            let mut words = [0u32; 16];
            for (i, w) in words.iter_mut().enumerate() {
                let off = i * 4;
                *w = u32::from_le_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
            }
            let is_last = end == chunk.len();
            let mut flags = if pos == 0 { CHUNK_START } else { 0 };
            if is_last {
                flags |= CHUNK_END | if is_root { ROOT } else { 0 };
            }
            cv = compress(&cv, &words, counter, (end - pos) as u32, flags);
            if is_last {
                return cv;
            }
            pos = end;
        }
    }

    fn parent_cv(left: &[u32; 8], right: &[u32; 8], is_root: bool) -> [u32; 8] {
        let mut words = [0u32; 16];
        words[..8].copy_from_slice(left);
        words[8..].copy_from_slice(right);
        compress(&IV, &words, 0, BLOCK_LEN as u32, PARENT | if is_root { ROOT } else { 0 })
    }

    let root = if input.len() <= CHUNK_LEN {
        hash_chunk(input, 0, true)
    } else {
        let mut stack: Vec<[u32; 8]> = Vec::with_capacity(54);
        let n_chunks = input.len().div_ceil(CHUNK_LEN);
        let mut final_cv = IV;
        for (idx, chunk) in input.chunks(CHUNK_LEN).enumerate() {
            let mut cv = hash_chunk(chunk, idx as u64, false);
            if idx + 1 < n_chunks {
                let mut total = (idx + 1) as u64;
                while (total & 1) == 0 {
                    if let Some(left) = stack.pop() {
                        cv = parent_cv(&left, &cv, false);
                    }
                    total >>= 1;
                }
                stack.push(cv);
            } else {
                while let Some(left) = stack.pop() {
                    cv = parent_cv(&left, &cv, stack.is_empty());
                }
                final_cv = cv;
            }
        }
        final_cv
    };

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for word in root {
        for byte in word.to_le_bytes() {
            hex.push(HEX[(byte >> 4) as usize] as char);
            hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    hex
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_lf(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> String {
    on_path(rel);
    let full = root.join(rel);
    std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("{}: {e}", full.display()))
        .replace("\r\n", "\n")
}

#[cfg(not(target_arch = "wasm32"))]
pub fn opt_blob(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> (String, String) {
    on_path(rel);
    let full = root.join(rel);
    match std::fs::read(&full) {
        Ok(bytes) if !bytes.is_empty() => (
            blake3_hex(&bytes),
            format!("include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{rel}\"))"),
        ),
        Ok(_) => (String::new(), "b\"\"".to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), "b\"\"".to_owned()),
        Err(e) => panic!("{}: {e}", full.display()),
    }
}

/// Returns `include_bytes!(...)` when `root/rel` is a non-empty file on disk, or `b""` otherwise.
#[cfg(not(target_arch = "wasm32"))]
pub fn opt_file_expr(root: &Path, rel: &str) -> String {
    let full = root.join(rel);
    match std::fs::metadata(&full) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => {
            format!("include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{rel}\"))")
        }
        Ok(_) => "b\"\"".to_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "b\"\"".to_owned(),
        Err(e) => panic!("{}: {e}", full.display()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn opt_presence_expr(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> (bool, String) {
    on_path(rel);
    let expr = opt_file_expr(root, rel);
    (expr != "b\"\"", expr)
}

/// `#[cfg(target_os = "windows")]` helper macro emitted ahead of generated `dxbc_static!` items so
/// each `static [u8; N]` derives `N` from `include_bytes!` instead of hardcoding a byte length,
/// keeping Windows compilable if `regen_dxbc` changes a blob's size before `UPDATE_UBER_WGSL=1`.
#[cfg(not(target_arch = "wasm32"))]
pub const DXBC_STATIC_MACRO: &str = "#[cfg(target_os = \"windows\")]\n#[allow(unused_macros)]\nmacro_rules! dxbc_static { ($name:ident, $bytes:expr) => { static $name: [u8; $bytes.len()] = *$bytes; }; }\n";

/// Appends a `#[cfg(target_os = "windows")]` byte-array `static` for a single DXBC stage blob
/// (`[u8; 0] = []` when missing or empty) so downstream `const` slices borrow one canonical
/// `.rodata` item instead of duplicating `include_bytes!` across uses.
#[cfg(not(target_arch = "wasm32"))]
pub fn push_dxbc_static(decls: &mut String, name: &str, expr: &str) {
    if expr == "b\"\"" {
        decls.push_str(&format!("#[cfg(target_os = \"windows\")]\nstatic {name}: [u8; 0] = [];\n"));
    } else {
        decls.push_str(&format!("#[cfg(target_os = \"windows\")]\ndxbc_static!({name}, {expr});\n"));
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn expected_abi_for(expected_abis: &[(&str, u64)], name: &str) -> Option<u64> {
    expected_abis.iter().find_map(|&(k, v)| (k == name).then_some(v))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn abi_matches(file: &str, name: &str, expected: Option<u64>) -> bool {
    let Some(rec) = recorded_u64_in(file, name) else {
        return false;
    };
    rec != 0 && expected.is_none_or(|exp| rec == exp)
}

/// Assembled Classic and Windfoil uber WGSL plus their BLAKE3 digests.
#[cfg(not(target_arch = "wasm32"))]
pub struct UberShaders {
    pub classic: String,
    pub windfoil: String,
    pub classic_hash: String,
    pub windfoil_hash: String,
}

/// Normalized LF WGSL sources embedded by `build.rs` and hashed for target staleness checks.
#[cfg(not(target_arch = "wasm32"))]
pub struct ShaderTexts {
    pub clip: String,
    pub shader: String,
    pub outline: String,
    pub surface_alpha: String,
    pub image_fast: String,
    pub glyph_compact: String,
    pub glyph_compact_unfaded: String,
    pub rect_opaque: String,
    pub rect_fast: String,
    pub glyph_compact_lcd: String,
    pub glyph_compact_lcd_unfaded: String,
    pub glyph_lcd_atlas: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl ShaderTexts {
    pub fn load(root: &Path, on_path: &mut dyn FnMut(&str)) -> Self {
        Self {
            clip: read_lf(root, "src/shaders/clip.wgsl", on_path),
            shader: read_lf(root, "src/shaders/shader.wgsl", on_path),
            outline: read_lf(root, "src/shaders/outline.wgsl", on_path),
            surface_alpha: read_lf(root, "src/shaders/surface_alpha.wgsl", on_path),
            image_fast: read_lf(root, "src/shaders/image_fast.wgsl", on_path),
            glyph_compact: read_lf(root, "src/shaders/glyph_compact.wgsl", on_path),
            glyph_compact_unfaded: read_lf(root, "src/shaders/glyph_compact_unfaded.wgsl", on_path),
            rect_opaque: read_lf(root, "src/shaders/rect_opaque.wgsl", on_path),
            rect_fast: read_lf(root, "src/shaders/rect_fast.wgsl", on_path),
            glyph_compact_lcd: read_lf(root, "src/shaders/glyph_compact_lcd.wgsl", on_path),
            glyph_compact_lcd_unfaded: read_lf(root, "src/shaders/glyph_compact_lcd_unfaded.wgsl", on_path),
            glyph_lcd_atlas: read_lf(root, "src/shaders/glyph_lcd_atlas.wgsl", on_path),
        }
    }

    /// Joins Classic and Windfoil uber WGSL, asserting Windfoil's single anchor invariant.
    pub fn assemble_uber(&self) -> UberShaders {
        let classic = format!("{}\n{}", self.clip, self.shader);
        assert!(
            classic.matches(GLYPH_BRANCH).count() == 1,
            "src/shaders/shader.wgsl must hold Windfoil's anchor `{GLYPH_BRANCH}` exactly once (build.rs puts outline.wgsl's glyph branch before it)"
        );
        let windfoil = format!("{}\n{}", classic.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1), self.outline);
        let classic_hash = blake3_hex(classic.as_bytes());
        let windfoil_hash = blake3_hex(windfoil.as_bytes());
        UberShaders { classic, windfoil, classic_hash, windfoil_hash }
    }
}

/// Checks all Windows DX12 precompiled shader groups (`dxbc_hash.rs`, `dxbc_pinned_hash.rs`,
/// core passes in `pass_dxbc_hash.rs`, and FX passes in `fx_pass_dxbc_hash.rs`) and returns the
/// `#[cfg(target_os = "windows")]` constant declarations for `uber_wgsl_gen.rs.inc`.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_dxbc(
    root: &Path,
    wgsl: &ShaderTexts,
    uber: &UberShaders,
    pinned_off: &str,
    expected_abis: &[(&str, u64)],
    report: &mut StaleReport,
    on_path: &mut dyn FnMut(&str),
) -> String {
    let mut decls = String::new();

    // 1. Uber DX12 shader (`dxbc_hash.rs`; bytecode lives solely in `rune-gpu` `uber_dx12.dxbc`).
    let dxbc_hash_src = read_lf(root, "src/uber/dxbc_hash.rs", on_path);
    let rec_uber = recorded_in(&dxbc_hash_src, "UBER_DXBC_WGSL_BLAKE3");
    if rec_uber != uber.windfoil_hash {
        report.messages.push(format!(
            "The precompiled DX12 uber shader was built from other WGSL (blake3 {rec_uber}, the sources now hash {}), so it isn't used: run `scripts/precompile-dxbc-shaders.ps1` and update `src/uber/dxbc_hash.rs` on Windows",
            uber.windfoil_hash
        ));
    }
    let uber_abi = recorded_u64_in(&dxbc_hash_src, "UBER_DXBC_ABI_FNV64");
    if !abi_matches(&dxbc_hash_src, "UBER_DXBC_ABI_FNV64", expected_abi_for(expected_abis, "UBER_DXBC_ABI_FNV64")) {
        report.messages.push(
            "The precompiled DX12 uber shader layout hash (UBER_DXBC_ABI_FNV64) is missing, zero, or mismatched against this build's pipeline layout: run `scripts/precompile-dxbc-shaders.ps1` on Windows".to_owned(),
        );
    }

    // 2. Pinned DX12 fragment WGSL digests (`dxbc_pinned_hash.rs`; bytecode lives in `uber_dx12.dxbc`).
    let pinned_wgsl: Vec<String> = DXBC_PINNED_SPECS
        .iter()
        .map(|&(kind, classic_src, _)| {
            let base = if classic_src { &uber.classic } else { &uber.windfoil };
            blake3_hex(base.replacen(pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1).as_bytes())
        })
        .collect();
    let pinned_hash_src = read_lf(root, "src/uber/dxbc_pinned_hash.rs", on_path);
    let recorded_wgsl = recorded_list_in(&pinned_hash_src, "UBER_DXBC_PINNED_WGSL_BLAKE3");
    let stale_tags: Vec<&str> = DXBC_PINNED_SPECS
        .iter()
        .enumerate()
        .filter_map(|(at, &(_, _, tag))| {
            (recorded_wgsl.get(at) != Some(&pinned_wgsl[at])).then_some(tag)
        })
        .collect();
    if !stale_tags.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 fragments pinned to {stale_tags:?} don't match `UBER_DXBC_PINNED_WGSL_BLAKE3`, so Windows falls back to the general uber shader until `scripts/precompile-dxbc-shaders.ps1` and `src/uber/dxbc_pinned_hash.rs` are updated"
        ));
    }
    let pinned_n = DXBC_PINNED_SPECS.len();
    let pinned_wgsl_lit = pinned_wgsl.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const PINNED_WGSL_BLAKE3: [&str; {pinned_n}] = [{pinned_wgsl_lit}];\n"
    ));

    // 3. Core passes in `src/uber/pass_dxbc_hash.rs`.
    let core_pass_hashes = read_lf(root, "src/uber/pass_dxbc_hash.rs", on_path);

    // 3a. Standalone core pass: ALPHA.
    decls.push_str(DXBC_STATIC_MACRO);
    let alpha_h = blake3_hex(wgsl.surface_alpha.as_bytes());
    let mut stale_core_standalone = Vec::new();
    let mut all_present = true;
    for (stage, blob) in [("VS", "shaders/dxbc/alpha.vs.dxbc"), ("FS", "shaders/dxbc/alpha.fs.dxbc")] {
        let (ok, expr) = opt_presence_expr(root, blob, on_path);
        all_present &= ok;
        push_dxbc_static(&mut decls, &format!("ALPHA_{stage}_DXBC"), &expr);
    }
    if !all_present || recorded_in(&core_pass_hashes, "ALPHA_DXBC_WGSL_BLAKE3") != alpha_h {
        stale_core_standalone.push("alpha");
    }
    decls.push_str(
        "#[cfg(target_os = \"windows\")]\npub(crate) const ALPHA_DXBC_BYTES: [&[u8]; 2] = [&ALPHA_VS_DXBC, &ALPHA_FS_DXBC];\n",
    );
    if !stale_core_standalone.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 core standalone passes {stale_core_standalone:?} are missing or stale against src/uber/pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    // 3b. Paired core passes (file-backed WGSL + VS/FS DXBC + ABI hash).
    let compact_abi = recorded_u64_in(&core_pass_hashes, "GLYPH_COMPACT_DXBC_ABI_FNV64");
    let pass_abi_ok = |hash_file: &str, ident: &str, shared_abi: Option<u64>| {
        let name = format!("{ident}_DXBC_ABI_FNV64");
        let exp = expected_abi_for(expected_abis, &name).or(shared_abi);
        abi_matches(hash_file, &name, exp)
    };
    let glyph_compact_h = blake3_hex(format!("{}\n{}", wgsl.clip, wgsl.glyph_compact).as_bytes());
    let paired_specs = [
        ("glyph_compact", "GLYPH_COMPACT", glyph_compact_h.clone(), None),
        ("rect_opaque", "RECT_OPAQUE", blake3_hex(wgsl.rect_opaque.as_bytes()), uber_abi),
        ("rect_fast", "RECT_FAST", blake3_hex(wgsl.rect_fast.as_bytes()), uber_abi),
        ("glyph_compact_lcd", "GLYPH_COMPACT_LCD", blake3_hex(format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_compact_lcd).as_bytes()), compact_abi),
        ("glyph_lcd_atlas", "GLYPH_LCD_ATLAS", blake3_hex(format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_lcd_atlas).as_bytes()), uber_abi),
        ("glyph_compact_unfaded", "GLYPH_COMPACT_UNFADED", blake3_hex(wgsl.glyph_compact_unfaded.as_bytes()), compact_abi),
        ("glyph_compact_lcd_unfaded", "GLYPH_COMPACT_LCD_UNFADED", blake3_hex(format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded).as_bytes()), compact_abi),
        ("image_fast", "IMAGE_FAST", blake3_hex(wgsl.image_fast.as_bytes()), uber_abi),
    ];
    let mut stale_core_paired = Vec::new();
    let mut glyph_compact_vs_hash = String::new();
    for (stem, ident, wgsl_hash, shared_abi) in &paired_specs {
        let (vs_hash, vs_bytes) = opt_blob(root, &format!("shaders/dxbc/{stem}.vs.dxbc"), on_path);
        let (fs_hash, fs_bytes) = opt_blob(root, &format!("shaders/dxbc/{stem}.fs.dxbc"), on_path);
        if *stem == "glyph_compact" {
            glyph_compact_vs_hash = vs_hash.clone();
        }
        if vs_hash.is_empty()
            || fs_hash.is_empty()
            || recorded_in(&core_pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&core_pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")) != vs_hash
            || recorded_in(&core_pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")) != fs_hash
            || !pass_abi_ok(&core_pass_hashes, ident, *shared_abi)
        {
            stale_core_paired.push(*stem);
        }
        push_dxbc_static(&mut decls, &format!("{ident}_VS_DXBC"), &vs_bytes);
        push_dxbc_static(&mut decls, &format!("{ident}_FS_DXBC"), &fs_bytes);
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_BYTES: [&[u8]; 2] = [&{ident}_VS_DXBC, &{ident}_FS_DXBC];\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_WGSL_BLAKE3: &str = \"{wgsl_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_VS_BLAKE3: &str = \"{vs_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_FS_BLAKE3: &str = \"{fs_hash}\";\n"
        ));
    }
    let (lcd_gray_fs_hash, lcd_gray_fs_bytes) =
        opt_blob(root, "shaders/dxbc/glyph_compact_lcd_gray.fs.dxbc", on_path);
    if glyph_compact_vs_hash.is_empty()
        || lcd_gray_fs_hash.is_empty()
        || recorded_in(&core_pass_hashes, "GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3") != glyph_compact_h
        || recorded_in(&core_pass_hashes, "GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3") != glyph_compact_vs_hash
        || recorded_in(&core_pass_hashes, "GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3") != lcd_gray_fs_hash
        || !pass_abi_ok(&core_pass_hashes, "GLYPH_COMPACT_LCD_GRAY", compact_abi)
    {
        stale_core_paired.push("glyph_compact_lcd_gray");
    }
    push_dxbc_static(&mut decls, "GLYPH_COMPACT_LCD_GRAY_FS_DXBC", &lcd_gray_fs_bytes);
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const GLYPH_COMPACT_LCD_GRAY_FS_DXBC_BYTES: &[u8] = &GLYPH_COMPACT_LCD_GRAY_FS_DXBC;\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const GLYPH_COMPACT_LCD_GRAY_FS_BLAKE3: &str = \"{lcd_gray_fs_hash}\";\n"
    ));
    if !stale_core_paired.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 core passes {stale_core_paired:?} are missing or stale against src/uber/pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    decls
}

/// Checks macOS precompiled Metal `.metallib` archives, WGSL digests, and layout/ABI hashes for
/// enabled Metal backend features, returning the optional-blob declarations for `$OUT_DIR/uber_wgsl.rs`.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_metallib(
    root: &Path,
    classic_hash: &str,
    windfoil_hash: &str,
    has_metal_backend: bool,
    has_wgpu_metal_fallback: bool,
    expected_abis: &[(&str, u64)],
    report: &mut StaleReport,
    on_path: &mut dyn FnMut(&str),
) -> String {
    let classic_src = read_lf(root, "src/uber/metallib_hash.rs", on_path);
    let rec_classic = recorded_in(&classic_src, "UBER_WGSL_BLAKE3");
    if rec_classic != classic_hash {
        report.messages.push(format!(
            "The precompiled Metal uber shader (uber.metallib) was built from other WGSL (blake3 {rec_classic}, the sources now hash {classic_hash}), so it isn't used: run scripts/precompile-metal-shaders.sh on a Mac"
        ));
    }
    if !abi_matches(&classic_src, "UBER_ABI_FNV64", expected_abi_for(expected_abis, "UBER_ABI_FNV64")) {
        report.messages.push(
            "The precompiled Metal uber shader layout hash (UBER_ABI_FNV64) is missing, zero, or mismatched against this build's pipeline layout: run scripts/precompile-metal-shaders.sh on a Mac".to_owned(),
        );
    }
    let windfoil_src = read_lf(root, "src/uber/windfoil_hash.rs", on_path);
    let rec_windfoil = recorded_in(&windfoil_src, "WINDFOIL_WGSL_BLAKE3");
    if rec_windfoil != windfoil_hash {
        report.messages.push(format!(
            "The precompiled Metal Windfoil shader (uber_windfoil.metallib) was built from other WGSL (blake3 {rec_windfoil}, the sources now hash {windfoil_hash}), so it isn't used: run scripts/precompile-metal-shaders.sh on a Mac"
        ));
    }
    if !abi_matches(&windfoil_src, "WINDFOIL_ABI_FNV64", expected_abi_for(expected_abis, "WINDFOIL_ABI_FNV64")) {
        report.messages.push(
            "The precompiled Metal Windfoil shader layout hash (WINDFOIL_ABI_FNV64) is missing, zero, or mismatched against this build's pipeline layout: run scripts/precompile-metal-shaders.sh on a Mac".to_owned(),
        );
    }

    let mut decls = String::new();
    let mut missing_metallibs = Vec::new();
    let _ = has_wgpu_metal_fallback;
    if has_metal_backend {
        let (nat_ok, nat_expr) = opt_presence_expr(root, "src/shaders/uber_native.metallib", on_path);
        if !nat_ok {
            missing_metallibs.push("src/shaders/uber_native.metallib");
        }
        let (wf_nat_ok, wf_nat_expr) =
            opt_presence_expr(root, "src/shaders/uber_windfoil_native.metallib", on_path);
        if !wf_nat_ok {
            missing_metallibs.push("src/shaders/uber_windfoil_native.metallib");
        }
        decls.push_str(&format!(
            "#[cfg(all(target_os = \"macos\", feature = \"metal-backend\"))]\n#[doc(hidden)]\npub static UBER_NATIVE_METALLIB_BYTES: &[u8] = {nat_expr};\n\
             #[cfg(all(target_os = \"macos\", feature = \"metal-backend\"))]\npub(crate) static UBER_WINDFOIL_NATIVE_METALLIB_BYTES: &[u8] = {wf_nat_expr};\n"
        ));
    }
    if !missing_metallibs.is_empty() {
        report.messages.push(format!(
            "The precompiled Metal shader libraries {missing_metallibs:?} are missing or empty, so macOS falls back to runtime WGSL compilation until scripts/precompile-metal-shaders.sh is run on a Mac"
        ));
    }
    decls
}