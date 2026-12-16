//! Parsed icon theme indices and their bounded process-wide cache.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use super::{is_safe_theme_name, read_bounded_text};

/// Maximum number of parsed icon theme indices kept in the process cache.
pub(crate) const MAX_CACHED_THEMES: usize = 64;
/// Maximum approximate memory used by cached theme indices (4 MiB).
pub(crate) const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirType { Fixed, Scalable, Threshold }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThemeDir {
    pub rel_path: String,
    pub size: u32,
    pub scale: u32,
    pub dir_type: DirType,
    pub min_size: u32,
    pub max_size: u32,
    pub threshold: u32,
    pub context: Option<String>,
}

impl ThemeDir {
    /// Freedesktop Icon Theme Specification `DirectoryMatchesSize`.
    pub(crate) fn matches_size(&self, size: u32, scale: u32) -> bool {
        if self.scale != scale { return false; }
        match self.dir_type {
            DirType::Fixed => self.size == size,
            DirType::Scalable => self.min_size <= size && size <= self.max_size,
            DirType::Threshold => size >= self.size.saturating_sub(self.threshold) && size <= self.size.saturating_add(self.threshold),
        }
    }

    /// Freedesktop Icon Theme Specification `DirectorySizeDistance`.
    pub(crate) fn size_distance(&self, size: u32, scale: u32) -> u32 {
        let target = size.saturating_mul(scale);
        let range_dist = |lo: u32, hi: u32| if target < lo { lo - target } else { target.saturating_sub(hi) };
        match self.dir_type {
            DirType::Fixed => self.size.saturating_mul(self.scale).abs_diff(target),
            DirType::Scalable => range_dist(self.min_size.saturating_mul(self.scale), self.max_size.saturating_mul(self.scale)),
            DirType::Threshold => range_dist(self.size.saturating_sub(self.threshold).saturating_mul(self.scale), self.size.saturating_add(self.threshold).saturating_mul(self.scale)),
        }
    }

    /// Whether this directory's largest effective size covers `size * scale` without upscaling.
    pub(crate) fn covers(&self, size: u32, scale: u32) -> bool {
        let upper = match self.dir_type {
            DirType::Fixed => self.size,
            DirType::Scalable => self.max_size,
            DirType::Threshold => self.size.saturating_add(self.threshold),
        };
        upper.saturating_mul(self.scale) >= size.saturating_mul(scale)
    }

    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.rel_path.capacity() + self.context.as_ref().map_or(0, String::capacity)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ThemeIndex {
    pub inherits: Vec<String>,
    pub directories: Vec<ThemeDir>,
    pub theme_roots: Vec<PathBuf>,
    pub approx_bytes: usize,
}

impl ThemeIndex {
    fn recompute_bytes(&mut self) {
        let inh: usize = self.inherits.iter().map(|s| std::mem::size_of::<String>() + s.capacity()).sum();
        let dirs: usize = self.directories.iter().map(ThemeDir::approx_bytes).sum();
        let roots: usize = self.theme_roots.iter().map(|p| std::mem::size_of::<PathBuf>() + p.as_os_str().len()).sum();
        self.approx_bytes = std::mem::size_of::<Self>() + inh + dirs + roots;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ThemeCacheKey { theme: String, icon_dirs: Vec<PathBuf> }
impl ThemeCacheKey {
    fn approx_bytes(&self) -> usize {
        let dirs: usize = self.icon_dirs.iter().map(|p| std::mem::size_of::<PathBuf>() + p.as_os_str().len()).sum();
        std::mem::size_of::<Self>() + self.theme.capacity() + dirs
    }
}

struct CacheEntry { index: Arc<ThemeIndex>, last_used: u64, bytes: usize }
struct CacheInner { entries: HashMap<ThemeCacheKey, CacheEntry>, total_bytes: usize, tick: u64, max_entries: usize, max_bytes: usize }

/// Bounded LRU cache of parsed icon-theme indices (capped in both entry count and bytes).
/// Filesystem I/O always runs outside the mutex.
pub(crate) struct ThemeCache { inner: Mutex<CacheInner> }

impl ThemeCache {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self { inner: Mutex::new(CacheInner { entries: HashMap::new(), total_bytes: 0, tick: 0, max_entries, max_bytes }) }
    }

    pub(crate) fn get_or_load(&self, theme: &str, icon_dirs: &[PathBuf]) -> Arc<ThemeIndex> {
        let key = ThemeCacheKey { theme: theme.to_owned(), icon_dirs: icon_dirs.to_vec() };
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.tick = inner.tick.wrapping_add(1);
            let tick = inner.tick;
            if let Some(entry) = inner.entries.get_mut(&key) {
                entry.last_used = tick;
                return entry.index.clone();
            }
        }
        let loaded = Arc::new(load_theme_index(theme, icon_dirs));
        let entry_bytes = key.approx_bytes().saturating_add(loaded.approx_bytes);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick = inner.tick.wrapping_add(1);
        let tick = inner.tick;
        if let Some(existing) = inner.entries.get_mut(&key) {
            existing.last_used = tick;
            return existing.index.clone();
        }
        if inner.max_entries == 0 || entry_bytes > inner.max_bytes { return loaded; }
        while inner.entries.len() >= inner.max_entries || inner.total_bytes.saturating_add(entry_bytes) > inner.max_bytes {
            let Some(evict_key) = inner.entries.iter().min_by_key(|(_, e)| e.last_used).map(|(k, _)| k.clone()) else { break };
            if let Some(removed) = inner.entries.remove(&evict_key) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes);
            }
        }
        inner.total_bytes = inner.total_bytes.saturating_add(entry_bytes);
        inner.entries.insert(key, CacheEntry { index: loaded.clone(), last_used: tick, bytes: entry_bytes });
        loaded
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize { self.inner.lock().unwrap_or_else(|e| e.into_inner()).entries.len() }
    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize { self.inner.lock().unwrap_or_else(|e| e.into_inner()).total_bytes }
    #[cfg(test)]
    pub(crate) fn contains(&self, theme: &str, icon_dirs: &[PathBuf]) -> bool {
        let key = ThemeCacheKey { theme: theme.to_owned(), icon_dirs: icon_dirs.to_vec() };
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).entries.contains_key(&key)
    }
}

static THEME_CACHE: OnceLock<ThemeCache> = OnceLock::new();
pub(crate) fn global_cache() -> &'static ThemeCache { THEME_CACHE.get_or_init(|| ThemeCache::new(MAX_CACHED_THEMES, MAX_CACHE_BYTES)) }

fn is_safe_rel_subdir(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') { return false; }
    let path = Path::new(rel);
    if path.is_absolute() { return false; }
    let mut has_normal = false;
    for comp in path.components() {
        match comp { Component::Normal(_) => has_normal = true, _ => return false }
    }
    has_normal
}

/// Parses a Freedesktop `index.theme` document into theme metadata.
pub(crate) fn parse_index_theme(text: &str) -> ThemeIndex {
    let mut current_group: Option<&str> = None;
    let mut inherits = Vec::new();
    let mut dir_order = Vec::new();
    let mut dir_seen = HashSet::new();
    #[derive(Default)]
    struct RawDir { size: Option<u32>, scale: Option<u32>, dir_type: Option<DirType>, min_size: Option<u32>, max_size: Option<u32>, threshold: Option<u32>, context: Option<String> }
    let mut raw_dirs: HashMap<&str, RawDir> = HashMap::new();

    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') { continue; }
        if line.starts_with('[') && line.ends_with(']') { current_group = Some(&line[1..line.len() - 1]); continue; }
        let Some(group) = current_group else { continue };
        let Some((key, val)) = line.split_once('=') else { continue };
        let (key, val) = (key.trim(), val.trim());
        if group == "Icon Theme" {
            match key {
                "Inherits" => inherits.extend(val.split(',').map(str::trim).filter(|s| is_safe_theme_name(s)).map(str::to_owned)),
                "Directories" | "ScaledDirectories" => {
                    for item in val.split(',').map(|s| s.trim().trim_end_matches('/')) {
                        if is_safe_rel_subdir(item) && dir_seen.insert(item) { dir_order.push(item); }
                    }
                }
                _ => {}
            }
        } else {
            let entry = raw_dirs.entry(group).or_default();
            match key {
                "Size" => entry.size = val.parse::<u32>().ok().filter(|&n| n > 0),
                "Scale" => entry.scale = val.parse::<u32>().ok().filter(|&n| n > 0),
                "Type" => entry.dir_type = match val { "Fixed" => Some(DirType::Fixed), "Scalable" => Some(DirType::Scalable), "Threshold" => Some(DirType::Threshold), _ => None },
                "MinSize" => entry.min_size = val.parse::<u32>().ok().filter(|&n| n > 0),
                "MaxSize" => entry.max_size = val.parse::<u32>().ok().filter(|&n| n > 0),
                "Threshold" => entry.threshold = val.parse::<u32>().ok(),
                "Context" if !val.is_empty() => entry.context = Some(val.to_owned()),
                _ => {}
            }
        }
    }

    let mut directories = Vec::with_capacity(dir_order.len());
    for rel in dir_order {
        let Some(raw) = raw_dirs.remove(rel) else { continue };
        let Some(size) = raw.size else { continue };
        let min_size = raw.min_size.unwrap_or(size);
        directories.push(ThemeDir {
            rel_path: rel.to_owned(), size, scale: raw.scale.unwrap_or(1).max(1),
            dir_type: raw.dir_type.unwrap_or(DirType::Threshold), min_size,
            max_size: raw.max_size.unwrap_or(size).max(min_size), threshold: raw.threshold.unwrap_or(2), context: raw.context,
        });
    }
    let mut index = ThemeIndex { inherits, directories, theme_roots: Vec::new(), approx_bytes: 0 };
    index.recompute_bytes();
    index
}

fn load_theme_index(theme: &str, icon_dirs: &[PathBuf]) -> ThemeIndex {
    if !is_safe_theme_name(theme) { return ThemeIndex::default(); }
    let theme_roots: Vec<PathBuf> = icon_dirs.iter().map(|d| d.join(theme)).filter(|p| p.is_dir()).collect();
    if theme_roots.is_empty() { return ThemeIndex::default(); }
    for root in &theme_roots {
        if let Some(text) = read_bounded_text(&root.join("index.theme")) {
            let mut index = parse_index_theme(&text);
            index.theme_roots = theme_roots;
            index.recompute_bytes();
            return index;
        }
    }
    synthesize_theme_index(theme_roots)
}

fn entry_is_dir(entry: &std::fs::DirEntry) -> bool {
    match entry.file_type() {
        Ok(ft) if ft.is_dir() => true,
        Ok(ft) if ft.is_symlink() => entry.path().is_dir(),
        _ => false,
    }
}

/// Fallback when a theme directory (such as a minimal `hicolor` fixture) has no `index.theme`.
fn synthesize_theme_index(theme_roots: Vec<PathBuf>) -> ThemeIndex {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for root in &theme_roots {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        for entry in entries.flatten() {
            let label = entry.file_name().to_string_lossy().into_owned();
            let Some((dir_type, size, scale, min_size, max_size)) = parse_dir_label(&label) else { continue };
            if !entry_is_dir(&entry) { continue; }
            let path = entry.path();
            let mut push = |rel: String| {
                if is_safe_rel_subdir(&rel) && seen.insert(rel.clone()) {
                    dirs.push(ThemeDir { rel_path: rel, size, scale, dir_type, min_size, max_size, threshold: 0, context: None });
                }
            };
            let mut found_sub = false;
            if let Ok(subs) = std::fs::read_dir(&path) {
                for sub in subs.flatten().filter(entry_is_dir) {
                    found_sub = true;
                    push(format!("{label}/{}", sub.file_name().to_string_lossy()));
                }
            }
            if !found_sub { push(label); }
        }
    }
    // `seen` keeps every `rel_path` unique, so the key is a total order and an unstable sort
    // is exact.
    rune_core::sort::small_sort_unstable_by(&mut dirs, |a, b| {
        let rank = |t: DirType| match t {
            DirType::Fixed | DirType::Threshold => 0u8,
            DirType::Scalable => 1u8,
        };
        (rank(a.dir_type), a.size.saturating_mul(a.scale), &a.rel_path)
            < (rank(b.dir_type), b.size.saturating_mul(b.scale), &b.rel_path)
    });
    let mut index = ThemeIndex { inherits: Vec::new(), directories: dirs, theme_roots, approx_bytes: 0 };
    index.recompute_bytes();
    index
}

fn parse_dir_label(label: &str) -> Option<(DirType, u32, u32, u32, u32)> {
    if label == "scalable" { return Some((DirType::Scalable, 128, 1, 128, 1024)); }
    let (dims, scale_str) = label.split_once('@').unwrap_or((label, "1"));
    let scale = scale_str.parse::<u32>().ok().filter(|&s| s > 0)?;
    let (w_str, h_str) = dims.split_once('x')?;
    let w = w_str.parse::<u32>().ok().filter(|&n| n > 0)?;
    let _h = h_str.parse::<u32>().ok().filter(|&n| n > 0)?;
    Some((DirType::Fixed, w, scale, w, w))
}
