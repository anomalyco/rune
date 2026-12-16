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
pub fn load_shaders(manifest_dir: &Path) -> Result<LoadedShaders, String> {
    let local_dir = manifest_dir.join("shaders");
    let workspace_render_dir = manifest_dir.join("../rune-render/src/shaders");
    let check_workspace = workspace_render_dir.is_dir();

    let mut rerun_paths = Vec::with_capacity(if check_workspace {
        SHADER_FILES.len() * 2
    } else {
        SHADER_FILES.len()
    });
    let mut contents = Vec::with_capacity(SHADER_FILES.len());

    for name in SHADER_FILES {
        rerun_paths.push(format!("shaders/{name}"));
        let local_path = local_dir.join(name);
        let local = read_lf(&local_path, "crate-local")?;

        if check_workspace {
            let workspace_path = workspace_render_dir.join(name);
            rerun_paths.push(format!("../rune-render/src/shaders/{name}"));
            let canonical = read_lf(&workspace_path, "workspace")?;
            if local != canonical {
                return Err(format!(
                    "crates/rune-paint/shaders/{name} differs from crates/rune-render/src/shaders/{name}; copy crates/rune-render/src/shaders/{name} to crates/rune-paint/shaders/{name}"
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
