//! Discovering the platform's font files for [`system_font_files`], reusing the in-process
//! fontconfig catalog on Linux and the BSDs before walking font directories.

/// Font files whose lowercase name, without spaces and dots, contains one of `fragments`,
/// ordered by the first fragment they match, then by path. The platform's font files are
/// discovered once per process (reusing fontconfig's in-process catalog on Linux and the BSDs).
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub fn system_font_files(_: &[&str]) -> Vec<std::path::PathBuf> { Vec::new() }

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn system_font_files(fragments: &[&str]) -> Vec<std::path::PathBuf> {
    static FILES: std::sync::OnceLock<Vec<(String, std::path::PathBuf)>> = std::sync::OnceLock::new();
    let mut files: Vec<_> = FILES
        .get_or_init(load_font_files)
        .iter()
        .filter_map(|(name, path)| Some((fragments.iter().position(|fragment| name.contains(fragment))?, path)))
        .collect();
    // Every path is distinct (`load_font_files` dedups them), so no two entries compare equal
    // and the unstable sort's order is the stable one's, without its merge scratch.
    rune_core::sort::small_sort_unstable_by(&mut files, |a, b| a < b);
    files.into_iter().map(|(_, path)| path.clone()).collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn load_font_files() -> Vec<(String, std::path::PathBuf)> {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    let catalog = super::fontconfig::all_files();
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    let catalog = None;
    resolve_font_files(catalog, walk_font_dirs)
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_font_files(
    catalog: Option<Vec<std::path::PathBuf>>,
    fallback: impl FnOnce() -> Vec<(String, std::path::PathBuf)>,
) -> Vec<(String, std::path::PathBuf)> {
    let Some(paths) = catalog else {
        return fallback();
    };
    let mut seen = rune_core::fx::FxHashSet::default();
    let mut found = Vec::with_capacity(paths.len());
    for path in paths {
        if let Some(name) = font_file_name(&path) && seen.insert(path.clone()) {
            found.push((name, path));
        }
    }
    if found.is_empty() {
        return fallback();
    }
    rune_core::sort::small_sort_unstable_by(&mut found, |a, b| a.1 < b.1);
    found
}

#[cfg(not(target_arch = "wasm32"))]
fn walk_font_dirs() -> Vec<(String, std::path::PathBuf)> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(Into::into));
        // Fonts macOS installs as assets, PingFang among them since macOS 11.
        if let Ok(assets) = std::fs::read_dir("/System/Library/AssetsV2") {
            dirs.extend(
                assets
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("com_apple_MobileAsset_Font"))
                    .map(|entry| entry.path()),
            );
        }
    } else if cfg!(target_os = "ios") {
        dirs.push("/System/Library/Fonts".into());
    } else if cfg!(target_os = "android") {
        dirs.extend(["/system/fonts", "/product/fonts", "/system_ext/fonts"].map(Into::into));
    } else if cfg!(windows) {
        let root = std::env::var_os("WINDIR").map_or_else(|| "C:\\Windows".into(), std::path::PathBuf::from);
        dirs.push(root.join("Fonts"));
    } else {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        dirs.extend(data_home.map(|d| d.join("fonts")));
        dirs.extend(home.map(|h| h.join(".fonts")));
        let data_dirs = rune_core::env::var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs.extend(data_dirs.split(':').filter(|d| !d.is_empty()).map(|d| std::path::Path::new(d).join("fonts")));
    }
    let mut found: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut seen = rune_core::fx::FxHashSet::default();
    let mut stack = dirs;
    let mut visited = rune_core::fx::FxHashSet::default();
    while let Some(dir) = stack.pop() {
        if visited.len() > 4096 || !visited.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = match entry.file_type() {
                Ok(ft) if ft.is_dir() => true,
                Ok(ft) if ft.is_symlink() => path.is_dir(),
                Ok(_) => false,
                Err(_) => path.is_dir(),
            };
            if is_dir {
                stack.push(path);
                continue;
            }
            if let Some(name) = font_file_name(&path) && seen.insert(path.clone()) {
                found.push((name, path));
            }
        }
    }
    // Fontconfig knows fonts outside these directories, such as NixOS's store paths.
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    if let Ok(out) = std::process::Command::new("fc-list").arg("--format=%{file}\n").output() {
        for path in String::from_utf8_lossy(&out.stdout).lines().map(std::path::PathBuf::from) {
            if let Some(name) = font_file_name(&path) && seen.insert(path.clone()) {
                found.push((name, path));
            }
        }
    }
    found
}

/// `path`'s file name, lowercase without spaces and dots, when it's a font file Rune loads.
#[cfg(not(target_arch = "wasm32"))]
pub fn font_file_name(path: &std::path::Path) -> Option<String> {
    let raw = path.file_name()?.to_string_lossy();
    let bytes = raw.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    let ext = &bytes[bytes.len() - 4..];
    if ![b".ttf", b".otf", b".ttc", b".otc"]
        .iter()
        .any(|wanted| ext.eq_ignore_ascii_case(*wanted))
    {
        return None;
    }
    if raw.is_ascii() {
        let mut out = String::with_capacity(raw.len());
        for b in raw.bytes() {
            if b != b' ' && b != b'.' {
                out.push(b.to_ascii_lowercase() as char);
            }
        }
        Some(out)
    } else {
        Some(raw.to_lowercase().replace([' ', '.'], ""))
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::path::PathBuf;

    use super::resolve_font_files;

    #[test]
    fn resolve_font_files_filters_dedups_and_sorts_without_fallback() {
        let mut fallback_called = false;
        let resolved = resolve_font_files(
            Some(vec![
                PathBuf::from("/fonts/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/fonts/ignored.otb"),
                PathBuf::from("/fonts/ignored.woff2"),
                PathBuf::from("/fonts/ignored.pfb"),
                PathBuf::from("/fonts/noext"),
                PathBuf::from("/fonts/DejaVu Sans.TTF"),
                PathBuf::from("/fonts/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/fonts/Alpha.otf"),
                PathBuf::from("/fonts/Beta.OTC"),
            ]),
            || {
                fallback_called = true;
                vec![(String::from("fallbackttf"), PathBuf::from("/fallback.ttf"))]
            },
        );
        assert!(!fallback_called);
        assert_eq!(
            resolved,
            vec![
                (String::from("alphaotf"), PathBuf::from("/fonts/Alpha.otf")),
                (String::from("betaotc"), PathBuf::from("/fonts/Beta.OTC")),
                (String::from("dejavusansttf"), PathBuf::from("/fonts/DejaVu Sans.TTF")),
                (
                    String::from("notosanscjk-regularttc"),
                    PathBuf::from("/fonts/NotoSansCJK-Regular.ttc"),
                ),
            ],
        );
    }

    #[test]
    fn resolve_font_files_falls_back_on_none_or_empty_catalog() {
        let sentinel = || vec![(String::from("fallbackttf"), PathBuf::from("/fallback.ttf"))];
        assert_eq!(resolve_font_files(None, sentinel), sentinel());
        assert_eq!(resolve_font_files(Some(Vec::new()), sentinel), sentinel());
        assert_eq!(
            resolve_font_files(
                Some(vec![PathBuf::from("/fonts/only.woff"), PathBuf::from("/fonts/a.pcf")]),
                sentinel,
            ),
            sentinel(),
        );
    }
}
