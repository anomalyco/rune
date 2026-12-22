//! Shared pure-Rust XCursor theme parser and bounded LRU cache for Wayland and X11.
//!
//! Resolves `XCURSOR_SIZE`, `XCURSOR_THEME`, `XCURSOR_PATH`, `HOME`, `XDG_DATA_HOME`,
//! `XDG_DATA_DIRS`, `XDG_CONFIG_HOME` (`gtk-4.0/settings.ini`, `gtk-3.0/settings.ini`,
//! `kcminputrc`), `index.theme` `Inherits=` chains, and existing theme cursor directories once via
//! `OnceLock`, and caches parsed cursor bitmaps within a bounded entry/byte budget so frame-loop
//! cursor switches perform zero environment lookups and zero filesystem I/O after first load.
//! Registers process-global trim and rest hooks when the cache initializes so soft trims keep the
//! most recent entries within a smaller budget and idle rest releases decoded bitmaps and map
//! capacity.

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::{FxHashMap, hash_usable_cap};

use crate::cursor::CursorIcon;

/// Maximum XCursor file size read from disk (8 MiB) to guard against corrupt/oversized files.
const MAX_XCURSOR_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum metadata/config file size read from disk (64 KiB) for `index.theme`, `settings.ini`,
/// and `kcminputrc`.
const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024;
/// Maximum number of unique themes expanded via `index.theme` `Inherits=` entries.
const MAX_INHERITED_THEMES: usize = 16;
/// Default `XDG_DATA_DIRS` search list per the XDG Base Directory Specification.
const DEFAULT_XDG_DATA_DIRS: &str = "/usr/local/share:/usr/share";
/// Maximum cached `(icon, target_size)` entries retained in process memory.
const MAX_CACHE_ENTRIES: usize = 64;
/// Maximum total decoded ARGB bitmap bytes retained across cached entries (16 MiB).
const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum cached `(icon, target_size)` entries retained after a soft global trim hook.
const TRIM_CACHE_ENTRIES: usize = 8;
/// Maximum total decoded ARGB bitmap bytes retained after a soft global trim hook (1 MiB).
const TRIM_CACHE_BYTES: usize = 1024 * 1024;

/// Parsed XCursor image frame (premultiplied little-endian ARGB8888 as stored on disk).
pub(crate) struct XCursorImage {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) xhot: i32,
    pub(crate) yhot: i32,
    pub(crate) argb: Vec<u8>,
}

struct XCursorConfig {
    base_size: u32,
    cursor_dirs: Vec<PathBuf>,
}

#[inline]
fn entry_bytes(value: &Option<Arc<XCursorImage>>) -> usize {
    value.as_ref().map_or(0, |img| img.argb.len())
}

struct CachedXCursor {
    value: Option<Arc<XCursorImage>>,
    last_used: u64,
}

pub(crate) struct BoundedXCursorCache {
    entries: FxHashMap<(CursorIcon, u32), CachedXCursor>,
    tick: u64,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl BoundedXCursorCache {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: FxHashMap::default(),
            tick: 0,
            total_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes,
        }
    }

    pub(crate) fn get(&mut self, key: &(CursorIcon, u32)) -> Option<&Option<Arc<XCursorImage>>> {
        let entry = self.entries.get_mut(key)?;
        self.tick += 1;
        entry.last_used = self.tick;
        Some(&entry.value)
    }

    /// Inserts or replaces `key` with `value`, evicting least-recently-used entries to stay within
    /// `max_entries` and `max_bytes`, and returning displaced bitmaps so callers can drop them
    /// outside a mutex.
    pub(crate) fn insert(
        &mut self,
        key: (CursorIcon, u32),
        value: Option<Arc<XCursorImage>>,
    ) -> Vec<Arc<XCursorImage>> {
        let mut evicted = Vec::new();
        let new_bytes = entry_bytes(&value);
        if new_bytes > self.max_bytes {
            return evicted;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&prev.value));
            if let Some(img) = prev.value {
                evicted.push(img);
            }
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(new_bytes) > self.max_bytes)
        {
            if let Some(Some(img)) = self.evict_lru() {
                evicted.push(img);
            }
        }
        self.tick += 1;
        self.total_bytes += new_bytes;
        self.entries.insert(key, CachedXCursor { value, last_used: self.tick });
        evicted
    }

    /// Evicts least-recently-used entries until `total_bytes <= max_bytes` and
    /// `entries.len() <= max_entries`, shrinking oversized map storage with [`hash_usable_cap`]
    /// hysteresis and returning evicted bitmaps so callers can drop them outside a mutex.
    pub(crate) fn trim_to(
        &mut self,
        max_bytes: usize,
        max_entries: usize,
    ) -> Vec<Arc<XCursorImage>> {
        if max_entries == 0 {
            return self.clear();
        }
        let mut evicted = Vec::new();
        while !self.entries.is_empty()
            && (self.entries.len() > max_entries || self.total_bytes > max_bytes)
        {
            if let Some(Some(img)) = self.evict_lru() {
                evicted.push(img);
            }
        }
        let len = self.entries.len();
        if len == 0 {
            if self.entries.capacity() > 0 {
                self.entries = FxHashMap::default();
            }
        } else if self.entries.capacity() > hash_usable_cap(len) {
            self.entries.shrink_to(len);
        }
        evicted
    }

    /// Clears all cached entries, resets tracked bytes and map capacity to zero, and returns
    /// evicted bitmaps so callers can drop them outside a mutex.
    pub(crate) fn clear(&mut self) -> Vec<Arc<XCursorImage>> {
        let drained = self.take_entries();
        if drained.is_empty() {
            return Vec::new();
        }
        drained.into_values().filter_map(|entry| entry.value).collect()
    }

    fn take_entries(&mut self) -> FxHashMap<(CursorIcon, u32), CachedXCursor> {
        self.total_bytes = 0;
        std::mem::take(&mut self.entries)
    }

    fn evict_lru(&mut self) -> Option<Option<Arc<XCursorImage>>> {
        let oldest = *self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)?
            .0;
        let removed = self.entries.remove(&oldest)?;
        self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&removed.value));
        Some(removed.value)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.entries.capacity()
    }
}

static CONFIG: OnceLock<XCursorConfig> = OnceLock::new();
static CACHE: OnceLock<Mutex<BoundedXCursorCache>> = OnceLock::new();

fn config() -> &'static XCursorConfig {
    CONFIG.get_or_init(|| {
        let xcursor_size = rune_core::env::var("XCURSOR_SIZE");
        let xcursor_theme = rune_core::env::var("XCURSOR_THEME");
        let xcursor_path = rune_core::env::var("XCURSOR_PATH");
        let home = rune_core::env::var("HOME");
        let xdg_data_home = rune_core::env::var("XDG_DATA_HOME");
        let xdg_data_dirs = rune_core::env::var("XDG_DATA_DIRS");
        let xdg_config_home = rune_core::env::var("XDG_CONFIG_HOME");
        resolve_config_with(
            xcursor_size.as_deref(),
            xcursor_theme.as_deref(),
            xcursor_path.as_deref(),
            home.as_deref(),
            xdg_data_home.as_deref(),
            xdg_data_dirs.as_deref(),
            xdg_config_home.as_deref(),
        )
    })
}

fn resolve_config_with(
    xcursor_size: Option<&str>,
    xcursor_theme: Option<&str>,
    xcursor_path: Option<&str>,
    home: Option<&str>,
    xdg_data_home: Option<&str>,
    xdg_data_dirs: Option<&str>,
    xdg_config_home: Option<&str>,
) -> XCursorConfig {
    let base_size = xcursor_size
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(24);
    let roots = search_roots(xcursor_path, home, xdg_data_home, xdg_data_dirs);
    let home_path = home.filter(|s| !s.is_empty()).map(Path::new);

    let mut seeds = Vec::new();
    if let Some(theme) = xcursor_theme.map(str::trim).filter(|s| is_valid_theme_name(s)) {
        seeds.push(theme.to_owned());
    } else if let Some(cfg_home) = xdg_dir(xdg_config_home, home_path, ".config") {
        seeds.extend(config_themes(&cfg_home));
    }
    for fallback in ["default", "Adwaita", "DMZ-White"] {
        seeds.push(String::from(fallback));
    }

    let themes = resolve_theme_order(&seeds, &roots);
    let cursor_dirs = resolve_cursor_dirs(&themes, &roots);
    XCursorConfig { base_size, cursor_dirs }
}

fn is_valid_theme_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn xdg_dir(override_var: Option<&str>, home: Option<&Path>, fallback_rel: &str) -> Option<PathBuf> {
    if let Some(raw) = override_var.filter(|s| !s.is_empty()) {
        let path = Path::new(raw);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
    }
    home.map(|h| h.join(fallback_rel))
}

fn push_unique(roots: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, path: PathBuf) {
    if seen.insert(path.clone()) {
        roots.push(path);
    }
}

fn search_roots(
    xcursor_path: Option<&str>,
    home: Option<&str>,
    xdg_data_home: Option<&str>,
    xdg_data_dirs: Option<&str>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Some(path) = xcursor_path {
        for entry in path.split(':').filter(|s| !s.is_empty()) {
            push_unique(&mut roots, &mut seen, PathBuf::from(entry));
        }
        if !roots.is_empty() {
            return roots;
        }
    }

    let home_path = home.filter(|s| !s.is_empty()).map(Path::new);
    if let Some(h) = home_path {
        push_unique(&mut roots, &mut seen, h.join(".icons"));
    }
    if let Some(data_home) = xdg_dir(xdg_data_home, home_path, ".local/share") {
        push_unique(&mut roots, &mut seen, data_home.join("icons"));
        push_unique(&mut roots, &mut seen, data_home.join("pixmaps"));
    }
    let data_dirs = xdg_data_dirs.filter(|s| !s.is_empty()).unwrap_or(DEFAULT_XDG_DATA_DIRS);
    for entry in data_dirs.split(':').filter(|s| !s.is_empty()) {
        let dir = Path::new(entry);
        if dir.is_absolute() {
            push_unique(&mut roots, &mut seen, dir.join("icons"));
            push_unique(&mut roots, &mut seen, dir.join("pixmaps"));
        }
    }
    roots
}

fn unquote_ini_value(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if let Some((quote, rest)) = trimmed
        .strip_prefix('"')
        .map(|r| ('"', r))
        .or_else(|| trimmed.strip_prefix('\'').map(|r| ('\'', r)))
    {
        let (inner, after) = rest.split_once(quote)?;
        let trailing = after.trim_start();
        if !trailing.is_empty() && !trailing.starts_with(['#', ';']) {
            return None;
        }
        return Some(inner.trim());
    }
    let without_comment = trimmed.split_once(['#', ';']).map_or(trimmed, |(v, _)| v).trim();
    if without_comment.ends_with(['"', '\'']) {
        return None;
    }
    Some(without_comment)
}

fn parse_ini_value<'a>(
    contents: &'a str,
    target_section: &str,
    target_key: &str,
) -> Option<&'a str> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut in_section = false;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_section = section.trim().eq_ignore_ascii_case(target_section);
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(target_key) {
            return Some(v.trim());
        }
    }
    None
}

fn parse_ini_theme(contents: &str, section: &str, key: &str) -> Option<String> {
    let val = unquote_ini_value(parse_ini_value(contents, section, key)?)?;
    is_valid_theme_name(val).then(|| val.to_owned())
}

fn parse_index_theme_inherits(contents: &str) -> Vec<String> {
    let Some(val) = parse_ini_value(contents, "Icon Theme", "Inherits").and_then(unquote_ini_value)
    else {
        return Vec::new();
    };
    val.split(',')
        .map(str::trim)
        .filter(|name| is_valid_theme_name(name))
        .map(str::to_owned)
        .collect()
}

fn config_themes(config_home: &Path) -> Vec<String> {
    const SOURCES: [(&str, &str, &str); 3] = [
        ("gtk-4.0/settings.ini", "Settings", "gtk-cursor-theme-name"),
        ("gtk-3.0/settings.ini", "Settings", "gtk-cursor-theme-name"),
        ("kcminputrc", "Mouse", "cursorTheme"),
    ];
    let mut themes = Vec::new();
    for (rel_path, section, key) in SOURCES {
        if let Some(contents) = read_bounded_text_file(&config_home.join(rel_path))
            && let Some(theme) = parse_ini_theme(&contents, section, key)
            && !themes.contains(&theme)
        {
            themes.push(theme);
        }
    }
    themes
}

fn resolve_theme_order(seeds: &[String], roots: &[PathBuf]) -> Vec<String> {
    let mut ordered = Vec::new();
    let mut visited = HashSet::new();
    let mut inherited_count = 0usize;
    let mut queue = VecDeque::new();

    for seed in seeds {
        if !is_valid_theme_name(seed) || !visited.insert(seed.clone()) {
            continue;
        }
        queue.push_back(seed.clone());
        while let Some(theme) = queue.pop_front() {
            for root in roots {
                if inherited_count >= MAX_INHERITED_THEMES {
                    break;
                }
                let index_path = root.join(&theme).join("index.theme");
                let Some(contents) = read_bounded_text_file(&index_path) else {
                    continue;
                };
                for parent in parse_index_theme_inherits(&contents) {
                    if inherited_count >= MAX_INHERITED_THEMES {
                        break;
                    }
                    if visited.insert(parent.clone()) {
                        inherited_count += 1;
                        queue.push_back(parent);
                    }
                }
            }
            ordered.push(theme);
        }
    }
    ordered
}

fn resolve_cursor_dirs(themes: &[String], roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut cursor_dirs = Vec::new();
    let mut seen = HashSet::new();
    for theme in themes {
        for root in roots {
            let candidate = root.join(theme).join("cursors");
            if candidate.is_dir() && seen.insert(candidate.clone()) {
                cursor_dirs.push(candidate);
            }
        }
    }
    cursor_dirs
}

/// Candidate XCursor filenames for a [`CursorIcon`] (CSS name + common legacy aliases).
pub(crate) fn xcursor_names(icon: CursorIcon) -> [&'static str; 3] {
    match icon {
        CursorIcon::Default => ["default", "left_ptr", "arrow"],
        CursorIcon::Pointer => ["pointer", "hand2", "hand1"],
        CursorIcon::Text => ["text", "xterm", "ibeam"],
        CursorIcon::Wait => ["wait", "watch", "left_ptr"],
        CursorIcon::Progress => ["progress", "left_ptr_watch", "watch"],
        CursorIcon::Crosshair => ["crosshair", "cross", "tcross"],
        CursorIcon::Move => ["move", "fleur", "left_ptr"],
        CursorIcon::Grab => ["grab", "openhand", "hand2"],
        CursorIcon::Grabbing => ["grabbing", "closedhand", "fleur"],
        CursorIcon::NotAllowed | CursorIcon::NoDrop => ["not-allowed", "no-drop", "crossed_circle"],
        CursorIcon::EwResize | CursorIcon::ColResize => {
            ["ew-resize", "col-resize", "sb_h_double_arrow"]
        }
        CursorIcon::NsResize | CursorIcon::RowResize => {
            ["ns-resize", "row-resize", "sb_v_double_arrow"]
        }
        CursorIcon::NwseResize | CursorIcon::NwResize | CursorIcon::SeResize => {
            ["nwse-resize", "nw-resize", "top_left_corner"]
        }
        CursorIcon::NeswResize | CursorIcon::NeResize | CursorIcon::SwResize => {
            ["nesw-resize", "ne-resize", "top_right_corner"]
        }
        CursorIcon::NResize => ["n-resize", "top_side", "sb_v_double_arrow"],
        CursorIcon::SResize => ["s-resize", "bottom_side", "sb_v_double_arrow"],
        CursorIcon::EResize => ["e-resize", "right_side", "sb_h_double_arrow"],
        CursorIcon::WResize => ["w-resize", "left_side", "sb_h_double_arrow"],
        _ => [icon.name(), "default", "left_ptr"],
    }
}

/// Parses an XCursor binary file and picks the image chunk closest to `target_size`.
pub(crate) fn parse_xcursor(bytes: &[u8], target_size: u32) -> Option<XCursorImage> {
    const IMAGE_TYPE: u32 = 0xfffd_0002;
    if bytes.len() < 16 || &bytes[0..4] != b"Xcur" {
        return None;
    }
    let header_len = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    let ntoc = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    if header_len < 16 || header_len.saturating_add(ntoc.saturating_mul(12)) > bytes.len() {
        return None;
    }

    let mut best_pos = None;
    let mut best_diff = u32::MAX;
    for i in 0..ntoc {
        let off = header_len + i * 12;
        let kind = u32::from_le_bytes(bytes[off..off + 4].try_into().ok()?);
        if kind != IMAGE_TYPE {
            continue;
        }
        let subtype = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().ok()?);
        let pos = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().ok()?) as usize;
        let diff = subtype.abs_diff(target_size);
        if diff < best_diff {
            best_diff = diff;
            best_pos = Some(pos);
        }
    }

    let pos = best_pos?;
    if pos.checked_add(36)? > bytes.len() {
        return None;
    }
    let w = u32::from_le_bytes(bytes[pos + 16..pos + 20].try_into().ok()?);
    let h = u32::from_le_bytes(bytes[pos + 20..pos + 24].try_into().ok()?);
    let xhot = u32::from_le_bytes(bytes[pos + 24..pos + 28].try_into().ok()?);
    let yhot = u32::from_le_bytes(bytes[pos + 28..pos + 32].try_into().ok()?);
    if w == 0 || h == 0 || w > 1024 || h > 1024 || xhot >= w || yhot >= h {
        return None;
    }
    let pixel_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let pixel_start = pos + 36;
    let pixel_end = pixel_start.checked_add(pixel_bytes)?;
    if pixel_end > bytes.len() {
        return None;
    }
    Some(XCursorImage {
        width: w as i32,
        height: h as i32,
        xhot: xhot as i32,
        yhot: yhot as i32,
        argb: bytes[pixel_start..pixel_end].to_vec(),
    })
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if (bytes.len() as u64) > max_bytes {
        return None;
    }
    Some(bytes)
}

fn read_bounded_text_file(path: &Path) -> Option<String> {
    let bytes = read_bounded_file(path, MAX_CONFIG_FILE_BYTES)?;
    Some(
        String::from_utf8(bytes)
            .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()),
    )
}

fn cache() -> &'static Mutex<BoundedXCursorCache> {
    CACHE.get_or_init(|| {
        rune_core::rest_hooks::register_global_trim_hook(trim_global_cache);
        rune_core::rest_hooks::register_global_rest_hook(clear_global_cache);
        Mutex::new(BoundedXCursorCache::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES))
    })
}

fn trim_global_cache() {
    let Some(cache) = CACHE.get() else {
        return;
    };
    let evicted = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .trim_to(TRIM_CACHE_BYTES, TRIM_CACHE_ENTRIES);
    drop(evicted);
}

fn clear_global_cache() {
    let Some(cache) = CACHE.get() else {
        return;
    };
    let dropped = cache.lock().unwrap_or_else(|e| e.into_inner()).take_entries();
    drop(dropped);
}

/// Loads (and caches per `(icon, target_size)`) a themed XCursor bitmap at `scale`.
pub(crate) fn load_xcursor_icon(icon: CursorIcon, scale: i32) -> Option<Arc<XCursorImage>> {
    let cfg = config();
    let target = cfg.base_size.saturating_mul(scale.max(1) as u32);
    let cache = cache();
    let cached = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(icon, target))
        .cloned();
    if let Some(hit) = cached {
        return hit;
    }

    let loaded = load_uncached(cfg, icon, target).map(Arc::new);
    let evicted = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((icon, target), loaded.clone());
    drop(evicted);
    loaded
}

fn load_uncached(cfg: &XCursorConfig, icon: CursorIcon, target: u32) -> Option<XCursorImage> {
    let names = xcursor_names(icon);
    for cursors_dir in &cfg.cursor_dirs {
        for name in names {
            if let Some(bytes) = read_bounded_file(&cursors_dir.join(name), MAX_XCURSOR_FILE_BYTES)
                && let Some(img) = parse_xcursor(&bytes, target)
            {
                return Some(img);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("rune-xcursor-test-{label}-{}-{id}", std::process::id()));
            if fs::remove_dir_all(&path).is_err() {}
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, contents: impl AsRef<[u8]>) {
            let full = self.0.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, contents).unwrap();
        }

        fn mkdir(&self, rel: &str) -> PathBuf {
            let full = self.0.join(rel);
            fs::create_dir_all(&full).unwrap();
            full
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if fs::remove_dir_all(&self.0).is_err() {}
        }
    }

    fn pb(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn search_roots_honors_xdg_defaults_and_dedups() {
        let roots = search_roots(None, Some("/home/u"), None, None);
        assert_eq!(
            roots,
            vec![
                pb("/home/u/.icons"),
                pb("/home/u/.local/share/icons"),
                pb("/home/u/.local/share/pixmaps"),
                pb("/usr/local/share/icons"),
                pb("/usr/local/share/pixmaps"),
                pb("/usr/share/icons"),
                pb("/usr/share/pixmaps"),
            ]
        );

        let custom = search_roots(
            Some(""),
            Some("/home/u"),
            Some("/xdg/data"),
            Some("/opt/share:relative/dir::/usr/share:/opt/share/"),
        );
        assert_eq!(
            custom,
            vec![
                pb("/home/u/.icons"),
                pb("/xdg/data/icons"),
                pb("/xdg/data/pixmaps"),
                pb("/opt/share/icons"),
                pb("/opt/share/pixmaps"),
                pb("/usr/share/icons"),
                pb("/usr/share/pixmaps"),
            ]
        );

        // Relative or empty XDG_DATA_HOME falls back to $HOME/.local/share; empty HOME is skipped.
        let rel_home = search_roots(None, Some("/home/u"), Some("rel/data"), Some(""));
        assert_eq!(rel_home[1], pb("/home/u/.local/share/icons"));
        assert_eq!(rel_home[3], pb("/usr/local/share/icons"));

        let no_home = search_roots(None, Some(""), Some("/srv/data"), Some("/usr/share"));
        assert_eq!(
            no_home,
            vec![
                pb("/srv/data/icons"),
                pb("/srv/data/pixmaps"),
                pb("/usr/share/icons"),
                pb("/usr/share/pixmaps"),
            ]
        );
    }

    #[test]
    fn search_roots_preserves_xcursor_path_override() {
        let roots = search_roots(
            Some("/custom/a::./rel:~/icons:/custom/a"),
            Some("/home/u"),
            Some("/xdg/data"),
            Some("/usr/share"),
        );
        assert_eq!(roots, vec![pb("/custom/a"), pb("./rel"), pb("~/icons")]);

        // Colon-only XCURSOR_PATH is empty and falls back to XDG defaults.
        let empty = search_roots(Some("::"), None, Some("/xdg/data"), Some("/usr/share"));
        assert_eq!(
            empty,
            vec![
                pb("/xdg/data/icons"),
                pb("/xdg/data/pixmaps"),
                pb("/usr/share/icons"),
                pb("/usr/share/pixmaps"),
            ]
        );
    }

    #[test]
    fn parse_index_theme_inherits_scopes_section_and_rejects_traversal() {
        let content = "\
\u{feff}# comment
[Other]
Inherits=Wrong

[Icon Theme]
Name=Example
; comment
Inherits = \"ParentA, , ParentB , ../evil, ./dot, a/b, a\\b, ., .., ParentC\"

[Tail]
Inherits=AlsoWrong
";
        assert_eq!(
            parse_index_theme_inherits(content),
            vec!["ParentA", "ParentB", "ParentC"]
        );
        assert!(parse_index_theme_inherits("[Icon Theme]\nName=NoParent\n").is_empty());
        assert_eq!(parse_index_theme_inherits("[Icon Theme]\nInherits=A, B # note\n"), vec!["A", "B"]);
        assert_eq!(parse_index_theme_inherits("[Icon Theme]\nInherits=A, B;note\n"), vec!["A", "B"]);
        assert!(parse_index_theme_inherits("[Icon Theme]\nInherits=\"Unclosed, B\n").is_empty());
        assert!(parse_ini_theme("[Settings]\ngtk-cursor-theme-name=a\0b\n", "Settings", "gtk-cursor-theme-name").is_none());
    }

    #[test]
    fn resolve_theme_order_handles_bfs_cycles_multi_root_and_cap() {
        let tmp = TempDir::new("inherits");
        let r1 = tmp.mkdir("r1");
        let r2 = tmp.mkdir("r2");

        // Multi-comma BFS: A -> B, C (r1) and E (r2); B -> D; cycle C -> A.
        tmp.write("r1/A/index.theme", "[Icon Theme]\nInherits=B, C, ../bad\n");
        tmp.write("r2/A/index.theme", "[Icon Theme]\nInherits=C, E\n");
        tmp.write("r1/B/index.theme", "[Icon Theme]\nInherits=D\n");
        tmp.write("r1/C/index.theme", "[Icon Theme]\nInherits=A, C\n");
        let seeds = vec!["A".to_owned(), "default".to_owned(), "Adwaita".to_owned()];
        let ordered = resolve_theme_order(&seeds, &[r1.clone(), r2.clone()]);
        assert_eq!(ordered, vec!["A", "B", "C", "E", "D", "default", "Adwaita"]);

        // Oversized index.theme (> 64 KiB) is ignored.
        let mut huge = String::from("[Icon Theme]\nInherits=ShouldSkip\n#");
        huge.push_str(&"x".repeat((MAX_CONFIG_FILE_BYTES as usize) + 64));
        tmp.write("r1/Huge/index.theme", huge);
        let huge_order = resolve_theme_order(&["Huge".to_owned()], &[r1.clone()]);
        assert_eq!(huge_order, vec!["Huge"]);

        // Cap at MAX_INHERITED_THEMES while still keeping fixed fallback seeds.
        let many = (0..30).map(|i| format!("T{i}")).collect::<Vec<_>>().join(",");
        tmp.write("r1/Many/index.theme", format!("[Icon Theme]\nInherits={many}\n"));
        let capped = resolve_theme_order(
            &["Many".to_owned(), "default".to_owned(), "Adwaita".to_owned()],
            &[r1],
        );
        assert_eq!(capped.len(), 1 + MAX_INHERITED_THEMES + 2);
        assert_eq!(capped.first().map(String::as_str), Some("Many"));
        assert_eq!(&capped[capped.len() - 2..], ["default", "Adwaita"].as_slice());
    }

    #[test]
    fn parse_and_read_config_themes_handles_gtk_kde_comments_and_quotes() {
        let gtk = |line: &str| parse_ini_theme(&format!("[Settings]\n{line}\n"), "Settings", "gtk-cursor-theme-name");
        assert_eq!(
            parse_ini_theme(
                "\u{feff}[Other]\ngtk-cursor-theme-name=Nope\n[Settings]\n# comment\ngtk-cursor-theme-name = \"Breeze_Amber\"\n",
                "Settings",
                "gtk-cursor-theme-name",
            ).as_deref(),
            Some("Breeze_Amber")
        );
        assert_eq!(gtk("gtk-cursor-theme-name='Bibata-2.0' ; note").as_deref(), Some("Bibata-2.0"));
        assert_eq!(gtk("gtk-cursor-theme-name=Breeze # note").as_deref(), Some("Breeze"));
        assert_eq!(gtk("gtk-cursor-theme-name=Breeze;note").as_deref(), Some("Breeze"));
        assert_eq!(gtk("gtk-cursor-theme-name=\"Breeze#1\" # note").as_deref(), Some("Breeze#1"));
        assert_eq!(gtk("gtk-cursor-theme-name='Breeze;1' # note").as_deref(), Some("Breeze;1"));
        for bad in ["\"Breeze", "Breeze'", "\"Breeze'", "Breeze\" # note", "\"Breeze\" junk", "../evil", "# only"] {
            assert!(gtk(&format!("gtk-cursor-theme-name={bad}")).is_none(), "expected rejection for {bad}");
        }
        assert_eq!(
            parse_ini_theme("[Other]\ncursorTheme=Wrong\n[Mouse]\ncursorTheme=Breeze_Dark # kde\n", "Mouse", "cursorTheme").as_deref(),
            Some("Breeze_Dark")
        );

        let tmp = TempDir::new("cfg");
        // kdeglobals [Icons] Theme is the icon theme, not the cursor theme, and must be ignored.
        tmp.write("kdeglobals", "[Icons]\nTheme=IconOnlyTheme\n");
        assert!(config_themes(tmp.path()).is_empty());

        tmp.write("kcminputrc", "[Mouse]\ncursorTheme=KdeCursor\n");
        tmp.write("gtk-3.0/settings.ini", "[Settings]\ngtk-cursor-theme-name=Gtk3Theme\n");
        assert_eq!(config_themes(tmp.path()), vec!["Gtk3Theme", "KdeCursor"]);

        tmp.write("gtk-4.0/settings.ini", "[Settings]\ngtk-cursor-theme-name=\"Gtk4Theme\"\n");
        assert_eq!(config_themes(tmp.path()), vec!["Gtk4Theme", "Gtk3Theme", "KdeCursor"]);
    }

    #[test]
    fn resolve_config_with_prefers_configured_theme_and_default_inherits() {
        let tmp = TempDir::new("e2e");
        let home = tmp.mkdir("home");
        let data_home = tmp.mkdir("xdg-data");
        let data_dir = tmp.mkdir("xdg-sys");
        let cfg_home = tmp.mkdir("xdg-cfg");

        // Adwaita in an earlier root ($HOME/.icons) must not shadow Breeze_Amber in $XDG_DATA_HOME.
        let adwaita = tmp.mkdir("home/.icons/Adwaita/cursors");
        let breeze = tmp.mkdir("xdg-data/icons/Breeze_Amber/cursors");
        let fallback_parent = tmp.mkdir("xdg-sys/icons/Breeze_Base/cursors");
        tmp.write(
            "xdg-data/icons/Breeze_Amber/index.theme",
            "[Icon Theme]\nInherits=Breeze_Base\n",
        );
        tmp.write(
            "xdg-data/icons/default/index.theme",
            "[Icon Theme]\nInherits=Breeze_Amber\n",
        );

        let h = home.to_str().unwrap();
        let dh = data_home.to_str().unwrap();
        let dd = data_dir.to_str().unwrap();
        let ch = cfg_home.to_str().unwrap();

        // 1. No XCURSOR_THEME, no settings.ini -> follows default/index.theme Inherits.
        let via_default = resolve_config_with(Some("32"), None, None, Some(h), Some(dh), Some(dd), Some(ch));
        assert_eq!(via_default.base_size, 32);
        assert_eq!(via_default.cursor_dirs, vec![breeze.clone(), fallback_parent.clone(), adwaita.clone()]);

        // 2. XDG_CONFIG_HOME gtk-3.0/settings.ini selects theme; relative XDG_CONFIG_HOME ignored.
        let gtk_theme = tmp.mkdir("xdg-data/icons/GtkOnly/cursors");
        tmp.write("xdg-cfg/gtk-3.0/settings.ini", "[Settings]\ngtk-cursor-theme-name=GtkOnly\n");
        let via_gtk = resolve_config_with(None, None, None, Some(h), Some(dh), Some(dd), Some(ch));
        assert_eq!(via_gtk.base_size, 24);
        assert_eq!(via_gtk.cursor_dirs[0], gtk_theme);

        let rel_cfg = resolve_config_with(None, None, None, Some(h), Some(dh), Some(dd), Some("rel/cfg"));
        assert_eq!(rel_cfg.cursor_dirs[0], breeze);

        // 3. Valid XCURSOR_THEME overrides settings.ini; traversal XCURSOR_THEME falls back to settings.ini.
        let via_env = resolve_config_with(None, Some("Breeze_Base"), None, Some(h), Some(dh), Some(dd), Some(ch));
        assert_eq!(via_env.cursor_dirs[0], fallback_parent);

        let bad_env = resolve_config_with(None, Some("../evil"), None, Some(h), Some(dh), Some(dd), Some(ch));
        assert_eq!(bad_env.cursor_dirs[0], gtk_theme);
    }

    #[test]
    fn bounded_cache_hits_distinct_keys_negative_entries_and_overwrites() {
        let mut cache = BoundedXCursorCache::new(4, 128);
        let arrow_24 = Arc::new(XCursorImage { width: 1, height: 1, xhot: 0, yhot: 0, argb: vec![1; 4] });
        let arrow_48 = Arc::new(XCursorImage { width: 2, height: 2, xhot: 0, yhot: 0, argb: vec![2; 16] });
        let arrow_24_v2 = Arc::new(XCursorImage { width: 1, height: 1, xhot: 0, yhot: 0, argb: vec![3; 8] });

        assert!(cache.get(&(CursorIcon::Default, 24)).is_none());
        cache.insert((CursorIcon::Default, 24), Some(Arc::clone(&arrow_24)));
        cache.insert((CursorIcon::Default, 48), Some(Arc::clone(&arrow_48)));
        cache.insert((CursorIcon::Pointer, 24), None);
        assert_eq!((cache.len(), cache.total_bytes()), (3, 20));

        assert!(cache
            .get(&(CursorIcon::Default, 24))
            .and_then(Option::as_ref)
            .is_some_and(|img| Arc::ptr_eq(img, &arrow_24)));
        assert!(cache
            .get(&(CursorIcon::Default, 48))
            .and_then(Option::as_ref)
            .is_some_and(|img| Arc::ptr_eq(img, &arrow_48)));
        assert!(matches!(cache.get(&(CursorIcon::Pointer, 24)), Some(None)));

        // Overwriting an existing key replaces its Arc and updates total_bytes without duplicating.
        cache.insert((CursorIcon::Default, 24), Some(Arc::clone(&arrow_24_v2)));
        assert_eq!((cache.len(), cache.total_bytes()), (3, 24));
        assert!(cache
            .get(&(CursorIcon::Default, 24))
            .and_then(Option::as_ref)
            .is_some_and(|img| Arc::ptr_eq(img, &arrow_24_v2)));
    }
}

#[cfg(test)]
#[path = "xcursor_trim_tests.rs"]
mod trim_tests;
