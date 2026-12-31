//! Linux and the BSDs: system font files found through fontconfig in process via runtime-dlopened
//! `libfontconfig.so.1` (`fontconfig_ffi`), reading fontconfig's own cache without walking font
//! directories or spawning `fc-match`/`fc-list`.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::fonts::aliases::{to_lowercase_owned, with_lowercase};
#[cfg(any(test, feature = "test-hooks"))]
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Language, Script};

use super::coverage::{canonical_script_cache_key, script_tags};
use super::fontconfig_ffi::FontconfigSystem;
use super::warm::WarmSlot;

/// Process-wide fontconfig system catalog so building it on any thread (or via
/// `prewarm_system_fonts`) serves every thread without repeating the fontconfig load.
static SYSTEM: WarmSlot<FontconfigSystem> = WarmSlot::new();

const MAX_FAMILY_CACHE_ENTRIES: usize = 256;
const MAX_SCRIPT_CACHE_ENTRIES: usize = 128;
const MAX_CHAR_CACHE_ENTRIES: usize = 1024;
const MAX_PATH_CACHE_BYTES: usize = 256 * 1024;

struct PathCache<K> {
    map: HashMap<K, Vec<PathBuf>>,
    order: VecDeque<K>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Eq + Hash + Clone> PathCache<K> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    fn paths_bytes(paths: &[PathBuf]) -> usize {
        paths.iter().map(|p| p.as_os_str().len()).sum()
    }

    fn get<Q: ?Sized + Eq + Hash>(&self, key: &Q) -> Option<Vec<PathBuf>>
    where
        K: Borrow<Q>,
    {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: K, paths: Vec<PathBuf>) {
        if self.map.contains_key(&key) {
            return;
        }
        let cost = Self::paths_bytes(&paths);
        if self.max_entries == 0 || cost > self.max_bytes {
            return;
        }
        while self.order.len() >= self.max_entries || self.bytes.saturating_add(cost) > self.max_bytes {
            let Some(old_key) = self.order.pop_front() else {
                break;
            };
            if let Some(old_paths) = self.map.remove(&old_key) {
                self.bytes = self.bytes.saturating_sub(Self::paths_bytes(&old_paths));
            }
        }
        self.bytes = self.bytes.saturating_add(cost);
        self.order.push_back(key.clone());
        self.map.insert(key, paths);
    }
}

fn family_cache() -> &'static Mutex<PathCache<String>> {
    static CACHE: OnceLock<Mutex<PathCache<String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PathCache::new(MAX_FAMILY_CACHE_ENTRIES, MAX_PATH_CACHE_BYTES)))
}

fn script_cache() -> &'static Mutex<PathCache<([u8; 4], Option<Language>)>> {
    static CACHE: OnceLock<Mutex<PathCache<([u8; 4], Option<Language>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PathCache::new(MAX_SCRIPT_CACHE_ENTRIES, MAX_PATH_CACHE_BYTES)))
}

fn char_cache() -> &'static Mutex<PathCache<char>> {
    static CACHE: OnceLock<Mutex<PathCache<char>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PathCache::new(MAX_CHAR_CACHE_ENTRIES, MAX_PATH_CACHE_BYTES)))
}

#[inline]
fn is_char_fallback_eligible(ch: char) -> bool {
    !ch.is_ascii() && !super::needs_no_font(ch)
}

static EMOJI_CACHE: OnceLock<Option<(String, Vec<PathBuf>)>> = OnceLock::new();
static MONO_CACHE: OnceLock<Option<(String, Vec<PathBuf>)>> = OnceLock::new();

static SYSTEM_GAUGE: Mutex<procwatch::Lease> =
    Mutex::new(procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE));

fn set_system_gauge(bytes: usize) {
    if procwatch::gauges_enabled() {
        SYSTEM_GAUGE.lock().unwrap_or_else(|e| e.into_inner()).set(bytes);
    }
}

fn build_system() -> FontconfigSystem {
    let sys = FontconfigSystem::load();
    if procwatch::gauges_enabled() {
        set_system_gauge(sys.estimated_heap_bytes());
    }
    sys
}

fn with_system<R>(f: impl FnOnce(&mut FontconfigSystem) -> R) -> R {
    SYSTEM.with(build_system, f)
}

fn clear_system_gauge() {
    set_system_gauge(0);
}

pub fn rest() {
    SYSTEM.evict(clear_system_gauge);
}

pub fn prewarm() {
    SYSTEM.prewarm_and_then(
        "rune-font-prewarm",
        super::system_fonts_enabled,
        build_system,
        preload_common_fallbacks,
        clear_system_gauge,
    );
}

const COMMON_FALLBACK_SAMPLES: [(char, Option<&'static str>); 9] = [
    ('\u{6F22}', Some("zh-CN")),
    ('\u{6F22}', None),
    ('\u{6F22}', Some("zh-TW")),
    ('\u{6F22}', Some("zh-HK")),
    ('\u{6F22}', Some("ja")),
    ('\u{6F22}', Some("ko")),
    ('\u{3042}', Some("ja")),
    ('\u{30A2}', Some("ja")),
    ('\u{D55C}', Some("ko")),
];

/// Warms the lightweight in-memory path caches (`family_cache`, `script_cache`, `EMOJI_CACHE`,
/// `MONO_CACHE`) without eagerly `mmap`ing fallback font blobs via `blobs::preload_paths`.
/// Multi-megabyte CJK `.ttc` and colour-emoji files would otherwise be mapped on startup and
/// evicted as soon as `blobs::trim_idle()` trims unreferenced entries back to `IDLE_BLOB_BYTES`
/// (4 MiB). Font files instead load lazily on first cache miss via `blobs::load_blob` using these
/// cached paths.
fn preload_common_fallbacks() {
    for &name in super::LINUX_SYMBOL_FAMILIES.iter().chain(super::LINUX_EMOJI_FAMILIES) {
        if !super::system_fonts_enabled() {
            return;
        }
        let _ = family_files(&[name]);
    }
    if !super::system_fonts_enabled() {
        return;
    }
    let _ = emoji();
    for (sample, locale) in COMMON_FALLBACK_SAMPLES {
        if !super::system_fonts_enabled() {
            return;
        }
        let _ = fallback_family_files(&[sample], locale);
    }
    if !super::system_fonts_enabled() {
        return;
    }
    let _ = monospace();
    for &name in super::SYSTEM_MONO_FAMILIES {
        if !super::system_fonts_enabled() {
            return;
        }
        let _ = family_files(&[name]);
    }
}

fn push_unique(out: &mut Vec<PathBuf>, paths: Vec<PathBuf>) {
    for path in paths {
        if !out.contains(&path) {
            out.push(path);
        }
    }
}

pub fn try_cached_family_files(names: &[&str]) -> Option<Vec<PathBuf>> {
    if names.is_empty() {
        return Some(Vec::new());
    }
    let cache = family_cache().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for name in names {
        let paths = with_lowercase(name, |key| cache.get(key))?;
        push_unique(&mut out, paths);
    }
    Some(out)
}

pub fn family_files(names: &[&str]) -> Vec<PathBuf> {
    if names.is_empty() {
        return Vec::new();
    }
    if let Some(hit) = try_cached_family_files(names) {
        return hit;
    }
    let mut out = Vec::new();
    for name in names {
        let cached = with_lowercase(name, |key| {
            family_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(key)
        });
        let paths = match cached {
            Some(paths) => paths,
            None => {
                let resolved = with_system(|system| system.family_files(name));
                family_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(to_lowercase_owned(name), resolved.clone());
                resolved
            }
        };
        push_unique(&mut out, paths);
    }
    if names.len() > 1 {
        super::loaded_files::dedup_paths_by_inode(&mut out);
    }
    out
}

pub fn default_face(name: &str) -> Option<super::installed::FamilyFace> {
    with_system(|system| system.default_face(name))
        .map(|(path, index)| super::installed::FamilyFace::from_path(path, index))
}

pub fn installed_families() -> Vec<super::installed::RawFamily> {
    with_system(|system| system.installed_families())
}

/// Returns every deduplicated, sorted loadable font file path (`.ttf`, `.otf`, `.ttc`, `.otc`)
/// from fontconfig's in-process catalog, or `None` when system fonts are disabled,
/// `libfontconfig` is unavailable, or the catalog contains no loadable font files.
pub(super) fn all_files() -> Option<Vec<PathBuf>> {
    if !super::system_fonts_enabled() {
        return None;
    }
    // `FontconfigSystem::empty()` leaves `families` empty whenever `libfontconfig` fails to load
    // or config initialization fails, so returning `None` on empty covers those cases too.
    with_system(|system| {
        collect_sorted_paths(
            system
                .families
                .iter()
                .flat_map(|family| family.faces.iter())
                .map(|face| face.path.as_path()),
        )
    })
}

fn collect_sorted_paths<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Option<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        if seen.insert(path) && super::dirs::font_file_name(path).is_some() {
            out.push(path.to_path_buf());
        }
    }
    if out.is_empty() {
        return None;
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    Some(out)
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn installed_families_from_collection(
    system: &FontCollection,
) -> Vec<super::installed::RawFamily> {
    let ids = system.family_ids();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(family) = system.family(id) else {
            continue;
        };
        let name = family.name().to_owned();
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let mut weights = Vec::with_capacity(family.fonts().len());
        for font in family.fonts() {
            weights.push(super::installed::clamp_weight(font.weight().value()));
            if let Some(axis) = font.axes().iter().find(|a| a.tag == *b"wght") {
                super::installed::push_weight_range(&mut weights, axis.min, axis.max);
            }
        }
        let monospace = family
            .default_font()
            .or_else(|| family.fonts().first())
            .is_some_and(|font| {
                super::installed::reader_is_monospace(
                    &mut std::io::Cursor::new(font.blob().as_ref()),
                    font.index(),
                )
            });
        out.push(super::installed::RawFamily { name, monospace, weights });
    }
    out
}

pub fn try_cached_monospace() -> Option<Option<(String, Vec<PathBuf>)>> {
    MONO_CACHE.get().cloned()
}

pub fn monospace() -> Option<(String, Vec<PathBuf>)> {
    MONO_CACHE
        .get_or_init(|| with_system(|system| system.monospace()))
        .clone()
}

pub fn try_cached_emoji() -> Option<Option<(String, Vec<PathBuf>)>> {
    EMOJI_CACHE.get().cloned()
}

pub fn emoji() -> Option<(String, Vec<PathBuf>)> {
    EMOJI_CACHE
        .get_or_init(|| with_system(|system| system.emoji()))
        .clone()
}

pub fn try_cached_fallback_family_files(
    chars: &[char],
    locale: Option<&str>,
) -> Option<Vec<PathBuf>> {
    let scripts = script_tags(chars);
    if scripts.is_empty() {
        return Some(Vec::new());
    }
    let cache = script_cache().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for script in scripts {
        let key = canonical_script_cache_key(script, locale);
        let paths = cache.get(&key)?;
        push_unique(&mut out, paths);
    }
    Some(out)
}

pub fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    let scripts = script_tags(chars);
    if scripts.is_empty() {
        return Vec::new();
    }
    if let Some(hit) = try_cached_fallback_family_files(chars, locale) {
        return hit;
    }
    let multi_script = scripts.len() > 1;
    let mut out = Vec::new();
    for script in scripts {
        let key = canonical_script_cache_key(script, locale);
        let cached = script_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key);
        let paths = match cached {
            Some(paths) => paths,
            None => {
                let resolved = with_system(|system| {
                    system.fallback_family_files(Script::from_bytes(script), key.1)
                });
                script_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, resolved.clone());
                resolved
            }
        };
        push_unique(&mut out, paths);
    }
    if multi_script {
        super::loaded_files::dedup_paths_by_inode(&mut out);
    }
    out
}

/// Non-blocking cache-only lookup for [`missing_char_family_files`].
///
/// Returns `Some` only when every script tag in `chars` is cached in `script_cache` and every
/// eligible non-ASCII character in `chars` is cached in `char_cache` (including negative hits).
pub fn try_cached_missing_char_family_files(
    chars: &[char],
    locale: Option<&str>,
) -> Option<Vec<PathBuf>> {
    if chars.is_empty() {
        return Some(Vec::new());
    }
    let mut out = try_cached_fallback_family_files(chars, locale)?;
    let cache = char_cache().lock().unwrap_or_else(|e| e.into_inner());
    for &ch in chars {
        if !is_char_fallback_eligible(ch) {
            continue;
        }
        let paths = cache.get(&ch)?;
        push_unique(&mut out, paths);
    }
    Some(out)
}

/// Resolves fallback font files for missing `chars`: first the script-level fallback from
/// [`fallback_family_files`], then a lazy, bounded, per-character `FC_CHARSET` lookup for any
/// eligible non-ASCII character still uncovered by the script fallback. Both hits and misses are
/// retained in a bounded process-wide cache so repeated lookups never re-query fontconfig.
pub fn missing_char_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    if chars.is_empty() {
        return Vec::new();
    }
    if let Some(hit) = try_cached_missing_char_family_files(chars, locale) {
        return hit;
    }
    let mut out = fallback_family_files(chars, locale);
    let mut uncached = Vec::new();
    {
        let cache = char_cache().lock().unwrap_or_else(|e| e.into_inner());
        for &ch in chars {
            if !is_char_fallback_eligible(ch) {
                continue;
            }
            if let Some(paths) = cache.get(&ch) {
                push_unique(&mut out, paths);
            } else if !uncached.contains(&ch) {
                uncached.push(ch);
            }
        }
    }
    if uncached.is_empty() {
        super::loaded_files::dedup_paths_by_inode(&mut out);
        return out;
    }
    let resolved = with_system(|system| system.char_fallback_family_files(&uncached, &out, locale));
    {
        let mut cache = char_cache().lock().unwrap_or_else(|e| e.into_inner());
        for (ch, paths) in resolved {
            cache.insert(ch, paths.clone());
            push_unique(&mut out, paths);
        }
    }
    super::loaded_files::dedup_paths_by_inode(&mut out);
    out
}

#[cfg(test)]
#[path = "fontconfig_tests.rs"]
mod tests;

#[cfg(test)]
mod catalog_tests {
    use std::path::{Path, PathBuf};

    use super::collect_sorted_paths;

    #[test]
    fn collect_sorted_paths_filters_dedups_and_returns_none_when_empty() {
        assert_eq!(collect_sorted_paths(std::iter::empty()), None);
        assert_eq!(
            collect_sorted_paths([Path::new("/fonts/a.otb"), Path::new("/fonts/b.woff2")]),
            None,
        );
        assert_eq!(
            collect_sorted_paths([
                Path::new("/fonts/Noto.ttc"),
                Path::new("/fonts/skip.pfb"),
                Path::new("/fonts/Alpha.OTF"),
                Path::new("/fonts/Noto.ttc"),
                Path::new("/fonts/DejaVu.ttf"),
                Path::new("/fonts/skip.pcf.gz"),
                Path::new("/fonts/Mono.otc"),
            ]),
            Some(vec![
                PathBuf::from("/fonts/Alpha.OTF"),
                PathBuf::from("/fonts/DejaVu.ttf"),
                PathBuf::from("/fonts/Mono.otc"),
                PathBuf::from("/fonts/Noto.ttc"),
            ]),
        );
    }
}
