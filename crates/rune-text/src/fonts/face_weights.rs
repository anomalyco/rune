//! The weights each of an app's own faces answers, as a stylesheet's `@font-face` declares them
//! with a `font-weight` range. Without a declaration a face answers its own weight, and CSS's
//! matching then sends a weight above 500 to the next heavier face: with IBM Plex Mono's Text
//! (450) and Bold (700) cuts, inline code at 530 drew in Bold, where OpenCode's Desktop, which
//! declares Text for 100-599 and Bold for 600-900, draws it in Text.

use std::sync::{Arc, Mutex};

use parley::fontique::{
    Blob, Collection, CollectionOptions, FamilyId, FontInfo, FontInfoOverride, FontStyle,
    FontWeight, FontWidth,
};

/// One face's declared weights: the face of `family` whose own weight (its `OS/2` weight class)
/// is `weight` answers every weight in `range`, of either style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceWeights {
    pub family: &'static str,
    pub weight: f32,
    pub range: (f32, f32),
}

static DECLARED: Mutex<&'static [FaceWeights]> = Mutex::new(&[]);

/// Declares the weights the app's faces answer, as its `@font-face` rules would. Call it before
/// the first [`crate::TextSystem`] is made: faces are registered then.
pub fn set_face_weights(faces: &'static [FaceWeights]) {
    let Ok(mut d) = DECLARED.lock() else { return };
    *d = faces;
}

/// The range declared for the face of `family` with its own `weight` (a browser's page fonts
/// declare it too).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn declared(family: &str, weight: f32) -> Option<(f32, f32)> {
    let faces = *DECLARED.lock().ok()?;
    range_in(faces, family, weight)
}

fn range_in(faces: &[FaceWeights], family: &str, weight: f32) -> Option<(f32, f32)> {
    faces.iter().find(|f| f.family.eq_ignore_ascii_case(family) && f.weight == weight).map(|f| f.range)
}

/// Returns the process-wide declared face-weight overrides set via [`set_face_weights`].
pub(crate) fn declared_snapshot() -> &'static [FaceWeights] {
    DECLARED.lock().map_or(&[][..], |d| *d)
}

fn single_face_override(
    collection: &mut Collection,
    added: &[(FamilyId, Vec<FontInfo>)],
    faces: &[FaceWeights],
) -> Option<FontWeight> {
    // An override applies to every face of the file, so a collection file stays as it is.
    let [(id, fonts)] = added else { return None };
    let [font] = fonts.as_slice() else { return None };
    let range = collection
        .family_name(*id)
        .and_then(|name| range_in(faces, name, font.weight().value()))?;
    Some(FontWeight::new(range.1))
}

type ProbedTarget = (String, FontWidth, FontStyle, FontWeight);

/// Inspects `blob` in a clean temporary collection without mutating the live collection, returning
/// each face's effective `(family_name, width, style, weight)` and any single-face override.
fn probe_faces(
    blob: &Blob<u8>,
    faces: &[FaceWeights],
) -> Option<(Vec<ProbedTarget>, Option<FontWeight>)> {
    let mut probe = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    let probed = probe.register_fonts(blob.clone(), None);
    if probed.is_empty() {
        return None;
    }
    let override_weight = single_face_override(&mut probe, &probed, faces);
    let mut targets = Vec::new();
    for (family_id, fonts) in probed {
        let Some(name) = probe.family_name(family_id).map(str::to_owned) else {
            continue;
        };
        for font in fonts {
            let effective_weight = override_weight.unwrap_or_else(|| font.weight());
            targets.push((name.clone(), font.width(), font.style(), effective_weight));
        }
    }
    Some((targets, override_weight))
}

fn unique_family_ids(added: Vec<(FamilyId, Vec<FontInfo>)>) -> Vec<FamilyId> {
    let mut ids = Vec::with_capacity(added.len());
    for (id, _) in added {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Registers the font file `data`, a declared face at the top of its range. Parley's matching
/// knows a face by one weight; at the tops of their ranges, CSS's rules pick each face for every
/// weight its range holds when the ranges meet end to end and each ends above 500, as Desktop's
/// Plex Mono's (599, 900) do: above 500 they take the lightest face at or above the weight asked
/// for, and at or below 500, with no face there, the lightest. Synthetic bold follows the range
/// too: it's added only for a weight more than 200 above the face's top.
pub(crate) fn register(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    data: &'static [u8],
) -> Vec<FamilyId> {
    let Some(blob) = super::woff2::normalize_static_font(data) else {
        return Vec::new();
    };
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

pub(crate) fn register_blob(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
    data: &[u8],
) -> Vec<FamilyId> {
    let blob = if super::woff2::is_woff2(data) {
        let Some(decoded) = super::woff2::decode_woff2_for_registration(
            data,
            super::woff2::MAX_WOFF2_DECOMPRESSED_BYTES,
        ) else {
            return Vec::new();
        };
        Blob::new(Arc::new(Arc::<[u8]>::from(decoded)))
    } else {
        blob
    };
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

/// Registers an already-normalized SFNT `blob` (never WOFF2) additively, applying
/// [`set_face_weights`].
pub(crate) fn register_blob_normalized(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
) -> Vec<FamilyId> {
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

/// Replaces any existing faces matching the incoming `blob`'s family, width, style, and effective
/// (overridden or native) weight, applying `faces` overrides and recording localized aliases
/// identically to boot-time [`register`]. Expects `blob` to already be normalized SFNT (never
/// WOFF2). Probing runs in a temporary collection so unrelated faces at an un-overridden native
/// weight are never removed.
pub(crate) fn replace_blob_with(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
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

/// Registers an already-normalized SFNT `blob` additively (preserving any earlier faces sharing
/// the same family, width, style, and weight — such as multi-subset icon fonts), applying `faces`
/// overrides and recording localized aliases.
pub(crate) fn register_blob_with(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let override_weight = if faces.is_empty() {
        None
    } else {
        let Some((_, weight)) = probe_faces(&blob, faces) else {
            return Vec::new();
        };
        weight
    };
    let info = override_weight.map(|weight| FontInfoOverride {
        weight: Some(weight),
        ..Default::default()
    });
    let added = collection.register_fonts(blob.clone(), info);
    aliases.record_faces(collection, blob.as_ref(), &added);
    unique_family_ids(added)
}

/// Registers a bundled canonical SFNT face whose family name (`canonical_family`), native weight
/// (`native_weight`), and absence of localized `name`-table aliases are known at compile time.
/// Resolves any declared [`FaceWeights`] override in O(1) without constructing a probe
/// `Collection` and skips scanning OpenType `name` records on startup.
#[cfg(any(test, feature = "embedded-fonts"))]
pub(crate) fn register_canonical_blob(
    collection: &mut Collection,
    blob: Blob<u8>,
    canonical_family: &str,
    native_weight: f32,
) -> Vec<FamilyId> {
    register_canonical_blob_with(collection, blob, canonical_family, native_weight, declared_snapshot())
}

/// Testable form of [`register_canonical_blob`] taking an explicit `faces` slice.
#[cfg(any(test, feature = "embedded-fonts"))]
pub(crate) fn register_canonical_blob_with(
    collection: &mut Collection,
    blob: Blob<u8>,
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

/// Initializes the process-wide shared default font collection (`SharedDefaultFonts::global()`)
/// on the calling thread so the first window's `TextSystem::for_window` hits an already-warmed
/// `OnceLock`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn warm_default_fonts() {
    let _ = crate::system::shared_fonts::SharedDefaultFonts::global();
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static BOOT_ASYNC_WAKER: std::cell::RefCell<Option<Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `f` with a thread-local async system-fallback waker active so `TextSystem::for_window`
/// enables non-blocking background system fallbacks before running `load_installed` /
/// `load_slot_fallbacks`. Restores the previous slot on return or unwind.
#[cfg(not(target_arch = "wasm32"))]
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

/// Returns a clone of the active thread-local boot async fallback waker, if any.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn boot_async_fallback_waker() -> Option<Arc<dyn Fn() + Send + Sync>> {
    BOOT_ASYNC_WAKER.with(|slot| slot.borrow().clone())
}