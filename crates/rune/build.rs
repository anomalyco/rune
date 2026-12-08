//! Joins the uber shader's WGSL and extracts shared shader constants once, when Rune builds.
//!
//! Classic is `clip.wgsl` and `shader.wgsl`; Windfoil (render/variant.rs) is Classic with
//! `outline.wgsl`'s glyph branch put before shader.wgsl's atlas branch, then outline.wgsl. Each
//! file's `\r\n` is read as `\n`, so a checkout with CRLF line endings (Git for Windows'
//! `core.autocrlf=true`) builds the same text, and the same hashes, as an LF one. The text and its
//! BLAKE3 go to `$OUT_DIR/uber_wgsl.rs` (render/uber_wgsl.rs includes it). When a hash differs from
//! the one recorded beside a precompiled shader (`src/render/uber/*_hash.rs`), the build says so
//! and names the command that rebuilds it: that shader isn't used until then.
//!
//! Canonical constants and ABI parameters from `src/shaders/*.wgsl` are parsed into
//! `$OUT_DIR/shader_consts.rs` (render/instance.rs includes it), so Rust mirrors share one source
//! of truth with WGSL without perturbing the precompiled shader bytes or hashes.

use std::path::Path;

#[path = "build/consts.rs"]
mod consts;
#[path = "src/render/wgsl_minify.rs"]
mod wgsl_minify;

use consts::{WgslSources, parse_shader_consts};

/// shader.wgsl's atlas glyph branch, which Windfoil puts the outline branch before.
const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";
const FS_ENTRY: &str = "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=build/consts.rs");
    x11_cfg();
    desktop_embed_cfg();
    println!("cargo::rerun-if-changed=src/render/wgsl_minify.rs");
    // Paths are from the package's folder, where cargo runs this.
    let read = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        text.replace("\r\n", "\n")
    };
    let clip_wgsl = read("src/shaders/clip.wgsl");
    let shader_wgsl = read("src/shaders/shader.wgsl");
    let outline_wgsl = read("src/shaders/outline.wgsl");
    let layer_blur_wgsl = read("src/shaders/layer_blur.wgsl");
    let backdrop_blur_wgsl = read("src/shaders/backdrop_blur.wgsl");
    let backdrop_composite_wgsl = read("src/shaders/backdrop_composite.wgsl");
    let surface_alpha_wgsl = read("src/shaders/surface_alpha.wgsl");

    let consts = parse_shader_consts(&WgslSources {
        clip: &clip_wgsl,
        shader: &shader_wgsl,
        outline: &outline_wgsl,
        layer_blur: &layer_blur_wgsl,
        backdrop_blur: &backdrop_blur_wgsl,
        backdrop_composite: &backdrop_composite_wgsl,
    });

    let classic = format!("{clip_wgsl}\n{shader_wgsl}");
    assert!(classic.matches(GLYPH_BRANCH).count() == 1,
        "src/shaders/shader.wgsl must hold Windfoil's anchor `{GLYPH_BRANCH}` exactly once (build.rs puts outline.wgsl's glyph branch before it)");
    let windfoil = format!("{}\n{outline_wgsl}", classic.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1));
    let (classic_hash, windfoil_hash) = (blake3::hash(classic.as_bytes()).to_hex(), blake3::hash(windfoil.as_bytes()).to_hex());

    let recorded = |path: &str, name: &str| {
        let file = read(path);
        let at = file.find(&format!("{name}: &str = \"")).unwrap_or_else(|| panic!("{path} records no {name}"));
        file[at..].split('"').nth(1).unwrap_or_default().to_owned()
    };
    let stale = |what: &str, recorded: String, now: &str, fix: &str| if recorded != now {
        println!("cargo::warning={what} was built from other WGSL (blake3 {recorded}, the sources now hash {now}), so it isn't used: run {fix}");
    };
    stale("The precompiled DX12 uber shader (uber.vs.dxbc, uber.fs.dxbc)", recorded("src/render/uber/dxbc_hash.rs", "UBER_DXBC_WGSL_BLAKE3"),
        &windfoil_hash, "`cargo run -p rune --example regen_dxbc` on Windows; until then every Windows launch compiles it with FXC, which takes seconds");
    // The frame pass's fragments pinned per kind (render/variant.rs `PINNED`, `pinned_wgsl`): the WGSL each compiles
    // from, and the BLAKE3 of the shipped bytecode beside the shared vertex stage. render/dxbc.rs uses a pinned
    // fragment only while all three agree with what regen_dxbc recorded (uber/dxbc_pinned_hash.rs), so nothing is
    // hashed at run time, and a fragment left from another shader, another wgpu or another vertex stage isn't used.
    let pinned_off = consts.pinned_kind_off_decl.as_str();
    let pinned_kinds = consts.pinned_kinds;
    let pinned_wgsl: Vec<String> = pinned_kinds.iter().map(|kind| {
        assert!(windfoil.matches(pinned_off).count() == 1, "src/shaders/shader.wgsl must hold `{pinned_off}` exactly once");
        blake3::hash(windfoil.replacen(pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1).as_bytes()).to_hex().to_string()
    }).collect();
    let file = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
        blake3::hash(&std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"))).to_hex().to_string()
    };
    let pinned_fs: Vec<String> = pinned_kinds.iter().map(|kind| file(&format!("shaders/dxbc/uber.fs-k{kind}.dxbc"))).collect();
    let pinned_vs = file("shaders/dxbc/uber.vs.dxbc");
    // What regen_dxbc recorded, in `PINNED` order: a list's quoted entries, in place.
    let recorded_list = |name: &str| {
        let file = read("src/render/uber/dxbc_pinned_hash.rs");
        let at = file.find(&format!("{name}: [&str; ")).unwrap_or_else(|| panic!("dxbc_pinned_hash.rs records no {name}"));
        let list = &file[at..];
        let list = &list[list.find("= [").map_or(0, |i| i + 3)..list.find("];").unwrap_or(list.len())];
        list.split('"').skip(1).step_by(2).map(str::to_owned).collect::<Vec<_>>()
    };
    let (recorded_wgsl, recorded_fs) = (recorded_list("UBER_DXBC_PINNED_WGSL_BLAKE3"), recorded_list("UBER_DXBC_PINNED_FS_BLAKE3"));
    let recorded_vs = recorded("src/render/uber/dxbc_pinned_hash.rs", "UBER_DXBC_PINNED_VS_BLAKE3");
    let stale_kinds: Vec<usize> = (0..3).filter(|&at| {
        recorded_wgsl.get(at) != Some(&pinned_wgsl[at]) || recorded_fs.get(at) != Some(&pinned_fs[at]) || recorded_vs != pinned_vs
    }).collect();
    if !stale_kinds.is_empty() {
        println!("cargo::warning=The precompiled DX12 fragments pinned to kinds {stale_kinds:?} (uber.fs-k*.dxbc) weren't compiled from this \
            shader beside this uber.vs.dxbc, or aren't the files regen_dxbc wrote, so they aren't used: Windows scrolling draws on the slow \
            path (the general shader) until `cargo run -p rune --example regen_dxbc` is run on Windows");
    }
    stale("The precompiled Metal uber shader (uber.metallib)", recorded("src/render/uber/metallib_hash.rs", "UBER_WGSL_BLAKE3"),
        &classic_hash, "scripts/precompile-metal-shaders.sh on a Mac");
    stale("The precompiled Metal Windfoil shader (uber_windfoil.metallib)", recorded("src/render/uber/windfoil_hash.rs", "WINDFOIL_WGSL_BLAKE3"),
        &windfoil_hash, "scripts/precompile-metal-shaders.sh on a Mac");

    let is_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").as_deref() == Some(std::ffi::OsStr::new("wasm32"));
    let embed = |src: &str| if is_wasm { wgsl_minify::minify(src) } else { src.to_owned() };
    let clip_embed = embed(&clip_wgsl);
    let shader_embed = embed(&shader_wgsl);
    let outline_embed = embed(&outline_wgsl);
    let layer_blur_embed = embed(&layer_blur_wgsl);
    let backdrop_blur_embed = embed(&backdrop_blur_wgsl);
    let backdrop_composite_embed = embed(&backdrop_composite_wgsl);
    let surface_alpha_embed = embed(&surface_alpha_wgsl);
    let glyph_branch = if is_wasm { wgsl_minify::minify(GLYPH_BRANCH) } else { GLYPH_BRANCH.to_owned() };
    let outline_branch = if is_wasm { wgsl_minify::minify(OUTLINE_BRANCH) } else { OUTLINE_BRANCH.to_owned() };
    assert!(shader_embed.matches(&glyph_branch).count() == 1,
        "embedded shader.wgsl must hold Windfoil's anchor `{glyph_branch}` exactly once");

    let out = Path::new(&std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).to_owned();
    let write = |name: &str, text: &str| std::fs::write(out.join(name), text).unwrap_or_else(|e| panic!("{name}: {e}"));
    // Embed each shader source once (minified on wasm32, normalized LF on native) and assemble
    // Classic/Windfoil at shader-creation time instead of duplicating clip.wgsl and shader.wgsl.
    write("clip.wgsl", &clip_embed);
    write("shader.wgsl", &shader_embed);
    write("outline.wgsl", &outline_embed);
    write("layer_blur.wgsl", &layer_blur_embed);
    write("backdrop_blur.wgsl", &backdrop_blur_embed);
    write("backdrop_composite.wgsl", &backdrop_composite_embed);
    write("surface_alpha.wgsl", &surface_alpha_embed);
    write("uber_wgsl.rs", &format!(
        "/// Shared clip helpers (`clip.wgsl`), embedded once.\n\
         pub(crate) const CLIP: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/clip.wgsl\"));\n\
         /// Uber shader body (`shader.wgsl`), embedded once.\n\
         pub(crate) const SHADER: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/shader.wgsl\"));\n\
         /// Windfoil outline glyph shader (`outline.wgsl`), embedded once.\n\
         pub(crate) const OUTLINE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/outline.wgsl\"));\n\
         /// Layer blur shader (`layer_blur.wgsl`), embedded once.\n\
         pub(crate) const LAYER_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/layer_blur.wgsl\"));\n\
         /// Backdrop blur shader (`backdrop_blur.wgsl`), embedded once.\n\
         pub(crate) const BACKDROP_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_blur.wgsl\"));\n\
         /// Backdrop composite shader (`backdrop_composite.wgsl`), embedded once.\n\
         pub(crate) const BACKDROP_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_composite.wgsl\"));\n\
         /// Surface alpha shader (`surface_alpha.wgsl`), embedded once.\n\
         pub(crate) const SURFACE_ALPHA: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/surface_alpha.wgsl\"));\n\
         /// Anchor inside [`SHADER`] replaced by [`OUTLINE_BRANCH`] when assembling Windfoil.\n\
         pub(crate) const GLYPH_BRANCH: &str = {glyph_branch:?};\n\
         pub(crate) const OUTLINE_BRANCH: &str = {outline_branch:?};\n\
         /// BLAKE3 of raw Classic WGSL, which only macOS ships a library for.\n\
         #[cfg_attr(not(target_os = \"macos\"), allow(dead_code))]\n\
         pub(crate) const CLASSIC_BLAKE3: &str = \"{classic_hash}\";\n\
         /// BLAKE3 of raw Windfoil WGSL, which Windows and macOS ship bytecode for.\n\
         #[cfg_attr(not(any(target_os = \"macos\", target_os = \"windows\")), allow(dead_code))]\n\
         pub(crate) const WINDFOIL_BLAKE3: &str = \"{windfoil_hash}\";\n\
         /// BLAKE3 of the WGSL of each fragment pinned to a kind (render/variant.rs `pinned_wgsl`, `PINNED` order).\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_WGSL_BLAKE3: [&str; 3] = [\"{}\", \"{}\", \"{}\"];\n\
         /// BLAKE3 of the shipped `uber.fs-k0/k1/k2.dxbc`, and of the `uber.vs.dxbc` they draw beside.\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_FS_BLAKE3: [&str; 3] = [\"{}\", \"{}\", \"{}\"];\n\
         /// BLAKE3 of the shipped `uber.vs.dxbc`.\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_VS_BLAKE3: &str = \"{pinned_vs}\";\n",
        pinned_wgsl[0], pinned_wgsl[1], pinned_wgsl[2], pinned_fs[0], pinned_fs[1], pinned_fs[2]));
    write("shader_consts.rs", &consts.generated);
}


struct WgslDecl {
    raw_value: String,
    line: String,
}

/// Strips `//` line comments while preserving newlines.
fn strip_comments(src: &str) -> String {
    src.lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Collapses runs of ASCII whitespace into single spaces.
fn normalize_ws(src: &str) -> String {
    src.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses a top-level `<keyword> <name>: <expected_ty> = <value>;` declaration, failing the build
/// if missing, duplicated, or typed differently.
fn parse_decl(path: &str, code: &str, keyword: &str, name: &str, expected_ty: &str) -> WgslDecl {
    let prefix = format!("{keyword} ");
    let mut found = Vec::new();
    for raw_line in code.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix(&prefix) else { continue };
        let Some((lhs, rhs)) = rest.split_once(':') else { continue };
        if lhs.trim() != name { continue; }
        let Some((ty, value_part)) = rhs.split_once('=') else {
            panic!("{path}: malformed `{keyword} {name}` declaration: `{line}`");
        };
        assert_eq!(ty.trim(), expected_ty, "{path}: `{keyword} {name}` must have type `{expected_ty}`, found `{}`", ty.trim());
        let raw_value = value_part.trim().strip_suffix(';')
            .unwrap_or_else(|| panic!("{path}: `{keyword} {name}` missing trailing `;`: `{line}`"))
            .trim()
            .to_owned();
        found.push(WgslDecl { raw_value, line: line.to_owned() });
    }
    assert_eq!(found.len(), 1, "{path}: expected exactly one `{keyword} {name}: {expected_ty} = ...;`, found {}", found.len());
    found.pop().unwrap()
}

/// Formats a WGSL float literal as a Rust `f32` literal while validating it parses cleanly.
fn parse_f32(path: &str, what: &str, raw: &str) -> (f32, String) {
    let trimmed = raw.trim().strip_suffix('f').unwrap_or(raw.trim());
    let val: f32 = trimmed.parse().unwrap_or_else(|e| panic!("{path}: invalid f32 for {what} (`{raw}`): {e}"));
    assert!(val.is_finite(), "{path}: non-finite f32 for {what} (`{raw}`)");
    // Emit `core::f32::consts::PI` when the parsed WGSL literal has the exact same `f32` bits
    // (for example `3.14159265_f32.to_bits() == core::f32::consts::PI.to_bits()`), avoiding
    // `clippy::approx_constant` without perturbing shader hashes or bit parity.
    let lit = if val.to_bits() == core::f32::consts::PI.to_bits() {
        "core::f32::consts::PI".to_owned()
    } else if trimmed.contains('.') || trimmed.contains('e') || trimmed.contains('E') {
        format!("{trimmed}_f32")
    } else {
        format!("{trimmed}.0_f32")
    };
    (val, lit)
}

fn parse_u32(path: &str, what: &str, raw: &str) -> u32 {
    let trimmed = raw.trim().strip_suffix('u').unwrap_or(raw.trim());
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).unwrap_or_else(|e| panic!("{path}: invalid hex u32 for {what} (`{raw}`): {e}"))
    } else {
        trimmed.parse::<u32>().unwrap_or_else(|e| panic!("{path}: invalid u32 for {what} (`{raw}`): {e}"))
    }
}

fn parse_bool(path: &str, what: &str, raw: &str) -> bool {
    match raw.trim() {
        "true" => true,
        "false" => false,
        other => panic!("{path}: invalid bool for {what} (`{other}`)"),
    }
}

/// Extracts the whitespace-normalized body of a unique WGSL `fn <name>` or `struct <name>` block.
fn wgsl_block(path: &str, code: &str, kind: &str, name: &str) -> String {
    let needle = format!("{kind} {name}");
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut from = 0;
    while let Some(rel) = code[from..].find(&needle) {
        let start = from + rel;
        let after = start + needle.len();
        from = after;
        let prev_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let next = code[after..].trim_start().as_bytes().first().copied();
        let next_ok = match kind {
            "fn" => next == Some(b'('),
            "struct" => next == Some(b'{'),
            _ => false,
        };
        if !prev_ok || !next_ok { continue; }
        let open_rel = code[after..].find('{').unwrap_or_else(|| panic!("{path}: `{kind} {name}` has no opening brace"));
        let body_start = after + open_rel + 1;
        let mut depth = 1usize;
        let mut body_end = None;
        for (off, ch) in code[body_start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        body_end = Some(body_start + off);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = body_end.unwrap_or_else(|| panic!("{path}: `{kind} {name}` has unbalanced braces"));
        matches.push(normalize_ws(&code[body_start..end]));
    }
    assert_eq!(matches.len(), 1, "{path}: expected exactly one `{kind} {name}`, found {}", matches.len());
    matches.pop().unwrap()
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Matches a template with `{}` holes against whitespace-normalized WGSL code.
/// Holes never span `;`, `{`, or `}` so captures stay within a single expression.
fn capture_all<'a>(haystack: &'a str, pattern: &str) -> Vec<Vec<&'a str>> {
    let parts: Vec<&str> = pattern.split("{}").collect();
    assert!(parts.len() >= 2, "template must contain at least one `{{}}`: {pattern}");
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = haystack[pos..].find(parts[0]) {
        let mut cursor = pos + rel + parts[0].len();
        let mut caps = Vec::with_capacity(parts.len() - 1);
        let mut ok = true;
        for part in &parts[1..] {
            let Some(next_rel) = haystack[cursor..].find(part) else { ok = false; break };
            let cap = haystack[cursor..cursor + next_rel].trim();
            if cap.is_empty() || cap.contains(';') || cap.contains('{') || cap.contains('}') {
                ok = false;
                break;
            }
            caps.push(cap);
            cursor += next_rel + part.len();
        }
        if ok {
            out.push(caps);
            pos = cursor;
        } else {
            pos = pos + rel + 1;
        }
    }
    out
}

fn capture_once<'a>(path: &str, label: &str, haystack: &'a str, pattern: &str) -> Vec<&'a str> {
    let mut all = capture_all(haystack, pattern);
    assert_eq!(all.len(), 1, "{path}: expected exactly one `{label}` matching `{pattern}`, found {}", all.len());
    all.pop().unwrap()
}

fn capture_unique<'a>(path: &str, label: &str, haystack: &'a str, pattern: &str) -> Vec<&'a str> {
    let all = capture_all(haystack, pattern);
    assert!(!all.is_empty(), "{path}: expected at least one `{label}` matching `{pattern}`, found none");
    let first = &all[0];
    assert!(all.iter().all(|c| c == first), "{path}: conflicting `{label}` values across shader: {all:?}");
    first.clone()
}

fn kind_between(path: &str, label: &str, lo: f32, hi: f32) -> u8 {
    assert!((hi - lo - 1.0).abs() < 1e-6, "{path}: {label} bounds ({lo}, {hi}) must bracket one integer kind");
    let mid = lo + 0.5;
    assert!(mid >= 0.0 && mid <= u8::MAX as f32 && mid.fract() == 0.0, "{path}: {label} midpoint {mid} is not a valid kind");
    mid as u8
}

fn unique_kind_in(path: &str, label: &str, lo_excl: f32, hi_excl: f32) -> u8 {
    let first = lo_excl.floor() as i32 + 1;
    let last = hi_excl.ceil() as i32 - 1;
    assert!(first == last && first >= 0 && first <= u8::MAX as i32,
        "{path}: {label} bounds ({lo_excl}, {hi_excl}) must enclose a single integer kind");
    first as u8
}

fn parse_vertex_locations(path: &str, struct_body: &str) -> Vec<(String, u32)> {
    capture_all(struct_body, "@location({}) {}:")
        .into_iter()
        .map(|c| (c[1].to_owned(), parse_u32(path, &format!("@location({})", c[1]), c[0])))
        .collect()
}

fn require_location(path: &str, locs: &[(String, u32)], field: &str) -> u32 {
    let found: Vec<u32> = locs.iter().filter(|(name, _)| name == field).map(|(_, loc)| *loc).collect();
    assert_eq!(found.len(), 1, "{path}: struct In must declare `@location(...) {field}:` once");
    found[0]
}


/// `cfg(desktop_embed)`: Windows, Linux and the BSDs, where `embed::LayerHost` draws into a
/// native window by its raw handle (Apple and Android have their own layer and window paths).
fn desktop_embed_cfg() {
    println!("cargo::rustc-check-cfg=cfg(desktop_embed)");
    let os = std::env::var_os("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var_os("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let unix = std::env::var_os("CARGO_CFG_UNIX").is_some();
    let apple_or_android = ["macos", "ios", "android"].iter().any(|o| os == *o);
    if arch != "wasm32" && (os == "windows" || (unix && !apple_or_android)) {
        println!("cargo::rustc-cfg=desktop_embed");
    }
}

/// `cfg(x11)`: a Linux or BSD build with the `x11` feature, where X11 windows, overlays,
/// shortcuts, pointer queries and arboard's clipboard are compiled in. `cfg(wayland_only)`: the
/// same targets without it, Wayland only, with the clipboard on wl-clipboard-rs (Cargo.toml, `x11`).
fn x11_cfg() {
    println!("cargo::rustc-check-cfg=cfg(x11)");
    println!("cargo::rustc-check-cfg=cfg(wayland_only)");
    let os = std::env::var_os("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let unix = std::env::var_os("CARGO_CFG_UNIX").is_some();
    if !unix || ["macos", "ios", "android"].iter().any(|apple_or_android| os == *apple_or_android) { return; }
    if std::env::var_os("CARGO_FEATURE_X11").is_some() {
        println!("cargo::rustc-cfg=x11");
    } else {
        println!("cargo::rustc-cfg=wayland_only");
    }
}
