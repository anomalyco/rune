//! Optional `[bundle.linux]` and `[bundle.deb]` configuration, Debian Policy §7.1 relationship
//! validation, and zero-dependency PNG `IHDR` dimension inspection for Linux hicolor icon staging.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use rune_toml::Value;

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::archive::normalize_archive_path;
use crate::bundle::config::{
    ResourceEntry, expect_string_array, invalid_field, resolve_relative, validate_single_line_text,
};

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MAX_ICON_DIMENSION: u32 = 65_535;

/// Unmerged TOML overlay for `[bundle.linux]` and `[bundle.deb]` (or their
/// `[package.metadata.rune.bundle.*]` equivalents in `Cargo.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileLinuxConfig {
    /// Relative-path-validated PNG/SVG icons to install into `usr/share/icons/hicolor/`.
    pub icons: Option<Vec<PathBuf>>,
    /// Extra Linux files or directories staged at explicit relative FHS destinations (`src:dst`).
    pub files: Option<Vec<ResourceEntry>>,
    /// Debian binary package `Depends` relationship entries.
    pub deb_depends: Option<Vec<String>>,
    /// Debian binary package `Recommends` relationship entries.
    pub deb_recommends: Option<Vec<String>>,
}

/// Resolved, validated Linux-specific packaging settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxBundleConfig {
    /// PNG/SVG icons installed into `usr/share/icons/hicolor/<W>x<H>/apps/` or `scalable/apps/`.
    pub icons: Vec<PathBuf>,
    /// Extra Linux files or directories staged at explicit relative FHS destinations (`src:dst`).
    pub files: Vec<ResourceEntry>,
    /// Validated Debian binary package `Depends` entries.
    pub deb_depends: Vec<String>,
    /// Validated Debian binary package `Recommends` entries.
    pub deb_recommends: Vec<String>,
}

/// A validated Linux icon source mapped to its deterministic FHS relative path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedLinuxIcon {
    pub src: PathBuf,
    pub rel_path: String,
    /// `Some((width, height))` for PNG icons, `None` for scalable SVG icons.
    pub dimensions: Option<(u32, u32)>,
}

impl FileLinuxConfig {
    /// Parses optional `[bundle.linux]` and `[bundle.deb]` subtables from a `[bundle]` TOML table.
    pub fn parse(bundle_table: &Value, path: &Path, base_dir: &Path) -> Result<Self, CliError> {
        let mut cfg = Self::default();
        if let Some(item) = bundle_table.get("linux") {
            let entries = item
                .as_table()
                .ok_or_else(|| invalid_field(path, "linux", "must be a table"))?;
            for (key, val) in entries {
                match key.as_str() {
                    "icons" => {
                        let raw = expect_string_array(val, "linux.icons", path)?;
                        let mut icons = Vec::with_capacity(raw.len());
                        for entry in &raw {
                            let rel = validate_linux_icon_rel_path(entry)?;
                            icons.push(base_dir.join(rel));
                        }
                        cfg.icons = Some(icons);
                    }
                    "files" => {
                        let raw = expect_string_array(val, "linux.files", path)?;
                        let mut files = Vec::with_capacity(raw.len());
                        for entry in &raw {
                            files.push(parse_linux_file_spec(entry, base_dir)?);
                        }
                        cfg.files = Some(files);
                    }
                    other => {
                        return Err(invalid_field(
                            path,
                            &format!("linux.{other}"),
                            "is not a recognized [bundle.linux] key",
                        ));
                    }
                }
            }
        }
        if let Some(item) = bundle_table.get("deb") {
            let entries = item
                .as_table()
                .ok_or_else(|| invalid_field(path, "deb", "must be a table"))?;
            for (key, val) in entries {
                match key.as_str() {
                    "depends" => {
                        cfg.deb_depends = Some(expect_string_array(val, "deb.depends", path)?);
                    }
                    "recommends" => {
                        cfg.deb_recommends =
                            Some(expect_string_array(val, "deb.recommends", path)?);
                    }
                    other => {
                        return Err(invalid_field(
                            path,
                            &format!("deb.{other}"),
                            "is not a recognized [bundle.deb] key",
                        ));
                    }
                }
            }
        }
        Ok(cfg)
    }

    /// Applies a higher-precedence overlay (`rune.toml` over `Cargo.toml`) field by field.
    pub fn apply_overlay(&mut self, other: Self) {
        if other.icons.is_some() {
            self.icons = other.icons;
        }
        if other.files.is_some() {
            self.files = other.files;
        }
        if other.deb_depends.is_some() {
            self.deb_depends = other.deb_depends;
        }
        if other.deb_recommends.is_some() {
            self.deb_recommends = other.deb_recommends;
        }
    }

    /// Resolves and validates the merged Linux bundle configuration.
    pub fn resolve(self) -> Result<LinuxBundleConfig, CliError> {
        let files = self.files.unwrap_or_default();
        validate_linux_files(&files)?;
        let deb_depends =
            validate_deb_relations("deb.depends", &self.deb_depends.unwrap_or_default())?;
        let deb_recommends =
            validate_deb_relations("deb.recommends", &self.deb_recommends.unwrap_or_default())?;
        Ok(LinuxBundleConfig {
            icons: self.icons.unwrap_or_default(),
            files,
            deb_depends,
            deb_recommends,
        })
    }
}

/// Parses one `[bundle.linux].files` entry (`<src>:<dst>`), requiring an explicit relative FHS
/// destination validated against path traversal, leading separators, and Windows drive prefixes.
pub fn parse_linux_file_spec(raw: &str, base_dir: &Path) -> Result<ResourceEntry, CliError> {
    validate_single_line_text("linux.files", raw)?;
    let bytes = raw.as_bytes();
    let start = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        2
    } else {
        0
    };
    let Some(off) = raw[start..].rfind(':') else {
        return Err(usage_fmt(format_args!(
            "invalid `linux.files` entry '{raw}': expected `<src>:<dst>` with an explicit relative destination path"
        )));
    };
    let src_raw = &raw[..start + off];
    let dst_raw = &raw[start + off + 1..];
    if src_raw.trim().is_empty() {
        return Err(usage_fmt(format_args!(
            "invalid `linux.files` entry '{raw}': source path is empty"
        )));
    }
    let dst = validate_linux_file_dst(dst_raw)?;
    let src = resolve_relative(base_dir, Path::new(src_raw));
    Ok(ResourceEntry { src, dst })
}

pub(crate) fn validate_linux_file_dst(raw: &str) -> Result<String, CliError> {
    validate_single_line_text("linux.files", raw)?;
    normalize_archive_path(raw).map_err(|err| {
        usage_fmt(format_args!(
            "invalid `linux.files` destination '{raw}': {}",
            err.message
        ))
    })
}

/// Validates every `[bundle.linux].files` destination path and rejects duplicate targets.
pub fn validate_linux_files(files: &[ResourceEntry]) -> Result<Vec<String>, CliError> {
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::with_capacity(files.len());
    for entry in files {
        let dst = validate_linux_file_dst(&entry.dst)?;
        if !seen.insert(dst.clone()) {
            return Err(usage_fmt(format_args!(
                "duplicate Linux file target `{dst}` in `linux.files`"
            )));
        }
        normalized.push(dst);
    }
    Ok(normalized)
}

fn validate_linux_icon_rel_path(raw: &str) -> Result<String, CliError> {
    validate_single_line_text("linux.icons", raw)?;
    let norm = normalize_archive_path(raw).map_err(|err| {
        usage_fmt(format_args!(
            "invalid `linux.icons` path '{raw}': {}",
            err.message
        ))
    })?;
    let ext = Path::new(&norm)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(ext.as_deref(), Some("png" | "svg")) {
        return Err(usage_fmt(format_args!(
            "invalid `linux.icons` path '{raw}': expected a .png or .svg file"
        )));
    }
    Ok(norm)
}

/// Validates and trims a list of Debian binary `control` relationship entries.
pub(crate) fn validate_deb_relations(
    field: &str,
    entries: &[String],
) -> Result<Vec<String>, CliError> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        out.push(validate_deb_relation(field, entry)?);
    }
    Ok(out)
}

/// Validates one Debian Policy §7.1 binary package relationship entry (such as `libxkbcommon0`,
/// `libwayland-client0 (>= 1.20)`, or `libvulkan1 | libgl1`), rejecting newlines, control
/// characters, non-ASCII characters, commas, and malformed package/version syntax.
pub fn validate_deb_relation(field: &str, raw: &str) -> Result<String, CliError> {
    validate_single_line_text(field, raw)?;
    if raw.chars().any(|ch| !ch.is_ascii() || ch.is_ascii_control()) {
        return Err(usage_fmt(format_args!(
            "invalid `{field}` entry {raw:?}: must contain only printable ASCII characters"
        )));
    }
    if raw.contains(',') {
        return Err(usage_fmt(format_args!(
            "invalid `{field}` entry '{raw}': pass multiple dependencies as separate array elements"
        )));
    }
    let trimmed = raw.trim();
    for alt in trimmed.split('|') {
        validate_deb_alternative(field, trimmed, alt.trim())?;
    }
    Ok(trimmed.to_string())
}

fn validate_deb_alternative(field: &str, full: &str, alt: &str) -> Result<(), CliError> {
    if alt.is_empty() {
        return Err(usage_fmt(format_args!(
            "invalid `{field}` entry '{full}': empty alternative around `|`"
        )));
    }
    let (pkg_spec, ver_spec) = match alt.split_once('(') {
        Some((pkg, rest)) => {
            let Some(inner) = rest.strip_suffix(')') else {
                return Err(usage_fmt(format_args!(
                    "invalid `{field}` entry '{full}': version constraint must end with `)`"
                )));
            };
            (pkg.trim(), Some(inner.trim()))
        }
        None => (alt, None),
    };
    let (pkg, arch) = match pkg_spec.split_once(':') {
        Some((p, a)) => (p, Some(a)),
        None => (pkg_spec, None),
    };
    let pb = pkg.as_bytes();
    if pb.len() < 2
        || !(pb[0].is_ascii_lowercase() || pb[0].is_ascii_digit())
        || !pb
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'+' | b'.' | b'-'))
    {
        return Err(usage_fmt(format_args!(
            "invalid `{field}` entry '{full}': invalid Debian package name '{pkg}'"
        )));
    }
    if let Some(arch) = arch
        && (arch.is_empty()
            || !arch
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    {
        return Err(usage_fmt(format_args!(
            "invalid `{field}` entry '{full}': invalid architecture qualifier '{arch}'"
        )));
    }
    if let Some(inner) = ver_spec {
        let rest = ["<<", "<=", ">=", ">>", "="]
            .into_iter()
            .find_map(|op| inner.strip_prefix(op))
            .ok_or_else(|| {
                usage_fmt(format_args!(
                    "invalid `{field}` entry '{full}': version operator must be one of <<, <=, =, >=, >>"
                ))
            })?;
        let ver = rest.trim();
        let vb = ver.as_bytes();
        if vb.is_empty()
            || !vb[0].is_ascii_digit()
            || !vb
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'+' | b'~' | b':' | b'-'))
        {
            return Err(usage_fmt(format_args!(
                "invalid `{field}` entry '{full}': invalid Debian version '{ver}'"
            )));
        }
    }
    Ok(())
}

/// Reads `(width, height)` from a PNG file's 24-byte signature and `IHDR` chunk header.
pub fn read_png_dimensions(path: &Path) -> Result<(u32, u32), CliError> {
    let mut file = fs::File::open(path).map_err(|err| {
        error_fmt(format_args!(
            "failed to open PNG icon {}: {err}",
            path.display()
        ))
    })?;
    let mut header = [0u8; 24];
    file.read_exact(&mut header).map_err(|err| {
        error_fmt(format_args!(
            "failed to read PNG header from {}: {err}",
            path.display()
        ))
    })?;
    if header[0..8] != PNG_SIGNATURE {
        return Err(error_fmt(format_args!(
            "invalid PNG icon {}: missing PNG signature",
            path.display()
        )));
    }
    let ihdr_len = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    if ihdr_len != 13 || &header[12..16] != b"IHDR" {
        return Err(error_fmt(format_args!(
            "invalid PNG icon {}: missing or malformed IHDR chunk",
            path.display()
        )));
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    if width == 0 || height == 0 || width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
        return Err(error_fmt(format_args!(
            "invalid PNG icon {}: dimensions {width}x{height} out of range 1..={MAX_ICON_DIMENSION}",
            path.display()
        )));
    }
    Ok((width, height))
}

/// Validates and maps configured `[bundle.linux].icons` entries to deterministic
/// `usr/share/icons/hicolor/<W>x<H>/apps/<app_id>.png` and `scalable/apps/<app_id>.svg` paths.
pub fn resolve_linux_icons(
    icons: &[PathBuf],
    app_id: &str,
) -> Result<Vec<StagedLinuxIcon>, CliError> {
    let mut seen = BTreeSet::new();
    let mut staged = Vec::with_capacity(icons.len());
    for icon in icons {
        let meta = fs::symlink_metadata(icon).map_err(|err| {
            error_fmt(format_args!(
                "failed to inspect Linux icon {}: {err}",
                icon.display()
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(error_fmt(format_args!(
                "Linux icon {} must be a regular non-symlink file",
                icon.display()
            )));
        }
        let ext = icon
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        let (rel_raw, dimensions) = match ext.as_deref() {
            Some("svg") => (
                format!("usr/share/icons/hicolor/scalable/apps/{app_id}.svg"),
                None,
            ),
            Some("png") => {
                let (w, h) = read_png_dimensions(icon)?;
                (
                    format!("usr/share/icons/hicolor/{w}x{h}/apps/{app_id}.png"),
                    Some((w, h)),
                )
            }
            _ => {
                return Err(usage_fmt(format_args!(
                    "invalid Linux icon {}: expected a .png or .svg file",
                    icon.display()
                )));
            }
        };
        let rel_path = normalize_archive_path(&rel_raw)?;
        if !seen.insert(rel_path.clone()) {
            return Err(usage_fmt(format_args!(
                "duplicate Linux icon target `{rel_path}` in `linux.icons`"
            )));
        }
        staged.push(StagedLinuxIcon {
            src: icon.clone(),
            rel_path,
            dimensions,
        });
    }
    Ok(staged)
}

/// Picks the representative top-level AppDir icon from staged `[bundle.linux].icons`:
/// the largest PNG by pixel area (breaking ties by width), or the SVG when no PNG is present.
pub(crate) fn select_appdir_icon(staged: &[StagedLinuxIcon]) -> Option<&StagedLinuxIcon> {
    staged
        .iter()
        .filter(|icon| icon.dimensions.is_some())
        .max_by_key(|icon| {
            let (w, h) = icon.dimensions.unwrap_or((0, 0));
            (u64::from(w) * u64::from(h), w)
        })
        .or_else(|| staged.first())
}
