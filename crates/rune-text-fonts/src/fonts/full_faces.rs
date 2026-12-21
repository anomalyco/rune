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
use std::sync::{Arc, Mutex, MutexGuard};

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
    /// Lazily populated SipHash-1-3 digest of `blob.data()`, computed only once two or more
    /// same-length candidates collide (or a caller already hashed the bytes).
    hash: Option<u64>,
    pub blob: Blob,
    families: Vec<String>,
    mode: RegisterMode,
}

#[derive(Default)]
pub struct Registry {
    pub faces: Vec<RegisteredFace>,
}

struct RegistryPoisoned;

enum LengthProbe {
    Hit(Vec<String>),
    UniqueLen,
    SameLen(Vec<(Blob, Option<u64>)>),
}

impl Registry {
    /// Returns the index of an existing face matching `bytes` by live pointer-and-length or exact
    /// content. Skips SipHash-1-3 hashing when no existing face shares `bytes.len()`, compares
    /// bytes directly for a single unhashed same-length candidate, and lazily computes and caches
    /// SipHash-1-3 digests once multiple same-length candidates exist (always confirming byte
    /// equality before deduplicating).
    fn find_index_mut(&mut self, bytes: &[u8], incoming_hash: &mut Option<u64>) -> Option<usize> {
        let mut same_len_count = 0usize;
        let mut single_idx = 0usize;
        for (i, face) in self.faces.iter().enumerate() {
            let data = face.blob.data();
            if data.len() != bytes.len() {
                continue;
            }
            // Both `face.blob` and `bytes` are simultaneously live immutable non-empty slices.
            if std::ptr::eq(data.as_ptr(), bytes.as_ptr()) {
                return Some(i);
            }
            same_len_count += 1;
            single_idx = i;
        }
        if same_len_count == 0 {
            return None;
        }
        if same_len_count == 1 && incoming_hash.is_none() && self.faces[single_idx].hash.is_none() {
            if self.faces[single_idx].blob.data() == bytes {
                return Some(single_idx);
            }
            return None;
        }
        let hash = *incoming_hash.get_or_insert_with(|| content_hash(bytes));
        for (i, face) in self.faces.iter_mut().enumerate() {
            let data = face.blob.data();
            if data.len() != bytes.len() {
                continue;
            }
            let face_hash = *face.hash.get_or_insert_with(|| content_hash(data));
            if face_hash == hash && data == bytes {
                return Some(i);
            }
        }
        None
    }

    /// Probes under the registry lock for an exact live pointer-and-length hit or collects
    /// same-length candidates to compare/hash outside the lock.
    fn probe_same_len(&self, bytes: &[u8]) -> LengthProbe {
        let mut matches = Vec::new();
        for face in &self.faces {
            let data = face.blob.data();
            if data.len() != bytes.len() {
                continue;
            }
            // Both `face.blob` and `bytes` are simultaneously live immutable non-empty slices.
            if std::ptr::eq(data.as_ptr(), bytes.as_ptr()) {
                return LengthProbe::Hit(face.families.clone());
            }
            matches.push((face.blob.clone(), face.hash));
        }
        if matches.is_empty() {
            LengthProbe::UniqueLen
        } else {
            LengthProbe::SameLen(matches)
        }
    }

    fn families_by_blob_id(&self, id: u64) -> Option<Vec<String>> {
        self.faces.iter().find(|face| face.blob.id() == id).map(|face| face.families.clone())
    }

    fn push_new(
        &mut self,
        hash: Option<u64>,
        blob: Blob,
        families: Vec<String>,
        mode: RegisterMode,
    ) -> (Vec<String>, bool) {
        self.faces.push(RegisteredFace { hash, blob, families: families.clone(), mode });
        (families, true)
    }

    /// Inserts a pre-validated face if not already present. Returns its family names and whether
    /// it was newly added.
    fn insert(
        &mut self,
        mut hash: Option<u64>,
        blob: Blob,
        families: Vec<String>,
        mode: RegisterMode,
    ) -> (Vec<String>, bool) {
        if let Some(idx) = self.find_index_mut(blob.data(), &mut hash) {
            return (self.faces[idx].families.clone(), false);
        }
        self.push_new(hash, blob, families, mode)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_with_limit(&mut self, bytes: Arc<[u8]>, max_bytes: usize) -> (Vec<String>, bool) {
        let Some(bytes) = super::woff2::decode_if_woff2(bytes, max_bytes) else {
            return (Vec::new(), false);
        };
        if rune_font::face_count(&bytes).is_err() {
            return (Vec::new(), false);
        }
        let mut hash = None;
        if let Some(idx) = self.find_index_mut(&bytes, &mut hash) {
            return (self.faces[idx].families.clone(), false);
        }
        let blob = Blob::from_arc_slice(bytes);
        let families = extract_families(&blob);
        if families.is_empty() {
            return (Vec::new(), false);
        }
        self.push_new(hash, blob, families, RegisterMode::Replace)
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
        if rune_font::face_count(bytes).is_err() {
            return (Vec::new(), false);
        }
        let mut hash = None;
        if let Some(idx) = self.find_index_mut(bytes, &mut hash) {
            return (self.faces[idx].families.clone(), false);
        }
        let blob = Blob::from_static(bytes);
        let families = extract_families(&blob);
        if families.is_empty() {
            return (Vec::new(), false);
        }
        self.push_new(hash, blob, families, RegisterMode::Replace)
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
            push_unique_owned(&mut names, registered);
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

fn lock_registry(
    registry: &Mutex<Registry>,
    recover_poison: bool,
) -> Result<MutexGuard<'_, Registry>, RegistryPoisoned> {
    match registry.lock() {
        Ok(guard) => Ok(guard),
        Err(poisoned) if recover_poison => Ok(poisoned.into_inner()),
        Err(_) => Err(RegistryPoisoned),
    }
}

/// Checks `registry` for a duplicate of `bytes` while running any byte comparison and lazy
/// SipHash-1-3 digest computation outside the mutex, backfilling newly computed digests by blob ID.
fn find_duplicate_outside_lock(
    registry: &Mutex<Registry>,
    bytes: &[u8],
    incoming_hash: &mut Option<u64>,
    recover_poison: bool,
) -> Result<Option<Vec<String>>, RegistryPoisoned> {
    let candidates = {
        let arrived = lock_registry(registry, recover_poison)?;
        match arrived.probe_same_len(bytes) {
            LengthProbe::Hit(families) => return Ok(Some(families)),
            LengthProbe::UniqueLen => return Ok(None),
            LengthProbe::SameLen(candidates) => candidates,
        }
    };
    if candidates.len() == 1 && incoming_hash.is_none() && candidates[0].1.is_none() {
        if candidates[0].0.data() != bytes {
            return Ok(None);
        }
        let id = candidates[0].0.id();
        let arrived = lock_registry(registry, recover_poison)?;
        return Ok(arrived.families_by_blob_id(id));
    }
    let hash = *incoming_hash.get_or_insert_with(|| content_hash(bytes));
    let mut computed: Vec<(u64, u64)> = Vec::new();
    let mut matched_id: Option<u64> = None;
    for (blob, cached) in &candidates {
        let data = blob.data();
        let face_hash = match *cached {
            Some(h) => h,
            None => {
                let h = content_hash(data);
                computed.push((blob.id(), h));
                h
            }
        };
        if face_hash == hash && data == bytes {
            matched_id = Some(blob.id());
            break;
        }
    }
    if computed.is_empty() && matched_id.is_none() {
        return Ok(None);
    }
    let mut arrived = lock_registry(registry, recover_poison)?;
    for (id, face_hash) in computed {
        if let Some(face) = arrived.faces.iter_mut().find(|f| f.blob.id() == id) {
            face.hash = Some(face_hash);
        }
    }
    Ok(matched_id.and_then(|id| arrived.families_by_blob_id(id)))
}

fn push_unique_names(names: &mut Vec<String>, extra: &[String]) {
    for name in extra {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
}

fn push_unique_owned(names: &mut Vec<String>, extra: Vec<String>) {
    for name in extra {
        if !names.contains(&name) {
            names.push(name);
        }
    }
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
    if rune_font::face_count(bytes).is_err() {
        return (Vec::new(), false);
    }
    let mut hash = None;
    if let Ok(Some(existing)) = find_duplicate_outside_lock(registry, bytes, &mut hash, true) {
        return (existing, false);
    }
    commit_blob_into(registry, count, hash, Blob::from_static(bytes), mode)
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
    if rune_font::face_count(&bytes).is_err() {
        return (Vec::new(), false);
    }
    let mut hash = None;
    if let Ok(Some(existing)) = find_duplicate_outside_lock(registry, &bytes, &mut hash, true) {
        return (existing, false);
    }
    commit_blob_into(registry, count, hash, Blob::from_arc_slice(bytes), mode)
}

fn commit_blob_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    hash: Option<u64>,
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

fn decode_owned_sfnt(raw: Vec<u8>, max_bytes: usize) -> Option<Blob> {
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
    Some(Blob::from_vec(sfnt))
}

/// Decodes a single owned font buffer (dropping the compressed WOFF2 input before returning the
/// uncompressed SFNT `Vec<u8>`) and wraps it zero-copy in a `fontique::Blob`.
pub fn decode_owned_face_to_blob(raw: Vec<u8>, max_bytes: usize) -> Option<(u64, Blob)> {
    let blob = decode_owned_sfnt(raw, max_bytes)?;
    Some((content_hash(blob.data()), blob))
}

/// Registers a single runtime-arrived face immediately (decoding WOFF2 in place and dropping any
/// temporary buffer before returning), returning its family names and whether it was newly added.
#[doc(hidden)]
pub fn arrive_one(raw: Vec<u8>) -> (Vec<String>, bool) {
    let Some(blob) = decode_owned_sfnt(raw, MAX_FONT_BYTES) else {
        return (Vec::new(), false);
    };
    if rune_font::face_count(blob.data()).is_err() {
        return (Vec::new(), false);
    }
    let mut hash = None;
    if let Ok(Some(existing)) = find_duplicate_outside_lock(&ARRIVED, blob.data(), &mut hash, true) {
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
    arrive_into(&ARRIVED, &COUNT, faces)
}

fn arrive_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    faces: Vec<Vec<u8>>,
) -> Vec<String> {
    let mut staged = Registry { faces: Vec::with_capacity(faces.len()) };
    let mut names: Vec<String> = Vec::new();
    for raw in faces {
        let Some(blob) = decode_owned_sfnt(raw, MAX_FONT_BYTES) else {
            continue;
        };
        if rune_font::face_count(blob.data()).is_err() {
            drop(blob);
            continue;
        }
        let mut hash = None;
        if let Some(idx) = staged.find_index_mut(blob.data(), &mut hash) {
            drop(blob);
            push_unique_names(&mut names, &staged.faces[idx].families);
            continue;
        }
        let Ok(existing) = find_duplicate_outside_lock(registry, blob.data(), &mut hash, false) else {
            return Vec::new();
        };
        if let Some(existing) = existing {
            drop(blob);
            push_unique_owned(&mut names, existing);
            continue;
        }
        let families = extract_families(&blob);
        if families.is_empty() {
            drop(blob);
            continue;
        }
        push_unique_names(&mut names, &families);
        staged.faces.push(RegisteredFace { hash, blob, families, mode: RegisterMode::Replace });
    }
    if staged.faces.is_empty() {
        return names;
    }
    let Ok(mut arrived) = registry.lock() else { return Vec::new() };
    let mut any_added = false;
    for face in staged.faces {
        let (_, added) = arrived.insert(face.hash, face.blob, face.families, face.mode);
        any_added |= added;
    }
    if any_added {
        count.store(arrived.faces.len(), Ordering::Release);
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

#[cfg(test)]
mod tests;
