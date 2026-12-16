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

use super::bundle::{NamedBytes, load_manifest, parse_action_script_json, verify_bundle_assets};
use super::diff::split_exported_html;
use super::fs_safe::{
    ByteBudget, check_no_symlink_dir, check_no_symlink_within, is_symlink_or_reparse,
    read_file_with_budget, read_string_bounded, read_string_with_budget, try_read_file_with_budget,
    try_read_string_with_budget,
};
use super::manifest::{
    ActionStep, FORMAT_ID, MAX_MANIFEST_BYTES, MAX_SINGLE_ASSET_BYTES, MAX_VIEWPORTS, PreviewTheme,
    is_safe_relative_asset_path,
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

#[derive(Default)]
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
    let explicit_widths = validated.explicit_widths.then(|| validated.widths.clone());
    if let Some(head_dir) = args.head.as_deref() {
        let widths = explicit_widths.map_or_else(|| discover_widths_in_dir(head_dir), Ok)?;
        return load_side_from_dir(head_dir, &widths, validated.height_px, "head", budget);
    }

    let widths = explicit_widths.unwrap_or_else(|| vec![DEFAULT_WIDTH_PX]);
    let scene_name = args.scene.as_deref().unwrap_or(&validated.story);

    if let Some(app_bin) = args.app_bin.as_deref() {
        let messages = (
            format!("failed to run {}", app_bin.display()),
            format!("static export failed for {}", app_bin.display()),
        );
        let command = || Command::new(app_bin);
        return capture_widths(scene_name, &widths, validated, budget, messages, command);
    }

    let has_cargo_opts = args.manifest_path.is_some()
        || args.package.is_some()
        || args.bin.is_some()
        || !args.features.is_empty();
    if has_cargo_opts {
        let messages = (
            "failed to invoke `cargo run`".to_owned(),
            "`cargo run` static export failed".to_owned(),
        );
        let command = || cargo_run_command(args);
        return capture_widths(scene_name, &widths, validated, budget, messages, command);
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
            let mut hasher = rune_core::blake3::Hasher::new();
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

/// Runs `command` once per width to export static HTML into a private temporary directory,
/// then loads the exported files as a live head capture. `messages` prefixes the spawn and
/// non-zero exit errors.
fn capture_widths(
    scene: &str,
    widths: &[u32],
    validated: &ValidatedInputs,
    budget: &mut ByteBudget,
    (spawn_failed, export_failed): (String, String),
    command: impl Fn() -> Command,
) -> Result<LoadedSide, CliError> {
    let tmp = TempCaptureDir::new()?;
    for &w in widths {
        let out_file = tmp.path().join(format!("w{w}.html"));
        let output = command()
            .args(build_html_export_flags(
                scene,
                &out_file,
                w,
                validated.height_px,
                validated.scale,
                validated.theme,
            ))
            .output()
            .map_err(|e| CliError::new(format!("{spawn_failed}: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(CliError::new(format!(
                "{export_failed} at {w}px (status {}): {stderr}",
                output.status
            )));
        }
    }
    let mut side = load_side_from_dir(tmp.path(), widths, validated.height_px, "head", budget)?;
    side.live_html_capture = true;
    Ok(side)
}

/// `cargo run [--manifest-path ..] [--package ..] [--bin ..] [--features ..] --`.
fn cargo_run_command(args: &PreviewArgs) -> Command {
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
    cmd.arg("--");
    cmd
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
        out_file.to_string_lossy().into_owned(),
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
    rune_core::sort::sort_u32(&mut found);
    found.dedup();
    if found.len() > MAX_VIEWPORTS {
        return Err(CliError::new(format!(
            "discovered {} viewport HTML files in {}, exceeding limit {MAX_VIEWPORTS}; pass explicit --width flags",
            found.len(),
            dir.display()
        )));
    }
    if found.is_empty() {
        found.push(DEFAULT_WIDTH_PX);
    }
    Ok(found)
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
        let page_css = ["page.css", "style.css"];
        let (html, css) = if let Some(raw) = read_width_string(dir, w, "html", budget)? {
            let (body, inline_css) = split_exported_html(&raw);
            let sidecar_css = read_width_string(dir, w, "css", budget)?.unwrap_or_default();
            (body, join_css(&inline_css, &sidecar_css))
        } else if let Some(body) = read_first_string(dir, &["body.html"], budget)? {
            let css = read_first_string(dir, &page_css, budget)?.unwrap_or_default();
            (body, css)
        } else if let Some(raw) =
            read_first_string(dir, &["index.html", "page.html", "story.html"], budget)?
        {
            let (body, inline_css) = split_exported_html(&raw);
            let sidecar_css = read_first_string(dir, &page_css, budget)?.unwrap_or_default();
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
        ..LoadedSide::default()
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
                let name = rel.rsplit('/').next().unwrap_or(rel).to_owned();
                Some(read_named_file(name, &p, budget)?)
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
        ..LoadedSide::default()
    })
}

/// Reads `path` within the asset budget as `name`, typed by its extension.
pub(super) fn read_named_file(
    name: String,
    path: &Path,
    budget: &mut ByteBudget,
) -> Result<NamedBytes, CliError> {
    let bytes =
        read_file_with_budget(path, MAX_SINGLE_ASSET_BYTES, budget).map_err(CliError::new)?;
    Ok(NamedBytes {
        name,
        media_type: media_type_for_path(path).to_owned(),
        bytes,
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

pub(super) fn ensure_safe_out_dir(out_dir: &Path, force: bool) -> Result<(), CliError> {
    let meta = match fs::symlink_metadata(out_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        meta => {
            meta.map_err(|err| CliError::new(format!("output path {}: {err}", out_dir.display())))?
        }
    };
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(CliError::new(format!(
            "output path {} must be a real directory (refusing to overwrite file, symlink, or junction)",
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DirEntryKind {
    File,
    Dir,
    SymlinkOrReparse,
    Other,
}

pub(super) fn classify_dir_entry(entry: &fs::DirEntry) -> io::Result<DirEntryKind> {
    let ft = entry.file_type()?;
    if ft.is_symlink() {
        return Ok(DirEntryKind::SymlinkOrReparse);
    }
    #[cfg(windows)]
    if is_symlink_or_reparse(&entry.metadata()?) {
        return Ok(DirEntryKind::SymlinkOrReparse);
    }
    if ft.is_dir() {
        Ok(DirEntryKind::Dir)
    } else if ft.is_file() {
        Ok(DirEntryKind::File)
    } else {
        Ok(DirEntryKind::Other)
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

/// Reads `w{width}.{ext}`, falling back to `{width}.{ext}`.
fn read_width_string(
    dir: &Path,
    width: u32,
    ext: &str,
    budget: &mut ByteBudget,
) -> Result<Option<String>, CliError> {
    let names = [format!("w{width}.{ext}"), format!("{width}.{ext}")];
    read_first_string(dir, &[names[0].as_str(), names[1].as_str()], budget)
}

fn join_css(a: &str, b: &str) -> String {
    match (a.trim(), b.trim()) {
        ("", only) | (only, "") => only.to_owned(),
        (a, b) => format!("{a}\n{b}"),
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
