mod index;

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::decode::{has_svg_extension, is_svg};
use crate::mips::{mip_chain, mip_chain_with_intrinsic};
use crate::svg::svg_rgba_with_size;
use crate::{DecodeFailure, Decoded, ImageError};

pub(crate) use index::*;

const MAX_CHAIN_LEN: usize = 64;
const MAX_TEXT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;
#[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")))), allow(dead_code))]
const MAX_ICON_SIDE: u32 = 1024;

/// A decoded icon: raster width and height, the SVG intrinsic size when there is one, and
/// straight-alpha sRGB RGBA8 bytes.
pub(crate) type IconRaster = (u32, u32, Option<[f32; 2]>, Vec<u8>);

pub(crate) fn home_dir() -> Option<PathBuf> { std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) }

pub(crate) fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| home_dir().map(|h| h.join(".local/share")));
    let system = rune_core::env::var("XDG_DATA_DIRS").filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter().chain(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from)).collect()
}

/// Icon search directories per spec: `$HOME/.icons` followed by `<data_dir>/icons`.
pub(crate) fn icon_dirs_from(data_dirs: &[PathBuf], home: Option<&Path>) -> Vec<PathBuf> {
    home.map(|h| h.join(".icons")).into_iter().chain(data_dirs.iter().map(|d| d.join("icons"))).collect()
}

/// Pixmaps fallback directories: `<data_dir>/pixmaps`.
pub(crate) fn pixmap_dirs_from(data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    data_dirs.iter().map(|d| d.join("pixmaps")).collect()
}

/// Detects the active Linux desktop icon theme from user GTK / KDE config files.
pub(crate) fn detect_desktop_theme() -> Option<String> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = home_dir();
    let desktop = rune_core::env::var("XDG_CURRENT_DESKTOP");
    detect_desktop_theme_from(config_home.as_deref(), home.as_deref(), desktop.as_deref())
}

/// Testable core of desktop theme detection with injected config paths and desktop name.
pub(crate) fn detect_desktop_theme_from(config_home: Option<&Path>, home: Option<&Path>, current_desktop: Option<&str>) -> Option<String> {
    let config_dir = config_home.map(PathBuf::from).or_else(|| home.map(|h| h.join(".config")));
    let prefer_kde = current_desktop.is_some_and(|d| d.split(':').any(|p| p.trim().eq_ignore_ascii_case("KDE")));
    let read_kde = || parse_ini_key(&read_bounded_text(&config_dir.as_ref()?.join("kdeglobals"))?, Some("Icons"), "Theme");
    let read_gtk = || {
        if let Some(cfg) = config_dir.as_ref() {
            for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
                if let Some(t) = read_bounded_text(&cfg.join(rel)).and_then(|s| parse_ini_key(&s, Some("Settings"), "gtk-icon-theme-name")) {
                    return Some(t);
                }
            }
        }
        parse_ini_key(&read_bounded_text(&home?.join(".gtkrc-2.0"))?, None, "gtk-icon-theme-name")
    };
    if prefer_kde { read_kde().or_else(read_gtk) } else { read_gtk().or_else(read_kde) }
}

fn parse_ini_key(text: &str, wanted_group: Option<&str>, wanted_key: &str) -> Option<String> {
    let mut group = "";
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') { continue; }
        if line.starts_with('[') && line.ends_with(']') { group = &line[1..line.len() - 1]; continue; }
        if wanted_group.is_some_and(|g| group != g) { continue; }
        if let Some((k, v)) = line.split_once('=') && k.trim() == wanted_key {
            let v = v.trim();
            let v = if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) { &v[1..v.len() - 1] } else { v }.trim();
            if is_safe_theme_name(v) { return Some(v.to_owned()); }
        }
    }
    None
}

fn is_safe_theme_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.contains('\0') && name != "." && name != ".."
}

/// Builds the breadth-first `Inherits` chain starting at `start_theme`, ending at `hicolor`
/// once, with cycle protection and a hard chain-length cap.
pub(crate) fn theme_chain(start_theme: &str, icon_dirs: &[PathBuf], cache: &ThemeCache) -> Vec<(String, Arc<ThemeIndex>)> {
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    let mut order = Vec::new();
    let defer_hicolor = !start_theme.eq_ignore_ascii_case("hicolor");
    if is_safe_theme_name(start_theme) {
        queue.push_back(start_theme.to_owned());
        visited.insert(start_theme.to_owned());
    }
    while let Some(name) = queue.pop_front() {
        if order.len() >= MAX_CHAIN_LEN { break; }
        let index = cache.get_or_load(&name, icon_dirs);
        for parent in &index.inherits {
            if defer_hicolor && parent == "hicolor" { continue; }
            if visited.insert(parent.clone()) { queue.push_back(parent.clone()); }
        }
        order.push((name, index));
    }
    if defer_hicolor && order.len() < MAX_CHAIN_LEN && visited.insert("hicolor".to_owned()) {
        order.push(("hicolor".to_owned(), cache.get_or_load("hicolor", icon_dirs)));
    }
    order
}

fn lookup_in_theme(index: &ThemeIndex, stem: &str, size: u32, scale: u32) -> Option<PathBuf> {
    if index.theme_roots.is_empty() || index.directories.is_empty() { return None; }
    // Both file names are built once per lookup, not once per directory and root probed.
    let files = [[stem, ".png"].concat(), [stem, ".svg"].concat()];
    let check_dir = |dir: &ThemeDir| -> Option<PathBuf> {
        for root in &index.theme_roots {
            let base = root.join(&dir.rel_path);
            for file in &files {
                let candidate = base.join(file);
                if candidate.is_file() { return Some(candidate); }
            }
        }
        None
    };
    for dir in &index.directories {
        if dir.matches_size(size, scale) && let Some(found) = check_dir(dir) { return Some(found); }
    }
    let mut ranked: Vec<usize> = (0..index.directories.len()).collect();
    // The trailing index `i` makes every key unique, so an unstable sort is exact.
    ranked.sort_unstable_by_key(|&i| {
        let d = &index.directories[i];
        (d.size_distance(size, scale), !d.covers(size, scale), d.scale != scale, i)
    });
    ranked.into_iter().find_map(|i| check_dir(&index.directories[i]))
}

fn strip_icon_extension(name: &str) -> &str {
    for ext in [".png", ".svg", ".xpm"] {
        if name.len() > ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

/// Resolves the first matching icon file from `names` using the Freedesktop Icon Theme
/// Specification across `icon_dirs` and `pixmap_dirs`.
pub(crate) fn find_icon_in_dirs(
    names: &[&str], theme: Option<&str>, size: u32, scale: u32, icon_dirs: &[PathBuf], pixmap_dirs: &[PathBuf], cache: &ThemeCache,
) -> Option<PathBuf> {
    let detected = if theme.is_none() { detect_desktop_theme() } else { None };
    let start = theme.map(str::trim).filter(|s| !s.is_empty()).or(detected.as_deref()).unwrap_or("Adwaita");
    let chain = theme_chain(start, icon_dirs, cache);
    let scale = scale.max(1);
    for raw in names {
        let raw = raw.trim();
        if raw.is_empty() { continue; }
        let as_path = Path::new(raw);
        if as_path.is_absolute() {
            if as_path.is_file() { return Some(as_path.to_path_buf()); }
            continue;
        }
        let stem = strip_icon_extension(raw);
        if !is_safe_theme_name(stem) { continue; }
        for (_, index) in &chain {
            if let Some(found) = lookup_in_theme(index, stem, size, scale) { return Some(found); }
        }
        for dir in pixmap_dirs {
            for ext in ["png", "svg"] {
                let candidate = dir.join(format!("{stem}.{ext}"));
                if candidate.is_file() { return Some(candidate); }
            }
        }
    }
    None
}

/// The `Icon=` key of the `[Desktop Entry]` group.
pub(crate) fn icon_name(entry: &str) -> Option<&str> {
    let mut group = "";
    for line in entry.lines().map(str::trim) {
        if line.starts_with('[') { group = line; continue; }
        if group != "[Desktop Entry]" { continue; }
        if let Some((key, value)) = line.split_once('=') && key.trim() == "Icon" {
            return Some(value.trim()).filter(|v| !v.is_empty());
        }
    }
    None
}

/// Resolves a `.desktop` entry's `Icon=` in `data_dirs` (uses `hicolor` when no theme is given).
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn icon_file(entry: &Path, px: u32, data_dirs: &[PathBuf]) -> Option<PathBuf> {
    icon_file_scaled(entry, px, 1, Some("hicolor"), data_dirs, None)
}

/// Resolves a `.desktop` entry's `Icon=` through the full theme chain in `data_dirs`.
pub(crate) fn icon_file_scaled(
    entry: &Path, nominal_px: u32, scale: u32, theme: Option<&str>, data_dirs: &[PathBuf], home: Option<&Path>,
) -> Option<PathBuf> {
    let text = read_bounded_text(entry)?;
    let name = icon_name(&text)?;
    let icon_dirs = icon_dirs_from(data_dirs, home);
    let pixmap_dirs = pixmap_dirs_from(data_dirs);
    find_icon_in_dirs(&[name], theme, nominal_px, scale, &icon_dirs, &pixmap_dirs, global_cache())
}

/// Decodes a resolved icon file (PNG/raster or SVG at `raster_px`), distinguishing missing
/// files (`not_found: true`) from corrupt/unreadable/oversized files (`not_found: false`).
pub(crate) fn decode_icon_file(file: &Path, raster_px: u32) -> Result<IconRaster, DecodeFailure> {
    let bytes = read_bounded_bytes(file, MAX_ICON_FILE_BYTES)?;
    if has_svg_extension(file) || is_svg(&bytes) {
        let (w, h, intrinsic, rgba) = svg_rgba_with_size(&bytes, raster_px).map_err(DecodeFailure::from)?;
        return Ok((w, h, Some(intrinsic), rgba));
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if let Some(err) = crate::decode::disabled_codec_error(&bytes) {
        return Err(path_error(file, &err));
    }
    #[cfg(any(
        feature = "png",
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
        )
    ))]
    {
        let mut reader = crate::image_crate::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format().map_err(|e| path_error(file, &e))?;
        let mut limits = crate::image_crate::Limits::default();
        limits.max_image_width = Some(MAX_ICON_SIDE);
        limits.max_image_height = Some(MAX_ICON_SIDE);
        limits.max_alloc = Some(MAX_ICON_FILE_BYTES);
        reader.limits(limits);
        let img = reader.decode().map_err(|e| path_error(file, &e))?.into_rgba8();
        if img.width() > MAX_ICON_SIDE || img.height() > MAX_ICON_SIDE {
            return Err(too_large_icon(file));
        }
        Ok((img.width(), img.height(), None, img.into_raw()))
    }
    #[cfg(not(any(
        feature = "png",
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
        )
    )))]
    {
        let _ = raster_px;
        Err(path_error(file, &"unsupported image format (no raster image codecs enabled)"))
    }
}

pub(crate) fn themed_icon_rgba_in(
    names: &[&str], theme: Option<&str>, px: u32, scale: u32, data_dirs: &[PathBuf], home: Option<&Path>,
) -> Result<Option<(u32, u32, Vec<u8>)>, ImageError> {
    if px == 0 || px > 1024 { return Err(ImageError("themed icon size must be 1..=1024 pixels".into())); }
    if scale == 0 { return Err(ImageError("themed icon scale must be at least 1".into())); }
    let icon_dirs = icon_dirs_from(data_dirs, home);
    let pixmap_dirs = pixmap_dirs_from(data_dirs);
    let Some(file) = find_icon_in_dirs(names, theme, px, scale, &icon_dirs, &pixmap_dirs, global_cache()) else { return Ok(None); };
    let (w, h, _, rgba) = decode_icon_file(&file, px.saturating_mul(scale).clamp(1, 1024)).map_err(|f| f.error)?;
    Ok(Some((w, h, rgba)))
}

pub(crate) fn decode_themed_icon_in(
    names: &[String], theme: Option<&str>, nominal_px: u32, scale: u32, raster_px: u32, data_dirs: &[PathBuf], home: Option<&Path>,
) -> Result<Decoded, DecodeFailure> {
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let icon_dirs = icon_dirs_from(data_dirs, home);
    let pixmap_dirs = pixmap_dirs_from(data_dirs);
    let Some(file) = find_icon_in_dirs(&name_refs, theme, nominal_px, scale, &icon_dirs, &pixmap_dirs, global_cache()) else {
        let label = if name_refs.is_empty() { "<empty>".to_owned() } else { name_refs.join(", ") };
        return Err(DecodeFailure::not_found(format!("no themed icon for {label}")));
    };
    let (w, h, intrinsic, rgba) = decode_icon_file(&file, raster_px)?;
    match intrinsic {
        Some(size) => mip_chain_with_intrinsic(w, h, &rgba, Some(size)).map_err(DecodeFailure::from),
        None => mip_chain(w, h, &rgba).map_err(DecodeFailure::from),
    }
}

/// `<path>: <e>` as a decode failure, built out of line since only failed loads reach it.
#[cold]
#[inline(never)]
fn path_error(path: &Path, e: &dyn std::fmt::Display) -> DecodeFailure {
    DecodeFailure::from(ImageError(format!("{}: {e}", path.display())))
}

/// `<path> is too large for an icon` as a decode failure.
#[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")))), allow(dead_code))]
#[cold]
#[inline(never)]
fn too_large_icon(path: &Path) -> DecodeFailure {
    DecodeFailure::from(ImageError(format!("{} is too large for an icon", path.display())))
}

fn read_bounded_bytes(path: &Path, max_bytes: u64) -> Result<Vec<u8>, DecodeFailure> {
    let map_io = |e: std::io::Error| {
        let msg = format!("{}: {e}", path.display());
        if e.kind() == std::io::ErrorKind::NotFound { DecodeFailure::not_found(msg) } else { DecodeFailure::from(ImageError(msg)) }
    };
    let meta = std::fs::metadata(path).map_err(map_io)?;
    if !meta.is_file() { return Err(DecodeFailure::from(ImageError(format!("{}: not a regular file", path.display())))); }
    if meta.len() > max_bytes { return Err(too_large_icon(path)); }
    let file = std::fs::File::open(path).map_err(map_io)?;
    let handle_meta = file.metadata().map_err(map_io)?;
    if !handle_meta.is_file() { return Err(DecodeFailure::from(ImageError(format!("{}: not a regular file", path.display())))); }
    let cap = handle_meta.len().min(max_bytes) as usize;
    let mut out = Vec::with_capacity(cap.min(64 * 1024));
    file.take(max_bytes + 1).read_to_end(&mut out).map_err(map_io)?;
    if out.len() as u64 > max_bytes { return Err(too_large_icon(path)); }
    Ok(out)
}

fn read_bounded_text(path: &Path) -> Option<String> { String::from_utf8(read_bounded_bytes(path, MAX_TEXT_FILE_BYTES).ok()?).ok() }
