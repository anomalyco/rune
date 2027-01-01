//! Linux FHS directory, `.tar.gz`, pure-Rust `.deb`, and AppImage packaging with injection-safe
//! FreeDesktop `.desktop` generation and Debian policy version conversion.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::archive::{
    ArchiveEntry, collect_dir_entries, copy_path_recursive, set_executable_permissions,
    write_deb_archive, write_tar_gz,
};
use rune_toml::Value;

use crate::bundle::config::{
    ResolvedBundleConfig, env_path, env_str, expect_string, invalid_field, read_optional_file,
    resolve_relative, validate_single_line_text,
};
pub use crate::bundle::linux_config::{
    FileLinuxConfig, LinuxBundleConfig, StagedLinuxIcon, parse_linux_file_spec,
    read_png_dimensions, resolve_linux_icons, validate_deb_relation, validate_linux_files,
};
use crate::bundle::linux_config::{
    select_appdir_icon, validate_deb_relations, validate_linux_file_dst,
};
use crate::bundle::macos::icon_composer_stem;
use crate::bundle::pipeline::run_command_spec;
use crate::bundle::windows::DEFAULT_MSIX_ICON_PNG;
use crate::bundle::windows::sign::tokenize_command_args;
use crate::bundle::{AppImageArgs, BundleFormat, BundleTargetOs, CommandSpec};
use crate::config::parse_toml;

const DEB_DESKTOP_HOOK: &str = "#!/bin/sh\nset -e\nif command -v update-desktop-database >/dev/null 2>&1; then\n  update-desktop-database -q /usr/share/applications || true\nfi\n";

/// Minimal valid 1×1 transparent RGBA PNG staged in AppDir when no Linux icon is provided.
pub const DEFAULT_APPIMAGE_ICON_PNG: &[u8] = DEFAULT_MSIX_ICON_PNG;

/// Output produced by [`package_linux`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxOutcome {
    pub artifacts: Vec<(BundleFormat, PathBuf)>,
}

/// Converts SemVer `X.Y.Z-pre` into Debian policy version `X.Y.Z~pre` so prereleases sort before release.
pub fn semver_to_debian_version(version: &str) -> Result<String, CliError> {
    validate_single_line_text("version", version)?;
    let no_build = version.split('+').next().unwrap_or(version).trim();
    let converted = match no_build.split_once('-') {
        Some((core, pre)) => format!("{core}~{}", pre.replace('-', ".")),
        None => no_build.to_string(),
    };
    let bytes = converted.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_digit()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'+' | b'~' | b':' | b'-'))
    {
        return Err(usage_fmt(format_args!(
            "invalid Debian version '{converted}' derived from '{version}'"
        )));
    }
    Ok(converted)
}

/// Converts a crate/package name into a valid Debian policy package name (`[a-z0-9][a-z0-9+.-]+`).
pub fn debian_package_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-') {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if trimmed.len() >= 2 {
        trimmed.to_string()
    } else if trimmed.is_empty() {
        "rune-app".to_string()
    } else {
        format!("rune-{trimmed}")
    }
}

fn validate_desktop_value(field: &str, value: &str) -> Result<(), CliError> {
    validate_single_line_text(field, value)?;
    if value.contains('\t') {
        return Err(usage_fmt(format_args!(
            "invalid desktop entry `{field}`: must not contain tabs"
        )));
    }
    Ok(())
}

fn linux_icon_file(cfg: &ResolvedBundleConfig) -> Option<&Path> {
    cfg.icon
        .as_deref()
        .filter(|path| icon_composer_stem(path).is_none())
}

/// Renders an injection-safe FreeDesktop `<app_id>.desktop` file.
pub fn render_desktop_entry(cfg: &ResolvedBundleConfig) -> Result<String, CliError> {
    let has_icon = !cfg.linux.icons.is_empty() || linux_icon_file(cfg).is_some();
    render_desktop_entry_with_icon(cfg, has_icon)
}

fn render_desktop_entry_with_icon(
    cfg: &ResolvedBundleConfig,
    include_icon: bool,
) -> Result<String, CliError> {
    validate_desktop_value("Name", &cfg.name)?;
    validate_desktop_value("Exec", &cfg.bin)?;
    validate_desktop_value("StartupWMClass", &cfg.app_id)?;

    let has_open_targets = !cfg.schemes.is_empty() || !cfg.file_types.is_empty();
    let exec_line = if has_open_targets {
        format!("{} %U", cfg.bin)
    } else {
        cfg.bin.clone()
    };

    let categories = match &cfg.category {
        Some(cat) => {
            validate_desktop_value("Categories", cat)?;
            if cat.ends_with(';') {
                cat.clone()
            } else {
                format!("{cat};")
            }
        }
        None => "Utility;".to_string(),
    };

    let mut mimes = BTreeSet::new();
    for ft in &cfg.file_types {
        mimes.insert(ft.mime.clone());
    }
    for scheme in &cfg.schemes {
        mimes.insert(format!("x-scheme-handler/{scheme}"));
    }

    let mut out = String::new();
    out.push_str("[Desktop Entry]\n");
    out.push_str("Type=Application\n");
    writeln!(out, "Name={}", cfg.name).ok();
    writeln!(out, "Exec={exec_line}").ok();
    if include_icon {
        writeln!(out, "Icon={}", cfg.app_id).ok();
    }
    out.push_str("Terminal=false\n");
    writeln!(out, "StartupWMClass={}", cfg.app_id).ok();
    writeln!(out, "Categories={categories}").ok();
    if !mimes.is_empty() {
        out.push_str("MimeType=");
        for mime in mimes {
            validate_desktop_value("MimeType", &mime)?;
            out.push_str(&mime);
            out.push(';');
        }
        out.push('\n');
    }
    Ok(out)
}

/// Renders the Debian binary package `control` file.
pub fn render_deb_control(
    cfg: &ResolvedBundleConfig,
    installed_size_kib: u64,
) -> Result<String, CliError> {
    let pkg = debian_package_name(&cfg.package);
    let deb_ver = semver_to_debian_version(&cfg.version)?;
    let maintainer = cfg
        .copyright
        .as_deref()
        .unwrap_or("Rune Packager <packages@rune.invalid>");
    validate_single_line_text("maintainer", maintainer)?;
    validate_single_line_text("name", &cfg.name)?;

    let mut out = String::new();
    writeln!(out, "Package: {pkg}").ok();
    writeln!(out, "Version: {deb_ver}").ok();
    writeln!(out, "Section: utils").ok();
    writeln!(out, "Priority: optional").ok();
    writeln!(out, "Architecture: {}", cfg.arch.deb_arch()).ok();
    writeln!(out, "Installed-Size: {}", installed_size_kib.max(1)).ok();
    if !cfg.linux.deb_depends.is_empty() {
        let deps = validate_deb_relations("deb.depends", &cfg.linux.deb_depends)?;
        writeln!(out, "Depends: {}", deps.join(", ")).ok();
    }
    if !cfg.linux.deb_recommends.is_empty() {
        let recs = validate_deb_relations("deb.recommends", &cfg.linux.deb_recommends)?;
        writeln!(out, "Recommends: {}", recs.join(", ")).ok();
    }
    writeln!(out, "Maintainer: {maintainer}").ok();
    writeln!(out, "Description: {}", cfg.name).ok();
    Ok(out)
}

/// Returns the `postinst` / `postrm` shell script that refreshes desktop MIME/scheme caches.
pub const fn render_deb_desktop_hook() -> &'static str {
    DEB_DESKTOP_HOOK
}

/// Environment-variable overrides for Linux AppImage packaging, kept separate from
/// [`crate::bundle::config::BundleEnv`] to preserve backwards-compatible struct literals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppImageEnv {
    pub appimagetool: Option<PathBuf>,
    pub appimage_runtime_file: Option<PathBuf>,
    pub appimagetool_args: Option<String>,
}

impl AppImageEnv {
    /// Reads AppImage tool and runtime overrides from the live process environment.
    pub fn from_env() -> Self {
        Self {
            appimagetool: env_path("APPIMAGETOOL").or_else(|| env_path("RUNE_APPIMAGETOOL")),
            appimage_runtime_file: env_path("APPIMAGE_RUNTIME_FILE")
                .or_else(|| env_path("RUNE_APPIMAGE_RUNTIME_FILE")),
            appimagetool_args: env_str("APPIMAGETOOL_ARGS")
                .or_else(|| env_str("RUNE_APPIMAGETOOL_ARGS")),
        }
    }
}

/// Resolved, validated invocation options for `appimagetool`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppImageOptions {
    pub tool: Option<PathBuf>,
    pub runtime_file: Option<PathBuf>,
    pub extra_args: Vec<String>,
}

fn read_toml_runtime_file(
    table: &Value,
    path: &Path,
    base_dir: &Path,
) -> Result<Option<PathBuf>, CliError> {
    let Some(item) = table.get("appimage_runtime_file") else {
        return Ok(None);
    };
    let raw = expect_string(item, "appimage_runtime_file", path)?;
    if raw.trim().is_empty() {
        return Err(invalid_field(path, "appimage_runtime_file", "must not be empty"));
    }
    Ok(Some(resolve_relative(base_dir, Path::new(&raw))))
}

fn load_appimage_runtime_from_toml(cfg: &ResolvedBundleConfig) -> Result<Option<PathBuf>, CliError> {
    let mut from_toml = None;
    if let Some(mp) = &cfg.manifest_path {
        let text = fs::read_to_string(mp)
            .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", mp.display())))?;
        let doc = parse_toml(&text, mp)?;
        if let Some(table) = doc
            .get(&["package", "metadata", "rune", "bundle"])
            .filter(|v| v.is_table())
        {
            from_toml = read_toml_runtime_file(table, mp, &cfg.crate_dir)?;
        }
    }
    let crate_cfg = cfg.crate_dir.join("rune.toml");
    let rune_toml = if let Some(text) = read_optional_file(&crate_cfg)? {
        Some((crate_cfg, cfg.crate_dir.as_path(), text))
    } else if cfg.workspace_root != cfg.crate_dir {
        let ws_cfg = cfg.workspace_root.join("rune.toml");
        read_optional_file(&ws_cfg)?.map(|text| (ws_cfg, cfg.workspace_root.as_path(), text))
    } else {
        None
    };
    if let Some((path, base_dir, text)) = rune_toml {
        let doc = parse_toml(&text, &path)?;
        if let Some(table) = doc.get_key("bundle").filter(|v| v.is_table())
            && let Some(rt) = read_toml_runtime_file(table, &path, base_dir)?
        {
            from_toml = Some(rt);
        }
    }
    Ok(from_toml)
}

/// Validates an [`AppImageOptions`] payload, ensuring paths are single-line and `--runtime-file`
/// is never passed inside `extra_args` / `APPIMAGETOOL_ARGS` (which would bypass runtime file
/// checks and `.bundle.json` receipt hashing).
pub fn validate_appimage_options(opts: &AppImageOptions) -> Result<(), CliError> {
    if let Some(tool) = &opts.tool {
        validate_single_line_text("appimagetool", &tool.to_string_lossy())?;
    }
    if let Some(runtime) = &opts.runtime_file {
        validate_single_line_text("appimage-runtime-file", &runtime.to_string_lossy())?;
    }
    if opts
        .extra_args
        .iter()
        .any(|arg| arg == "--runtime-file" || arg.starts_with("--runtime-file="))
    {
        return Err(CliError::usage(
            "`--runtime-file` is not allowed in APPIMAGETOOL_ARGS (it bypasses runtime \
             validation and receipt hashing); use --appimage-runtime-file, \
             APPIMAGE_RUNTIME_FILE, or [bundle].appimage_runtime_file in rune.toml",
        ));
    }
    Ok(())
}

/// Resolves and validates `appimagetool` options using precedence
/// `Cargo.toml < rune.toml < env < CLI` (with `appimagetool` intentionally excluded from TOML).
pub fn resolve_appimage_options(
    cfg: &ResolvedBundleConfig,
    cwd: &Path,
    cli: &AppImageArgs,
    env: &AppImageEnv,
) -> Result<AppImageOptions, CliError> {
    let from_toml = load_appimage_runtime_from_toml(cfg)?;
    let tool = cli
        .appimagetool
        .as_deref()
        .or(env.appimagetool.as_deref())
        .map(|p| {
            if p.to_string_lossy().contains(['/', '\\']) {
                resolve_relative(cwd, p)
            } else {
                p.to_path_buf()
            }
        });
    let runtime_file = cli
        .appimage_runtime_file
        .as_deref()
        .or(env.appimage_runtime_file.as_deref())
        .map(|p| resolve_relative(cwd, p))
        .or(from_toml);
    let extra_args = match env.appimagetool_args.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            validate_single_line_text("APPIMAGETOOL_ARGS", raw)?;
            tokenize_command_args(raw, "APPIMAGETOOL_ARGS")?
        }
        _ => Vec::new(),
    };
    let opts = AppImageOptions {
        tool,
        runtime_file,
        extra_args,
    };
    validate_appimage_options(&opts)?;
    Ok(opts)
}

/// Builds the default `appimagetool` command spec for turning an AppDir into an `.AppImage`.
pub fn build_appimagetool_command(appdir: &Path, output_appimage: &Path) -> CommandSpec {
    build_appimagetool_command_with_options(appdir, output_appimage, &AppImageOptions::default())
}

/// Builds an `appimagetool` command spec with optional tool override, `--runtime-file`, and extra
/// flags placed before the positional `<AppDir> <out>` arguments (zero shell evaluation).
pub fn build_appimagetool_command_with_options(
    appdir: &Path,
    output_appimage: &Path,
    opts: &AppImageOptions,
) -> CommandSpec {
    let program = opts.tool.as_ref().map_or_else(
        || "appimagetool".to_string(),
        |p| p.to_string_lossy().into_owned(),
    );
    let mut args = Vec::with_capacity(opts.extra_args.len() + 4);
    if let Some(runtime) = &opts.runtime_file {
        args.push("--runtime-file".to_string());
        args.push(runtime.to_string_lossy().into_owned());
    }
    args.extend(opts.extra_args.iter().cloned());
    args.push(appdir.to_string_lossy().into_owned());
    args.push(output_appimage.to_string_lossy().into_owned());
    CommandSpec::new(program, args)
}

/// Returns the planned output path for a Linux bundle format.
pub fn planned_output_path(cfg: &ResolvedBundleConfig, fmt: BundleFormat) -> PathBuf {
    let stem = cfg.artifact_stem();
    match fmt {
        BundleFormat::LinuxDir => cfg.out_dir.join(format!("{stem}-linux-{}", cfg.arch)),
        BundleFormat::TarGz => cfg.out_dir.join(format!("{stem}-linux-{}.tar.gz", cfg.arch)),
        BundleFormat::Deb => {
            let pkg = debian_package_name(&cfg.package);
            let ver = semver_to_debian_version(&cfg.version).unwrap_or_else(|_| cfg.version.clone());
            cfg.out_dir
                .join(format!("{pkg}_{ver}_{}.deb", cfg.arch.deb_arch()))
        }
        BundleFormat::AppImage => cfg.out_dir.join(format!("{stem}-linux-{}.AppImage", cfg.arch)),
        _ => cfg.out_dir.join(stem),
    }
}

fn icon_fhs_rel_path(cfg: &ResolvedBundleConfig) -> Option<String> {
    let ext = linux_icon_file(cfg)?
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "png".to_string());
    if ext == "svg" {
        Some(format!("usr/share/icons/hicolor/scalable/apps/{}.svg", cfg.app_id))
    } else {
        Some(format!("usr/share/icons/hicolor/256x256/apps/{}.{ext}", cfg.app_id))
    }
}

/// Returns a warning when building an AppImage with `[bundle.linux].files` configured, since
/// an AppImage cannot install system files onto the host filesystem.
pub fn appimage_linux_files_warning(cfg: &ResolvedBundleConfig) -> Option<String> {
    if cfg.linux.files.is_empty() || !cfg.formats.contains(&BundleFormat::AppImage) {
        return None;
    }
    let count = cfg.linux.files.len();
    let noun = if count == 1 { "entry" } else { "entries" };
    let preview: Vec<&str> = cfg
        .linux
        .files
        .iter()
        .take(3)
        .map(|entry| entry.dst.as_str())
        .collect();
    let suffix = if count > 3 {
        format!(", ... (+{} more)", count - 3)
    } else {
        String::new()
    };
    Some(format!(
        "`[bundle.linux].files` has {count} {noun} ({}{suffix}); \
         AppImage cannot install system files onto the host (they are only packed inside the AppImage)",
        preview.join(", ")
    ))
}

fn check_ancestor_file_conflicts(linux_dir: &Path, dst_rel: &str) -> Result<(), CliError> {
    let mut prefix = linux_dir.to_path_buf();
    let mut rel_prefix = String::new();
    let mut it = dst_rel.split('/');
    let mut prev = it.next();
    for next in it {
        if let Some(seg) = prev {
            prefix.push(seg);
            if !rel_prefix.is_empty() {
                rel_prefix.push('/');
            }
            rel_prefix.push_str(seg);
            if let Ok(meta) = fs::symlink_metadata(&prefix)
                && !meta.is_dir()
            {
                return Err(usage_fmt(format_args!(
                    "`linux.files` destination `{dst_rel}` conflicts with an existing bundled file at `{rel_prefix}`"
                )));
            }
        }
        prev = Some(next);
    }
    Ok(())
}

fn validate_linux_dir_tree(src: &Path, dst_rel: &str, linux_dir: &Path) -> Result<(), CliError> {
    let dst_path = linux_dir.join(dst_rel);
    if let Ok(existing) = fs::symlink_metadata(&dst_path)
        && !existing.is_dir()
    {
        return Err(usage_fmt(format_args!(
            "`linux.files` destination `{dst_rel}` conflicts with an existing bundled file"
        )));
    }
    let mut stack = vec![(src.to_path_buf(), dst_rel.to_string(), 0usize)];
    while let Some((cur_src, cur_rel, depth)) = stack.pop() {
        let mut children = Vec::new();
        for entry in fs::read_dir(&cur_src).map_err(|err| {
            error_fmt(format_args!(
                "failed to read directory {}: {err}",
                cur_src.display()
            ))
        })? {
            let entry = entry
                .map_err(|err| error_fmt(format_args!("failed to read dir entry: {err}")))?;
            children.push(entry.path());
        }
        rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);
        for child in children.into_iter().rev() {
            let child_meta = crate::fs_safe::non_reparse_metadata(&child)?;
            let name = child
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| {
                    usage_fmt(format_args!(
                        "invalid `linux.files` child path under `{cur_rel}`: filename must be valid UTF-8"
                    ))
                })?;
            if name.contains('\\') {
                return Err(usage_fmt(format_args!(
                    "invalid `linux.files` child path `{cur_rel}/{name}`: component must not contain `\\`"
                )));
            }
            let child_rel = format!("{cur_rel}/{name}");
            let child_rel = validate_linux_file_dst(&child_rel)?;
            let target = linux_dir.join(&child_rel);
            if child_meta.is_dir() {
                if depth >= crate::fs_safe::MAX_WALK_DEPTH {
                    return Err(error_fmt(format_args!(
                        "directory nesting exceeds maximum depth {} at {}",
                        crate::fs_safe::MAX_WALK_DEPTH,
                        child.display()
                    )));
                }
                if let Ok(existing) = fs::symlink_metadata(&target)
                    && !existing.is_dir()
                {
                    return Err(usage_fmt(format_args!(
                        "`linux.files` destination `{child_rel}` conflicts with an existing bundled file"
                    )));
                }
                stack.push((child, child_rel, depth + 1));
            } else if fs::symlink_metadata(&target).is_ok() {
                return Err(usage_fmt(format_args!(
                    "`linux.files` destination `{child_rel}` conflicts with an existing bundled path"
                )));
            }
        }
    }
    Ok(())
}

fn stage_linux_file(src: &Path, dst_rel: &str, linux_dir: &Path) -> Result<(), CliError> {
    let meta = crate::fs_safe::non_reparse_metadata(src)?;
    check_ancestor_file_conflicts(linux_dir, dst_rel)?;
    let dst_path = linux_dir.join(dst_rel);
    if meta.is_dir() {
        validate_linux_dir_tree(src, dst_rel, linux_dir)?;
    } else if fs::symlink_metadata(&dst_path).is_ok() {
        return Err(usage_fmt(format_args!(
            "`linux.files` destination `{dst_rel}` conflicts with an existing bundled path"
        )));
    }
    copy_path_recursive(src, &dst_path)
}

/// Assembles `<out_dir>/<stem>-linux-<arch>/` with FHS layout (`usr/bin`, `.desktop`, icons, resources, extra Linux files).
pub fn assemble_linux_dir(cfg: &ResolvedBundleConfig, binary: &Path) -> Result<PathBuf, CliError> {
    let dir = planned_output_path(cfg, BundleFormat::LinuxDir);
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|err| error_fmt(format_args!("failed to clean {}: {err}", dir.display())))?;
    }
    let bin_dir = dir.join("usr").join("bin");
    let apps_dir = dir.join("usr").join("share").join("applications");
    fs::create_dir_all(&bin_dir)
        .and_then(|_| fs::create_dir_all(&apps_dir))
        .map_err(|err| error_fmt(format_args!("failed to create Linux FHS layout: {err}")))?;

    let exe_dst = bin_dir.join(&cfg.bin);
    fs::copy(binary, &exe_dst).map_err(|err| {
        error_fmt(format_args!(
            "failed to copy binary {} -> {}: {err}",
            binary.display(),
            exe_dst.display()
        ))
    })?;
    set_executable_permissions(&exe_dst)?;

    let desktop = render_desktop_entry(cfg)?;
    fs::write(apps_dir.join(format!("{}.desktop", cfg.app_id)), desktop.as_bytes())
        .map_err(|err| error_fmt(format_args!("failed to write .desktop file: {err}")))?;

    if !cfg.linux.icons.is_empty() {
        for staged in resolve_linux_icons(&cfg.linux.icons, &cfg.app_id)? {
            copy_path_recursive(&staged.src, &dir.join(staged.rel_path))?;
        }
    } else if let (Some(icon), Some(rel)) = (linux_icon_file(cfg), icon_fhs_rel_path(cfg)) {
        copy_path_recursive(icon, &dir.join(rel))?;
    }
    let res_root = dir.join("usr").join("share").join(debian_package_name(&cfg.package));
    for res in &cfg.resources {
        copy_path_recursive(&res.src, &res_root.join(&res.dst))?;
    }
    let file_dsts = validate_linux_files(&cfg.linux.files)?;
    for (entry, dst_rel) in cfg.linux.files.iter().zip(file_dsts.iter()) {
        stage_linux_file(&entry.src, dst_rel, &dir)?;
    }
    Ok(dir)
}

/// Packs an assembled Linux FHS directory into a deterministic `.tar.gz`.
pub fn build_linux_tar_gz(cfg: &ResolvedBundleConfig, linux_dir: &Path) -> Result<PathBuf, CliError> {
    let out_path = planned_output_path(cfg, BundleFormat::TarGz);
    let prefix = format!("{}-linux-{}", cfg.artifact_stem(), cfg.arch);
    let mut exec_paths = BTreeSet::new();
    exec_paths.insert(format!("usr/bin/{}", cfg.bin));
    let entries = collect_dir_entries(linux_dir, &prefix, &exec_paths)?;
    let bytes = write_tar_gz(&entries)?;
    fs::write(&out_path, bytes)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", out_path.display())))?;
    Ok(out_path)
}

/// Packs an assembled Linux FHS directory into a deterministic pure-Rust `.deb`.
pub fn build_linux_deb(cfg: &ResolvedBundleConfig, linux_dir: &Path) -> Result<PathBuf, CliError> {
    let out_path = planned_output_path(cfg, BundleFormat::Deb);
    let mut exec_paths = BTreeSet::new();
    exec_paths.insert(format!("usr/bin/{}", cfg.bin));
    let data_entries = collect_dir_entries(linux_dir, "", &exec_paths)?;
    let total_bytes: u64 = data_entries.iter().map(|e| e.data.len() as u64).sum();
    let installed_kib = total_bytes.div_ceil(1024).max(1);

    let control = render_deb_control(cfg, installed_kib)?;
    let mut control_entries = vec![ArchiveEntry::file("control", control.into_bytes())];
    let mut conffiles = String::new();
    for entry in &data_entries {
        if entry.path.starts_with("etc/") {
            validate_single_line_text("conffiles", &entry.path)?;
            conffiles.push('/');
            conffiles.push_str(&entry.path);
            conffiles.push('\n');
        }
    }
    if !conffiles.is_empty() {
        control_entries.push(ArchiveEntry::file("conffiles", conffiles.into_bytes()));
    }
    if !cfg.schemes.is_empty() || !cfg.file_types.is_empty() {
        let hook = render_deb_desktop_hook().as_bytes().to_vec();
        control_entries.push(ArchiveEntry::executable("postinst", hook.clone()));
        control_entries.push(ArchiveEntry::executable("postrm", hook));
    }

    let deb_bytes = write_deb_archive(&control_entries, &data_entries)?;
    fs::write(&out_path, deb_bytes)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", out_path.display())))?;
    Ok(out_path)
}

/// Stages an AppImage `.AppDir` with `AppRun`, `<app_id>.desktop`, and an icon file
/// (falling back to [`DEFAULT_APPIMAGE_ICON_PNG`] when no Linux icon is provided).
pub fn stage_appdir(
    cfg: &ResolvedBundleConfig,
    linux_dir: &Path,
    appdir: &Path,
) -> Result<(), CliError> {
    if appdir.exists() {
        fs::remove_dir_all(appdir).ok();
    }
    copy_path_recursive(linux_dir, appdir)?;
    let desktop = render_desktop_entry_with_icon(cfg, true)?;
    fs::write(appdir.join(format!("{}.desktop", cfg.app_id)), desktop.as_bytes())
        .map_err(|err| error_fmt(format_args!("failed to write AppDir .desktop: {err}")))?;
    let apprun = format!(
        "#!/bin/sh\nHERE=\"$(dirname \"$(readlink -f \"$0\")\")\"\nexec \"$HERE/usr/bin/{}\" \"$@\"\n",
        cfg.bin
    );
    let apprun_path = appdir.join("AppRun");
    fs::write(&apprun_path, apprun.as_bytes())
        .map_err(|err| error_fmt(format_args!("failed to write AppRun: {err}")))?;
    set_executable_permissions(&apprun_path)?;
    let staged_icons = if cfg.linux.icons.is_empty() {
        Vec::new()
    } else {
        resolve_linux_icons(&cfg.linux.icons, &cfg.app_id)?
    };
    let primary_icon = if cfg.linux.icons.is_empty() {
        linux_icon_file(cfg)
    } else {
        select_appdir_icon(&staged_icons).map(|icon| icon.src.as_path())
    };
    if let Some(icon) = primary_icon {
        let ext = icon
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| "png".to_string());
        copy_path_recursive(icon, &appdir.join(format!("{}.{ext}", cfg.app_id)))?;
    } else {
        let default_icon = appdir.join(format!("{}.png", cfg.app_id));
        fs::write(&default_icon, DEFAULT_APPIMAGE_ICON_PNG).map_err(|err| {
            error_fmt(format_args!(
                "failed to write default AppImage icon {}: {err}",
                default_icon.display()
            ))
        })?;
    }
    Ok(())
}

/// Executes Linux packaging (`linux-dir`, `tar-gz`, pure-Rust `deb`, optional `appimage`).
pub fn package_linux(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
) -> Result<LinuxOutcome, CliError> {
    package_linux_with_options(cfg, binary, host_os, &AppImageOptions::default())
}

/// Executes Linux packaging with explicit [`AppImageOptions`] for `.AppImage` builds.
pub fn package_linux_with_options(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
    opts: &AppImageOptions,
) -> Result<LinuxOutcome, CliError> {
    let linux_dir = assemble_linux_dir(cfg, binary)?;
    let mut artifacts = Vec::new();

    if cfg.formats.contains(&BundleFormat::LinuxDir) {
        artifacts.push((BundleFormat::LinuxDir, linux_dir.clone()));
    }
    if cfg.formats.contains(&BundleFormat::TarGz) {
        artifacts.push((BundleFormat::TarGz, build_linux_tar_gz(cfg, &linux_dir)?));
    }
    if cfg.formats.contains(&BundleFormat::Deb) {
        artifacts.push((BundleFormat::Deb, build_linux_deb(cfg, &linux_dir)?));
    }
    if cfg.formats.contains(&BundleFormat::AppImage) {
        if host_os != BundleTargetOs::Linux {
            return Err(CliError::new(
                "building `.AppImage` packages requires a Linux host with `appimagetool`",
            ));
        }
        if let Some(warning) = appimage_linux_files_warning(cfg) {
            eprintln!("warning: {warning}");
        }
        validate_appimage_options(opts)?;
        if let Some(runtime) = &opts.runtime_file
            && !runtime.is_file()
        {
            return Err(error_fmt(format_args!(
                "AppImage runtime file not found: {}",
                runtime.display()
            )));
        }
        let appdir = cfg.out_dir.join(format!("{}-linux-{}.AppDir", cfg.artifact_stem(), cfg.arch));
        stage_appdir(cfg, &linux_dir, &appdir)?;
        let appimage_path = planned_output_path(cfg, BundleFormat::AppImage);
        let cmd = build_appimagetool_command_with_options(&appdir, &appimage_path, opts);
        run_command_spec(&cmd, "appimagetool")?;
        fs::remove_dir_all(&appdir).ok();
        artifacts.push((BundleFormat::AppImage, appimage_path));
    }
    if !cfg.formats.contains(&BundleFormat::LinuxDir) {
        fs::remove_dir_all(&linux_dir).ok();
    }

    Ok(LinuxOutcome { artifacts })
}