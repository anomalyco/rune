#![forbid(unsafe_code)]

//! Bounded, symlink-rejecting directory loaders and headless app export runners for
//! `rune preview`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::CliError;
use crate::args::PreviewArgs;

use super::bundle::{
    InteractiveInput, NamedBytes, load_manifest, parse_action_script_json, verify_bundle_assets,
};
use super::diff::split_exported_html;
use super::manifest::{
    ActionStep, FORMAT_ID, MAX_ASSETS, MAX_MANIFEST_BYTES, MAX_SINGLE_ASSET_BYTES, MAX_VIEWPORTS,
    PreviewTheme, is_safe_relative_asset_path,
};
use super::{DEFAULT_WIDTH_PX, ValidatedInputs};

static TEMP_CAPTURE_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) struct LoadedViewport {
    pub(super) height_px: u32,
    pub(super) html: String,
    pub(super) css: String,
    pub(super) nodes: Option<usize>,
    pub(super) still: Option<NamedBytes>,
    pub(super) omitted_input_nodes: usize,
    pub(super) omitted_secure_nodes: usize,
}

pub(super) struct LoadedSide {
    pub(super) viewports: BTreeMap<u32, LoadedViewport>,
    pub(super) inherited_rev: Option<String>,
    pub(super) inherited_ref: Option<String>,
}

pub(super) fn acquire_head(
    validated: &ValidatedInputs,
    args: &PreviewArgs,
) -> Result<LoadedSide, CliError> {
    if let Some(head_dir) = args.head.as_deref() {
        let widths = if validated.explicit_widths {
            validated.widths.clone()
        } else {
            discover_widths_in_dir(head_dir)?
        };
        return load_side_from_dir(head_dir, &widths, validated.height_px, "head");
    }

    let widths = if validated.explicit_widths {
        validated.widths.clone()
    } else {
        vec![DEFAULT_WIDTH_PX]
    };
    let scene_name = args.scene.as_deref().unwrap_or(&validated.story);

    if let Some(app_bin) = args.app_bin.as_deref() {
        return capture_with_app_bin(app_bin, scene_name, &widths, validated);
    }

    let has_cargo_opts = args.manifest_path.is_some()
        || args.package.is_some()
        || args.bin.is_some()
        || !args.features.is_empty();
    if has_cargo_opts {
        return capture_with_cargo(args, scene_name, &widths, validated);
    }

    Err(CliError::usage(
        "no head capture source supplied; pass `--head <dir>` (pre-captured static HTML or existing preview bundle), `--app-bin <exe>`, or `--manifest-path <Cargo.toml>`",
    ))
}

struct TempCaptureDir(PathBuf);

impl TempCaptureDir {
    fn new() -> Result<Self, CliError> {
        let seq = TEMP_CAPTURE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("rune-preview-cap-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)
            .map_err(|e| CliError::new(format!("failed to create temp capture dir: {e}")))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempCaptureDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn capture_with_app_bin(
    app_bin: &Path,
    scene: &str,
    widths: &[u32],
    validated: &ValidatedInputs,
) -> Result<LoadedSide, CliError> {
    let tmp = TempCaptureDir::new()?;
    for &w in widths {
        let out_file = tmp.path().join(format!("w{w}.html"));
        let status = Command::new(app_bin)
            .args(build_html_export_flags(
                scene,
                &out_file,
                w,
                validated.height_px,
                validated.scale,
                validated.theme,
            ))
            .output()
            .map_err(|e| CliError::new(format!("failed to run {}: {e}", app_bin.display())))?;
        if !status.status.success() {
            let stderr = String::from_utf8_lossy(&status.stderr).trim().to_owned();
            return Err(CliError::new(format!(
                "static export failed for {} at {w}px (status {}): {stderr}",
                app_bin.display(),
                status.status
            )));
        }
    }
    load_side_from_dir(tmp.path(), widths, validated.height_px, "head")
}

fn capture_with_cargo(
    args: &PreviewArgs,
    scene: &str,
    widths: &[u32],
    validated: &ValidatedInputs,
) -> Result<LoadedSide, CliError> {
    let tmp = TempCaptureDir::new()?;
    for &w in widths {
        let out_file = tmp.path().join(format!("w{w}.html"));
        let mut cmd = Command::new("cargo");
        cmd.arg("run");
        if let Some(manifest) = args.manifest_path.as_deref() {
            cmd.arg("--manifest-path").arg(manifest);
        }
        if let Some(pkg) = args.package.as_deref() {
            cmd.arg("--package").arg(pkg);
        }
        if let Some(bin) = args.bin.as_deref() {
            cmd.arg("--bin").arg(bin);
        }
        if !args.features.is_empty() {
            cmd.arg("--features").arg(args.features.join(","));
        }
        cmd.arg("--").args(build_html_export_flags(
            scene,
            &out_file,
            w,
            validated.height_px,
            validated.scale,
            validated.theme,
        ));
        let output = cmd
            .output()
            .map_err(|e| CliError::new(format!("failed to invoke `cargo run`: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(CliError::new(format!(
                "`cargo run` static export failed at {w}px (status {}): {stderr}",
                output.status
            )));
        }
    }
    load_side_from_dir(tmp.path(), widths, validated.height_px, "head")
}

/// Builds the per-width `--html` flags passed to a Rune app binary.
pub fn build_html_export_flags(
    scene: &str,
    out_file: &Path,
    width_px: u32,
    height_px: u32,
    scale: f32,
    theme: PreviewTheme,
) -> Vec<String> {
    vec![
        "--scene".to_owned(),
        scene.to_owned(),
        "--html".to_owned(),
        out_file.to_string_lossy().to_string(),
        "--size".to_owned(),
        format!("{width_px}x{height_px}"),
        "--scale".to_owned(),
        format!("{scale}"),
        "--theme".to_owned(),
        theme.as_str().to_owned(),
    ]
}

fn discover_widths_in_dir(dir: &Path) -> Result<Vec<u32>, CliError> {
    if is_existing_preview_bundle(dir) {
        let manifest = load_manifest(dir).map_err(CliError::new)?;
        return Ok(manifest.viewport_widths);
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| CliError::new(format!("failed to read {}: {e}", dir.display())))?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            CliError::new(format!("failed to read entry in {}: {e}", dir.display()))
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(stem) = name_str.strip_suffix(".html") {
            let digits = stem.strip_prefix('w').unwrap_or(stem);
            if let Ok(w) = digits.parse::<u32>()
                && w > 0
            {
                found.push(w);
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    if found.len() > MAX_VIEWPORTS {
        return Err(CliError::new(format!(
            "discovered {} viewport HTML files in {}, exceeding limit {MAX_VIEWPORTS}; pass explicit --width flags",
            found.len(),
            dir.display()
        )));
    }
    if found.is_empty() {
        Ok(vec![DEFAULT_WIDTH_PX])
    } else {
        Ok(found)
    }
}

fn is_existing_preview_bundle(dir: &Path) -> bool {
    let manifest_path = dir.join("manifest.json");
    let Ok(meta) = fs::symlink_metadata(&manifest_path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return false;
    }
    if meta.len() > u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX) {
        return false;
    }
    fs::read_to_string(&manifest_path)
        .ok()
        .is_some_and(|raw| raw.contains(FORMAT_ID))
}

pub(super) fn load_side_from_dir(
    dir: &Path,
    widths: &[u32],
    default_height: u32,
    label: &str,
) -> Result<LoadedSide, CliError> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| CliError::new(format!("{label} directory {}: {e}", dir.display())))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(CliError::new(format!(
            "{label} path {} must be a real directory (symlinks are rejected)",
            dir.display()
        )));
    }

    if is_existing_preview_bundle(dir) {
        return load_side_from_existing_bundle(dir, widths);
    }

    let mut viewports = BTreeMap::new();
    for &w in widths {
        let per_width_html = find_regular_file(dir, &[&format!("w{w}.html"), &format!("{w}.html")]);
        let (html, css) = if let Some(path) = per_width_html {
            let raw = read_bounded_string(&path, MAX_SINGLE_ASSET_BYTES)?;
            let (body, inline_css) = split_exported_html(&raw);
            let sidecar_css = find_regular_file(dir, &[&format!("w{w}.css"), &format!("{w}.css")])
                .map(|p| read_bounded_string(&p, MAX_SINGLE_ASSET_BYTES))
                .transpose()?
                .unwrap_or_default();
            (body, join_css(&inline_css, &sidecar_css))
        } else if let Some(body_path) = find_regular_file(dir, &["body.html"]) {
            let body = read_bounded_string(&body_path, MAX_SINGLE_ASSET_BYTES)?;
            let css = find_regular_file(dir, &["page.css", "style.css"])
                .map(|p| read_bounded_string(&p, MAX_SINGLE_ASSET_BYTES))
                .transpose()?
                .unwrap_or_default();
            (body, css)
        } else if let Some(page_path) =
            find_regular_file(dir, &["index.html", "page.html", "story.html"])
        {
            let raw = read_bounded_string(&page_path, MAX_SINGLE_ASSET_BYTES)?;
            let (body, inline_css) = split_exported_html(&raw);
            let sidecar_css = find_regular_file(dir, &["page.css", "style.css"])
                .map(|p| read_bounded_string(&p, MAX_SINGLE_ASSET_BYTES))
                .transpose()?
                .unwrap_or_default();
            (body, join_css(&inline_css, &sidecar_css))
        } else {
            return Err(CliError::new(format!(
                "{label} directory {} has no HTML snapshot for {w}px (expected w{w}.html, {w}.html, index.html, body.html, or a preview bundle manifest.json)",
                dir.display()
            )));
        };

        let still = load_optional_still(dir, w)?;
        viewports.insert(
            w,
            LoadedViewport {
                height_px: default_height,
                html,
                css,
                nodes: None,
                still,
                omitted_input_nodes: 0,
                omitted_secure_nodes: 0,
            },
        );
    }

    Ok(LoadedSide {
        viewports,
        inherited_rev: None,
        inherited_ref: None,
    })
}

fn load_side_from_existing_bundle(dir: &Path, widths: &[u32]) -> Result<LoadedSide, CliError> {
    let manifest = load_manifest(dir).map_err(CliError::new)?;
    verify_bundle_assets(dir, &manifest).map_err(CliError::new)?;
    let mut by_width: BTreeMap<u32, LoadedViewport> = BTreeMap::new();
    for vp in &manifest.viewports {
        if !widths.contains(&vp.width_px) {
            continue;
        }
        let html_path = resolve_safe_bundle_asset(dir, &vp.head_html)?;
        let css_path = resolve_safe_bundle_asset(dir, &vp.head_css)?;
        let raw_html = read_bounded_string(&html_path, MAX_SINGLE_ASSET_BYTES)?;
        let (body, inline_css) = split_exported_html(&raw_html);
        let css = read_bounded_string(&css_path, MAX_SINGLE_ASSET_BYTES)?;
        let still = match vp.head_still.as_deref() {
            Some(rel) => {
                let p = resolve_safe_bundle_asset(dir, rel)?;
                let bytes = read_bounded_bytes(&p, MAX_SINGLE_ASSET_BYTES)?;
                let name = rel.strip_prefix("assets/").unwrap_or(rel).to_owned();
                let media_type = media_type_for_path(&p).to_owned();
                Some(NamedBytes {
                    name,
                    media_type,
                    bytes,
                })
            }
            None => None,
        };
        by_width.insert(
            vp.width_px,
            LoadedViewport {
                height_px: vp.height_px,
                html: body,
                css: join_css(&inline_css, &css),
                nodes: Some(vp.head_nodes),
                still,
                omitted_input_nodes: vp.omitted_input_nodes,
                omitted_secure_nodes: vp.omitted_secure_nodes,
            },
        );
    }
    Ok(LoadedSide {
        viewports: by_width,
        inherited_rev: manifest.scenario.git.head_rev,
        inherited_ref: manifest.scenario.git.head_ref,
    })
}

fn resolve_safe_bundle_asset(bundle_dir: &Path, rel: &str) -> Result<PathBuf, CliError> {
    if !is_safe_relative_asset_path(rel) {
        return Err(CliError::new(format!("unsafe bundle asset path {rel:?}")));
    }
    let name = rel
        .strip_prefix("assets/")
        .ok_or_else(|| CliError::new(format!("asset path missing assets/ prefix: {rel:?}")))?;
    Ok(bundle_dir.join("assets").join(name))
}

fn load_optional_still(dir: &Path, width_px: u32) -> Result<Option<NamedBytes>, CliError> {
    let candidates = [
        format!("w{width_px}.png"),
        format!("{width_px}.png"),
        format!("w{width_px}.svg"),
        format!("{width_px}.svg"),
        format!("w{width_px}.webp"),
        format!("w{width_px}.avif"),
    ];
    for name in &candidates {
        let p = dir.join(name);
        if is_regular_non_symlink(&p) {
            let bytes = read_bounded_bytes(&p, MAX_SINGLE_ASSET_BYTES)?;
            return Ok(Some(NamedBytes {
                name: name.clone(),
                media_type: media_type_for_path(&p).to_owned(),
                bytes,
            }));
        }
    }
    Ok(None)
}

pub(super) fn read_action_script(path: &Path) -> Result<Vec<ActionStep>, CliError> {
    let raw = read_bounded_string(path, u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX))?;
    parse_action_script_json(&raw).map_err(CliError::new)
}

pub(super) fn load_interactive_dir(
    dir: &Path,
    requires_jspi: bool,
    requires_webgpu: bool,
    supports_webgl2: bool,
) -> Result<InteractiveInput, CliError> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| CliError::new(format!("interactive directory {}: {e}", dir.display())))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(CliError::new(format!(
            "interactive path {} must be a real directory (symlinks are rejected)",
            dir.display()
        )));
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| CliError::new(format!("failed to read {}: {e}", dir.display())))?;
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            CliError::new(format!("failed to read entry in {}: {e}", dir.display()))
        })?;
        let path = entry.path();
        let entry_meta = fs::symlink_metadata(&path)
            .map_err(|e| CliError::new(format!("failed to stat {}: {e}", path.display())))?;
        if entry_meta.file_type().is_symlink() {
            return Err(CliError::new(format!(
                "refusing to bundle symlink inside interactive dir: {}",
                path.display()
            )));
        }
        if !entry_meta.file_type().is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.')
            || name.ends_with(".map")
            || name.ends_with(".d.ts")
            || name == "index.html"
            || name == "manifest.json"
        {
            continue;
        }
        files.push((name, path));
        if files.len() > MAX_ASSETS {
            return Err(CliError::new(format!(
                "interactive directory {} exceeds maximum {MAX_ASSETS} files",
                dir.display()
            )));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let wasm_candidates: Vec<(String, PathBuf)> = files
        .iter()
        .filter(|(n, _)| n.ends_with(".wasm"))
        .cloned()
        .collect();
    let (wasm_name, wasm_path) = match wasm_candidates.as_slice() {
        [] => {
            return Err(CliError::new(format!(
                "interactive directory {} contains no .wasm file",
                dir.display()
            )));
        }
        [single] => single.clone(),
        many => many
            .iter()
            .find(|(n, _)| n.ends_with("_bg.wasm"))
            .cloned()
            .ok_or_else(|| {
                CliError::new(format!(
                    "interactive directory {} contains multiple .wasm files without a unique *_bg.wasm entry",
                    dir.display()
                ))
            })?,
    };

    let stem_base = wasm_name
        .strip_suffix("_bg.wasm")
        .or_else(|| wasm_name.strip_suffix(".wasm"))
        .unwrap_or("story");
    let preferred_js = format!("{stem_base}.js");
    let js_candidates: Vec<(String, PathBuf)> = files
        .iter()
        .filter(|(n, _)| n.ends_with(".js") || n.ends_with(".mjs"))
        .cloned()
        .collect();
    let (js_name, js_path) = js_candidates
        .iter()
        .find(|(n, _)| *n == preferred_js)
        .or_else(|| js_candidates.iter().find(|(n, _)| n == "index.js"))
        .or_else(|| (js_candidates.len() == 1).then(|| &js_candidates[0]))
        .cloned()
        .ok_or_else(|| {
            CliError::new(format!(
                "interactive directory {} is missing matching JS entry module (expected {preferred_js})",
                dir.display()
            ))
        })?;

    let wasm = NamedBytes {
        name: wasm_name.clone(),
        media_type: "application/wasm".to_owned(),
        bytes: read_bounded_bytes(&wasm_path, MAX_SINGLE_ASSET_BYTES)?,
    };
    let entry_js = NamedBytes {
        name: js_name.clone(),
        media_type: "text/javascript; charset=utf-8".to_owned(),
        bytes: read_bounded_bytes(&js_path, MAX_SINGLE_ASSET_BYTES)?,
    };

    let mut support_files = Vec::new();
    for (name, path) in files {
        if name == wasm_name || name == js_name {
            continue;
        }
        let media_type = media_type_for_path(&path).to_owned();
        let bytes = read_bounded_bytes(&path, MAX_SINGLE_ASSET_BYTES)?;
        support_files.push(NamedBytes {
            name,
            media_type,
            bytes,
        });
    }

    Ok(InteractiveInput {
        entry_js,
        wasm,
        support_files,
        requires_jspi,
        requires_webgpu,
        supports_webgl2,
    })
}

pub(super) fn ensure_safe_out_dir(out_dir: &Path, force: bool) -> Result<(), CliError> {
    if !out_dir.exists() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(out_dir)
        .map_err(|e| CliError::new(format!("output path {}: {e}", out_dir.display())))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(CliError::new(format!(
            "output path {} must be a directory (refusing to overwrite file or symlink)",
            out_dir.display()
        )));
    }
    let mut entries = fs::read_dir(out_dir)
        .map_err(|e| CliError::new(format!("failed to read {}: {e}", out_dir.display())))?;
    let is_empty = entries.next().is_none();
    if is_empty || force || is_existing_preview_bundle(out_dir) {
        return Ok(());
    }
    Err(CliError::new(format!(
        "output directory {} is not empty and does not contain a Rune preview manifest.json; pass --force to write into it",
        out_dir.display()
    )))
}

fn find_regular_file(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names
        .iter()
        .map(|n| dir.join(n))
        .find(|p| is_regular_non_symlink(p))
}

fn is_regular_non_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .is_some_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
}

fn read_bounded_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, CliError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| CliError::new(format!("failed to stat {}: {e}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CliError::new(format!(
            "{} must be a regular file (symlinks are rejected)",
            path.display()
        )));
    }
    if meta.len() > limit {
        return Err(CliError::new(format!(
            "{} size {} bytes exceeds limit {limit}",
            path.display(),
            meta.len()
        )));
    }
    fs::read(path).map_err(|e| CliError::new(format!("failed to read {}: {e}", path.display())))
}

fn read_bounded_string(path: &Path, limit: u64) -> Result<String, CliError> {
    let bytes = read_bounded_bytes(path, limit)?;
    String::from_utf8(bytes)
        .map_err(|e| CliError::new(format!("{} is not valid UTF-8: {e}", path.display())))
}

fn join_css(a: &str, b: &str) -> String {
    match (a.trim().is_empty(), b.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => a.trim().to_owned(),
        (true, false) => b.trim().to_owned(),
        (false, false) => format!("{}\n{}", a.trim(), b.trim()),
    }
}

fn media_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        _ => "application/octet-stream",
    }
}
