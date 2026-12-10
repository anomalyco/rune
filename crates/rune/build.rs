//! Joins the uber shader's WGSL once, when Rune builds.
//!
//! Classic is `clip.wgsl` and `shader.wgsl`; Windfoil (render/variant.rs) is Classic with
//! `outline.wgsl`'s glyph branch put before shader.wgsl's atlas branch, then outline.wgsl. Each
//! file's `\r\n` is read as `\n`, so a checkout with CRLF line endings (Git for Windows'
//! `core.autocrlf=true`) builds the same text, and the same hashes, as an LF one. The text and its
//! BLAKE3 go to `$OUT_DIR/uber_wgsl.rs` (render/uber_wgsl.rs includes it). When a hash differs from
//! the one recorded beside a precompiled shader (`src/render/uber/*_hash.rs`), the build says so
//! and names the command that rebuilds it: that shader isn't used until then.
//!
//! Canonical constants and ABI parameters from `src/shaders/*.wgsl` are parsed by
//! `crates/rune-paint/build.rs` into `rune_paint::shader_consts`, so Rust mirrors share one source
//! of truth with WGSL without perturbing the precompiled shader bytes or hashes.

use std::path::Path;

#[path = "src/render/wgsl_minify.rs"]
mod wgsl_minify;

/// shader.wgsl's atlas glyph branch, which Windfoil puts the outline branch before.
const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";
/// Primitive kinds with dedicated precompiled DX12 fragments (`Rect`, `Shadow`, `Glyph`,
/// `Triangle`); cross-checked against `rune_paint::Kind` and `variant::DXBC_PINNED` in
/// `src/render/variant.rs`.
const DXBC_PINNED_KINDS: [u8; 4] = [0, 1, 2, 6];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    rune_build_rev();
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
    let image_fast_wgsl = read("src/shaders/image_fast.wgsl");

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
    // The frame pass's fragments pinned per kind (render/variant.rs `DXBC_PINNED`, `pinned_wgsl`): the WGSL each
    // compiles from, and the BLAKE3 of the shipped bytecode beside the shared vertex stage. render/dxbc.rs uses a
    // pinned fragment only while all three agree with what regen_dxbc recorded (uber/dxbc_pinned_hash.rs), so
    // nothing is hashed at run time, and a fragment left from another shader, another wgpu or another vertex stage
    // isn't used.
    let pinned_off = parse_pinned_kind_decl(&shader_wgsl);
    let pinned_wgsl: Vec<String> = DXBC_PINNED_KINDS.iter().map(|kind| {
        assert!(windfoil.matches(pinned_off.as_str()).count() == 1, "src/shaders/shader.wgsl must hold `{pinned_off}` exactly once");
        blake3::hash(windfoil.replacen(pinned_off.as_str(), &format!("const PINNED_KIND: f32 = {kind}.0;"), 1).as_bytes()).to_hex().to_string()
    }).collect();
    let file = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
        blake3::hash(&std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"))).to_hex().to_string()
    };
    let mut pinned_fs = Vec::with_capacity(DXBC_PINNED_KINDS.len());
    let mut pinned_bytes = Vec::with_capacity(DXBC_PINNED_KINDS.len());
    for &kind in &DXBC_PINNED_KINDS {
        let path = format!("shaders/dxbc/uber.fs-k{kind}.dxbc");
        println!("cargo::rerun-if-changed={path}");
        match std::fs::read(&path) {
            Ok(bytes) => {
                pinned_fs.push(blake3::hash(&bytes).to_hex().to_string());
                pinned_bytes.push(format!("include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{path}\"))"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                pinned_fs.push(String::new());
                pinned_bytes.push("b\"\"".to_owned());
            }
            Err(e) => panic!("{path}: {e}"),
        }
    }
    let pinned_vs = file("shaders/dxbc/uber.vs.dxbc");
    // What regen_dxbc recorded, in `DXBC_PINNED` order: a list's quoted entries, in place.
    let recorded_list = |name: &str| {
        let file = read("src/render/uber/dxbc_pinned_hash.rs");
        let at = file.find(&format!("{name}: [&str; ")).unwrap_or_else(|| panic!("dxbc_pinned_hash.rs records no {name}"));
        let list = &file[at..];
        let list = &list[list.find("= [").map_or(0, |i| i + 3)..list.find("];").unwrap_or(list.len())];
        list.split('"').skip(1).step_by(2).map(str::to_owned).collect::<Vec<_>>()
    };
    let (recorded_wgsl, recorded_fs) = (recorded_list("UBER_DXBC_PINNED_WGSL_BLAKE3"), recorded_list("UBER_DXBC_PINNED_FS_BLAKE3"));
    let recorded_vs = recorded("src/render/uber/dxbc_pinned_hash.rs", "UBER_DXBC_PINNED_VS_BLAKE3");
    let stale_kinds: Vec<u8> = DXBC_PINNED_KINDS.iter().enumerate().filter_map(|(at, &kind)| {
        let stale = pinned_fs[at].is_empty()
            || recorded_wgsl.get(at) != Some(&pinned_wgsl[at])
            || recorded_fs.get(at) != Some(&pinned_fs[at])
            || recorded_vs != pinned_vs;
        stale.then_some(kind)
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
    let image_fast_embed = embed(&image_fast_wgsl);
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
    write("image_fast.wgsl", &image_fast_embed);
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
         /// Specialized fast-path `Kind::Image` shader (`image_fast.wgsl`), embedded on Vulkan and test targets.\n\
         #[cfg(any(target_os = \"android\", target_os = \"linux\", test))]\n\
         pub(crate) const IMAGE_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/image_fast.wgsl\"));\n\
         /// Anchor inside [`SHADER`] replaced by [`OUTLINE_BRANCH`] when assembling Windfoil.\n\
         pub(crate) const GLYPH_BRANCH: &str = {glyph_branch:?};\n\
         pub(crate) const OUTLINE_BRANCH: &str = {outline_branch:?};\n\
         /// BLAKE3 of raw Classic WGSL, which only macOS ships a library for.\n\
         #[cfg_attr(not(target_os = \"macos\"), allow(dead_code))]\n\
         pub(crate) const CLASSIC_BLAKE3: &str = \"{classic_hash}\";\n\
         /// BLAKE3 of raw Windfoil WGSL, which Windows and macOS ship bytecode for.\n\
         #[cfg_attr(not(any(target_os = \"macos\", target_os = \"windows\")), allow(dead_code))]\n\
         pub(crate) const WINDFOIL_BLAKE3: &str = \"{windfoil_hash}\";\n\
         /// BLAKE3 of the WGSL of each fragment pinned to a kind (render/variant.rs `pinned_wgsl`, `DXBC_PINNED` order).\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_WGSL_BLAKE3: [&str; {pinned_n}] = [{pinned_wgsl_lit}];\n\
         /// BLAKE3 of the shipped `uber.fs-k0/k1/k2/k6.dxbc`, and of the `uber.vs.dxbc` they draw beside.\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_FS_BLAKE3: [&str; {pinned_n}] = [{pinned_fs_lit}];\n\
         /// Embedded DXBC bytes for each pinned fragment (`DXBC_PINNED` order; empty slice if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const PINNED_FS_BYTES: [&[u8]; {pinned_n}] = [{pinned_bytes_lit}];\n\
         /// BLAKE3 of the shipped `uber.vs.dxbc`.\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_VS_BLAKE3: &str = \"{pinned_vs}\";\n",
        pinned_n = DXBC_PINNED_KINDS.len(),
        pinned_wgsl_lit = pinned_wgsl.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", "),
        pinned_fs_lit = pinned_fs.iter().map(|h| format!("\"{h}\"")).collect::<Vec<_>>().join(", "),
        pinned_bytes_lit = pinned_bytes.join(", ")));
}

/// Finds the unique top-level `const PINNED_KIND: f32 = ...;` declaration in `shader.wgsl`.
fn parse_pinned_kind_decl(src: &str) -> String {
    let mut found = Vec::new();
    for raw_line in src.lines() {
        let code = raw_line.split_once("//").map_or(raw_line, |(c, _)| c).trim();
        let Some(rest) = code.strip_prefix("const ") else { continue };
        let Some((lhs, rhs)) = rest.split_once(':') else { continue };
        if lhs.trim() != "PINNED_KIND" { continue; }
        let Some((ty, value_part)) = rhs.split_once('=') else {
            panic!("src/shaders/shader.wgsl: malformed `const PINNED_KIND` declaration: `{code}`");
        };
        assert_eq!(ty.trim(), "f32", "src/shaders/shader.wgsl: `const PINNED_KIND` must have type `f32`, found `{}`", ty.trim());
        assert!(value_part.trim().ends_with(';'), "src/shaders/shader.wgsl: `const PINNED_KIND` missing trailing `;`: `{code}`");
        found.push(code.to_owned());
    }
    assert_eq!(found.len(), 1, "src/shaders/shader.wgsl: expected exactly one `const PINNED_KIND: f32 = ...;`, found {}", found.len());
    found.pop().unwrap()
}

/// Emits `RUNE_BUILD_REV` so `inspect_socket` `hello` reports the server's Rune git revision
/// across local checkouts, worktrees, and Cargo git-pinned dependencies.
fn rune_build_rev() {
    println!("cargo::rerun-if-env-changed=RUNE_BUILD_REV");
    if let Some(rev) = std::env::var_os("RUNE_BUILD_REV")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        println!("cargo::rustc-env=RUNE_BUILD_REV={rev}");
        return;
    }

    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let rev = git_head_rev_with_watches(&manifest_dir)
        .or_else(|| cargo_git_checkout_rev(&manifest_dir))
        .unwrap_or_default();
    println!("cargo::rustc-env=RUNE_BUILD_REV={rev}");
}

fn is_valid_git_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn watch_git_path(dir: &Path, rel: &str) {
    let Some(raw) = git_stdout(dir, &["rev-parse", "--git-path", rel]) else {
        return;
    };
    let path = std::path::PathBuf::from(&raw);
    let resolved = if path.is_absolute() { path } else { dir.join(path) };
    if resolved.is_file() {
        println!("cargo::rerun-if-changed={}", resolved.display());
    }
}

fn git_head_rev_with_watches(dir: &Path) -> Option<String> {
    let rev = git_stdout(dir, &["rev-parse", "HEAD"]).filter(|s| is_valid_git_sha(s))?;
    watch_git_path(dir, "HEAD");
    if let Some(symref) = git_stdout(dir, &["symbolic-ref", "-q", "HEAD"]) {
        watch_git_path(dir, &symref);
    }
    Some(rev)
}

fn cargo_git_checkout_rev(dir: &Path) -> Option<String> {
    let mut cur = Some(dir);
    for _ in 0..4 {
        let candidate = cur?;
        if candidate.join(".cargo-ok").is_file() {
            let rev = candidate.file_name().and_then(|n| n.to_str())?;
            let in_cargo_checkouts = candidate
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "checkouts");
            if in_cargo_checkouts && is_valid_git_sha(rev) {
                return Some(rev.to_ascii_lowercase());
            }
        }
        cur = candidate.parent();
    }
    None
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
