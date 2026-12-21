//! Faces added to the process-wide font collection at runtime: via [`add_font`] on any
//! platform, and on web for the full Inter faces and `App::font_url_later`.
//!
//! A web app without Inter of its own embeds Inter cut to Latin, Greek and Cyrillic text
//! (`scripts/web-fonts.sh`) and fetches the full faces after its first frame only once shaped
//! text actually uses the cut faces or explicitly names Inter. The cut faces keep each of their
//! glyphs' outline, advance, kerning and layout features, so text they cover stays where it is
//! and only text they lacked moves. When faces arrive, every text system registers them in place
//! of any with the same family, width, style and weight, and drops what it shaped.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::blob::FontBlob as Blob;
use super::collection::{FamilyId, scan};

use super::FontState;

mod inter_demand;

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"),
    any(test, feature = "test-hooks"),
))]
pub use inter_demand::EmbeddedInterFetcher;
#[cfg(any(test, feature = "test-hooks"))]
pub use inter_demand::EmbeddedInterDemand;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"))]
pub use inter_demand::{FILES, embedded_inter, set_embedded_inter_fetcher};

/// Maximum byte length accepted for a single font blob registered at runtime (64 MiB).
pub const MAX_FONT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterMode {
    /// Replace any existing face with the same family, width, style, and effective weight.
    Replace,
    /// Append alongside earlier faces of the same family, width, style, and effective weight
    /// (for multi-subset lazy PUA icon fonts).
    Additive,
}

pub struct RegisteredFace {
    hash: u64,
    pub blob: Blob,
    families: Vec<String>,
    mode: RegisterMode,
}

#[derive(Default)]
pub struct Registry {
    pub faces: Vec<RegisteredFace>,
}

impl Registry {
    fn find(&self, hash: u64, bytes: &[u8]) -> Option<&[String]> {
        self.faces
            .iter()
            .find(|face| face.hash == hash && face.blob.data() == bytes)
            .map(|face| face.families.as_slice())
    }

    /// Pointer-and-length check for a repeat `&'static [u8]` registration without rehashing raw
    /// SFNT bytes.
    fn find_by_ptr(&self, bytes: &'static [u8]) -> Option<&[String]> {
        self.faces
            .iter()
            .find(|face| {
                let data = face.blob.data();
                data.len() == bytes.len() && std::ptr::eq(data.as_ptr(), bytes.as_ptr())
            })
            .map(|face| face.families.as_slice())
    }

    /// Inserts a pre-validated face if not already present. Returns its family names and whether
    /// it was newly added.
    fn insert(
        &mut self,
        hash: u64,
        blob: Blob,
        families: Vec<String>,
        mode: RegisterMode,
    ) -> (Vec<String>, bool) {
        if let Some(existing) = self.find(hash, blob.data()) {
            return (existing.to_vec(), false);
        }
        self.faces.push(RegisteredFace { hash, blob, families: families.clone(), mode });
        (families, true)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_with_limit(&mut self, bytes: Arc<[u8]>, max_bytes: usize) -> (Vec<String>, bool) {
        let Some(bytes) = super::woff2::decode_if_woff2(bytes, max_bytes) else {
            return (Vec::new(), false);
        };
        let hash = content_hash(&bytes);
        if let Some(existing) = self.find(hash, &bytes) {
            return (existing.to_vec(), false);
        }
        let blob = Blob::from_arc_slice(bytes);
        let families = extract_families(&blob);
        if families.is_empty() {
            return (Vec::new(), false);
        }
        self.insert(hash, blob, families, RegisterMode::Replace)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_static_with_limit(&mut self, bytes: &'static [u8], max_bytes: usize) -> (Vec<String>, bool) {
        if bytes.is_empty() || bytes.len() > max_bytes {
            return (Vec::new(), false);
        }
        if super::woff2::is_woff2(bytes) {
            let Some(decoded) = super::woff2::decode_woff2_for_registration(bytes, max_bytes) else {
                return (Vec::new(), false);
            };
            return self.add_with_limit(Arc::from(decoded), max_bytes);
        }
        if let Some(existing) = self.find_by_ptr(bytes) {
            return (existing.to_vec(), false);
        }
        let hash = content_hash(bytes);
        if let Some(existing) = self.find(hash, bytes) {
            return (existing.to_vec(), false);
        }
        let blob = Blob::from_static(bytes);
        let families = extract_families(&blob);
        if families.is_empty() {
            return (Vec::new(), false);
        }
        self.insert(hash, blob, families, RegisterMode::Replace)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_batch_with_limit(&mut self, faces: Vec<Vec<u8>>, max_bytes: usize) -> (Vec<String>, usize) {
        let mut names = Vec::new();
        let mut added = 0;
        for raw in faces {
            let (registered, is_new) = self.add_with_limit(Arc::from(raw), max_bytes);
            if is_new {
                added += 1;
            }
            for name in registered {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        (names, added)
    }
}

static ARRIVED: Mutex<Registry> = Mutex::new(Registry { faces: Vec::new() });
/// `ARRIVED`'s length, read without the lock on every frame and by [`crate::font_epoch`].
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

fn extract_families(blob: &Blob) -> Vec<String> {
    let Some(targets) = scan::probe_faces_meta(blob.data()) else {
        return Vec::new();
    };
    let mut families = Vec::new();
    for (name, _, _, _) in targets {
        if !families.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&name)) {
            families.push(name);
        }
    }
    families
}

/// Number of font blobs registered at runtime so far, read lock-free.
pub fn count() -> usize {
    COUNT.load(Ordering::Acquire)
}

/// Registers font bytes into the process-wide font collection at runtime, returning the
/// registered family names in registration order.
///
/// Accepts raw font file bytes (TTF, OTF, TTC, WOFF2, or variable fonts) as `Vec<u8>`, `&[u8]`,
/// `Box<[u8]>`, or `Arc<[u8]>`. Read font files off the UI thread and pass their bytes here;
/// this function performs no file I/O.
///
/// Every existing and future [`TextSystem`] picks up the added faces on its next sync (and
/// [`crate::measure`], [`crate::advance`], [`crate::ink`], and [`crate::font_epoch`] follow
/// immediately). Select a returned family with `Tx::set_font_families`,
/// `Runtime::set_font_families`, or `Family::Named`.
///
/// Empty slices, blobs larger than 64 MiB, and unrecognised font data are ignored and return an
/// empty list. Registering bytes that are already registered returns their family names without
/// duplicating data or advancing [`crate::font_epoch`].
///
/// ```no_run
/// let bytes: Vec<u8> = std::fs::read("path/to/MyFont.ttf").unwrap();
/// let families = rune_text::add_font(bytes);
/// assert!(!families.is_empty());
/// ```
pub fn add_font(bytes: impl Into<Arc<[u8]>>) -> Vec<String> {
    add_font_checked(bytes.into()).0
}

/// Registers static embedded font bytes (`&'static [u8]`) into the process-wide font collection
/// at runtime with zero heap copy for raw SFNT (TTF, OTF, TTC, or variable font) slices,
/// returning the registered family names in registration order.
///
/// Unlike [`add_font`], raw SFNT `&'static [u8]` slices are wrapped directly in a
/// `fontique::Blob` without copying the font bytes onto the heap. WOFF2 slices are still decoded
/// on demand when WOFF2 support is enabled. Repeat calls with the same static slice deduplicate
/// by pointer and length without rehashing raw SFNT bytes or advancing [`crate::font_epoch`].
pub fn add_static_font(bytes: &'static [u8]) -> Vec<String> {
    add_static_font_checked(bytes).0
}

/// Like [`add_static_font`], also returning whether the blob was newly registered (`false` when
/// rejected or already present).
#[doc(hidden)]
pub fn add_static_font_checked(bytes: &'static [u8]) -> (Vec<String>, bool) {
    add_static_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Replace)
}

/// Like [`add_static_font_checked`], registering additively so multiple deferred lazy PUA
/// subsets sharing a family, weight, and style coexist without replacing earlier subsets.
pub fn add_static_font_additive_checked(bytes: &'static [u8]) -> (Vec<String>, bool) {
    add_static_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Additive)
}

fn add_static_font_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    bytes: &'static [u8],
    mode: RegisterMode,
) -> (Vec<String>, bool) {
    if bytes.is_empty() || bytes.len() > MAX_FONT_BYTES {
        return (Vec::new(), false);
    }
    if super::woff2::is_woff2(bytes) {
        let Some(decoded) = super::woff2::decode_woff2_for_registration(bytes, MAX_FONT_BYTES) else {
            return (Vec::new(), false);
        };
        return add_sfnt_arc_into(registry, count, Arc::from(decoded), mode);
    }
    let ptr_hit = {
        let arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
        arrived.find_by_ptr(bytes).map(<[String]>::to_vec)
    };
    if let Some(existing) = ptr_hit {
        return (existing, false);
    }
    let hash = content_hash(bytes);
    let existing = {
        let arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
        arrived.find(hash, bytes).map(<[String]>::to_vec)
    };
    if let Some(existing) = existing {
        return (existing, false);
    }
    let blob = Blob::from_static(bytes);
    commit_blob_into(registry, count, hash, blob, mode)
}

/// Like [`add_font`], also returning whether the blob was newly registered (`false` when
/// rejected or already present).
#[doc(hidden)]
pub fn add_font_checked(bytes: Arc<[u8]>) -> (Vec<String>, bool) {
    add_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Replace)
}

/// Like [`add_font_checked`], registering additively so multiple Unicode-range on-demand subsets
/// sharing a family, weight, and style coexist without replacing earlier subsets.
pub fn add_font_additive_checked(bytes: Arc<[u8]>) -> (Vec<String>, bool) {
    add_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Additive)
}

fn add_font_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    bytes: Arc<[u8]>,
    mode: RegisterMode,
) -> (Vec<String>, bool) {
    let Some(bytes) = super::woff2::decode_if_woff2(bytes, MAX_FONT_BYTES) else {
        return (Vec::new(), false);
    };
    add_sfnt_arc_into(registry, count, bytes, mode)
}

fn add_sfnt_arc_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    bytes: Arc<[u8]>,
    mode: RegisterMode,
) -> (Vec<String>, bool) {
    let hash = content_hash(&bytes);
    let existing = {
        let arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
        arrived.find(hash, &bytes).map(<[String]>::to_vec)
    };
    if let Some(existing) = existing {
        return (existing, false);
    }
    let blob = Blob::from_arc_slice(bytes);
    commit_blob_into(registry, count, hash, blob, mode)
}

fn commit_blob_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    hash: u64,
    blob: Blob,
    mode: RegisterMode,
) -> (Vec<String>, bool) {
    let families = extract_families(&blob);
    if families.is_empty() {
        return (Vec::new(), false);
    }
    let mut arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
    let (families, added) = arrived.insert(hash, blob, families, mode);
    if added {
        count.store(arrived.faces.len(), Ordering::Release);
    }
    (families, added)
}

/// Decodes a single owned font buffer (dropping the compressed WOFF2 input before returning the
/// uncompressed SFNT `Vec<u8>`) and wraps it zero-copy in a `fontique::Blob`.
pub fn decode_owned_face_to_blob(raw: Vec<u8>, max_bytes: usize) -> Option<(u64, Blob)> {
    if raw.is_empty() || raw.len() > max_bytes {
        return None;
    }
    let sfnt = if super::woff2::is_woff2(&raw) {
        let decoded = super::woff2::decode_woff2_for_registration(&raw, max_bytes)?;
        drop(raw);
        decoded
    } else {
        raw
    };
    let hash = content_hash(&sfnt);
    Some((hash, Blob::from_vec(sfnt)))
}

/// Registers a single runtime-arrived face immediately (decoding WOFF2 in place and dropping any
/// temporary buffer before returning), returning its family names and whether it was newly added.
#[doc(hidden)]
pub fn arrive_one(raw: Vec<u8>) -> (Vec<String>, bool) {
    let Some((hash, blob)) = decode_owned_face_to_blob(raw, MAX_FONT_BYTES) else {
        return (Vec::new(), false);
    };
    let existing = {
        let arrived = ARRIVED.lock().unwrap_or_else(|e| e.into_inner());
        arrived.find(hash, blob.data()).map(<[String]>::to_vec)
    };
    if let Some(existing) = existing {
        return (existing, false);
    }
    commit_blob_into(&ARRIVED, &COUNT, hash, blob, RegisterMode::Replace)
}

/// Hands over a batch of faces atomically: decodes and validates each face one at a time
/// (dropping each temporary compressed, duplicate, or invalid buffer before decoding the next) and
/// inserts plus publishes the entire batch under one lock so concurrent readers never observe a
/// partial batch. Returns the deduplicated family names registered across the batch.
#[doc(hidden)]
pub fn arrive(faces: Vec<Vec<u8>>) -> Vec<String> {
    let mut staged: Vec<(u64, Blob, Vec<String>)> = Vec::with_capacity(faces.len());
    let mut names: Vec<String> = Vec::new();
    for raw in faces {
        let Some((hash, blob)) = decode_owned_face_to_blob(raw, MAX_FONT_BYTES) else {
            continue;
        };
        if let Some((_, _, existing)) =
            staged.iter().find(|(h, b, _)| *h == hash && b.data() == blob.data())
        {
            drop(blob);
            for name in existing {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            continue;
        }
        let existing = {
            let Ok(arrived) = ARRIVED.lock() else { return Vec::new() };
            arrived.find(hash, blob.data()).map(<[String]>::to_vec)
        };
        if let Some(existing) = existing {
            drop(blob);
            for name in existing {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            continue;
        }
        let families = extract_families(&blob);
        if families.is_empty() {
            drop(blob);
            continue;
        }
        for name in &families {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        staged.push((hash, blob, families));
    }
    if staged.is_empty() {
        return names;
    }
    let Ok(mut arrived) = ARRIVED.lock() else { return Vec::new() };
    let mut any_added = false;
    for (hash, blob, families) in staged {
        let (_, added) = arrived.insert(hash, blob, families, RegisterMode::Replace);
        any_added |= added;
    }
    if any_added {
        COUNT.store(arrived.faces.len(), Ordering::Release);
    }
    names
}

/// Isolated runtime-face registry for parallel unit tests exercising multi-window
/// `follow_full_faces` sharing without mutating process-wide `ARRIVED`.
#[cfg(any(test, feature = "test-hooks"))]
pub struct TestFaceRegistry {
    registry: Mutex<Registry>,
    count: AtomicUsize,
}

#[cfg(any(test, feature = "test-hooks"))]
impl TestFaceRegistry {
    pub fn new() -> Self {
        Self { registry: Mutex::new(Registry::default()), count: AtomicUsize::new(0) }
    }

    pub fn add_font(&self, bytes: impl Into<Arc<[u8]>>) -> Vec<String> {
        add_font_into(&self.registry, &self.count, bytes.into(), RegisterMode::Replace).0
    }

    pub fn behind(&self, ts: &FontState) -> bool {
        ts.registry_behind(&self.count)
    }

    pub fn follow(&self, ts: &mut FontState, slot: (&str, &str)) -> bool {
        ts.follow_from_registry(slot, &self.registry, &self.count)
    }
}

impl FontState {
    /// Whether runtime-added faces (or browser `document.fonts` updates on `wasm32`) arrived
    /// since this text system last followed them.
    #[doc(hidden)]
    #[inline]
    pub fn full_faces_behind(&self) -> bool {
        self.registry_behind(&COUNT)
    }

    #[inline]
    fn registry_behind(&self, count: &AtomicUsize) -> bool {
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        if super::platform_face::generation() != self.platform_font_gen {
            return true;
        }
        !self.isolated && count.load(Ordering::Acquire) > self.faces_taken
    }

    /// Takes up the faces that arrived since it last looked; true when any did.
    #[doc(hidden)]
    #[inline]
    pub fn follow_full_faces(&mut self, slot: (&str, &str)) -> bool {
        if !self.registry_behind(&COUNT) {
            return false;
        }
        self.follow_from_registry(slot, &ARRIVED, &COUNT)
    }

    #[cold]
    #[inline(never)]
    fn follow_from_registry(&mut self, slot: (&str, &str), registry: &Mutex<Registry>, count: &AtomicUsize) -> bool {
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        let platform_changed = {
            let current = super::platform_face::generation();
            if current != self.platform_font_gen {
                self.platform_font_gen = current;
                true
            } else {
                false
            }
        };
        #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
        let platform_changed = false;

        if self.isolated || count.load(Ordering::Acquire) <= self.faces_taken {
            if platform_changed {
                self.drop_shaped();
                return true;
            }
            return false;
        }
        if let Some(shared) = self.shared_fonts.clone() {
            let mut state = shared.faces_applied.lock().unwrap_or_else(|e| e.into_inner());
            let (total, to_swap, batch_replaced_inter) = {
                let arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
                let total = arrived.faces.len();
                if total > state.applied {
                    let slice = &arrived.faces[state.applied..total];
                    let replaced_inter = slice.iter().any(|f| {
                        f.mode == RegisterMode::Replace
                            && f.families.iter().any(|name| name.eq_ignore_ascii_case("Inter"))
                    });
                    let to_swap = slice.iter().map(|f| (f.blob.clone(), f.mode)).collect::<Vec<_>>();
                    (total, to_swap, replaced_inter)
                } else {
                    (total, Vec::new(), false)
                }
            };
            if !to_swap.is_empty() {
                let declared = super::face_weights::declared_snapshot();
                let added_ids = self.apply_faces_with(&to_swap, declared);
                for id in added_ids {
                    if !state.families.contains(&id) {
                        state.families.push(id);
                    }
                }
                state.replaced_inter |= batch_replaced_inter;
                state.applied = total;
            }
            let (shared_families, replaced_inter) = if total > self.faces_taken {
                (state.families.clone(), state.replaced_inter)
            } else {
                (Vec::new(), false)
            };
            drop(state);
            if total <= self.faces_taken {
                if platform_changed {
                    self.drop_shaped();
                    return true;
                }
                return false;
            }
            if replaced_inter {
                self.has_embedded_inter = false;
            }
            for id in shared_families {
                if !self.fallbacks.own_families.contains(&id) {
                    self.fallbacks.own_families.push(id);
                }
            }
            self.faces_taken = total;
            self.fallbacks.clear_color_family_cache();
            self.sync_cjk_fallbacks(slot);
            self.drop_shaped();
            self.sync_fonts_gauge();
            return true;
        }
        let faces: Vec<(Blob, RegisterMode)> = {
            let arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
            arrived.faces[self.faces_taken..]
                .iter()
                .map(|f| (f.blob.clone(), f.mode))
                .collect()
        };
        if faces.is_empty() {
            if platform_changed {
                self.drop_shaped();
                return true;
            }
            return false;
        }
        self.faces_taken += faces.len();
        let declared = super::face_weights::declared_snapshot();
        let _added = self.apply_faces_with(&faces, declared);
        self.sync_cjk_fallbacks(slot);
        self.drop_shaped();
        self.sync_fonts_gauge();
        true
    }

    /// Registers each face in place of those with its family, width, style and effective weight,
    /// applying any declared [`super::face_weights::FaceWeights`] overrides and recording registered families in
    /// `fallbacks.own_families` to match boot-time registration.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn swap_faces(&mut self, faces: &[Blob]) -> Vec<FamilyId> {
        let declared = super::face_weights::declared_snapshot();
        self.swap_faces_with(faces, declared)
    }

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn swap_faces_with(
        &mut self,
        faces: &[Blob],
        declared: &[super::face_weights::FaceWeights],
    ) -> Vec<FamilyId> {
        let entries: Vec<(Blob, RegisterMode)> =
            faces.iter().map(|b| (b.clone(), RegisterMode::Replace)).collect();
        self.apply_faces_with(&entries, declared)
    }

    fn apply_faces_with(
        &mut self,
        faces: &[(Blob, RegisterMode)],
        declared: &[super::face_weights::FaceWeights],
    ) -> Vec<FamilyId> {
        self.fallbacks.clear_color_family_cache();
        let mut added_families = Vec::new();
        for (blob, mode) in faces {
            let mut ids = match mode {
                RegisterMode::Replace => super::face_weights::replace_blob_with(
                    &mut self.fonts,
                    &mut self.family_aliases,
                    blob.clone(),
                    declared,
                ),
                RegisterMode::Additive => super::face_weights::register_blob_with(
                    &mut self.fonts,
                    &mut self.family_aliases,
                    blob.clone(),
                    declared,
                ),
            };
            rune_core::sort::small_sort_unstable_by(&mut ids, |a, b| a < b);
            for id in ids {
                if *mode == RegisterMode::Replace
                    && self
                        .fonts
                        .family_name(id)
                        .is_some_and(|name| name.eq_ignore_ascii_case("Inter"))
                {
                    self.has_embedded_inter = false;
                }
                if !self.fallbacks.own_families.contains(&id) {
                    self.fallbacks.own_families.push(id);
                }
                if !added_families.contains(&id) {
                    added_families.push(id);
                }
            }
        }
        added_families
    }
}
