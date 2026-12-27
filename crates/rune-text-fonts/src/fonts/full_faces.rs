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
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_text_types::font_types::{FontFace, normalize_unicode_ranges};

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

type FaceRanges = Option<Arc<[RangeInclusive<u32>]>>;

fn pack_ranges(ranges: &[RangeInclusive<u32>]) -> FaceRanges {
    if ranges.is_empty() { return None; }
    let norm = normalize_unicode_ranges(ranges.iter().cloned());
    (!norm.is_empty()).then(|| Arc::from(norm))
}

pub struct RegisteredFace {
    /// Lazily populated SipHash-1-3 digest of `blob.data()`, computed only once two or more
    /// same-length candidates collide (or a caller already hashed the bytes).
    hash: Option<u64>,
    pub blob: Blob,
    families: Vec<String>,
    mode: RegisterMode,
    unicode_ranges: FaceRanges,
}

#[derive(Default)]
pub struct Registry {
    pub faces: Vec<RegisteredFace>,
}

enum LengthProbe {
    Hit(Vec<String>),
    Suffix(usize, Vec<(Blob, Option<u64>)>),
}

#[derive(Default)]
struct SeenReg {
    checked_len: usize,
    same_len: usize,
    unhashed: Option<Blob>,
}

struct StagedFace {
    face: RegisteredFace,
    seen: SeenReg,
}

impl Registry {
    #[cfg(any(test, feature = "test-hooks"))]
    fn find_index_mut(&mut self, bytes: &[u8], incoming_hash: &mut Option<u64>) -> Option<usize> {
        let (mut same_len_count, mut single_idx) = (0usize, 0usize);
        for (i, face) in self.faces.iter().enumerate() {
            let data = face.blob.data();
            if data.len() != bytes.len() { continue; }
            if std::ptr::eq(data.as_ptr(), bytes.as_ptr()) { return Some(i); }
            same_len_count += 1;
            single_idx = i;
        }
        if same_len_count == 0 { return None; }
        if same_len_count == 1 && incoming_hash.is_none() && self.faces[single_idx].hash.is_none() {
            return if self.faces[single_idx].blob.data() == bytes { Some(single_idx) } else { None };
        }
        let hash = *incoming_hash.get_or_insert_with(|| content_hash(bytes));
        for (i, face) in self.faces.iter_mut().enumerate() {
            let data = face.blob.data();
            if data.len() != bytes.len() { continue; }
            if *face.hash.get_or_insert_with(|| content_hash(data)) == hash && data == bytes {
                return Some(i);
            }
        }
        None
    }

    /// Probes the append-only suffix `faces[start..]` under the registry lock for a live
    /// pointer-and-length hit or snapshots same-length candidates (never hashing or reading bytes).
    fn probe_same_len_from(&self, start: usize, bytes: &[u8], ranges: &[RangeInclusive<u32>]) -> LengthProbe {
        let mut matches = Vec::new();
        for face in &self.faces[start..] {
            if face.unicode_ranges.as_deref().unwrap_or(&[]) != ranges { continue; }
            let data = face.blob.data();
            if data.len() != bytes.len() { continue; }
            // Both `face.blob` and `bytes` are simultaneously live immutable non-empty slices.
            if std::ptr::eq(data.as_ptr(), bytes.as_ptr()) {
                return LengthProbe::Hit(face.families.clone());
            }
            matches.push((face.blob.clone(), face.hash));
        }
        LengthProbe::Suffix(self.faces.len(), matches)
    }

    fn backfill(&mut self, entries: &mut Vec<(u64, u64)>) {
        for (id, hash) in entries.drain(..) {
            if let Some(face) = self.faces.iter_mut().find(|f| f.blob.id() == id) {
                face.hash = Some(hash);
            }
        }
    }

    fn families_by_blob_id(&self, id: u64) -> Option<Vec<String>> {
        self.faces.iter().find(|face| face.blob.id() == id).map(|face| face.families.clone())
    }

    fn push_new(&mut self, hash: Option<u64>, blob: Blob, families: Vec<String>, mode: RegisterMode, unicode_ranges: FaceRanges) -> (Vec<String>, bool) {
        self.faces.push(RegisteredFace { hash, blob, families: families.clone(), mode, unicode_ranges });
        (families, true)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn add_sfnt_mut<B: AsRef<[u8]>>(&mut self, raw: B, to_blob: fn(B) -> Blob) -> (Vec<String>, bool) {
        if rune_font::face_count(raw.as_ref()).is_err() { return (Vec::new(), false); }
        let mut hash = None;
        if let Some(idx) = self.find_index_mut(raw.as_ref(), &mut hash) {
            return (self.faces[idx].families.clone(), false);
        }
        let families = extract_families(raw.as_ref());
        if families.is_empty() { return (Vec::new(), false); }
        self.push_new(hash, to_blob(raw), families, RegisterMode::Replace, None)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_with_limit(&mut self, bytes: Arc<[u8]>, max_bytes: usize) -> (Vec<String>, bool) {
        let Some(bytes) = super::woff2::decode_if_woff2(bytes, max_bytes) else {
            return (Vec::new(), false);
        };
        self.add_sfnt_mut(bytes, Blob::from_arc_slice)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_static_with_limit(&mut self, bytes: &'static [u8], max_bytes: usize) -> (Vec<String>, bool) {
        if bytes.is_empty() || bytes.len() > max_bytes { return (Vec::new(), false); }
        if super::woff2::is_woff2(bytes) {
            let Some(decoded) = super::woff2::decode_woff2_for_registration(bytes, max_bytes) else {
                return (Vec::new(), false);
            };
            return self.add_with_limit(Arc::from(decoded), max_bytes);
        }
        self.add_sfnt_mut(bytes, Blob::from_static)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn add_batch_with_limit(&mut self, faces: Vec<Vec<u8>>, max_bytes: usize) -> (Vec<String>, usize) {
        let (mut names, mut added) = (Vec::new(), 0);
        for raw in faces {
            let (registered, is_new) = self.add_with_limit(Arc::from(raw), max_bytes);
            if is_new { added += 1; }
            push_unique(&mut names, registered);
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

fn hash_with_backfill(blob: &Blob, cached: Option<u64>, pending: &mut Vec<(u64, u64)>) -> u64 {
    if let Some(h) = cached { return h; }
    let id = blob.id();
    if let Some(&(_, h)) = pending.iter().find(|&&(pid, _)| pid == id) { return h; }
    let h = content_hash(blob.data());
    pending.push((id, h));
    h
}

/// Compares `bytes` against newly snapshotted same-length registered `candidates` strictly outside
/// the registry mutex, returning a matching registered `Blob::id()` or updating `seen`,
/// `incoming_hash`, and `backfill` without re-comparing indices already covered by `seen`.
fn check_reg_candidates(
    bytes: &[u8],
    incoming_hash: &mut Option<u64>,
    seen: &mut SeenReg,
    candidates: Vec<(Blob, Option<u64>)>,
    extra_same_len: usize,
    backfill: &mut Vec<(u64, u64)>,
) -> Option<u64> {
    if candidates.is_empty() { return None; }
    let next_reg_same = seen.same_len + candidates.len();
    if next_reg_same + extra_same_len == 1 && incoming_hash.is_none() && candidates[0].1.is_none() {
        if candidates[0].0.data() == bytes { return Some(candidates[0].0.id()); }
        seen.same_len = 1;
        seen.unhashed = candidates.into_iter().next().map(|(blob, _)| blob);
        return None;
    }
    let hash = *incoming_hash.get_or_insert_with(|| content_hash(bytes));
    if let Some(prev) = seen.unhashed.take() {
        hash_with_backfill(&prev, None, backfill);
    }
    for (blob, cached) in &candidates {
        if hash_with_backfill(blob, *cached, backfill) == hash && blob.data() == bytes {
            return Some(blob.id());
        }
    }
    seen.same_len = next_reg_same;
    None
}

fn push_unique<S: AsRef<str> + Into<String>>(names: &mut Vec<String>, extra: impl IntoIterator<Item = S>) {
    for name in extra {
        if !names.iter().any(|existing| existing.as_str() == name.as_ref()) {
            names.push(name.into());
        }
    }
}

fn extract_families(bytes: &[u8]) -> Vec<String> {
    let Some(targets) = scan::probe_faces_meta(bytes) else {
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
    add_static_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Replace, None)
}

/// Registers font bytes with a [`FontFace`] descriptor (such as CSS `unicode-range`).
/// Faces with non-empty ranges register additively so multiple subsets of one family coexist.
pub fn add_font_with(bytes: impl Into<Arc<[u8]>>, face: FontFace) -> Vec<String> {
    add_font_with_checked(bytes.into(), face).0
}

/// Zero-copy static-slice counterpart of [`add_font_with`].
pub fn add_static_font_with(bytes: &'static [u8], face: FontFace) -> Vec<String> {
    add_static_font_with_checked(bytes, face).0
}

/// Like [`add_font_with`], also returning whether the face was newly registered.
#[doc(hidden)]
pub fn add_font_with_checked(bytes: Arc<[u8]>, face: FontFace) -> (Vec<String>, bool) {
    let ranges = pack_ranges(face.ranges());
    let mode = if ranges.is_some() { RegisterMode::Additive } else { RegisterMode::Replace };
    add_font_into(&ARRIVED, &COUNT, bytes, mode, ranges)
}

/// Like [`add_static_font_with`], also returning whether the face was newly registered.
#[doc(hidden)]
pub fn add_static_font_with_checked(bytes: &'static [u8], face: FontFace) -> (Vec<String>, bool) {
    let ranges = pack_ranges(face.ranges());
    let mode = if ranges.is_some() { RegisterMode::Additive } else { RegisterMode::Replace };
    add_static_font_into(&ARRIVED, &COUNT, bytes, mode, ranges)
}

/// Like [`add_static_font_checked`], registering additively so multiple deferred lazy PUA
/// subsets sharing a family, weight, and style coexist without replacing earlier subsets.
pub fn add_static_font_additive_checked(bytes: &'static [u8]) -> (Vec<String>, bool) {
    add_static_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Additive, None)
}

fn add_static_font_into(registry: &Mutex<Registry>, count: &AtomicUsize, bytes: &'static [u8], mode: RegisterMode, ranges: FaceRanges) -> (Vec<String>, bool) {
    if bytes.is_empty() || bytes.len() > MAX_FONT_BYTES { return (Vec::new(), false); }
    if super::woff2::is_woff2(bytes) {
        let Some(decoded) = super::woff2::decode_woff2_for_registration(bytes, MAX_FONT_BYTES) else { return (Vec::new(), false); };
        return add_sfnt_arc_into(registry, count, Arc::from(decoded), mode, ranges);
    }
    register_sfnt_into(registry, count, bytes, mode, ranges, Blob::from_static)
}

/// Like [`add_font`], also returning whether the blob was newly registered (`false` when
/// rejected or already present).
#[doc(hidden)]
pub fn add_font_checked(bytes: Arc<[u8]>) -> (Vec<String>, bool) {
    add_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Replace, None)
}

/// Like [`add_font_checked`], registering additively so multiple Unicode-range on-demand subsets
/// sharing a family, weight, and style coexist without replacing earlier subsets.
pub fn add_font_additive_checked(bytes: Arc<[u8]>) -> (Vec<String>, bool) {
    add_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Additive, None)
}

/// Like [`add_font_additive_checked`], keeping `ranges` as a post-load `unicode-range` restriction.
pub fn add_font_additive_with_ranges_checked(bytes: Arc<[u8]>, ranges: &[RangeInclusive<u32>]) -> (Vec<String>, bool) {
    add_font_into(&ARRIVED, &COUNT, bytes, RegisterMode::Additive, pack_ranges(ranges))
}

fn add_font_into(registry: &Mutex<Registry>, count: &AtomicUsize, bytes: Arc<[u8]>, mode: RegisterMode, ranges: FaceRanges) -> (Vec<String>, bool) {
    let Some(bytes) = super::woff2::decode_if_woff2(bytes, MAX_FONT_BYTES) else { return (Vec::new(), false); };
    add_sfnt_arc_into(registry, count, bytes, mode, ranges)
}

fn add_sfnt_arc_into(registry: &Mutex<Registry>, count: &AtomicUsize, bytes: Arc<[u8]>, mode: RegisterMode, ranges: FaceRanges) -> (Vec<String>, bool) {
    register_sfnt_into(registry, count, bytes, mode, ranges, Blob::from_arc_slice)
}

/// Registers an SFNT/TTC buffer using an append-only snapshot loop so all byte comparisons,
/// SipHash-1-3 digests, and metadata extraction execute strictly outside `registry`'s mutex.
fn register_sfnt_into<B: AsRef<[u8]>>(registry: &Mutex<Registry>, count: &AtomicUsize, raw: B, mode: RegisterMode, ranges: FaceRanges, to_blob: fn(B) -> Blob) -> (Vec<String>, bool) {
    if crate::fonts::WEB_PLATFORM_TEXT { return (Vec::new(), false); }
    if rune_font::face_count(raw.as_ref()).is_err() { return (Vec::new(), false); }
    let (mut seen, mut hash, mut backfill, mut families) = (SeenReg::default(), None, Vec::new(), None);
    loop {
        let candidates = {
            let mut arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
            arrived.backfill(&mut backfill);
            match arrived.probe_same_len_from(seen.checked_len, raw.as_ref(), ranges.as_deref().unwrap_or(&[])) {
                LengthProbe::Hit(existing) => return (existing, false),
                LengthProbe::Suffix(new_len, candidates) => {
                    seen.checked_len = new_len;
                    if candidates.is_empty() && let Some(fams) = families.take() {
                        let res = arrived.push_new(hash, to_blob(raw), fams, mode, ranges);
                        count.store(arrived.faces.len(), Ordering::Release);
                        return res;
                    }
                    candidates
                }
            }
        };
        if let Some(id) = check_reg_candidates(raw.as_ref(), &mut hash, &mut seen, candidates, 0, &mut backfill) {
            let mut arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
            arrived.backfill(&mut backfill);
            if let Some(existing) = arrived.families_by_blob_id(id) { return (existing, false); }
        }
        if families.is_none() {
            let extracted = extract_families(raw.as_ref());
            if extracted.is_empty() {
                if !backfill.is_empty() {
                    registry.lock().unwrap_or_else(|e| e.into_inner()).backfill(&mut backfill);
                }
                return (Vec::new(), false);
            }
            families = Some(extracted);
        }
    }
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
    register_sfnt_into(&ARRIVED, &COUNT, blob, RegisterMode::Replace, None, std::convert::identity)
}

/// Hands over a batch of faces atomically: decodes and validates each face one at a time
/// (dropping each temporary compressed, duplicate, or invalid buffer before decoding the next) and
/// inserts plus publishes the entire batch under one lock so concurrent readers never observe a
/// partial batch. Returns the deduplicated family names registered across the batch.
#[doc(hidden)]
pub fn arrive(faces: Vec<Vec<u8>>) -> Vec<String> {
    arrive_into(&ARRIVED, &COUNT, faces)
}

fn arrive_into(registry: &Mutex<Registry>, count: &AtomicUsize, faces: Vec<Vec<u8>>) -> Vec<String> {
    if crate::fonts::WEB_PLATFORM_TEXT { return Vec::new(); }
    let (mut staged, mut names, mut backfill): (Vec<StagedFace>, Vec<String>, Vec<(u64, u64)>) =
        (Vec::with_capacity(faces.len()), Vec::new(), Vec::new());
    for raw in faces {
        let Some(blob) = decode_owned_sfnt(raw, MAX_FONT_BYTES) else { continue; };
        if rune_font::face_count(blob.data()).is_err() { continue; }
        let (new_len, candidates) = {
            let Ok(mut arrived) = registry.lock() else { return Vec::new() };
            arrived.backfill(&mut backfill);
            match arrived.probe_same_len_from(0, blob.data(), &[]) {
                LengthProbe::Hit(existing) => { push_unique(&mut names, existing); continue; }
                LengthProbe::Suffix(new_len, candidates) => (new_len, candidates),
            }
        };
        let len = blob.len();
        let staged_same = staged.iter().filter(|s| s.face.blob.len() == len).count();
        let need_hash = candidates.len() + staged_same >= 2
            || candidates.iter().any(|(_, h)| h.is_some())
            || staged.iter().any(|s| s.face.blob.len() == len && s.face.hash.is_some());
        let mut hash = if need_hash { Some(content_hash(blob.data())) } else { None };
        let mut staged_dup = None;
        for (i, item) in staged.iter_mut().enumerate() {
            let data = item.face.blob.data();
            if data.len() != len { continue; }
            if let Some(h) = hash {
                let sh = *item.face.hash.get_or_insert_with(|| content_hash(data));
                if let Some(prev) = item.seen.unhashed.take() { hash_with_backfill(&prev, None, &mut backfill); }
                if sh == h && data == blob.data() { staged_dup = Some(i); break; }
            } else if data == blob.data() {
                staged_dup = Some(i);
                break;
            }
        }
        if let Some(idx) = staged_dup {
            push_unique(&mut names, staged[idx].face.families.iter().map(String::as_str));
            continue;
        }
        let mut seen = SeenReg { checked_len: new_len, same_len: 0, unhashed: None };
        if let Some(id) = check_reg_candidates(blob.data(), &mut hash, &mut seen, candidates, staged_same, &mut backfill) {
            let Ok(mut arrived) = registry.lock() else { return Vec::new() };
            arrived.backfill(&mut backfill);
            if let Some(existing) = arrived.families_by_blob_id(id) { push_unique(&mut names, existing); }
            continue;
        }
        let families = extract_families(blob.data());
        if families.is_empty() { continue; }
        push_unique(&mut names, families.iter().map(String::as_str));
        staged.push(StagedFace { face: RegisteredFace { hash, blob, families, mode: RegisterMode::Replace, unicode_ranges: None }, seen });
    }
    if !commit_staged_into(registry, count, staged, &mut names, &mut backfill) { return Vec::new(); }
    names
}

fn commit_staged_into(
    registry: &Mutex<Registry>,
    count: &AtomicUsize,
    mut staged: Vec<StagedFace>,
    names: &mut Vec<String>,
    backfill: &mut Vec<(u64, u64)>,
) -> bool {
    loop {
        if staged.is_empty() && backfill.is_empty() { return true; }
        let mut work = Vec::new();
        let mut keep = vec![true; staged.len()];
        {
            let Ok(mut arrived) = registry.lock() else { return false };
            arrived.backfill(backfill);
            let cur_len = arrived.faces.len();
            for (i, item) in staged.iter_mut().enumerate() {
                if item.seen.checked_len == cur_len { continue; }
                match arrived.probe_same_len_from(item.seen.checked_len, item.face.blob.data(), &[]) {
                    LengthProbe::Hit(existing) => { push_unique(names, existing); keep[i] = false; }
                    LengthProbe::Suffix(new_len, candidates) => {
                        item.seen.checked_len = new_len;
                        if !candidates.is_empty() { work.push((i, candidates)); }
                    }
                }
            }
            if work.is_empty() {
                let mut any_added = false;
                for (item, alive) in staged.into_iter().zip(keep) {
                    if alive { arrived.faces.push(item.face); any_added = true; }
                }
                if any_added { count.store(arrived.faces.len(), Ordering::Release); }
                return true;
            }
        }
        for (idx, candidates) in work {
            let len = staged[idx].face.blob.len();
            let extra = staged.iter().enumerate().filter(|&(j, s)| j != idx && keep[j] && s.face.blob.len() == len).count();
            let item = &mut staged[idx];
            if check_reg_candidates(item.face.blob.data(), &mut item.face.hash, &mut item.seen, candidates, extra, backfill).is_some() {
                keep[idx] = false;
            } else if staged[idx].face.hash.is_some() {
                for (j, sib) in staged.iter_mut().enumerate() {
                    if j != idx && keep[j] && sib.face.blob.len() == len {
                        let data = sib.face.blob.data();
                        sib.face.hash.get_or_insert_with(|| content_hash(data));
                        if let Some(prev) = sib.seen.unhashed.take() { hash_with_backfill(&prev, None, backfill); }
                    }
                }
            }
        }
        let mut iter = keep.into_iter();
        staged.retain(|_| iter.next().unwrap_or(false));
    }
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
        add_font_into(&self.registry, &self.count, bytes.into(), RegisterMode::Replace, None).0
    }

    pub fn add_font_with(&self, bytes: impl Into<Arc<[u8]>>, face: FontFace) -> Vec<String> {
        let ranges = pack_ranges(face.ranges());
        let mode = if ranges.is_some() { RegisterMode::Additive } else { RegisterMode::Replace };
        add_font_into(&self.registry, &self.count, bytes.into(), mode, ranges).0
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
                    let to_swap = slice.iter().map(|f| (f.blob.clone(), f.mode, f.unicode_ranges.clone())).collect::<Vec<_>>();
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
        let faces: Vec<(Blob, RegisterMode, FaceRanges)> = {
            let arrived = registry.lock().unwrap_or_else(|e| e.into_inner());
            arrived.faces[self.faces_taken..]
                .iter()
                .map(|f| (f.blob.clone(), f.mode, f.unicode_ranges.clone()))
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
        let entries: Vec<(Blob, RegisterMode, FaceRanges)> =
            faces.iter().map(|b| (b.clone(), RegisterMode::Replace, None)).collect();
        self.apply_faces_with(&entries, declared)
    }

    fn apply_faces_with(
        &mut self,
        faces: &[(Blob, RegisterMode, FaceRanges)],
        declared: &[super::face_weights::FaceWeights],
    ) -> Vec<FamilyId> {
        self.fallbacks.clear_color_family_cache();
        let mut added_families = Vec::new();
        for (blob, mode, ranges) in faces {
            let mut ids = match mode {
                RegisterMode::Replace => super::face_weights::replace_blob_with(
                    &mut self.fonts, &mut self.family_aliases, blob.clone(), declared,
                ),
                RegisterMode::Additive => super::face_weights::register_blob_with_ranges(
                    &mut self.fonts, &mut self.family_aliases, blob.clone(), declared,
                    ranges.as_deref().unwrap_or(&[]),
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
