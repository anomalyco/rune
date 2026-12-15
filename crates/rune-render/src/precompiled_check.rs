//! Pure build-time helpers for target-gated precompiled shader checks (`build.rs`) and unit tests.
//!
//! Shared by `crates/rune-render/build.rs` (via `#[path = "src/precompiled_check.rs"]`) and
//! `crates/rune-render/src/lib.rs` (`#[cfg(test)]`) so target gating, `RUNE_REQUIRE_PRECOMPILED_SHADERS`
//! parsing, WGSL/hash extraction, BLAKE3 hashing, and DX12/Metal staleness checks have one
//! implementation and are directly unit-testable on every host platform.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

/// `shader.wgsl`'s atlas glyph branch, which Windfoil puts the outline branch before.
pub(crate) const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
/// Windfoil's outline + LCD glyph branch spliced in ahead of [`GLYPH_BRANCH`].
pub(crate) const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";

/// Primitive fragments with dedicated precompiled DX12 bytecode in `variant::DXBC_PINNED` order:
/// `(kind, classic_outline_free, filename_tag)`.
pub(crate) const DXBC_PINNED_SPECS: [(u8, bool, &str); 7] = [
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
pub(crate) struct StaleReport {
    pub messages: Vec<String>,
}

/// Returns `true` when an opt-in environment flag (such as `RUNE_REQUIRE_PRECOMPILED_SHADERS`)
/// is non-empty after trimming and not ASCII case-insensitive `"0"`, `"false"`, `"no"`, or `"off"`.
pub(crate) fn env_flag_enabled(val: Option<&str>) -> bool {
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
pub(crate) fn target_checks_dxbc(target_os: &str) -> bool {
    target_os == "windows"
}

/// Returns `true` when the build target uses precompiled Metal `.metallib` archives: strictly
/// `macos` (not `ios` or `target_vendor = "apple"`) with at least one Metal backend feature on.
pub(crate) fn target_checks_metallib(
    target_os: &str,
    has_metal_backend: bool,
    has_wgpu_metal_fallback: bool,
) -> bool {
    target_os == "macos" && (has_metal_backend || has_wgpu_metal_fallback)
}

/// Formats the failure message emitted when `RUNE_REQUIRE_PRECOMPILED_SHADERS` is enabled and one
/// or more precompiled shaders for the target are missing or stale.
pub(crate) fn format_require_error(messages: &[String]) -> String {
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
pub(crate) fn recorded_in<'a>(file: &'a str, name: &str) -> &'a str {
    let at = file
        .find(&format!("const {name}: &str = \""))
        .unwrap_or_else(|| panic!("hash file records no {name}"));
    file[at..].split('"').nth(1).unwrap_or_default()
}

/// Extracts a `const <name>: u64 = 0x...;` (or decimal) layout/ABI hash from a hash file.
pub(crate) fn recorded_u64_in(file: &str, name: &str) -> Option<u64> {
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
pub(crate) fn recorded_list_in(file: &str, name: &str) -> Vec<String> {
    let at = file
        .find(&format!("const {name}: [&str; "))
        .unwrap_or_else(|| panic!("hash file records no {name}"));
    let list = &file[at..];
    let list = &list[list.find("= [").map_or(0, |i| i + 3)..list.find("];").unwrap_or(list.len())];
    list.split('"').skip(1).step_by(2).map(str::to_owned).collect()
}

/// Extracts the body of `pub const <name>: &str = r#*"..."#*;` or `const <name>: &str = r#*"..."#*;`
/// from an inline WGSL Rust module.
pub(crate) fn extract_const<'a>(src: &'a str, name: &str) -> &'a str {
    let pub_needle = format!("pub const {name}: &str = r");
    let pub_crate_needle = format!("pub(crate) const {name}: &str = r");
    let priv_needle = format!("const {name}: &str = r");
    let mut offset = 0;
    let mut found_rest = None;
    for line in src.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(needle) = [&pub_needle, &pub_crate_needle, &priv_needle]
            .into_iter()
            .find(|n| trimmed.starts_with(n.as_str()))
        {
            found_rest = Some(&src[offset + indent + needle.len()..]);
            break;
        }
        offset += line.len();
    }
    let rest =
        found_rest.unwrap_or_else(|| panic!("inline WGSL source missing `const {name}: &str = r`"));
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    let body = rest[hashes..]
        .strip_prefix('"')
        .unwrap_or_else(|| panic!("inline WGSL `{name}` missing opening quote"));
    let end = format!("\"{};", "#".repeat(hashes));
    let len = body
        .find(&end)
        .unwrap_or_else(|| panic!("inline WGSL `{name}` missing closing `{end}`"));
    &body[..len]
}

/// Finds the unique top-level `const PINNED_KIND: f32 = ...;` declaration in `shader.wgsl`.
pub(crate) fn parse_pinned_kind_decl(src: &str) -> String {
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
pub(crate) fn validate_pinned_marker(classic: &str, windfoil: &str, pinned_off: &str) {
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
pub(crate) fn blake3_hex(input: &[u8]) -> String {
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
fn read_lf(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> String {
    on_path(rel);
    let full = root.join(rel);
    std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("{}: {e}", full.display()))
        .replace("\r\n", "\n")
}

#[cfg(not(target_arch = "wasm32"))]
fn opt_blob(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> (String, String) {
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
pub(crate) fn opt_file_expr(root: &Path, rel: &str) -> String {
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
fn opt_presence_expr(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> (bool, String) {
    on_path(rel);
    let expr = opt_file_expr(root, rel);
    (expr != "b\"\"", expr)
}

#[cfg(not(target_arch = "wasm32"))]
fn expected_abi_for(expected_abis: &[(&str, u64)], name: &str) -> Option<u64> {
    expected_abis.iter().find_map(|&(k, v)| (k == name).then_some(v))
}

#[cfg(not(target_arch = "wasm32"))]
fn abi_matches(file: &str, name: &str, expected: Option<u64>) -> bool {
    let Some(rec) = recorded_u64_in(file, name) else {
        return false;
    };
    rec != 0 && expected.is_none_or(|exp| rec == exp)
}

/// Assembled Classic and Windfoil uber WGSL plus their BLAKE3 digests.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct UberShaders {
    pub classic: String,
    pub windfoil: String,
    pub classic_hash: String,
    pub windfoil_hash: String,
}

/// Normalized LF WGSL sources embedded by `build.rs` and hashed for target staleness checks.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ShaderTexts {
    pub clip: String,
    pub shader: String,
    pub outline: String,
    pub layer_blur: String,
    pub blur_atlas: String,
    pub blur_atlas_composite: String,
    pub backdrop_blur: String,
    pub backdrop_composite: String,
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
    pub(crate) fn load(root: &Path, on_path: &mut dyn FnMut(&str)) -> Self {
        Self {
            clip: read_lf(root, "src/shaders/clip.wgsl", on_path),
            shader: read_lf(root, "src/shaders/shader.wgsl", on_path),
            outline: read_lf(root, "src/shaders/outline.wgsl", on_path),
            layer_blur: read_lf(root, "src/shaders/layer_blur.wgsl", on_path),
            blur_atlas: read_lf(root, "src/shaders/blur_atlas.wgsl", on_path),
            blur_atlas_composite: read_lf(root, "src/shaders/blur_atlas_composite.wgsl", on_path),
            backdrop_blur: read_lf(root, "src/shaders/backdrop_blur.wgsl", on_path),
            backdrop_composite: read_lf(root, "src/shaders/backdrop_composite.wgsl", on_path),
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
    pub(crate) fn assemble_uber(&self) -> UberShaders {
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

/// Checks all Windows DX12 precompiled shader groups (`dxbc_hash.rs`, `dxbc_pinned_hash.rs`, and
/// every standalone, paired, and inline pass in `pass_dxbc_hash.rs`) and returns the
/// `#[cfg(target_os = "windows")]` constant declarations for `$OUT_DIR/uber_wgsl.rs`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn check_dxbc(
    root: &Path,
    wgsl: &ShaderTexts,
    uber: &UberShaders,
    pinned_off: &str,
    expected_abis: &[(&str, u64)],
    report: &mut StaleReport,
    on_path: &mut dyn FnMut(&str),
) -> String {
    let mut decls = String::new();

    // 1. Uber DX12 shader (`dxbc_hash.rs` + uber.{vs,fs,vs-dual,fs-dual}.dxbc).
    let dxbc_hash_src = read_lf(root, "src/uber/dxbc_hash.rs", on_path);
    let rec_uber = recorded_in(&dxbc_hash_src, "UBER_DXBC_WGSL_BLAKE3");
    if rec_uber != uber.windfoil_hash {
        report.messages.push(format!(
            "The precompiled DX12 uber shader (uber.vs.dxbc, uber.fs.dxbc) was built from other WGSL (blake3 {rec_uber}, the sources now hash {}), so it isn't used: run `cargo run -p rune --example regen_dxbc` on Windows; until then every Windows launch compiles it with FXC, which takes seconds",
            uber.windfoil_hash
        ));
    }
    let uber_abi = recorded_u64_in(&dxbc_hash_src, "UBER_DXBC_ABI_FNV64");
    if !abi_matches(&dxbc_hash_src, "UBER_DXBC_ABI_FNV64", expected_abi_for(expected_abis, "UBER_DXBC_ABI_FNV64")) {
        report.messages.push(
            "The precompiled DX12 uber shader layout hash (UBER_DXBC_ABI_FNV64) is missing, zero, or mismatched against this build's pipeline layout: run `cargo run -p rune --example regen_dxbc` on Windows".to_owned(),
        );
    }
    let (pinned_vs, uber_vs_expr) = opt_blob(root, "shaders/dxbc/uber.vs.dxbc", on_path);
    let (fs_ok, uber_fs_expr) = opt_presence_expr(root, "shaders/dxbc/uber.fs.dxbc", on_path);
    let (vs_dual_ok, uber_vs_dual_expr) = opt_presence_expr(root, "shaders/dxbc/uber.vs-dual.dxbc", on_path);
    let (fs_dual_ok, uber_fs_dual_expr) = opt_presence_expr(root, "shaders/dxbc/uber.fs-dual.dxbc", on_path);
    let mut missing_uber = Vec::new();
    for (name, ok) in [
        ("uber.vs.dxbc", !pinned_vs.is_empty()),
        ("uber.fs.dxbc", fs_ok),
        ("uber.vs-dual.dxbc", vs_dual_ok),
        ("uber.fs-dual.dxbc", fs_dual_ok),
    ] {
        if !ok {
            missing_uber.push(name);
        }
    }
    if !missing_uber.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 uber shader bytecode {missing_uber:?} is missing or empty, so Windows falls back to runtime FXC compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const UBER_DXBC_BYTES: [&[u8]; 4] = [{uber_vs_expr}, {uber_fs_expr}, {uber_vs_dual_expr}, {uber_fs_dual_expr}];\n"
    ));

    // 2. Pinned DX12 fragments (`dxbc_pinned_hash.rs` + uber.fs-{tag}.dxbc beside uber.vs.dxbc).
    let pinned_wgsl: Vec<String> = DXBC_PINNED_SPECS
        .iter()
        .map(|&(kind, classic_src, _)| {
            let base = if classic_src { &uber.classic } else { &uber.windfoil };
            blake3_hex(base.replacen(pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1).as_bytes())
        })
        .collect();
    let mut pinned_fs = Vec::with_capacity(DXBC_PINNED_SPECS.len());
    let mut pinned_bytes = Vec::with_capacity(DXBC_PINNED_SPECS.len());
    for &(_, _, tag) in &DXBC_PINNED_SPECS {
        let (hash, bytes) = opt_blob(root, &format!("shaders/dxbc/uber.fs-{tag}.dxbc"), on_path);
        pinned_fs.push(hash);
        pinned_bytes.push(bytes);
    }
    let pinned_hash_src = read_lf(root, "src/uber/dxbc_pinned_hash.rs", on_path);
    let recorded_wgsl = recorded_list_in(&pinned_hash_src, "UBER_DXBC_PINNED_WGSL_BLAKE3");
    let recorded_fs = recorded_list_in(&pinned_hash_src, "UBER_DXBC_PINNED_FS_BLAKE3");
    let recorded_vs = recorded_in(&pinned_hash_src, "UBER_DXBC_PINNED_VS_BLAKE3");
    let stale_tags: Vec<&str> = DXBC_PINNED_SPECS
        .iter()
        .enumerate()
        .filter_map(|(at, &(_, _, tag))| {
            let stale = pinned_fs[at].is_empty()
                || pinned_vs.is_empty()
                || recorded_wgsl.get(at) != Some(&pinned_wgsl[at])
                || recorded_fs.get(at) != Some(&pinned_fs[at])
                || recorded_vs != pinned_vs;
            stale.then_some(tag)
        })
        .collect();
    if !stale_tags.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 fragments pinned to {stale_tags:?} (uber.fs-*.dxbc) weren't compiled from this \
            shader beside this uber.vs.dxbc, or aren't the files regen_dxbc wrote, so they aren't used: Windows scrolling draws on the slow \
            path (the general shader) until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }
    let pinned_n = DXBC_PINNED_SPECS.len();
    let pinned_wgsl_lit = pinned_wgsl.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
    let pinned_fs_lit = pinned_fs.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", ");
    let pinned_bytes_lit = pinned_bytes.join(", ");
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const PINNED_WGSL_BLAKE3: [&str; {pinned_n}] = [{pinned_wgsl_lit}];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const PINNED_FS_BLAKE3: [&str; {pinned_n}] = [{pinned_fs_lit}];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const PINNED_FS_BYTES: [&[u8]; {pinned_n}] = [{pinned_bytes_lit}];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const PINNED_VS_BLAKE3: &str = \"{pinned_vs}\";\n"
    ));

    // 3. All passes in `src/uber/pass_dxbc_hash.rs`.
    let pass_hashes = read_lf(root, "src/uber/pass_dxbc_hash.rs", on_path);

    // 3a. Standalone passes: ALPHA, LAYER_BLUR, BACKDROP_BLUR, BACKDROP_COMPOSITE.
    let alpha_h = blake3_hex(wgsl.surface_alpha.as_bytes());
    let layer_blur_h = blake3_hex(wgsl.layer_blur.as_bytes());
    let backdrop_blur_h = blake3_hex(wgsl.backdrop_blur.as_bytes());
    let backdrop_comp_h = blake3_hex(format!("{}\n{}", wgsl.clip, wgsl.backdrop_composite).as_bytes());
    let mut stale_standalone = Vec::new();
    let mut collect_blobs = |name: &'static str, const_name: &str, wgsl_hash: &str, blobs: &[&str]| -> Vec<String> {
        let mut exprs = Vec::with_capacity(blobs.len());
        let mut all_present = true;
        for blob in blobs {
            let (ok, expr) = opt_presence_expr(root, blob, on_path);
            all_present &= ok;
            exprs.push(expr);
        }
        if !all_present || recorded_in(&pass_hashes, const_name) != wgsl_hash {
            stale_standalone.push(name);
        }
        exprs
    };
    let alpha_exprs = collect_blobs("alpha", "ALPHA_DXBC_WGSL_BLAKE3", &alpha_h, &["shaders/dxbc/alpha.vs.dxbc", "shaders/dxbc/alpha.fs.dxbc"]);
    let lblur_exprs = collect_blobs("layer_blur", "LAYER_BLUR_DXBC_WGSL_BLAKE3", &layer_blur_h, &[
        "shaders/dxbc/layer_blur.vs.dxbc", "shaders/dxbc/layer_blur.fs0.dxbc", "shaders/dxbc/layer_blur.fs1.dxbc",
        "shaders/dxbc/layer_blur.fs2.dxbc", "shaders/dxbc/layer_blur.fs3.dxbc", "shaders/dxbc/layer_blur.fs4.dxbc",
    ]);
    let bblur_exprs = collect_blobs("backdrop_blur", "BACKDROP_BLUR_DXBC_WGSL_BLAKE3", &backdrop_blur_h, &[
        "shaders/dxbc/backdrop_blur.vs.dxbc", "shaders/dxbc/backdrop_blur.fs_down.dxbc", "shaders/dxbc/backdrop_blur.fs_up.dxbc",
    ]);
    let bcomp_exprs = collect_blobs("backdrop_composite", "BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3", &backdrop_comp_h, &[
        "shaders/dxbc/backdrop_composite.vs.dxbc", "shaders/dxbc/backdrop_composite.fs.dxbc",
    ]);
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const ALPHA_DXBC_BYTES: [&[u8]; 2] = [{}, {}];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const LAYER_BLUR_VS_DXBC_BYTES: &[u8] = {};\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const LAYER_BLUR_FS_DXBC_BYTES: [&[u8]; 5] = [{}];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const BACKDROP_BLUR_DXBC_BYTES: [&[u8]; 3] = [{}];\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const BACKDROP_COMPOSITE_DXBC_BYTES: [&[u8]; 2] = [{}];\n",
        alpha_exprs[0], alpha_exprs[1], lblur_exprs[0], lblur_exprs[1..].join(", "),
        bblur_exprs.join(", "), bcomp_exprs.join(", ")
    ));
    if !stale_standalone.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 standalone passes {stale_standalone:?} are missing or stale against src/uber/pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    // 3b. Paired passes (file-backed WGSL + VS/FS DXBC + ABI hash).
    let compact_abi = recorded_u64_in(&pass_hashes, "GLYPH_COMPACT_DXBC_ABI_FNV64");
    let pass_abi_ok = |ident: &str, shared_abi: Option<u64>| {
        let name = format!("{ident}_DXBC_ABI_FNV64");
        let exp = expected_abi_for(expected_abis, &name).or(shared_abi);
        abi_matches(&pass_hashes, &name, exp)
    };
    let glyph_compact_h = blake3_hex(format!("{}\n{}", wgsl.clip, wgsl.glyph_compact).as_bytes());
    let paired_specs = [
        ("glyph_compact", "GLYPH_COMPACT", glyph_compact_h.clone(), None),
        ("rect_opaque", "RECT_OPAQUE", blake3_hex(wgsl.rect_opaque.as_bytes()), uber_abi),
        ("rect_fast", "RECT_FAST", blake3_hex(wgsl.rect_fast.as_bytes()), uber_abi),
        ("glyph_compact_lcd", "GLYPH_COMPACT_LCD", blake3_hex(format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_compact_lcd).as_bytes()), compact_abi),
        ("glyph_lcd_atlas", "GLYPH_LCD_ATLAS", blake3_hex(format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_lcd_atlas).as_bytes()), uber_abi),
        ("blur_atlas", "BLUR_ATLAS", blake3_hex(wgsl.blur_atlas.as_bytes()), None),
        ("blur_atlas_composite", "BLUR_ATLAS_COMPOSITE", blake3_hex(format!("{}\n{}", wgsl.clip, wgsl.blur_atlas_composite).as_bytes()), uber_abi),
        ("glyph_compact_unfaded", "GLYPH_COMPACT_UNFADED", blake3_hex(wgsl.glyph_compact_unfaded.as_bytes()), compact_abi),
        ("glyph_compact_lcd_unfaded", "GLYPH_COMPACT_LCD_UNFADED", blake3_hex(format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded).as_bytes()), compact_abi),
        ("image_fast", "IMAGE_FAST", blake3_hex(wgsl.image_fast.as_bytes()), uber_abi),
    ];
    let mut stale_paired = Vec::new();
    let mut glyph_compact_vs_hash = String::new();
    for (stem, ident, wgsl_hash, shared_abi) in &paired_specs {
        let (vs_hash, vs_bytes) = opt_blob(root, &format!("shaders/dxbc/{stem}.vs.dxbc"), on_path);
        let (fs_hash, fs_bytes) = opt_blob(root, &format!("shaders/dxbc/{stem}.fs.dxbc"), on_path);
        if *stem == "glyph_compact" {
            glyph_compact_vs_hash = vs_hash.clone();
        }
        if vs_hash.is_empty()
            || fs_hash.is_empty()
            || recorded_in(&pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")) != vs_hash
            || recorded_in(&pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")) != fs_hash
            || !pass_abi_ok(ident, *shared_abi)
        {
            stale_paired.push(*stem);
        }
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_BYTES: [&[u8]; 2] = [{vs_bytes}, {fs_bytes}];\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_WGSL_BLAKE3: &str = \"{wgsl_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_VS_BLAKE3: &str = \"{vs_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_FS_BLAKE3: &str = \"{fs_hash}\";\n"
        ));
    }
    let (lcd_gray_fs_hash, lcd_gray_fs_bytes) =
        opt_blob(root, "shaders/dxbc/glyph_compact_lcd_gray.fs.dxbc", on_path);
    if glyph_compact_vs_hash.is_empty()
        || lcd_gray_fs_hash.is_empty()
        || recorded_in(&pass_hashes, "GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3") != glyph_compact_h
        || recorded_in(&pass_hashes, "GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3") != glyph_compact_vs_hash
        || recorded_in(&pass_hashes, "GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3") != lcd_gray_fs_hash
        || !pass_abi_ok("GLYPH_COMPACT_LCD_GRAY", compact_abi)
    {
        stale_paired.push("glyph_compact_lcd_gray");
    }
    decls.push_str(&format!(
        "#[cfg(target_os = \"windows\")]\npub(crate) const GLYPH_COMPACT_LCD_GRAY_FS_DXBC_BYTES: &[u8] = {lcd_gray_fs_bytes};\n\
         #[cfg(target_os = \"windows\")]\npub(crate) const GLYPH_COMPACT_LCD_GRAY_FS_BLAKE3: &str = \"{lcd_gray_fs_hash}\";\n"
    ));
    if !stale_paired.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 passes {stale_paired:?} are missing or stale against src/uber/pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    // 3c. All 9 inline passes (each checked against its extracted inline WGSL + VS/FS DXBC + ABI hash).
    let filter_rs = read_lf(root, "src/backdrop_blur/filter.rs", on_path);
    let affine_rs = read_lf(root, "src/layers/affine.rs", on_path);
    let mask_rs = read_lf(root, "src/layers/mask.rs", on_path);
    let sfb_rs = read_lf(root, "src/layers/scroll_fade_blur/wgsl.rs", on_path);
    let ds_rs = read_lf(root, "src/layers/drop_shadow/wgsl.rs", on_path);
    let cutout_rs = read_lf(root, "src/layers/cutout/wgsl.rs", on_path);
    let mb_rs = read_lf(root, "src/layers/motion_blur/wgsl.rs", on_path);
    let sfb_gauss = extract_const(&sfb_rs, "PROGRESSIVE_GAUSSIAN_WGSL");

    let inline_specs = [
        ("backdrop_filter_composite", "BACKDROP_FILTER_COMPOSITE", blake3_hex(format!("{}\n{}", wgsl.clip, extract_const(&filter_rs, "FILTER_COMPOSITE_WGSL")).as_bytes()), None),
        ("affine", "AFFINE", blake3_hex(format!("{}\n{}", wgsl.clip, extract_const(&affine_rs, "WGSL")).as_bytes()), uber_abi),
        ("layer_mask", "LAYER_MASK", blake3_hex(format!("{}\n{}", wgsl.clip, extract_const(&mask_rs, "WGSL")).as_bytes()), None),
        ("scroll_fade_blur_pass1", "SCROLL_FADE_BLUR_PASS1", blake3_hex(format!("{}\n{sfb_gauss}", extract_const(&sfb_rs, "BLUR_PASS_BODY_WGSL")).as_bytes()), None),
        ("scroll_fade_blur_composite", "SCROLL_FADE_BLUR_COMPOSITE", blake3_hex(format!("{}\n{}\n{sfb_gauss}", wgsl.clip, extract_const(&sfb_rs, "COMPOSITE_BODY_WGSL")).as_bytes()), None),
        ("drop_shadow_alpha_blur", "DROP_SHADOW_ALPHA_BLUR", blake3_hex(extract_const(&ds_rs, "ALPHA_BLUR_WGSL").as_bytes()), None),
        ("drop_shadow_composite", "DROP_SHADOW_COMPOSITE", blake3_hex(format!("{}\n{}", wgsl.clip, extract_const(&ds_rs, "COMPOSITE_WGSL")).as_bytes()), None),
        ("cutout", "CUTOUT", blake3_hex(format!("{}\n{}", wgsl.clip, extract_const(&cutout_rs, "WGSL")).as_bytes()), None),
        ("motion_blur", "MOTION_BLUR", blake3_hex(format!("{}\n{}", wgsl.clip, extract_const(&mb_rs, "WGSL")).as_bytes()), None),
    ];
    let mut stale_inline = Vec::new();
    for (stem, ident, wgsl_hash, shared_abi) in &inline_specs {
        let (vs_hash, vs_bytes) = opt_blob(root, &format!("shaders/dxbc/{stem}.vs.dxbc"), on_path);
        let (fs_hash, fs_bytes) = opt_blob(root, &format!("shaders/dxbc/{stem}.fs.dxbc"), on_path);
        if vs_hash.is_empty()
            || fs_hash.is_empty()
            || recorded_in(&pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != wgsl_hash.as_str()
            || recorded_in(&pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3")) != vs_hash
            || recorded_in(&pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3")) != fs_hash
            || !pass_abi_ok(ident, *shared_abi)
        {
            stale_inline.push(*stem);
        }
        decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\npub(crate) const {ident}_DXBC_BYTES: [&[u8]; 2] = [{vs_bytes}, {fs_bytes}];\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_VS_BLAKE3: &str = \"{vs_hash}\";\n\
             #[cfg(target_os = \"windows\")]\npub(crate) const {ident}_FS_BLAKE3: &str = \"{fs_hash}\";\n"
        ));
    }
    if !stale_inline.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 layer passes {stale_inline:?} ({{stem}}.{{vs,fs}}.dxbc) are missing or stale against src/uber/pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        ));
    }

    decls
}

/// Checks macOS precompiled Metal `.metallib` archives, WGSL digests, and layout/ABI hashes for
/// enabled Metal backend features, returning the optional-blob declarations for `$OUT_DIR/uber_wgsl.rs`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn check_metallib(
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
    let uber_expr = if has_wgpu_metal_fallback {
        let (ok, expr) = opt_presence_expr(root, "src/shaders/uber.metallib", on_path);
        if !ok {
            missing_metallibs.push("src/shaders/uber.metallib");
        }
        let (wf_ok, wf_expr) = opt_presence_expr(root, "src/shaders/uber_windfoil.metallib", on_path);
        if !wf_ok {
            missing_metallibs.push("src/shaders/uber_windfoil.metallib");
        }
        decls.push_str(&format!(
            "#[cfg(all(target_os = \"macos\", feature = \"wgpu-metal-fallback\"))]\npub(crate) const UBER_WINDFOIL_METALLIB_BYTES: &[u8] = {wf_expr};\n"
        ));
        expr
    } else {
        opt_file_expr(root, "src/shaders/uber.metallib")
    };
    decls.push_str(&format!(
        "#[cfg(any(any(test, feature = \"test-hooks\"), all(target_os = \"macos\", feature = \"wgpu-metal-fallback\")))]\npub(crate) const UBER_METALLIB_BYTES: &[u8] = {uber_expr};\n"
    ));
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
            "#[cfg(all(target_os = \"macos\", feature = \"metal-backend\"))]\npub(crate) const UBER_NATIVE_METALLIB_BYTES: &[u8] = {nat_expr};\n\
             #[cfg(all(target_os = \"macos\", feature = \"metal-backend\"))]\npub(crate) const UBER_WINDFOIL_NATIVE_METALLIB_BYTES: &[u8] = {wf_nat_expr};\n"
        ));
    }
    if !missing_metallibs.is_empty() {
        report.messages.push(format!(
            "The precompiled Metal shader libraries {missing_metallibs:?} are missing or empty, so macOS falls back to runtime WGSL compilation until scripts/precompile-metal-shaders.sh is run on a Mac"
        ));
    }
    decls
}