#![forbid(unsafe_code)]

//! Crate-local WGSL shader loader and workspace parity checker for `rune-paint`.

use std::path::Path;

pub const SHADER_FILES: [&str; 6] = [
    "clip.wgsl",
    "shader.wgsl",
    "outline.wgsl",
    "layer_blur.wgsl",
    "backdrop_blur.wgsl",
    "backdrop_composite.wgsl",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedShaders {
    pub clip: String,
    pub shader: String,
    pub outline: String,
    pub layer_blur: String,
    pub backdrop_blur: String,
    pub backdrop_composite: String,
    pub rerun_paths: Vec<String>,
}

/// Loads all six WGSL shaders from `<manifest_dir>/shaders/` (normalizing CRLF to LF).
///
/// Never falls back to a sibling `rune-render` directory when a crate-local shader is missing.
/// When built inside the Rune workspace where `../rune-render/src/shaders` exists, requires all
/// six canonical files to exist and match (after LF normalization), recording each path for Cargo
/// rerun tracking.
pub fn canonical_crate_for(name: &str) -> &'static str {
    match name {
        "layer_blur.wgsl" | "backdrop_blur.wgsl" | "backdrop_composite.wgsl" => "rune-render-fx",
        _ => "rune-render-core",
    }
}

pub fn load_shaders(manifest_dir: &Path) -> Result<LoadedShaders, String> {
    let local_dir = manifest_dir.join("shaders");
    let core_dir = manifest_dir.join("../rune-render-core/src/shaders");
    let fx_dir = manifest_dir.join("../rune-render-fx/src/shaders");
    let check_core = core_dir.is_dir();
    let check_fx = fx_dir.is_dir();

    let mut rerun_paths = Vec::with_capacity(SHADER_FILES.len() * 2);
    let mut contents = Vec::with_capacity(SHADER_FILES.len());

    for name in SHADER_FILES {
        rerun_paths.push(format!("shaders/{name}"));
        let local_path = local_dir.join(name);
        let local = read_lf(&local_path, "crate-local")?;

        let owner = canonical_crate_for(name);
        let (check_owner, owner_dir) = if owner == "rune-render-fx" {
            (check_fx, &fx_dir)
        } else {
            (check_core, &core_dir)
        };
        if check_owner {
            let workspace_path = owner_dir.join(name);
            rerun_paths.push(format!("../{owner}/src/shaders/{name}"));
            let canonical = read_lf(&workspace_path, "workspace")?;
            if local != canonical {
                return Err(format!(
                    "crates/rune-paint/shaders/{name} differs from crates/{owner}/src/shaders/{name}; copy crates/{owner}/src/shaders/{name} to crates/rune-paint/shaders/{name}"
                ));
            }
        }
        contents.push(local);
    }

    let [
        clip,
        shader,
        outline,
        layer_blur,
        backdrop_blur,
        backdrop_composite,
    ]: [String; 6] = contents
        .try_into()
        .expect("SHADER_FILES has exactly 6 entries");

    Ok(LoadedShaders {
        clip,
        shader,
        outline,
        layer_blur,
        backdrop_blur,
        backdrop_composite,
        rerun_paths,
    })
}

fn read_lf(path: &Path, label: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {label} shader `{}`: {e}", path.display()))?;
    Ok(text.replace("\r\n", "\n"))
}
