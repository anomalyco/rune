//! Installed system font families (`installed_families`), queried lazily once per process
//! through the platform's own font registry (CoreText, DirectWrite, fontconfig) without walking
//! font directories.

// Lowercase family names come from the platform font registry: trusted keys, Fx hashing.
use rune_core::HashMap;
use std::sync::OnceLock;

use crate::fonts::aliases::{to_lowercase_owned, with_lowercase};

mod sfnt;
pub(super) use sfnt::reader_is_monospace;
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
pub(super) use sfnt::reader_sfnt_meta;

/// A font family installed on the current system, returned by [`installed_families`].
///
/// Pass [`name`](Self::name) to `AppSpec::families`, `Tx::set_font_families`,
/// [`TextSystem::set_families`](crate::TextSystem::set_families), or `Family::Named`.
///
/// ```
/// if let Some(fam) = rune_text::installed_families().first() {
///     let _ = (fam.name(), fam.monospace(), fam.weights());
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledFamily {
    name: String,
    monospace: bool,
    weights: Vec<u16>,
}

impl InstalledFamily {
    /// The family's display name (for example `"Menlo"`, `"Consolas"`, or `"DejaVu Sans"`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the family is monospaced (fixed pitch).
    pub fn monospace(&self) -> bool {
        self.monospace
    }

    /// Available CSS/OpenType weights in `100..=900`, sorted and deduplicated.
    ///
    /// Static faces contribute their weight; variable faces with a `wght` axis contribute every
    /// hundred-step weight (`100, 200, …, 900`) within their axis range.
    pub fn weights(&self) -> &[u16] {
        &self.weights
    }

    /// How many entries in `chars` this family's default (regular, or first available) face maps
    /// to a non-zero glyph ID in its `cmap` table.
    ///
    /// Resolved lazily through Rune's shared system font registry and memory-mapped blob cache so
    /// [`installed_families`] does no extra work when callers never ask. Equivalent to
    /// [`family_coverage`]`(self.name(), chars)`.
    ///
    /// Returns `None` when the family cannot be resolved, its font file cannot be read or has no
    /// usable `cmap` table, system fonts are disabled
    /// ([`set_system_fonts`](crate::set_system_fonts)`(false)` or `RUNE_SYSTEM_FONTS=off`), or on
    /// `wasm32`.
    pub fn coverage(&self, chars: &[char]) -> Option<usize> {
        family_coverage(&self.name, chars)
    }

    /// Whether this family's default (regular, or first available) face maps `ch` to a non-zero
    /// glyph ID in its `cmap` table.
    ///
    /// Resolved lazily; equivalent to [`family_maps`]`(self.name(), ch)`. Returns `None` under the
    /// same conditions as [`coverage`](Self::coverage).
    pub fn maps(&self, ch: char) -> Option<bool> {
        family_maps(&self.name, ch)
    }
}

/// Every public font family installed on the current system, sorted case-insensitively by name
/// and deduplicated.
///
/// Populated lazily on first call and cached for the lifetime of the process, so apps that do
/// not call it pay nothing at launch. Queries the platform's own font registry (CoreText on
/// Apple platforms, DirectWrite on Windows, fontconfig on Linux/Unix, and `font_fallback.xml` /
/// `fonts.xml` on Android) without walking font directories; returns an empty slice on `wasm32`.
/// System-private families whose names start with `.` are omitted.
///
/// ```
/// let mono: Vec<&str> = rune_text::installed_families()
///     .iter()
///     .filter(|f| f.monospace())
///     .map(|f| f.name())
///     .collect();
/// let _ = mono;
/// ```
pub fn installed_families() -> &'static [InstalledFamily] {
    static FAMILIES: OnceLock<Vec<InstalledFamily>> = OnceLock::new();
    static GAUGE: OnceLock<procwatch::Lease> = OnceLock::new();
    FAMILIES.get_or_init(|| {
        let list = finalize(super::platform::installed_families());
        if procwatch::gauges_enabled() {
            let bytes = list.capacity() * std::mem::size_of::<InstalledFamily>()
                + list
                    .iter()
                    .map(|f| f.name.capacity() + f.weights.capacity() * std::mem::size_of::<u16>())
                    .sum::<usize>();
            GAUGE.get_or_init(|| crate::fonts::FONTS_GAUGE.track(bytes));
        }
        list
    })
}

/// How many entries in `chars` the installed font family's default (regular, or first available)
/// face maps to a non-zero glyph ID in its `cmap` table.
///
/// Safe to call from any thread (including worker threads). Reuses Rune's shared system font
/// registry and memory-mapped font blob cache without constructing a second font collection or
/// performing shaping. Glyph ID `0` (`.notdef`) counts as unmapped, and each entry in `chars` is
/// counted (including duplicates); an empty slice returns `Some(0)` when the family resolves to a
/// readable face with a usable `cmap` table.
///
/// Face index is respected for font collections (`.ttc` / `.otc`). Matching is case-insensitive,
/// following the platform registry.
///
/// Returns `None` when `family` is blank or not installed, its font file cannot be read or has no
/// usable `cmap` table, system fonts are disabled
/// ([`set_system_fonts`](crate::set_system_fonts)`(false)` or `RUNE_SYSTEM_FONTS=off`), or on
/// `wasm32`.
///
/// ```
/// let ascii: Vec<char> = ('a'..='z').chain('A'..='Z').collect();
/// if let Some(fam) = rune_text::installed_families().first()
///     && let Some(mapped) = rune_text::family_coverage(fam.name(), &ascii)
/// {
///     assert!(mapped <= ascii.len());
/// }
/// ```
pub fn family_coverage(family: &str, chars: &[char]) -> Option<usize> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (family, chars);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let name = family.trim();
        if name.is_empty() || !super::system_fonts_enabled() {
            return None;
        }
        resolve_default_face(name)?.count_mapped(chars)
    }
}

/// Whether the installed font family's default (regular, or first available) face maps `ch` to a
/// non-zero glyph ID in its `cmap` table.
///
/// Safe to call from any thread. Glyph ID `0` (`.notdef`) counts as unmapped. Reuses Rune's shared
/// system font registry and memory-mapped font blob cache. Returns `None` under the same
/// conditions as [`family_coverage`].
///
/// ```
/// assert_eq!(rune_text::family_maps("Nonexistent Font Family 4538", 'a'), None);
/// ```
pub fn family_maps(family: &str, ch: char) -> Option<bool> {
    family_coverage(family, &[ch]).map(|n| n > 0)
}

/// Resolved default face of an installed family: either an in-memory `Blob<u8>` or a file path
/// plus its collection face index (and optional precomputed fontique `CharmapIndex` when resolved
/// from a `fontique::Collection`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(super) struct FamilyFace {
    source: FamilyFaceSource,
    index: u32,
    charmap_index: Option<parley::fontique::CharmapIndex>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
enum FamilyFaceSource {
    #[cfg_attr(
        not(any(all(unix, not(target_vendor = "apple"), not(target_os = "android")), test)),
        allow(dead_code)
    )]
    Memory(parley::fontique::Blob<u8>),
    Path(std::path::PathBuf),
}

#[cfg(not(target_arch = "wasm32"))]
impl FamilyFace {
    #[cfg_attr(
        all(unix, not(target_vendor = "apple"), not(target_os = "android"), not(test)),
        allow(dead_code)
    )]
    pub(super) fn from_path(path: std::path::PathBuf, index: u32) -> Self {
        Self { source: FamilyFaceSource::Path(path), index, charmap_index: None }
    }

    pub(super) fn count_mapped(&self, chars: &[char]) -> Option<usize> {
        let blob = match &self.source {
            FamilyFaceSource::Memory(blob) => blob.clone(),
            FamilyFaceSource::Path(path) => super::blobs::load_blob(path)?,
        };
        if let Some(cmap_idx) = self.charmap_index
            && let Some(cmap) = cmap_idx.charmap(blob.as_ref())
        {
            return Some(
                chars
                    .iter()
                    .filter(|&&ch| cmap.map(ch).is_some_and(|gid| gid != 0))
                    .count(),
            );
        }
        count_mapped_chars(blob.as_ref(), self.index, chars)
    }

    #[cfg(test)]
    pub(super) fn face_index(&self) -> u32 {
        self.index
    }
}

/// Counts how many entries in `chars` face `index` of `data` (SFNT or TTC) maps to a non-zero
/// glyph ID in its `cmap` table. Returns `None` when `data` cannot be parsed at `index` or lacks a
/// usable Unicode/symbol `cmap` subtable.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(super) fn count_mapped_chars(data: &[u8], index: u32, chars: &[char]) -> Option<usize> {
    use skrifa::MetadataProvider;
    let face = skrifa::FontRef::from_index(data, index).ok()?;
    let cmap = face.charmap();
    if !cmap.has_map() {
        return None;
    }
    Some(
        chars
            .iter()
            .filter(|&&ch| cmap.map(ch).is_some_and(|gid| gid.to_u32() != 0))
            .count(),
    )
}

/// Selects the default (regular, or first available) face of `name` inside `collection`, matching
/// `fontique`'s case-insensitive family lookup and carrying the face's `.ttc` index and
/// precomputed `CharmapIndex`.
#[cfg(any(
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
    all(test, not(target_arch = "wasm32")),
))]
pub(super) fn default_face_in_collection(
    collection: &mut parley::fontique::Collection,
    name: &str,
) -> Option<FamilyFace> {
    let id = collection.family_id(name)?;
    let family = collection.family(id)?;
    let font = family.default_font().or_else(|| family.fonts().first())?;
    let source = match &font.source().kind {
        parley::fontique::SourceKind::Memory(blob) => FamilyFaceSource::Memory(blob.clone()),
        parley::fontique::SourceKind::Path(path) => FamilyFaceSource::Path(path.to_path_buf()),
    };
    Some(FamilyFace {
        source,
        index: font.index(),
        charmap_index: Some(font.charmap_index()),
    })
}

/// Selects the best default (regular upright, normal width, weight closest to 400) face matching
/// `name` across `paths`, honouring face indices inside `.ttc` collections and loading through the
/// shared bounded blob cache. Stops immediately on an exact matching regular upright face.
#[cfg(any(target_vendor = "apple", target_os = "android", all(test, not(target_arch = "wasm32"))))]
pub(super) fn select_family_face_from_paths(
    name: &str,
    paths: Vec<std::path::PathBuf>,
) -> Option<FamilyFace> {
    use skrifa::MetadataProvider;
    use skrifa::attribute::Style;
    use skrifa::string::StringId;

    let wanted = (!name.is_ascii()).then(|| name.to_lowercase());
    let mut scratch = String::new();
    let mut best: Option<((u8, u8, u32, u32), FamilyFace)> = None;
    for path in paths {
        let Some(blob) = super::blobs::load_blob(&path) else {
            continue;
        };
        let Ok(file) = skrifa::raw::FileRef::new(blob.as_ref()) else {
            continue;
        };
        for (idx, face) in file.fonts().enumerate() {
            let Ok(face) = face else { continue };
            let Ok(index) = u32::try_from(idx) else { break };
            let name_matches = [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME]
                .into_iter()
                .any(|id| {
                    face.localized_strings(id).any(|s| {
                        scratch.clear();
                        scratch.extend(s.chars());
                        crate::fonts::aliases::eq_ignore_case_with_lower(
                            scratch.trim(),
                            name,
                            wanted.as_deref(),
                        )
                    })
                });
            let name_rank = u8::from(!name_matches);
            let attrs = face.attributes();
            let style_rank = match attrs.style {
                Style::Normal => 0u8,
                Style::Oblique(_) => 1,
                Style::Italic => 2,
            };
            let stretch_dist = ((attrs.stretch.ratio() - 1.0).abs() * 1000.0).round() as u32;
            let weight_dist = ((attrs.weight.value() - 400.0).abs() * 10.0).round() as u32;
            let rank = (name_rank, style_rank, stretch_dist, weight_dist);
            if rank == (0, 0, 0, 0) {
                return Some(FamilyFace::from_path(path, index));
            }
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, FamilyFace::from_path(path.clone(), index)));
            }
        }
    }
    best.map(|(_, face)| face)
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_FACE_CACHE_ENTRIES: usize = 512;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FACE_CACHE_BYTES: usize = 128 * 1024;

/// Bounded FIFO cache of path-backed positive and negative (`None`) [`FamilyFace`] resolutions
/// keyed by lowercase family name, avoiding repeated platform registry locks (and Linux
/// `fontconfig::SYSTEM` rebuilds after rest) without pinning font blobs outside `blobs.rs`.
#[cfg(not(target_arch = "wasm32"))]
struct DefaultFaceCache {
    map: HashMap<String, Option<FamilyFace>>,
    order: std::collections::VecDeque<String>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl DefaultFaceCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::default(),
            order: std::collections::VecDeque::new(),
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    fn entry_bytes(key: &str, face: &Option<FamilyFace>) -> Option<usize> {
        match face {
            Some(face) => {
                let FamilyFaceSource::Path(path) = &face.source else {
                    return None;
                };
                Some(key.len() + path.as_os_str().len() + std::mem::size_of::<Option<FamilyFace>>())
            }
            None => Some(key.len() + std::mem::size_of::<Option<FamilyFace>>()),
        }
    }

    fn get(&self, key: &str) -> Option<Option<FamilyFace>> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: String, face: Option<FamilyFace>) {
        if self.map.contains_key(&key) {
            return;
        }
        let Some(cost) = Self::entry_bytes(&key, &face) else {
            return;
        };
        if self.max_entries == 0 || cost > self.max_bytes {
            return;
        }
        while self.order.len() >= self.max_entries
            || self.bytes.saturating_add(cost) > self.max_bytes
        {
            let Some(old_key) = self.order.pop_front() else {
                break;
            };
            if let Some(old_face) = self.map.remove(&old_key)
                && let Some(old_cost) = Self::entry_bytes(&old_key, &old_face)
            {
                self.bytes = self.bytes.saturating_sub(old_cost);
            }
        }
        self.bytes = self.bytes.saturating_add(cost);
        self.order.push_back(key.clone());
        self.map.insert(key, face);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn default_face_cache() -> &'static std::sync::Mutex<DefaultFaceCache> {
    static CACHE: OnceLock<std::sync::Mutex<DefaultFaceCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        std::sync::Mutex::new(DefaultFaceCache::new(MAX_FACE_CACHE_ENTRIES, MAX_FACE_CACHE_BYTES))
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_default_face(name: &str) -> Option<FamilyFace> {
    if let Some(hit) = with_lowercase(name, |k| default_face_cache().lock().unwrap_or_else(|e| e.into_inner()).get(k)) {
        return hit;
    }
    let resolved = resolve_default_face_uncached(name);
    default_face_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(to_lowercase_owned(name), resolved.clone());
    resolved
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_default_face_uncached(name: &str) -> Option<FamilyFace> {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        super::fontconfig::default_face(name)
    }
    #[cfg(windows)]
    {
        super::direct_write::default_face(name)
    }
    #[cfg(any(target_vendor = "apple", target_os = "android"))]
    {
        select_family_face_from_paths(name, super::platform::family_files(&[name]))
    }
}

/// Raw family record collected by a platform backend before filtering, merging, and sorting.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) struct RawFamily {
    pub(super) name: String,
    pub(super) monospace: bool,
    pub(super) weights: Vec<u16>,
}

/// Clamps an OpenType/CSS numeric weight into `100..=900`, defaulting non-finite values to `400`.
#[cfg_attr(any(target_os = "android", target_arch = "wasm32", target_vendor = "apple"), allow(dead_code))]
pub(super) fn clamp_weight(weight: f32) -> u16 {
    if !weight.is_finite() {
        return 400;
    }
    weight.round().clamp(100.0, 900.0) as u16
}

/// Adds every hundred-step weight (`100..=900`) covered by a variable `wght` axis range `[min, max]`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn push_weight_range(weights: &mut Vec<u16>, min: f32, max: f32) {
    if !min.is_finite() || !max.is_finite() || max <= min {
        return;
    }
    let mut step = 100u16;
    while step <= 900 {
        let w = f32::from(step);
        if w >= min && w <= max {
            weights.push(step);
        }
        step += 100;
    }
}

/// Maps CoreText's normalized `kCTFontWeightTrait` (`-1.0..=1.0`, Apple's `NSFontWeight` scale)
/// to the nearest CSS/OpenType hundred-step weight (`100..=900`).
#[cfg_attr(not(any(target_vendor = "apple", test)), allow(dead_code))]
pub(super) fn apple_weight_trait_to_css(trait_weight: f64) -> u16 {
    if !trait_weight.is_finite() {
        return 400;
    }
    // Apple NSFontWeight constants (AppKit NSFontDescriptor.h).
    const STOPS: [(f64, u16); 9] = [
        (-0.80, 100),
        (-0.60, 200),
        (-0.40, 300),
        (0.00, 400),
        (0.23, 500),
        (0.30, 600),
        (0.40, 700),
        (0.56, 800),
        (0.62, 900),
    ];
    STOPS
        .iter()
        .min_by(|(a, _), (b, _)| (trait_weight - a).abs().total_cmp(&(trait_weight - b).abs()))
        .map_or(400, |&(_, w)| w)
}

/// Filters hidden/blank names, merges case-insensitive duplicates, clamps and deduplicates
/// weights, and sorts case-insensitively by name (with lexicographic tie-breaking).
pub(super) fn finalize(raw: Vec<RawFamily>) -> Vec<InstalledFamily> {
    let mut by_lower: HashMap<String, usize> =
        HashMap::with_capacity_and_hasher(raw.len(), Default::default());
    let mut entries: Vec<(String, InstalledFamily)> = Vec::with_capacity(raw.len());

    for mut item in raw {
        let trimmed = item.name.trim();
        let trimmed_len = trimmed.len();
        if trimmed_len == 0 || trimmed.starts_with('.') { continue; }
        if let Some(idx) = with_lowercase(trimmed, |lower| by_lower.get(lower).copied()) {
            let existing = &mut entries[idx].1;
            existing.monospace |= item.monospace;
            existing.weights.extend(item.weights.into_iter().map(|w| w.clamp(100, 900)));
        } else {
            by_lower.insert(to_lowercase_owned(trimmed), entries.len());
            let name = if trimmed_len == item.name.len() { item.name } else { trimmed.to_owned() };
            item.weights.iter_mut().for_each(|w| *w = (*w).clamp(100, 900));
            entries.push((String::new(), InstalledFamily { name, monospace: item.monospace, weights: item.weights }));
        }
    }

    for (lower, idx) in by_lower {
        entries[idx].0 = lower;
    }
    for (_, family) in &mut entries {
        family.weights.sort_unstable();
        family.weights.dedup();
        if family.weights.is_empty() {
            family.weights.push(400);
        }
    }

    // Case-insensitive duplicates merge above, so every lowercase key is unique and the order is
    // total: unstable is exact.
    entries.sort_unstable_by(|(a_low, a), (b_low, b)| {
        a_low.cmp(b_low).then_with(|| a.name.cmp(&b.name))
    });
    entries.into_iter().map(|(_, family)| family).collect()
}

#[cfg(test)]
#[path = "installed_tests.rs"]
mod tests;
