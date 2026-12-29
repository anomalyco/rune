//! Options and isolated font preparation for [`crate::svg_rgba_with_options`].

use std::sync::Arc;
#[cfg(feature = "svg-text")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "svg-text")]
use std::sync::{OnceLock, RwLock};

#[cfg(feature = "svg-text")]
use crate::ImageError;
use crate::ImageLimits;

/// Maximum number of font blobs accepted by a single [`SvgRasterOptions`] rasterization.
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BLOBS: usize = rune_svg::MAX_SVG_FONT_BLOBS;

/// Maximum combined byte length across all font blobs in a single [`SvgRasterOptions`]
/// rasterization (64 MiB).
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BYTES: usize = rune_svg::MAX_SVG_FONT_BYTES;

/// Options for rasterizing an SVG or SVGZ document with [`crate::svg_rgba_with_options`].
///
/// Always stays isolated from host system fonts: no system font directories or fontconfig files
/// are scanned. Supplying app-owned TrueType/OpenType font bytes via [`Self::font_bytes`] and
/// optional fallback selection via [`Self::fallback_family`] requires enabling the opt-in
/// `svg-text` feature.
#[derive(Clone, Debug)]
pub struct SvgRasterOptions {
    max_side: u32,
    limits: ImageLimits,
    fonts: Vec<Arc<[u8]>>,
    fallback_family: Option<Box<str>>,
    reject_dropped_text: bool,
}

impl SvgRasterOptions {
    /// Creates SVG rasterization options fitting the rendered image inside `max_side` pixels
    /// while preserving aspect ratio.
    ///
    /// Passing `0` rasterizes at twice the SVG's intrinsic CSS-pixel size; every raster side is
    /// capped at 4096 pixels and checked against [`Self::limits`].
    pub fn new(max_side: u32) -> Self {
        Self {
            max_side,
            limits: ImageLimits::new(),
            fonts: Vec::new(),
            fallback_family: None,
            reject_dropped_text: false,
        }
    }

    /// Appends an app-supplied TrueType/OpenType font blob (`.ttf`, `.otf`, `.ttc`, `.otc`) to
    /// the isolated font set used for `<text>` elements.
    ///
    /// May be called repeatedly to register multiple faces or weights (up to 64 blobs and 64 MiB
    /// combined). Requires the `svg-text` feature at rasterization time.
    pub fn font_bytes(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
        self.font_bytes_inner(bytes.into());
        self
    }

    fn font_bytes_inner(&mut self, bytes: Arc<[u8]>) {
        self.fonts.push(bytes);
    }

    /// Sets the fallback font family name used for generic families (`serif`, `sans-serif`,
    /// `monospace`, `cursive`, `fantasy`), `<text>` elements without `font-family`, and unknown
    /// family names.
    ///
    /// Leading and trailing whitespace is trimmed; empty or whitespace-only names are ignored.
    /// When unset, the primary family name of the first loaded font face is used automatically.
    /// Requires the `svg-text` feature at rasterization time.
    pub fn fallback_family(mut self, family: impl AsRef<str>) -> Self {
        self.fallback_family_inner(family.as_ref());
        self
    }

    fn fallback_family_inner(&mut self, family: &str) {
        let trimmed = family.trim();
        if !trimmed.is_empty() {
            self.fallback_family = Some(trimmed.into());
        }
    }

    /// Sets the per-raster output side, pixel count, and allocation limits enforced before and
    /// during SVG rasterization.
    pub fn limits(mut self, limits: ImageLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns an [`ImageError`](crate::ImageError) from [`crate::svg_rgba_with_options`] when the
    /// SVG contains visible `<text>` or `<foreignObject>` elements that would be omitted because
    /// `svg-text` is disabled or no font faces were supplied. Defaults to `false`.
    pub fn reject_dropped_text(mut self, reject: bool) -> Self {
        self.reject_dropped_text = reject;
        self
    }

    pub(super) fn rejects_dropped_text(&self) -> bool {
        self.reject_dropped_text
    }

    pub(super) fn max_side(&self) -> u32 {
        self.max_side
    }

    pub(super) fn limits_value(&self) -> ImageLimits {
        self.limits
    }

    pub(super) fn has_text_options(&self) -> bool {
        !self.fonts.is_empty() || self.fallback_family.is_some()
    }

    /// Builds a validated, isolated [`rune_svg::FontSet`] from `self` with zero host OS fonts.
    #[cfg(feature = "svg-text")]
    pub(super) fn build_font_set(&self) -> Result<Option<Arc<rune_svg::FontSet>>, ImageError> {
        if !self.has_text_options() {
            return Ok(None);
        }
        if self.fonts.len() > MAX_SVG_FONT_BLOBS {
            return Err(ImageError(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }
        let mut total_bytes = 0usize;
        for blob in &self.fonts {
            if blob.is_empty() {
                return Err(ImageError("SVG font data is empty".into()));
            }
            total_bytes = total_bytes
                .checked_add(blob.len())
                .filter(|&n| n <= MAX_SVG_FONT_BYTES)
                .ok_or_else(|| {
                    ImageError(format!(
                        "SVG font data exceeds maximum budget of {MAX_SVG_FONT_BYTES} bytes"
                    ))
                })?;
        }
        let mut set = rune_svg::FontSet::new();
        for blob in &self.fonts {
            set.add_font_bytes(Arc::clone(blob))
                .map_err(|e| ImageError(e.0.into_string()))?;
        }
        if let Some(ref fb) = self.fallback_family {
            set.set_fallback_family(fb);
        }
        Ok(Some(Arc::new(set)))
    }

    /// Builds a validated, isolated [`DefaultSvgFonts`] entry and its content digest from `self`.
    /// Returns `Ok(None)` when `self` carries no font blobs.
    #[cfg(feature = "svg-text")]
    pub(super) fn build_default_svg_fonts(&self) -> Result<Option<DefaultSvgFonts>, ImageError> {
        if self.fonts.is_empty() {
            return Ok(None);
        }
        let Some(set) = self.build_font_set()? else {
            return Ok(None);
        };
        let hash = hash_svg_fonts(
            self.fonts.iter().map(|b: &Arc<[u8]>| b.as_ref()),
            self.fallback_family.as_deref(),
        );
        Ok(Some(DefaultSvgFonts::new(hash, set)))
    }
}

/// Sentinel digest when no process-wide default SVG text fonts are configured.
#[cfg(feature = "svg-text")]
pub(super) const NO_SVG_FONTS_HASH: [u8; 32] = [0u8; 32];

#[cfg(feature = "svg-text")]
struct DefaultSvgFontsInner {
    hash: [u8; 32],
    set: Arc<rune_svg::FontSet>,
    has_fallback: bool,
}

/// Pre-validated, shared SVG `<text>` font collection paired with its deterministic BLAKE3 digest.
/// Kept behind a single `Arc` so `Option<DefaultSvgFonts>` stays pointer-sized (8 bytes on 64-bit).
#[cfg(feature = "svg-text")]
#[derive(Clone)]
pub(crate) struct DefaultSvgFonts(Arc<DefaultSvgFontsInner>);

#[cfg(feature = "svg-text")]
impl DefaultSvgFonts {
    fn new(hash: [u8; 32], set: Arc<rune_svg::FontSet>) -> Self {
        Self(Arc::new(DefaultSvgFontsInner {
            hash,
            set,
            has_fallback: false,
        }))
    }

    /// Returns a copy with `resolver` attached and a domain-separated digest. Idempotent when a
    /// fallback resolver is already attached.
    pub(super) fn with_fallback(&self, resolver: rune_svg::FontFallbackFn) -> Self {
        if self.0.has_fallback {
            return self.clone();
        }
        let mut set = (*self.0.set).clone();
        set.set_fallback_resolver(Some(resolver));
        let mut hasher = rune_core::blake3::Hasher::new();
        hasher.update(b"rune-svg-fonts-fallback-v1\0");
        hasher.update(&self.0.hash);
        Self(Arc::new(DefaultSvgFontsInner {
            hash: *hasher.finalize().as_bytes(),
            set: Arc::new(set),
            has_fallback: true,
        }))
    }

    #[inline]
    pub(crate) fn hash(&self) -> [u8; 32] {
        self.0.hash
    }

    #[inline]
    pub(super) fn font_set(&self) -> Arc<rune_svg::FontSet> {
        Arc::clone(&self.0.set)
    }
}

#[cfg(feature = "svg-text")]
struct PendingSvgFonts {
    fonts: Box<[&'static [u8]]>,
    fallback_family: Option<Box<str>>,
}

#[cfg(feature = "svg-text")]
#[derive(Clone, Default)]
enum DefaultSvgFontsState {
    #[default]
    Unset,
    Pending(Arc<PendingSvgFonts>),
    Resolved {
        fonts: DefaultSvgFonts,
        seeded: bool,
    },
}

#[cfg(feature = "svg-text")]
impl DefaultSvgFontsState {
    #[inline]
    fn is_set(&self) -> bool {
        !matches!(self, Self::Unset)
    }
}

#[cfg(feature = "svg-text")]
static HAS_DEFAULT_SVG_FONTS: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "svg-text")]
static DEFAULT_SVG_FONTS: OnceLock<RwLock<DefaultSvgFontsState>> = OnceLock::new();
#[cfg(feature = "svg-text")]
static SEEDED_SVG_FONT_FALLBACK: OnceLock<rune_svg::FontFallbackFn> = OnceLock::new();

#[cfg(feature = "svg-text")]
#[inline]
fn default_svg_fonts_lock() -> &'static RwLock<DefaultSvgFontsState> {
    DEFAULT_SVG_FONTS.get_or_init(|| RwLock::new(DefaultSvgFontsState::Unset))
}

#[cfg(feature = "svg-text")]
fn is_default_svg_fonts_set() -> bool {
    has_default_svg_fonts()
        && default_svg_fonts_lock()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_set()
}

#[cfg(feature = "svg-text")]
fn hash_svg_fonts<'a>(
    blobs: impl IntoIterator<Item = &'a [u8]>,
    fallback_family: Option<&str>,
) -> [u8; 32] {
    let mut hash = rune_core::blake3::Hasher::new();
    hash.update(b"rune-svg-fonts-v1\0");
    match fallback_family.map(str::trim).filter(|s| !s.is_empty()) {
        Some(fb) => {
            hash.update(&[1]);
            hash.update(&(fb.len() as u64).to_le_bytes());
            hash.update(fb.as_bytes());
        }
        None => {
            hash.update(&[0]);
        }
    }
    for blob in blobs {
        hash.update(&[1]);
        hash.update(&(blob.len() as u64).to_le_bytes());
        hash.update(blob);
    }
    hash.update(&[0]);
    *hash.finalize().as_bytes()
}

/// Builds a [`DefaultSvgFonts`] from `'static` slices (for deferred app-startup seeding)
/// without copying font bytes onto the heap, skipping empty, unsupported, malformed, or
/// over-budget blobs instead of failing startup.
#[cfg(feature = "svg-text")]
pub(super) fn build_default_from_slices(
    fonts: &[&'static [u8]],
    fallback_family: Option<&str>,
) -> Option<DefaultSvgFonts> {
    let mut set = rune_svg::FontSet::new();
    let mut accepted: Vec<&'static [u8]> = Vec::new();
    let mut total_bytes = 0usize;
    for &blob in fonts {
        if accepted.len() >= MAX_SVG_FONT_BLOBS {
            break;
        }
        if blob.is_empty() {
            continue;
        }
        let Some(next_total) = total_bytes
            .checked_add(blob.len())
            .filter(|&n| n <= MAX_SVG_FONT_BYTES)
        else {
            continue;
        };
        if set.add_static_font_bytes(blob).is_err() {
            continue;
        }
        accepted.push(blob);
        total_bytes = next_total;
    }
    if set.is_empty() {
        return None;
    }
    if let Some(fb) = fallback_family {
        set.set_fallback_family(fb);
    }
    let hash = hash_svg_fonts(accepted, fallback_family);
    Some(DefaultSvgFonts::new(hash, Arc::new(set)))
}

#[cfg(feature = "svg-text")]
#[inline]
pub(crate) fn has_default_svg_fonts() -> bool {
    HAS_DEFAULT_SVG_FONTS.load(Ordering::Acquire)
}

#[cfg(feature = "svg-text")]
pub(crate) fn snapshot_default_svg_fonts() -> Option<DefaultSvgFonts> {
    if !has_default_svg_fonts() {
        return None;
    }
    let state = default_svg_fonts_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let pending = match state {
        DefaultSvgFontsState::Unset => return None,
        DefaultSvgFontsState::Resolved { fonts, .. } => return Some(fonts),
        DefaultSvgFontsState::Pending(pending) => pending,
    };
    resolve_pending_default_svg_fonts(pending)
}

#[cfg(feature = "svg-text")]
#[cold]
#[inline(never)]
fn resolve_pending_default_svg_fonts(
    mut pending: Arc<PendingSvgFonts>,
) -> Option<DefaultSvgFonts> {
    loop {
        let mut built =
            build_default_from_slices(&pending.fonts, pending.fallback_family.as_deref());
        if let (Some(fonts), Some(resolver)) = (built.as_ref(), SEEDED_SVG_FONT_FALLBACK.get()) {
            built = Some(fonts.with_fallback(Arc::clone(resolver)));
        }
        let (outcome, retired_state, retired_built) = {
            let mut guard = default_svg_fonts_lock()
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if matches!(
                &*guard,
                DefaultSvgFontsState::Pending(current) if Arc::ptr_eq(current, &pending)
            ) {
                if let (Some(fonts), Some(resolver)) =
                    (built.as_ref(), SEEDED_SVG_FONT_FALLBACK.get())
                {
                    built = Some(fonts.with_fallback(Arc::clone(resolver)));
                }
                let next = match &built {
                    Some(fonts) => DefaultSvgFontsState::Resolved {
                        fonts: fonts.clone(),
                        seeded: true,
                    },
                    None => DefaultSvgFontsState::Unset,
                };
                let old = std::mem::replace(&mut *guard, next);
                HAS_DEFAULT_SVG_FONTS.store(built.is_some(), Ordering::Release);
                (Ok(built), Some(old), None)
            } else {
                match &*guard {
                    DefaultSvgFontsState::Resolved { fonts, .. } => {
                        (Ok(Some(fonts.clone())), None, built)
                    }
                    DefaultSvgFontsState::Unset => (Ok(None), None, built),
                    DefaultSvgFontsState::Pending(current) => {
                        (Err(Arc::clone(current)), None, built)
                    }
                }
            }
        };
        drop(retired_state);
        drop(retired_built);
        match outcome {
            Ok(result) => return result,
            Err(next_pending) => pending = next_pending,
        }
    }
}

#[cfg(feature = "svg-text")]
#[inline]
pub(crate) fn hash_svg_fonts_digest(hasher: &mut rune_core::blake3::Hasher, fonts_hash: [u8; 32]) {
    if fonts_hash != NO_SVG_FONTS_HASH {
        hasher.update(b"\0rune-svg-fonts\0");
        hasher.update(&fonts_hash);
    }
}

#[cfg(feature = "svg-text")]
pub(super) fn set_default_svg_fonts(options: &SvgRasterOptions) -> Result<(), ImageError> {
    let next = match options.build_default_svg_fonts()? {
        Some(fonts) => DefaultSvgFontsState::Resolved {
            fonts,
            seeded: false,
        },
        None => DefaultSvgFontsState::Unset,
    };
    let has_fonts = next.is_set();
    let prev = {
        let mut guard = default_svg_fonts_lock()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let prev = std::mem::replace(&mut *guard, next);
        HAS_DEFAULT_SVG_FONTS.store(has_fonts, Ordering::Release);
        prev
    };
    drop(prev);
    Ok(())
}

#[cfg(feature = "svg-text")]
pub(crate) fn set_default_svg_fonts_if_unset(
    options: &SvgRasterOptions,
) -> Result<bool, ImageError> {
    if is_default_svg_fonts_set() {
        return Ok(false);
    }
    let Some(next) = options.build_default_svg_fonts()? else {
        return Ok(false);
    };
    let mut guard = default_svg_fonts_lock()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_set() {
        drop(guard);
        drop(next);
        return Ok(false);
    }
    *guard = DefaultSvgFontsState::Resolved {
        fonts: next,
        seeded: false,
    };
    HAS_DEFAULT_SVG_FONTS.store(true, Ordering::Release);
    Ok(true)
}

/// Registers a lazy fallback font resolver once for default SVG font sets seeded via
/// [`seed_default_svg_fonts_if_unset`]. Explicit [`set_default_svg_fonts`] calls and
/// [`crate::svg_rgba_with_options`] remain strictly isolated and never invoke `resolver`.
#[cfg(feature = "svg-text")]
pub(crate) fn set_seeded_svg_font_fallback_if_unset(
    resolver: rune_svg::FontFallbackFn,
) -> bool {
    if SEEDED_SVG_FONT_FALLBACK.set(Arc::clone(&resolver)).is_err() {
        return false;
    }
    let retired = {
        let mut guard = default_svg_fonts_lock()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        match &mut *guard {
            DefaultSvgFontsState::Resolved {
                fonts,
                seeded: true,
            } => {
                let upgraded = fonts.with_fallback(resolver);
                Some(std::mem::replace(fonts, upgraded))
            }
            _ => None,
        }
    };
    drop(retired);
    true
}

/// Records `'static` startup font slices as a pending default SVG font set when none is set,
/// without reading, copying, parsing, or hashing any font bytes. The set is materialized lazily
/// on the first [`snapshot_default_svg_fonts`] call. Returns `false` if `fonts` contains no
/// non-empty slices or if a pending or resolved default font set is already registered.
#[cfg(feature = "svg-text")]
pub(crate) fn seed_default_svg_fonts_if_unset(
    fonts: &[&'static [u8]],
    fallback_family: &str,
) -> bool {
    if !fonts.iter().any(|blob| !blob.is_empty()) {
        return false;
    }
    if is_default_svg_fonts_set() {
        return false;
    }
    let trimmed = fallback_family.trim();
    let pending = Arc::new(PendingSvgFonts {
        fonts: Box::from(fonts),
        fallback_family: (!trimmed.is_empty()).then(|| Box::<str>::from(trimmed)),
    });
    let mut guard = default_svg_fonts_lock()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_set() {
        drop(guard);
        drop(pending);
        return false;
    }
    *guard = DefaultSvgFontsState::Pending(pending);
    HAS_DEFAULT_SVG_FONTS.store(true, Ordering::Release);
    true
}
