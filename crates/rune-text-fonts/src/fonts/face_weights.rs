//! The weights each of an app's own faces answers, as a stylesheet's `@font-face` declares them
//! with a `font-weight` range.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
use std::sync::atomic::{AtomicBool, Ordering};

use super::blob::FontBlob;
use super::collection::{FaceInfo, FamilyId, FontCollection, FontInfoOverride, scan};
use super::locale::FontWeight;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::shared_fonts;

/// One face's declared weights: the face of `family` whose own weight (its `OS/2` weight class)
/// is `weight` answers every weight in `range`, of either style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceWeights {
    pub family: &'static str,
    pub weight: f32,
    pub range: (f32, f32),
}

static DECLARED: Mutex<&'static [FaceWeights]> = Mutex::new(&[]);
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
static HAS_DECLARED: AtomicBool = AtomicBool::new(false);

/// Declares the weights the app's faces answer, as its `@font-face` rules would. Call it before
/// the first [`crate::TextSystem`] is made: faces are registered then.
pub fn set_face_weights(faces: &'static [FaceWeights]) {
    let Ok(mut d) = DECLARED.lock() else { return };
    *d = faces;
    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
    ))]
    HAS_DECLARED.store(!faces.is_empty(), Ordering::Release);
}

/// Lock-free check for whether any process-wide [`FaceWeights`] overrides are declared.
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
#[inline]
pub fn has_declared() -> bool {
    HAS_DECLARED.load(Ordering::Acquire)
}

/// The range declared for the face of `family` with its own `weight` (a browser's page fonts
/// declare it too).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn declared(family: &str, weight: f32) -> Option<(f32, f32)> {
    let faces = *DECLARED.lock().ok()?;
    range_in(faces, family, weight)
}

pub fn range_in(faces: &[FaceWeights], family: &str, weight: f32) -> Option<(f32, f32)> {
    faces.iter().find(|f| f.family.eq_ignore_ascii_case(family) && f.weight == weight).map(|f| f.range)
}

/// Returns the process-wide declared face-weight overrides set via [`set_face_weights`].
pub fn declared_snapshot() -> &'static [FaceWeights] {
    DECLARED.lock().map_or(&[][..], |d| *d)
}

/// Value equality for [`FaceWeights`] slices with an O(1) pointer+length fast path.
pub fn same_declared(a: &[FaceWeights], b: &[FaceWeights]) -> bool {
    if std::ptr::eq(a.as_ptr(), b.as_ptr()) && a.len() == b.len() {
        return true;
    }
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.family == y.family
                && x.weight.to_bits() == y.weight.to_bits()
                && x.range.0.to_bits() == y.range.0.to_bits()
                && x.range.1.to_bits() == y.range.1.to_bits()
        })
}

pub type ProbedTarget = (String, super::locale::FontWidth, super::locale::FontStyle, FontWeight);

pub fn probe_faces(
    blob: &FontBlob,
    faces: &[FaceWeights],
) -> Option<(Vec<ProbedTarget>, Option<FontWeight>)> {
    let mut targets = scan::probe_faces_meta(blob.data())?;
    let override_weight = if targets.len() == 1 {
        range_in(faces, &targets[0].0, targets[0].3.value())
            .map(|range| FontWeight::new(range.1))
    } else {
        None
    };
    if let Some(weight) = override_weight {
        targets[0].3 = weight;
    }
    Some((targets, override_weight))
}

pub fn probe_single_face_override(
    blob: &FontBlob,
    faces: &[FaceWeights],
) -> Option<Option<FontWeight>> {
    match scan::probe_single_face_meta(blob.data())? {
        Some((family, weight)) => {
            Some(range_in(faces, &family, weight.value()).map(|range| FontWeight::new(range.1)))
        }
        None => Some(None),
    }
}

fn unique_family_ids(added: Vec<(FamilyId, Vec<FaceInfo>)>) -> Vec<FamilyId> {
    let mut ids = Vec::with_capacity(added.len());
    for (id, _) in added {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

pub fn register(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    data: &'static [u8],
) -> Vec<FamilyId> {
    register_with(collection, aliases, data, declared_snapshot())
}

pub fn register_with(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    data: &'static [u8],
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let Some(blob) = super::woff2::normalize_static_font(data) else {
        return Vec::new();
    };
    register_blob_with(collection, aliases, blob, faces)
}

pub fn register_blob(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: FontBlob,
    data: &[u8],
) -> Vec<FamilyId> {
    let blob = if super::woff2::is_woff2(data) {
        let Some(decoded) = super::woff2::decode_woff2_for_registration(
            data,
            super::woff2::MAX_WOFF2_DECOMPRESSED_BYTES,
        ) else {
            return Vec::new();
        };
        FontBlob::from_vec(decoded)
    } else {
        blob
    };
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

pub fn register_blob_normalized(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: FontBlob,
) -> Vec<FamilyId> {
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

pub fn register_blob_normalized_with_ranges(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: FontBlob,
    ranges: &[std::ops::RangeInclusive<u32>],
) -> Vec<FamilyId> {
    register_blob_with_ranges(collection, aliases, blob, declared_snapshot(), ranges)
}

pub fn replace_blob_with(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: FontBlob,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let Some((targets, override_weight)) = probe_faces(&blob, faces) else {
        return Vec::new();
    };
    for (family_name, width, style, effective_weight) in targets {
        if let Some(id) = collection.family_id(&family_name) {
            collection.unregister_font(id, width, style, effective_weight);
        }
    }
    let info = override_weight.map(|weight| FontInfoOverride {
        weight: Some(weight),
        ..Default::default()
    });
    let added = collection.register_fonts(blob.clone(), info);
    aliases.record_faces(collection, blob.as_ref(), &added);
    unique_family_ids(added)
}

pub fn register_blob_with(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: FontBlob,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    register_blob_with_ranges(collection, aliases, blob, faces, &[])
}

pub fn register_blob_with_ranges(
    collection: &mut FontCollection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: FontBlob,
    faces: &[FaceWeights],
    ranges: &[std::ops::RangeInclusive<u32>],
) -> Vec<FamilyId> {
    let override_weight = if faces.is_empty() {
        None
    } else {
        let Some(weight) = probe_single_face_override(&blob, faces) else {
            return Vec::new();
        };
        weight
    };
    let info = override_weight.map(|weight| FontInfoOverride {
        weight: Some(weight),
        ..Default::default()
    });
    let added = collection.register_fonts_with_ranges(blob.clone(), info, ranges);
    aliases.record_faces(collection, blob.as_ref(), &added);
    unique_family_ids(added)
}

#[cfg(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))]
pub fn register_canonical_blob_with(
    collection: &mut FontCollection,
    blob: FontBlob,
    canonical_family: &str,
    native_weight: f32,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let info = range_in(faces, canonical_family, native_weight).map(|range| FontInfoOverride {
        weight: Some(FontWeight::new(range.1)),
        ..Default::default()
    });
    let added = collection.register_fonts(blob, info);
    unique_family_ids(added)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn warm_default_fonts_store(_shared: &shared_fonts::SharedDefaultFonts) {
    // Keep `Medium500` and `SemiBold600` lazily inflated per requested weight in
    // `TextSystem::ensure_bundled_inter_for_weight` rather than decompressing unused weights on
    // cold launch.
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn warm_default_fonts() {
    let shared = shared_fonts::SharedDefaultFonts::global();
    warm_default_fonts_store(shared);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn warm_fonts(fonts: &'static [&'static [u8]]) {
    if fonts.is_empty() {
        warm_default_fonts();
    } else {
        let _ = shared_fonts::SharedDefaultFonts::for_custom(fonts);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
rune_core::tls::thread_local! {
    static BOOT_ASYNC_WAKER: std::cell::RefCell<Option<Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn with_boot_async_system_fallbacks<R>(
    waker: Arc<dyn Fn() + Send + Sync>,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard(Option<Arc<dyn Fn() + Send + Sync>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            BOOT_ASYNC_WAKER.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let prev = BOOT_ASYNC_WAKER.with(|slot| slot.borrow_mut().replace(waker));
    let _guard = Guard(prev);
    f()
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(all(target_arch = "wasm32", not(target_os = "unknown")), allow(dead_code))]
pub fn boot_async_fallback_waker() -> Option<Arc<dyn Fn() + Send + Sync>> {
    BOOT_ASYNC_WAKER.with(|slot| slot.borrow().clone())
}
