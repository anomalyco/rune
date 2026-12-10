#![forbid(unsafe_code)]

//! Bounded, symlink-rejecting directory loaders and headless app export runners for
//! `rune preview`.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder};
use std::hash::BuildHasher;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::CliError;
use crate::args::PreviewArgs;

use super::bundle::{
    InteractiveInput, NamedBytes, load_manifest, parse_action_script_json, verify_bundle_assets,
};
use super::diff::split_exported_html;
use super::fs_safe::{
    ByteBudget, check_no_symlink_dir, check_no_symlink_within, is_symlink_or_reparse,
    read_file_with_budget, read_string_bounded, read_string_with_budget, try_read_file_with_budget,
    try_read_string_with_budget,
};
use super::manifest::{
    ActionStep, FORMAT_ID, MAX_ASSET_DEPTH, MAX_ASSETS, MAX_MANIFEST_BYTES, MAX_SINGLE_ASSET_BYTES,
    MAX_VIEWPORTS, PreviewTheme, is_safe_path_segment, is_safe_relative_asset_path,
};
use super::{DEFAULT_WIDTH_PX, ValidatedInputs};

static TEMP_CAPTURE_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_TEMP_DIR_ATTEMPTS: u32 = 32;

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
    pub(super) missing_widths: Vec<u32>,
    pub(super) live_html_capture: bool,
}

pub(super) fn acquire_head(
    validated: &ValidatedInputs,
    args: &PreviewArgs,
    budget: &mut ByteBudget,
) -> Result<LoadedSide, CliError> {
    if let Some(head_dir) = args.head.as_deref() {
        let widths = if validated.explicit_widths {
            validated.widths.clone()
        } else {
            discover_widths_in_dir(head_dir)?
        };
        return load_side_from_dir(head_dir, &widths, validated.height_px, "head", budget);
    }

    let widths = if validated.explicit_widths {
        validated.widths.clone()
    } else {
        vec![DEFAULT_WIDTH_PX]
    };
    let scene_name = args.scene.as_deref().unwrap_or(&validated.story);

    if let Some(app_bin) = args.app_bin.as_deref() {
        let mut side = capture_with_app_bin(app_bin, scene_name, &widths, validated, budget)?;
        side.live_html_capture = true;
        return Ok(side);
    }

    let has_cargo_opts = args.manifest_path.is_some()
        || args.package.is_some()
        || args.bin.is_some()
        || !args.features.is_empty();
    if has_cargo_opts {
        let mut side = capture_with_cargo(args, scene_name, &widths, validated, budget)?;
        side.live_html_capture = true;
        return Ok(side);
    }

    Err(CliError::usage(
        "no head capture source supplied; pass `--head <dir>` (pre-captured static HTML or existing preview bundle), `--app-bin <exe>`, or `--manifest-path <Cargo.toml>`",
    ))
}

struct TempCaptureDir(PathBuf);

impl TempCaptureDir {
    /// Creates an unpredictable private temporary directory atomically (`create_dir`, mode
    /// `0o700` on Unix) so a pre-created symlink or directory cannot be hijacked.
    fn new() -> Result<Self, CliError> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for attempt in 0..MAX_TEMP_DIR_ATTEMPTS {
            let seq = TEMP_CAPTURE_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut hasher = blake3::Hasher::new();
            hasher.update(&pid.to_le_bytes());
            hasher.update(&seq.to_le_bytes());
            hasher.update(&attempt.to_le_bytes());
            hasher.update(&RandomState::new().hash_one(seq).to_le_bytes());
            hasher.update(&RandomState::new().hash_one(attempt).to_le_bytes());
            let hex = hasher.finalize().to_hex();
            let suffix = &hex.as_str()[..16];
            let dir = base.join(format!("rune-preview-cap-{pid}-{suffix}"));

            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(CliError::new(format!(
                        "failed to create temp capture dir {}: {err}",
                        dir.display()
                    )));
                }
            }
        }
        Err(CliError::new(
            "failed to allocate a unique temporary capture directory after repeated collisions",
        ))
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
    budget: &mut ByteBudget,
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
    load_side_from_dir(tmp.path(), widths, validated.height_px, "head", budget)
}

fn capture_with_cargo(
    args: &PreviewArgs,
    scene: &str,
    widths: &[u32],
    validated: &ValidatedInputs,
    budget: &mut ByteBudget,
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
    load_side_from_dir(tmp.path(), widths, validated.height_px, "head", budget)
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
    check_no_symlink_dir(dir).map_err(CliError::new)?;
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
        let Some(stem) = name_str.strip_suffix(".html") else {
            continue;
        };
        let digits = stem.strip_prefix('w').unwrap_or(stem);
        let Ok(w) = digits.parse::<u32>() else {
            continue;
        };
        if w > 0 && entry_is_regular_non_symlink(&entry) {
            found.push(w);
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
    let limit = u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX);
    read_string_bounded(&dir.join("manifest.json"), limit)
        .ok()
        .is_some_and(|raw| raw.contains(FORMAT_ID))
}

pub(super) fn load_side_from_dir(
    dir: &Path,
    widths: &[u32],
    default_height: u32,
    label: &str,
    budget: &mut ByteBudget,
) -> Result<LoadedSide, CliError> {
    check_no_symlink_dir(dir)
        .map_err(|e| CliError::new(format!("{label} directory invalid: {e}")))?;

    if is_existing_preview_bundle(dir) {
        return load_side_from_existing_bundle(dir, widths, label, budget);
    }

    let mut viewports = BTreeMap::new();
    for &w in widths {
        let per_width_names = [format!("w{w}.html"), format!("{w}.html")];
        let per_width_refs = [per_width_names[0].as_str(), per_width_names[1].as_str()];
        let (html, css) = if let Some(raw) = read_first_string(dir, &per_width_refs, budget)? {
            let (body, inline_css) = split_exported_html(&raw);
            let css_names = [format!("w{w}.css"), format!("{w}.css")];
            let css_refs = [css_names[0].as_str(), css_names[1].as_str()];
            let sidecar_css = read_first_string(dir, &css_refs, budget)?.unwrap_or_default();
            (body, join_css(&inline_css, &sidecar_css))
        } else if let Some(body) = read_first_string(dir, &["body.html"], budget)? {
            let css =
                read_first_string(dir, &["page.css", "style.css"], budget)?.unwrap_or_default();
            (body, css)
        } else if let Some(raw) =
            read_first_string(dir, &["index.html", "page.html", "story.html"], budget)?
        {
            let (body, inline_css) = split_exported_html(&raw);
            let sidecar_css =
                read_first_string(dir, &["page.css", "style.css"], budget)?.unwrap_or_default();
            (body, join_css(&inline_css, &sidecar_css))
        } else {
            return Err(CliError::new(format!(
                "{label} directory {} has no HTML snapshot for {w}px (expected w{w}.html, {w}.html, index.html, body.html, or a preview bundle manifest.json)",
                dir.display()
            )));
        };

        let still = load_optional_still(dir, w, budget)?;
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
        missing_widths: Vec::new(),
        live_html_capture: false,
    })
}

fn load_side_from_existing_bundle(
    dir: &Path,
    widths: &[u32],
    label: &str,
    budget: &mut ByteBudget,
) -> Result<LoadedSide, CliError> {
    let manifest = load_manifest(dir).map_err(CliError::new)?;
    verify_bundle_assets(dir, &manifest).map_err(CliError::new)?;
    let mut by_width: BTreeMap<u32, LoadedViewport> = BTreeMap::new();
    for vp in &manifest.viewports {
        if !widths.contains(&vp.width_px) {
            continue;
        }
        let html_path = resolve_safe_bundle_asset(dir, &vp.head_html)?;
        let css_path = resolve_safe_bundle_asset(dir, &vp.head_css)?;
        let raw_html = read_string_with_budget(&html_path, MAX_SINGLE_ASSET_BYTES, budget)
            .map_err(CliError::new)?;
        // Snapshot frames inline their stylesheet for `file://` support; read the canonical
        // standalone stylesheet from `vp.head_css` so chaining bundles never duplicates CSS.
        let (body, _inlined_css) = split_exported_html(&raw_html);
        let css = read_string_with_budget(&css_path, MAX_SINGLE_ASSET_BYTES, budget)
            .map_err(CliError::new)?;
        let still = match vp.head_still.as_deref() {
            Some(rel) => {
                let p = resolve_safe_bundle_asset(dir, rel)?;
                let bytes = read_file_with_budget(&p, MAX_SINGLE_ASSET_BYTES, budget)
                    .map_err(CliError::new)?;
                let name = rel.rsplit('/').next().unwrap_or(rel).to_owned();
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
                css,
                nodes: Some(vp.head_nodes),
                still,
                omitted_input_nodes: vp.omitted_input_nodes,
                omitted_secure_nodes: vp.omitted_secure_nodes,
            },
        );
    }
    if by_width.is_empty() {
        return Err(CliError::new(format!(
            "{label} preview bundle {} has no matching viewport widths (requested {:?}, bundle provides {:?})",
            dir.display(),
            widths,
            manifest.viewport_widths
        )));
    }
    let missing_widths: Vec<u32> = widths
        .iter()
        .copied()
        .filter(|w| !by_width.contains_key(w))
        .collect();
    Ok(LoadedSide {
        viewports: by_width,
        inherited_rev: manifest.scenario.git.head_rev,
        inherited_ref: manifest.scenario.git.head_ref,
        missing_widths,
        live_html_capture: false,
    })
}

fn resolve_safe_bundle_asset(bundle_dir: &Path, rel: &str) -> Result<PathBuf, CliError> {
    if !is_safe_relative_asset_path(rel) {
        return Err(CliError::new(format!("unsafe bundle asset path {rel:?}")));
    }
    check_no_symlink_within(bundle_dir, rel).map_err(CliError::new)
}

fn load_optional_still(
    dir: &Path,
    width_px: u32,
    budget: &mut ByteBudget,
) -> Result<Option<NamedBytes>, CliError> {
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
        if let Some(bytes) =
            try_read_file_with_budget(&p, MAX_SINGLE_ASSET_BYTES, budget).map_err(CliError::new)?
        {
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
    let limit = u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX);
    let raw = read_string_bounded(path, limit).map_err(CliError::new)?;
    parse_action_script_json(&raw).map_err(CliError::new)
}

/// Recursively loads a standalone `wasm-bindgen` web build directory, rejecting symlinks and
/// junctions at every depth, validating every path segment (including trailing dots and Windows
/// reserved device names), preserving nested relative paths such as
/// `snippets/<hash>/src/platform/web/bridge.js`, and enforcing the running [`ByteBudget`].
pub(super) fn load_interactive_dir(
    dir: &Path,
    requires_jspi: bool,
    requires_webgpu: bool,
    supports_webgl2: bool,
    budget: &mut ByteBudget,
) -> Result<InteractiveInput, CliError> {
    check_no_symlink_dir(dir)
        .map_err(|e| CliError::new(format!("interactive directory invalid: {e}")))?;

    let max_depth = MAX_ASSET_DEPTH.saturating_sub(1);
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect_interactive_files(dir, "", 1, max_depth, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let wasm_candidates: Vec<(String, PathBuf)> = files
        .iter()
        .filter(|(rel, _)| !rel.contains('/') && rel.ends_with(".wasm"))
        .cloned()
        .collect();
    let (wasm_rel, wasm_path) = match wasm_candidates.as_slice() {
        [] => {
            return Err(CliError::new(format!(
                "interactive directory {} contains no top-level .wasm file",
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

    let stem_base = wasm_rel
        .strip_suffix("_bg.wasm")
        .or_else(|| wasm_rel.strip_suffix(".wasm"))
        .unwrap_or("story");
    let preferred_js = format!("{stem_base}.js");
    let top_js: Vec<(String, PathBuf)> = files
        .iter()
        .filter(|(rel, _)| !rel.contains('/') && (rel.ends_with(".js") || rel.ends_with(".mjs")))
        .cloned()
        .collect();
    let (js_rel, js_path) = top_js
        .iter()
        .find(|(n, _)| *n == preferred_js)
        .or_else(|| top_js.iter().find(|(n, _)| n == "index.js"))
        .or_else(|| (top_js.len() == 1).then(|| &top_js[0]))
        .cloned()
        .ok_or_else(|| {
            CliError::new(format!(
                "interactive directory {} is missing matching top-level JS entry module (expected {preferred_js})",
                dir.display()
            ))
        })?;

    let wasm = NamedBytes {
        name: wasm_rel.clone(),
        media_type: "application/wasm".to_owned(),
        bytes: read_file_with_budget(&wasm_path, MAX_SINGLE_ASSET_BYTES, budget)
            .map_err(CliError::new)?,
    };
    let entry_js = NamedBytes {
        name: js_rel.clone(),
        media_type: "text/javascript; charset=utf-8".to_owned(),
        bytes: read_file_with_budget(&js_path, MAX_SINGLE_ASSET_BYTES, budget)
            .map_err(CliError::new)?,
    };

    let mut support_files = Vec::new();
    for (rel, path) in files {
        if rel == wasm_rel || rel == js_rel {
            continue;
        }
        let media_type = media_type_for_path(&path).to_owned();
        let bytes =
            read_file_with_budget(&path, MAX_SINGLE_ASSET_BYTES, budget).map_err(CliError::new)?;
        support_files.push(NamedBytes {
            name: rel,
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

fn collect_interactive_files(
    dir: &Path,
    rel_prefix: &str,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), CliError> {
    if depth > max_depth {
        return Err(CliError::new(format!(
            "interactive directory nesting exceeds maximum depth {max_depth} at {}",
            dir.display()
        )));
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| CliError::new(format!("failed to read {}: {e}", dir.display())))?;
    let mut children: Vec<(String, PathBuf, io::Result<DirEntryKind>)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            CliError::new(format!("failed to read entry in {}: {e}", dir.display()))
        })?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(CliError::new(format!(
                "non-UTF-8 entry name inside interactive dir: {}",
                entry.path().display()
            )));
        };
        if name.starts_with('.') {
            continue;
        }
        let kind = classify_dir_entry(&entry);
        children.push((name, entry.path(), kind));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, kind) in children {
        let kind =
            kind.map_err(|e| CliError::new(format!("failed to stat {}: {e}", path.display())))?;
        if kind == DirEntryKind::SymlinkOrReparse {
            return Err(CliError::new(format!(
                "refusing to bundle symlink or junction inside interactive dir: {}",
                path.display()
            )));
        }
        let is_top = rel_prefix.is_empty();
        if kind == DirEntryKind::File
            && (name.ends_with(".map")
                || name.ends_with(".d.ts")
                || (is_top && (name == "index.html" || name == "manifest.json")))
        {
            continue;
        }
        if !is_safe_path_segment(&name, true) {
            return Err(CliError::new(format!(
                "unsafe path segment {name:?} inside interactive dir {}",
                path.display()
            )));
        }
        let rel = if is_top {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        if kind == DirEntryKind::Dir {
            collect_interactive_files(&path, &rel, depth + 1, max_depth, out)?;
        } else if kind == DirEntryKind::File {
            out.push((rel, path));
            if out.len() > MAX_ASSETS {
                return Err(CliError::new(format!(
                    "interactive directory exceeds maximum {MAX_ASSETS} files"
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn ensure_safe_out_dir(out_dir: &Path, force: bool) -> Result<(), CliError> {
    match fs::symlink_metadata(out_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(CliError::new(format!(
                "output path {}: {err}",
                out_dir.display()
            )));
        }
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(CliError::new(format!(
                    "output path {} must be a real directory (refusing to overwrite file, symlink, or junction)",
                    out_dir.display()
                )));
            }
        }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirEntryKind {
    File,
    Dir,
    SymlinkOrReparse,
    Other,
}

fn classify_dir_entry(entry: &fs::DirEntry) -> io::Result<DirEntryKind> {
    #[cfg(windows)]
    {
        let meta = entry.metadata()?;
        if is_symlink_or_reparse(&meta) {
            Ok(DirEntryKind::SymlinkOrReparse)
        } else if meta.file_type().is_dir() {
            Ok(DirEntryKind::Dir)
        } else if meta.file_type().is_file() {
            Ok(DirEntryKind::File)
        } else {
            Ok(DirEntryKind::Other)
        }
    }
    #[cfg(not(windows))]
    {
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            Ok(DirEntryKind::SymlinkOrReparse)
        } else if ft.is_dir() {
            Ok(DirEntryKind::Dir)
        } else if ft.is_file() {
            Ok(DirEntryKind::File)
        } else {
            Ok(DirEntryKind::Other)
        }
    }
}

fn entry_is_regular_non_symlink(entry: &fs::DirEntry) -> bool {
    classify_dir_entry(entry).is_ok_and(|kind| kind == DirEntryKind::File)
}

fn read_first_string(
    dir: &Path,
    names: &[&str],
    budget: &mut ByteBudget,
) -> Result<Option<String>, CliError> {
    for name in names {
        let path = dir.join(name);
        if let Some(text) = try_read_string_with_budget(&path, MAX_SINGLE_ASSET_BYTES, budget)
            .map_err(CliError::new)?
        {
            return Ok(Some(text));
        }
    }
    Ok(None)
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
