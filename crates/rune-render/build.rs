//! Joins the uber shader's WGSL once, when Rune builds.
//!
//! Classic is `clip.wgsl` and `shader.wgsl`; Windfoil (render/variant.rs) is Classic with
//! `outline.wgsl`'s glyph branch put before shader.wgsl's atlas branch, then outline.wgsl. Each
//! file's `\r\n` is read as `\n`, so a checkout with CRLF line endings (Git for Windows'
//! `core.autocrlf=true`) builds the same text, and the same hashes, as an LF one. The text and its
//! BLAKE3 go to `$OUT_DIR/uber_wgsl.rs` (render/uber_wgsl.rs includes it). When a hash differs from
//! the one recorded beside a precompiled shader (`src/uber/*_hash.rs`), the build says so
//! and names the command that rebuilds it: that shader isn't used until then.
//!
//! Canonical constants and ABI parameters from `src/shaders/*.wgsl` are parsed by
//! `crates/rune-paint/build.rs` into `rune_paint::shader_consts`, so Rust mirrors share one source
//! of truth with WGSL without perturbing the precompiled shader bytes or hashes.

use std::path::Path;

#[path = "src/wgsl_minify.rs"]
mod wgsl_minify;

/// shader.wgsl's atlas glyph branch, which Windfoil puts the outline branch before.
const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";
/// Primitive fragments with dedicated precompiled DX12 bytecode in `variant::DXBC_PINNED` order:
/// `(kind, classic_outline_free, filename_tag)`. Cross-checked against `rune_paint::Kind` and
/// `variant::DXBC_PINNED` in `src/variant.rs` and `src/dxbc.rs`.
const DXBC_PINNED_SPECS: [(u8, bool, &str); 7] = [
    (0, false, "k0"),
    (1, false, "k1"),
    (2, false, "k2"),
    (6, false, "k6"),
    (2, true, "k2-atlas"),
    (7, true, "k7"),
    (8, true, "k8"),
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/wgsl_minify.rs");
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
    let blur_atlas_wgsl = read("src/shaders/blur_atlas.wgsl");
    let blur_atlas_composite_wgsl = read("src/shaders/blur_atlas_composite.wgsl");
    let backdrop_blur_wgsl = read("src/shaders/backdrop_blur.wgsl");
    let backdrop_composite_wgsl = read("src/shaders/backdrop_composite.wgsl");
    let surface_alpha_wgsl = read("src/shaders/surface_alpha.wgsl");
    let image_fast_wgsl = read("src/shaders/image_fast.wgsl");
    let glyph_compact_wgsl = read("src/shaders/glyph_compact.wgsl");
    let glyph_compact_unfaded_wgsl = read("src/shaders/glyph_compact_unfaded.wgsl");
    let rect_opaque_wgsl = read("src/shaders/rect_opaque.wgsl");
    let rect_fast_wgsl = read("src/shaders/rect_fast.wgsl");
    let glyph_compact_lcd_wgsl = read("src/shaders/glyph_compact_lcd.wgsl");
    let glyph_compact_lcd_unfaded_wgsl = read("src/shaders/glyph_compact_lcd_unfaded.wgsl");
    let glyph_lcd_atlas_wgsl = read("src/shaders/glyph_lcd_atlas.wgsl");


    let classic = format!("{clip_wgsl}\n{shader_wgsl}");
    assert!(
        classic.matches(GLYPH_BRANCH).count() == 1,
        "src/shaders/shader.wgsl must hold Windfoil's anchor `{GLYPH_BRANCH}` exactly once (build.rs puts outline.wgsl's glyph branch before it)"
    );
    let windfoil = format!(
        "{}\n{outline_wgsl}",
        classic.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1)
    );
    let (classic_hash, windfoil_hash) = (
        blake3_hex(classic.as_bytes()),
        blake3_hex(windfoil.as_bytes()),
    );

    let recorded = |path: &str, name: &str| {
        let file = read(path);
        let at = file
            .find(&format!("{name}: &str = \""))
            .unwrap_or_else(|| panic!("{path} records no {name}"));
        file[at..].split('"').nth(1).unwrap_or_default().to_owned()
    };
    let stale = |what: &str, recorded: String, now: &str, fix: &str| {
        if recorded != now {
            println!(
                "cargo::warning={what} was built from other WGSL (blake3 {recorded}, the sources now hash {now}), so it isn't used: run {fix}"
            );
        }
    };
    stale(
        "The precompiled DX12 uber shader (uber.vs.dxbc, uber.fs.dxbc)",
        recorded("src/uber/dxbc_hash.rs", "UBER_DXBC_WGSL_BLAKE3"),
        &windfoil_hash,
        "`cargo run -p rune --example regen_dxbc` on Windows; until then every Windows launch compiles it with FXC, which takes seconds",
    );
    // The frame pass's fragments pinned per kind (render/variant.rs `DXBC_PINNED`, `pinned_wgsl`): the WGSL each
    // compiles from, and the BLAKE3 of the shipped bytecode beside the shared vertex stage. render/dxbc.rs uses a
    // pinned fragment only while all three agree with what regen_dxbc recorded (uber/dxbc_pinned_hash.rs), so
    // nothing is hashed at run time, and a fragment left from another shader, another wgpu or another vertex stage
    // isn't used.
    let pinned_off = parse_pinned_kind_decl(&shader_wgsl);
    let pinned_wgsl: Vec<String> = DXBC_PINNED_SPECS
        .iter()
        .map(|&(kind, classic_src, _)| {
            let base = if classic_src { &classic } else { &windfoil };
            assert!(
                base.matches(pinned_off.as_str()).count() == 1,
                "src/shaders/shader.wgsl must hold `{pinned_off}` exactly once"
            );
            blake3_hex(
                base.replacen(
                    pinned_off.as_str(),
                    &format!("const PINNED_KIND: f32 = {kind}.0;"),
                    1,
                )
                .as_bytes(),
            )
        })
        .collect();
    let file = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
        blake3_hex(&std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}")))
    };
    let mut pinned_fs = Vec::with_capacity(DXBC_PINNED_SPECS.len());
    let mut pinned_bytes = Vec::with_capacity(DXBC_PINNED_SPECS.len());
    for &(_, _, tag) in &DXBC_PINNED_SPECS {
        let path = format!("shaders/dxbc/uber.fs-{tag}.dxbc");
        println!("cargo::rerun-if-changed={path}");
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => {
                pinned_fs.push(blake3_hex(&bytes));
                pinned_bytes.push(format!(
                    "include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{path}\"))"
                ));
            }
            Ok(_) => {
                pinned_fs.push(String::new());
                pinned_bytes.push("b\"\"".to_owned());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                pinned_fs.push(String::new());
                pinned_bytes.push("b\"\"".to_owned());
            }
            Err(e) => panic!("{path}: {e}"),
        }
    }
    let opt_dxbc = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => (
                blake3_hex(&bytes),
                format!(
                    "include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{path}\"))"
                ),
            ),
            Ok(_) => (String::new(), "b\"\"".to_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), "b\"\"".to_owned()),
            Err(e) => panic!("{path}: {e}"),
        }
    };
    let (glyph_compact_vs_hash, glyph_compact_vs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact.vs.dxbc");
    let (glyph_compact_fs_hash, glyph_compact_fs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact.fs.dxbc");
    let (glyph_compact_lcd_gray_fs_hash, glyph_compact_lcd_gray_fs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_lcd_gray.fs.dxbc");
    let (glyph_compact_unfaded_vs_hash, glyph_compact_unfaded_vs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_unfaded.vs.dxbc");
    let (glyph_compact_unfaded_fs_hash, glyph_compact_unfaded_fs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_unfaded.fs.dxbc");
    let glyph_compact_unfaded_wgsl_hash = blake3_hex(glyph_compact_unfaded_wgsl.as_bytes());
    let (rect_opaque_vs_hash, rect_opaque_vs_bytes) =
        opt_dxbc("shaders/dxbc/rect_opaque.vs.dxbc");
    let (rect_opaque_fs_hash, rect_opaque_fs_bytes) =
        opt_dxbc("shaders/dxbc/rect_opaque.fs.dxbc");
    let rect_opaque_wgsl_hash = blake3_hex(rect_opaque_wgsl.as_bytes());
    let (rect_fast_vs_hash, rect_fast_vs_bytes) =
        opt_dxbc("shaders/dxbc/rect_fast.vs.dxbc");
    let (rect_fast_fs_hash, rect_fast_fs_bytes) =
        opt_dxbc("shaders/dxbc/rect_fast.fs.dxbc");
    let rect_fast_wgsl_hash = blake3_hex(rect_fast_wgsl.as_bytes());
    let (image_fast_vs_hash, image_fast_vs_bytes) =
        opt_dxbc("shaders/dxbc/image_fast.vs.dxbc");
    let (image_fast_fs_hash, image_fast_fs_bytes) =
        opt_dxbc("shaders/dxbc/image_fast.fs.dxbc");
    let image_fast_wgsl_hash = blake3_hex(image_fast_wgsl.as_bytes());
    let glyph_compact_full = format!("{clip_wgsl}\n{glyph_compact_wgsl}");
    let glyph_compact_wgsl_hash = blake3_hex(glyph_compact_full.as_bytes());
    let (glyph_compact_lcd_vs_hash, glyph_compact_lcd_vs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_lcd.vs.dxbc");
    let (glyph_compact_lcd_fs_hash, glyph_compact_lcd_fs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_lcd.fs.dxbc");
    let glyph_compact_lcd_full =
        format!("enable dual_source_blending;\n{clip_wgsl}\n{glyph_compact_lcd_wgsl}");
    let glyph_compact_lcd_wgsl_hash = blake3_hex(glyph_compact_lcd_full.as_bytes());
    let (glyph_compact_lcd_unfaded_vs_hash, glyph_compact_lcd_unfaded_vs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_lcd_unfaded.vs.dxbc");
    let (glyph_compact_lcd_unfaded_fs_hash, glyph_compact_lcd_unfaded_fs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_compact_lcd_unfaded.fs.dxbc");
    let glyph_compact_lcd_unfaded_full =
        format!("enable dual_source_blending;\n{glyph_compact_lcd_unfaded_wgsl}");
    let glyph_compact_lcd_unfaded_wgsl_hash = blake3_hex(glyph_compact_lcd_unfaded_full.as_bytes());
    let (glyph_lcd_atlas_vs_hash, glyph_lcd_atlas_vs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_lcd_atlas.vs.dxbc");
    let (glyph_lcd_atlas_fs_hash, glyph_lcd_atlas_fs_bytes) =
        opt_dxbc("shaders/dxbc/glyph_lcd_atlas.fs.dxbc");
    let glyph_lcd_atlas_full =
        format!("enable dual_source_blending;\n{clip_wgsl}\n{glyph_lcd_atlas_wgsl}");
    let glyph_lcd_atlas_wgsl_hash = blake3_hex(glyph_lcd_atlas_full.as_bytes());
    let (blur_atlas_vs_hash, blur_atlas_vs_bytes) = opt_dxbc("shaders/dxbc/blur_atlas.vs.dxbc");
    let (blur_atlas_fs_hash, blur_atlas_fs_bytes) = opt_dxbc("shaders/dxbc/blur_atlas.fs.dxbc");
    let blur_atlas_wgsl_hash = blake3_hex(blur_atlas_wgsl.as_bytes());
    let (blur_atlas_comp_vs_hash, blur_atlas_comp_vs_bytes) =
        opt_dxbc("shaders/dxbc/blur_atlas_composite.vs.dxbc");
    let (blur_atlas_comp_fs_hash, blur_atlas_comp_fs_bytes) =
        opt_dxbc("shaders/dxbc/blur_atlas_composite.fs.dxbc");
    let blur_atlas_comp_full = format!("{clip_wgsl}\n{blur_atlas_composite_wgsl}");
    let blur_atlas_comp_wgsl_hash = blake3_hex(blur_atlas_comp_full.as_bytes());
    let pass_hashes = read("src/uber/pass_dxbc_hash.rs");
    let ds_wgsl_rs = read("src/layers/drop_shadow/wgsl.rs");
    let cutout_wgsl_rs = read("src/layers/cutout/wgsl.rs");
    let mb_wgsl_rs = read("src/layers/motion_blur/wgsl.rs");
    let ds_blur_wgsl_hash = blake3_hex(extract_raw_const(&ds_wgsl_rs, "ALPHA_BLUR_WGSL").as_bytes());
    let ds_comp_wgsl_hash = blake3_hex(
        format!("{clip_wgsl}\n{}", extract_raw_const(&ds_wgsl_rs, "COMPOSITE_WGSL")).as_bytes(),
    );
    let cutout_wgsl_hash = blake3_hex(
        format!("{clip_wgsl}\n{}", extract_raw_const(&cutout_wgsl_rs, "WGSL")).as_bytes(),
    );
    let mb_wgsl_hash = blake3_hex(
        format!("{clip_wgsl}\n{}", extract_raw_const(&mb_wgsl_rs, "WGSL")).as_bytes(),
    );
    let mut inline_dxbc_decls = String::new();
    let mut stale_inline_passes = Vec::new();
    for (stem, ident, wgsl_hash) in [
        ("backdrop_filter_composite", "BACKDROP_FILTER_COMPOSITE", None),
        ("affine", "AFFINE", None),
        ("layer_mask", "LAYER_MASK", None),
        ("scroll_fade_blur_pass1", "SCROLL_FADE_BLUR_PASS1", None),
        ("scroll_fade_blur_composite", "SCROLL_FADE_BLUR_COMPOSITE", None),
        ("drop_shadow_alpha_blur", "DROP_SHADOW_ALPHA_BLUR", Some(ds_blur_wgsl_hash.as_str())),
        ("drop_shadow_composite", "DROP_SHADOW_COMPOSITE", Some(ds_comp_wgsl_hash.as_str())),
        ("cutout", "CUTOUT", Some(cutout_wgsl_hash.as_str())),
        ("motion_blur", "MOTION_BLUR", Some(mb_wgsl_hash.as_str())),
    ] {
        let (vs_hash, vs_bytes) = opt_dxbc(&format!("shaders/dxbc/{stem}.vs.dxbc"));
        let (fs_hash, fs_bytes) = opt_dxbc(&format!("shaders/dxbc/{stem}.fs.dxbc"));
        let rec_vs = recorded_in(&pass_hashes, &format!("{ident}_DXBC_VS_BLAKE3"));
        let rec_fs = recorded_in(&pass_hashes, &format!("{ident}_DXBC_FS_BLAKE3"));
        let wgsl_stale = wgsl_hash.is_some_and(|now| {
            recorded_in(&pass_hashes, &format!("{ident}_DXBC_WGSL_BLAKE3")) != now
        });
        if vs_hash.is_empty()
            || fs_hash.is_empty()
            || rec_vs != vs_hash
            || rec_fs != fs_hash
            || wgsl_stale
        {
            stale_inline_passes.push(stem);
        }
        inline_dxbc_decls.push_str(&format!(
            "#[cfg(target_os = \"windows\")]\n\
             pub(crate) const {ident}_DXBC_BYTES: [&[u8]; 2] = [{vs_bytes}, {fs_bytes}];\n\
             #[cfg(target_os = \"windows\")]\n\
             pub(crate) const {ident}_VS_BLAKE3: &str = \"{vs_hash}\";\n\
             #[cfg(target_os = \"windows\")]\n\
             pub(crate) const {ident}_FS_BLAKE3: &str = \"{fs_hash}\";\n"
        ));
    }
    if !stale_inline_passes.is_empty() {
        println!(
            "cargo::warning=The precompiled DX12 layer passes {stale_inline_passes:?} ({{stem}}.{{vs,fs}}.dxbc) are missing or stale against src/uber/pass_dxbc_hash.rs, so Windows falls back to runtime WGSL compilation until `cargo run -p rune --example regen_dxbc` is run on Windows"
        );
    }

    let pinned_vs = file("shaders/dxbc/uber.vs.dxbc");
    // What regen_dxbc recorded, in `DXBC_PINNED` order: a list's quoted entries, in place.
    let recorded_list = |name: &str| {
        let file = read("src/uber/dxbc_pinned_hash.rs");
        let at = file
            .find(&format!("{name}: [&str; "))
            .unwrap_or_else(|| panic!("dxbc_pinned_hash.rs records no {name}"));
        let list = &file[at..];
        let list =
            &list[list.find("= [").map_or(0, |i| i + 3)..list.find("];").unwrap_or(list.len())];
        list.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let (recorded_wgsl, recorded_fs) = (
        recorded_list("UBER_DXBC_PINNED_WGSL_BLAKE3"),
        recorded_list("UBER_DXBC_PINNED_FS_BLAKE3"),
    );
    let recorded_vs = recorded("src/uber/dxbc_pinned_hash.rs", "UBER_DXBC_PINNED_VS_BLAKE3");
    let stale_tags: Vec<&str> = DXBC_PINNED_SPECS
        .iter()
        .enumerate()
        .filter_map(|(at, &(_, _, tag))| {
            let stale = pinned_fs[at].is_empty()
                || recorded_wgsl.get(at) != Some(&pinned_wgsl[at])
                || recorded_fs.get(at) != Some(&pinned_fs[at])
                || recorded_vs != pinned_vs;
            stale.then_some(tag)
        })
        .collect();
    if !stale_tags.is_empty() {
        println!(
            "cargo::warning=The precompiled DX12 fragments pinned to {stale_tags:?} (uber.fs-*.dxbc) weren't compiled from this \
            shader beside this uber.vs.dxbc, or aren't the files regen_dxbc wrote, so they aren't used: Windows scrolling draws on the slow \
            path (the general shader) until `cargo run -p rune --example regen_dxbc` is run on Windows"
        );
    }
    stale(
        "The precompiled Metal uber shader (uber.metallib)",
        recorded("src/uber/metallib_hash.rs", "UBER_WGSL_BLAKE3"),
        &classic_hash,
        "scripts/precompile-metal-shaders.sh on a Mac",
    );
    stale(
        "The precompiled Metal Windfoil shader (uber_windfoil.metallib)",
        recorded("src/uber/windfoil_hash.rs", "WINDFOIL_WGSL_BLAKE3"),
        &windfoil_hash,
        "scripts/precompile-metal-shaders.sh on a Mac",
    );

    let is_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").as_deref()
        == Some(std::ffi::OsStr::new("wasm32"));
    let embed = |src: &str| {
        if is_wasm {
            wgsl_minify::minify(src)
        } else {
            src.to_owned()
        }
    };
    let clip_embed = embed(&clip_wgsl);
    let shader_embed = embed(&shader_wgsl);
    let outline_embed = embed(&outline_wgsl);
    let layer_blur_embed = embed(&layer_blur_wgsl);
    let blur_atlas_embed = embed(&blur_atlas_wgsl);
    let blur_atlas_composite_embed = embed(&blur_atlas_composite_wgsl);
    let backdrop_blur_embed = embed(&backdrop_blur_wgsl);
    let backdrop_composite_embed = embed(&backdrop_composite_wgsl);
    let surface_alpha_embed = embed(&surface_alpha_wgsl);
    let image_fast_embed = embed(&image_fast_wgsl);
    let glyph_compact_embed = embed(&glyph_compact_wgsl);
    let glyph_compact_unfaded_embed = embed(&glyph_compact_unfaded_wgsl);
    let rect_opaque_embed = embed(&rect_opaque_wgsl);
    let rect_fast_embed = embed(&rect_fast_wgsl);
    let glyph_compact_lcd_embed = embed(&glyph_compact_lcd_wgsl);
    let glyph_compact_lcd_unfaded_embed = embed(&glyph_compact_lcd_unfaded_wgsl);
    let glyph_lcd_atlas_embed = embed(&glyph_lcd_atlas_wgsl);

    let glyph_branch = if is_wasm {
        wgsl_minify::minify(GLYPH_BRANCH)
    } else {
        GLYPH_BRANCH.to_owned()
    };
    let outline_branch = if is_wasm {
        wgsl_minify::minify(OUTLINE_BRANCH)
    } else {
        OUTLINE_BRANCH.to_owned()
    };
    assert!(
        shader_embed.matches(&glyph_branch).count() == 1,
        "embedded shader.wgsl must hold Windfoil's anchor `{glyph_branch}` exactly once"
    );

    let Some(out_os) = std::env::var_os("OUT_DIR") else {
        panic!("cargo sets OUT_DIR");
    };
    let out = Path::new(&out_os).to_owned();
    let write = |name: &str, text: &str| {
        std::fs::write(out.join(name), text).unwrap_or_else(|e| panic!("{name}: {e}"))
    };
    // Embed each shader source once (minified on wasm32, normalized LF on native) and assemble
    // Classic/Windfoil at shader-creation time instead of duplicating clip.wgsl and shader.wgsl.
    write("clip.wgsl", &clip_embed);
    write("shader.wgsl", &shader_embed);
    write("outline.wgsl", &outline_embed);
    write("layer_blur.wgsl", &layer_blur_embed);
    write("blur_atlas.wgsl", &blur_atlas_embed);
    write("blur_atlas_composite.wgsl", &blur_atlas_composite_embed);
    write("backdrop_blur.wgsl", &backdrop_blur_embed);
    write("backdrop_composite.wgsl", &backdrop_composite_embed);
    write("surface_alpha.wgsl", &surface_alpha_embed);
    write("image_fast.wgsl", &image_fast_embed);
    write("glyph_compact.wgsl", &glyph_compact_embed);
    write("glyph_compact_unfaded.wgsl", &glyph_compact_unfaded_embed);
    write("rect_opaque.wgsl", &rect_opaque_embed);
    write("rect_fast.wgsl", &rect_fast_embed);
    write("glyph_compact_lcd.wgsl", &glyph_compact_lcd_embed);
    write("glyph_compact_lcd_unfaded.wgsl", &glyph_compact_lcd_unfaded_embed);
    write("glyph_lcd_atlas.wgsl", &glyph_lcd_atlas_embed);

    write(
        "uber_wgsl.rs",
        &format!(
            "/// Shared clip helpers (`clip.wgsl`), embedded once.\n\
         pub(crate) const CLIP: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/clip.wgsl\"));\n\
         /// Uber shader body (`shader.wgsl`), embedded once.\n\
         pub(crate) const SHADER: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/shader.wgsl\"));\n\
         /// Windfoil outline glyph shader (`outline.wgsl`), embedded once.\n\
         pub(crate) const OUTLINE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/outline.wgsl\"));\n\
         /// Layer blur shader (`layer_blur.wgsl`), embedded once.\n\
         pub(crate) const LAYER_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/layer_blur.wgsl\"));\n\
         /// Batched blur atlas pass shader (`blur_atlas.wgsl`), embedded once.\n\
         pub(crate) const BLUR_ATLAS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/blur_atlas.wgsl\"));\n\
         /// Batched blur atlas composite shader body (`blur_atlas_composite.wgsl`), embedded once.\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/blur_atlas_composite.wgsl\"));\n\
         /// Backdrop blur shader (`backdrop_blur.wgsl`), embedded once.\n\
         pub(crate) const BACKDROP_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_blur.wgsl\"));\n\
         /// Backdrop composite shader (`backdrop_composite.wgsl`), embedded once.\n\
         pub(crate) const BACKDROP_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_composite.wgsl\"));\n\
         /// Surface alpha shader (`surface_alpha.wgsl`), embedded once.\n\
         pub(crate) const SURFACE_ALPHA: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/surface_alpha.wgsl\"));\n\
         /// Specialized fast-path `Kind::Image` shader (`image_fast.wgsl`), embedded on pinned-pipeline and test targets.\n\
         #[cfg(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"))]\n\
         pub(crate) const IMAGE_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/image_fast.wgsl\"));\n\
         /// Specialized 24 B compact gray-glyph shader body (`glyph_compact.wgsl`), embedded on all targets.\n\
         pub(crate) const GLYPH_COMPACT: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact.wgsl\"));\n\
         /// Standalone SIMD32 unfaded 24 B compact gray-glyph shader (`glyph_compact_unfaded.wgsl`), embedded on all targets.\n\
         pub(crate) const GLYPH_COMPACT_UNFADED: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_unfaded.wgsl\"));\n\
         /// Write-only flat opaque `Kind::Rect` shader (`rect_opaque.wgsl`), embedded on pinned-pipeline and test targets.\n\
         #[cfg(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"))]\n\
         pub(crate) const RECT_OPAQUE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/rect_opaque.wgsl\"));\n\
         /// Fast solid/circular-rounded `Kind::Rect` shader (`rect_fast.wgsl`), embedded on pinned-pipeline and test targets.\n\
         #[cfg(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"))]\n\
         pub(crate) const RECT_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/rect_fast.wgsl\"));\n\
         /// Specialized 24 B compact LCD-glyph shader body (`glyph_compact_lcd.wgsl`), embedded on all targets.\n\
         pub(crate) const GLYPH_COMPACT_LCD: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_lcd.wgsl\"));\n\
         /// Standalone SIMD32 unfaded 24 B compact LCD-glyph shader body (`glyph_compact_lcd_unfaded.wgsl`), embedded on all targets.\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_lcd_unfaded.wgsl\"));\n\
         /// Specialized outline-free dual-source LCD atlas shader body (`glyph_lcd_atlas.wgsl`), embedded on all targets.\n\
         pub(crate) const GLYPH_LCD_ATLAS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_lcd_atlas.wgsl\"));\n\
         /// Anchor inside [`SHADER`] replaced by [`OUTLINE_BRANCH`] when assembling Windfoil.\n\
         pub(crate) const GLYPH_BRANCH: &str = {glyph_branch:?};\n\
         pub(crate) const OUTLINE_BRANCH: &str = {outline_branch:?};\n\
         /// BLAKE3 of raw Classic WGSL, which only macOS ships a library for.\n\
         #[doc(hidden)]\n\
         pub const CLASSIC_BLAKE3: &str = \"{classic_hash}\";\n\
         /// BLAKE3 of raw Windfoil WGSL, which Windows and macOS ship bytecode for.\n\
         #[doc(hidden)]\n\
         pub const WINDFOIL_BLAKE3: &str = \"{windfoil_hash}\";\n\
         /// BLAKE3 of the WGSL of each fragment pinned to a kind (render/variant.rs `pinned_wgsl`, `DXBC_PINNED` order).\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_WGSL_BLAKE3: [&str; {pinned_n}] = [{pinned_wgsl_lit}];\n\
         /// BLAKE3 of the shipped `uber.fs-*.dxbc`, and of the `uber.vs.dxbc` they draw beside.\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_FS_BLAKE3: [&str; {pinned_n}] = [{pinned_fs_lit}];\n\
         /// Embedded DXBC bytes for each pinned fragment (`DXBC_PINNED` order; empty slice if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const PINNED_FS_BYTES: [&[u8]; {pinned_n}] = [{pinned_bytes_lit}];\n\
         /// Embedded DXBC bytes for `glyph_compact.wgsl` (`vs_glyph_compact`, `fs_glyph_compact`; empty slices if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_DXBC_BYTES: [&[u8]; 2] = [{glyph_compact_vs_bytes}, {glyph_compact_fs_bytes}];\n\
         /// BLAKE3 of assembled `glyph_compact` WGSL and of the shipped `glyph_compact.{{vs,fs}}.dxbc` stages.\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_WGSL_BLAKE3: &str = \"{glyph_compact_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_VS_BLAKE3: &str = \"{glyph_compact_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_FS_BLAKE3: &str = \"{glyph_compact_fs_hash}\";\n\
         /// Embedded DXBC bytes for `rect_opaque.wgsl` (`vs`, `fs`; empty slices if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_OPAQUE_DXBC_BYTES: [&[u8]; 2] = [{rect_opaque_vs_bytes}, {rect_opaque_fs_bytes}];\n\
         /// BLAKE3 of raw `rect_opaque.wgsl` and of the shipped `rect_opaque.{{vs,fs}}.dxbc` stages.\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_OPAQUE_WGSL_BLAKE3: &str = \"{rect_opaque_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_OPAQUE_VS_BLAKE3: &str = \"{rect_opaque_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_OPAQUE_FS_BLAKE3: &str = \"{rect_opaque_fs_hash}\";\n\
         /// Embedded DXBC bytes for `rect_fast.wgsl` (`vs`, `fs`; empty slices if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_FAST_DXBC_BYTES: [&[u8]; 2] = [{rect_fast_vs_bytes}, {rect_fast_fs_bytes}];\n\
         /// BLAKE3 of raw `rect_fast.wgsl` and of the shipped `rect_fast.{{vs,fs}}.dxbc` stages.\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_FAST_WGSL_BLAKE3: &str = \"{rect_fast_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_FAST_VS_BLAKE3: &str = \"{rect_fast_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const RECT_FAST_FS_BLAKE3: &str = \"{rect_fast_fs_hash}\";\n\
         /// Embedded DXBC bytes for `glyph_compact_lcd.wgsl` (`vs_glyph_compact_lcd`, `fs_glyph_compact_lcd`; empty slices if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_DXBC_BYTES: [&[u8]; 2] = [{glyph_compact_lcd_vs_bytes}, {glyph_compact_lcd_fs_bytes}];\n\
         /// BLAKE3 of assembled `glyph_compact_lcd` WGSL and of the shipped `glyph_compact_lcd.{{vs,fs}}.dxbc` stages.\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_WGSL_BLAKE3: &str = \"{glyph_compact_lcd_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_VS_BLAKE3: &str = \"{glyph_compact_lcd_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_FS_BLAKE3: &str = \"{glyph_compact_lcd_fs_hash}\";\n\
         /// Embedded DXBC bytes for `glyph_lcd_atlas.wgsl` (`vs_glyph_lcd_atlas`, `fs_glyph_lcd_atlas`; empty slices if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_LCD_ATLAS_DXBC_BYTES: [&[u8]; 2] = [{glyph_lcd_atlas_vs_bytes}, {glyph_lcd_atlas_fs_bytes}];\n\
         /// BLAKE3 of assembled `glyph_lcd_atlas` WGSL and of the shipped `glyph_lcd_atlas.{{vs,fs}}.dxbc` stages.\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_LCD_ATLAS_WGSL_BLAKE3: &str = \"{glyph_lcd_atlas_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_LCD_ATLAS_VS_BLAKE3: &str = \"{glyph_lcd_atlas_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_LCD_ATLAS_FS_BLAKE3: &str = \"{glyph_lcd_atlas_fs_hash}\";\n\
         /// Embedded DXBC bytes for `blur_atlas.wgsl` (`vs_blur_atlas`, `fs_blur_atlas`; empty slices if not yet generated).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_DXBC_BYTES: [&[u8]; 2] = [{blur_atlas_vs_bytes}, {blur_atlas_fs_bytes}];\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_WGSL_BLAKE3: &str = \"{blur_atlas_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_VS_BLAKE3: &str = \"{blur_atlas_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_FS_BLAKE3: &str = \"{blur_atlas_fs_hash}\";\n\
         /// Embedded DXBC bytes for `blur_atlas_composite.wgsl` (`vs_blur_atlas_composite`, `fs_blur_atlas_composite`).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE_DXBC_BYTES: [&[u8]; 2] = [{blur_atlas_comp_vs_bytes}, {blur_atlas_comp_fs_bytes}];\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3: &str = \"{blur_atlas_comp_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE_VS_BLAKE3: &str = \"{blur_atlas_comp_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE_FS_BLAKE3: &str = \"{blur_atlas_comp_fs_hash}\";\n\
         /// Embedded DXBC bytes for `glyph_compact_unfaded.wgsl` (`vs_glyph_compact_unfaded`, `fs_glyph_compact_unfaded`).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED_DXBC_BYTES: [&[u8]; 2] = [{glyph_compact_unfaded_vs_bytes}, {glyph_compact_unfaded_fs_bytes}];\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED_WGSL_BLAKE3: &str = \"{glyph_compact_unfaded_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED_VS_BLAKE3: &str = \"{glyph_compact_unfaded_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED_FS_BLAKE3: &str = \"{glyph_compact_unfaded_fs_hash}\";\n\
         /// Embedded DXBC bytes for `glyph_compact_lcd_unfaded.wgsl` (`vs_glyph_compact_lcd_unfaded`, `fs_glyph_compact_lcd_unfaded`).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED_DXBC_BYTES: [&[u8]; 2] = [{glyph_compact_lcd_unfaded_vs_bytes}, {glyph_compact_lcd_unfaded_fs_bytes}];\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED_WGSL_BLAKE3: &str = \"{glyph_compact_lcd_unfaded_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED_VS_BLAKE3: &str = \"{glyph_compact_lcd_unfaded_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED_FS_BLAKE3: &str = \"{glyph_compact_lcd_unfaded_fs_hash}\";\n\
         /// Embedded DXBC bytes for `fs_glyph_compact_lcd_gray` (sharing `glyph_compact.vs.dxbc`).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_GRAY_FS_DXBC_BYTES: &[u8] = {glyph_compact_lcd_gray_fs_bytes};\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const GLYPH_COMPACT_LCD_GRAY_FS_BLAKE3: &str = \"{glyph_compact_lcd_gray_fs_hash}\";\n\
         /// Embedded DXBC bytes for `image_fast.wgsl` (`vs`, `fs`).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const IMAGE_FAST_DXBC_BYTES: [&[u8]; 2] = [{image_fast_vs_bytes}, {image_fast_fs_bytes}];\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const IMAGE_FAST_WGSL_BLAKE3: &str = \"{image_fast_wgsl_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const IMAGE_FAST_VS_BLAKE3: &str = \"{image_fast_vs_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const IMAGE_FAST_FS_BLAKE3: &str = \"{image_fast_fs_hash}\";\n\
         {inline_dxbc_decls}\
         /// BLAKE3 of the shipped `uber.vs.dxbc`.\n\
         #[cfg_attr(not(target_os = \"windows\"), allow(dead_code))]\n\
         pub(crate) const PINNED_VS_BLAKE3: &str = \"{pinned_vs}\";\n",
            pinned_n = DXBC_PINNED_SPECS.len(),
            pinned_wgsl_lit = pinned_wgsl
                .iter()
                .map(|h| format!("\"{h}\""))
                .collect::<Vec<_>>()
                .join(", "),
            pinned_fs_lit = pinned_fs
                .iter()
                .map(|h| format!("\"{h}\""))
                .collect::<Vec<_>>()
                .join(", "),
            pinned_bytes_lit = pinned_bytes.join(", ")
        ),
    );
}

/// Extracts the quoted value of `<name>: &str = "..."` from a generated hash file.
fn recorded_in<'a>(file: &'a str, name: &str) -> &'a str {
    let at = file
        .find(&format!("{name}: &str = \""))
        .unwrap_or_else(|| panic!("pass_dxbc_hash.rs records no {name}"));
    file[at..].split('"').nth(1).unwrap_or_default()
}

/// Extracts the body of `pub const <name>: &str = r#*"..."#*;` from an inline WGSL Rust module.
fn extract_raw_const<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("pub const {name}: &str = r");
    let at = src
        .find(&needle)
        .unwrap_or_else(|| panic!("inline WGSL source missing `{needle}`"));
    let rest = &src[at + needle.len()..];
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
fn parse_pinned_kind_decl(src: &str) -> String {
    let mut found = Vec::new();
    for raw_line in src.lines() {
        let code = raw_line
            .split_once("//")
            .map_or(raw_line, |(c, _)| c)
            .trim();
        let Some(rest) = code.strip_prefix("const ") else {
            continue;
        };
        let Some((lhs, rhs)) = rest.split_once(':') else {
            continue;
        };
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
    let Some(val) = found.pop() else {
        unreachable!()
    };
    val
}

/// Pure-Rust single-pass BLAKE3 implementation (standard 32-byte digest as 64 lowercase hex chars),
/// avoiding a `[build-dependencies] blake3` + host `cc` C/ASM build just to hash WGSL/DXBC files.
fn blake3_hex(input: &[u8]) -> String {
    const IV: [u32; 8] = [
        0x6A09_E667,
        0xBB67_AE85,
        0x3C6E_F372,
        0xA54F_F53A,
        0x510E_527F,
        0x9B05_688C,
        0x1F83_D9AB,
        0x5BE0_CD19,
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
            let mut flags = 0u32;
            if pos == 0 {
                flags |= CHUNK_START;
            }
            if is_last {
                flags |= CHUNK_END;
                if is_root {
                    flags |= ROOT;
                }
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
        let flags = PARENT | if is_root { ROOT } else { 0 };
        compress(&IV, &words, 0, BLOCK_LEN as u32, flags)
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
