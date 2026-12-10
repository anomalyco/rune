#![forbid(unsafe_code)]
//! Owned runtime-registered SVG icons (`OwnedIcon`), zero-alloc static/dynamic icon handles
//! (`IconSource`), generation-fenced identifiers (`DynamicIconId`), and a strictly bounded LRU
//! icon cache (`DynamicIconCache`) tracked by `procwatch`.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_image::{SanitizedSvg, SvgDiagnostic, SvgLimits, admit_icon_svg, sanitize_svg};

mod cache;

#[cfg(test)]
use cache::DYNAMIC_ICONS_GAUGE;
pub use cache::{DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits};

use super::Icon;

static NEXT_OWNED_ICON_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_owned_icon_id() -> NonZeroU64 {
    loop {
        let id = NEXT_OWNED_ICON_ID.fetch_add(1, Ordering::Relaxed);
        if let Some(nz) = NonZeroU64::new(id) {
            return nz;
        }
    }
}

#[inline]
fn canonical_view_bits(view: f32) -> u32 {
    if view == 0.0 {
        0.0f32.to_bits()
    } else if view.is_nan() {
        f32::NAN.to_bits()
    } else {
        view.to_bits()
    }
}

fn content_hash_of(name: &str, view: f32, body: &str) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    name.hash(&mut h);
    canonical_view_bits(view).hash(&mut h);
    body.hash(&mut h);
    h.finish()
}

/// Cache identity separating immortal static `&'static Icon` addresses from strictly monotonic
/// dynamic icon generations so freed/reallocated or evicted icons can never alias stale rasters,
/// classifications, compiled SMIL plans, or playback clocks.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconCacheKey {
    /// Address of a `&'static Icon` (never freed for the life of the process).
    Static(usize),
    /// Strictly monotonic non-zero token owned by an [`OwnedIcon`].
    Dynamic(u64),
}

/// Borrowed icon geometry view shared across static monochrome, animated monochrome, and colour
/// rasterization paths with zero string allocation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IconData<'a> {
    #[cfg_attr(not(all(debug_assertions, not(all(target_arch = "wasm32", target_os = "unknown")))), allow(dead_code))]
    pub(crate) name: &'a str,
    pub(crate) view: f32,
    pub(crate) body: &'a str,
}

impl<'a> IconData<'a> {
    #[inline]
    pub(crate) const fn from_icon(icon: &'a Icon) -> Self {
        Self {
            name: icon.name,
            view: icon.view,
            body: icon.body,
        }
    }

    #[inline]
    pub(crate) fn from_owned(icon: &'a OwnedIcon) -> Self {
        Self {
            name: icon.name(),
            view: icon.view(),
            body: icon.body(),
        }
    }

    #[inline]
    pub(crate) fn view_box(self) -> Option<[f32; 4]> {
        super::view_box::resolve(self.body, self.view)
    }
}

#[derive(Debug)]
struct OwnedIconInner {
    id: NonZeroU64,
    name: Arc<str>,
    view: f32,
    body: Arc<str>,
    content_hash: u64,
}

/// Refcounted, runtime-owned SVG icon whose name and body are backed by `Arc<str>` (zero
/// `Box::leak`).
///
/// Cloning an [`OwnedIcon`] bumps its atomic reference count and preserves its strictly monotonic
/// generation token ([`Self::id`]). Already-mounted views holding an [`OwnedIcon`] continue to
/// render after the icon is removed or evicted from a [`DynamicIconCache`], and memory is freed
/// deterministically once the last handle drops.
#[derive(Clone, Debug)]
pub struct OwnedIcon(Arc<OwnedIconInner>);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<OwnedIcon>() == 8);

impl PartialEq for OwnedIcon {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for OwnedIcon {}

impl OwnedIcon {
    /// Validates an untrusted SVG document through [`admit_icon_svg`] (restricted plain-geometry
    /// icon subset + bounded SMIL) and constructs an owned icon without leaking memory.
    pub fn from_restricted_svg(
        name: impl Into<Arc<str>>,
        raw_svg: &str,
    ) -> Result<Self, SvgDiagnostic> {
        admit_icon_svg(raw_svg).map(|clean| Self::from_sanitized(name, clean))
    }

    /// Like [`Self::from_restricted_svg`], using explicit [`SvgLimits`].
    pub fn from_restricted_svg_with_limits(
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        limits: &SvgLimits,
    ) -> Result<Self, SvgDiagnostic> {
        sanitize_svg(raw_svg, limits).map(|clean| Self::from_sanitized(name, clean))
    }

    /// Wraps an already-sanitized [`SanitizedSvg`] produced by [`admit_icon_svg`] or
    /// [`sanitize_svg`] without parsing it a second time.
    pub fn from_sanitized(name: impl Into<Arc<str>>, svg: SanitizedSvg) -> Self {
        Self::from_parts(name, svg.view, svg.body)
    }

    /// Constructs an owned icon from trusted host-generated parts (for example, generated QR code
    /// or progress-ring geometry) for a square `0 0 view view` canvas.
    ///
    /// For untrusted or plugin-supplied SVGs, prefer [`Self::from_restricted_svg`].
    pub fn from_parts(name: impl Into<Arc<str>>, view: f32, body: impl Into<Arc<str>>) -> Self {
        let name: Arc<str> = name.into();
        let body: Arc<str> = body.into();
        let content_hash = content_hash_of(&name, view, &body);
        Self(Arc::new(OwnedIconInner {
            id: alloc_owned_icon_id(),
            name,
            view,
            body,
            content_hash,
        }))
    }

    /// Constructs an owned icon whose `body` is a root `<svg viewBox="...">...</svg>` document
    /// (`view: 0.0`, matching [`Icon::svg`]).
    ///
    /// For untrusted or plugin-supplied SVGs, prefer [`Self::from_restricted_svg`].
    pub fn svg(name: impl Into<Arc<str>>, body: impl Into<Arc<str>>) -> Self {
        Self::from_parts(name, 0.0, body)
    }

    /// Strictly monotonic non-zero generation token uniquely identifying this owned icon allocation.
    #[inline]
    pub fn id(&self) -> u64 {
        self.0.id.get()
    }

    /// Display or catalog name.
    #[inline]
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Square viewBox side (`0.0` when `body` carries its own root `<svg viewBox="...">`).
    #[inline]
    pub fn view(&self) -> f32 {
        self.0.view
    }

    /// SVG body markup.
    #[inline]
    pub fn body(&self) -> &str {
        &self.0.body
    }

    /// Shared `Arc<str>` reference to the icon's name.
    #[inline]
    pub fn name_arc(&self) -> &Arc<str> {
        &self.0.name
    }

    /// Shared `Arc<str>` reference to the icon's body markup.
    #[inline]
    pub fn body_arc(&self) -> &Arc<str> {
        &self.0.body
    }

    /// Deterministic 64-bit hash of `(name, view.to_bits(), body)`.
    #[inline]
    pub fn content_hash(&self) -> u64 {
        self.0.content_hash
    }

    /// Resolved `[min_x, min_y, width, height]` viewBox, matching [`Icon::view_box`].
    #[inline]
    pub fn view_box(&self) -> Option<[f32; 4]> {
        super::view_box::resolve(&self.0.body, self.0.view)
    }

    /// Approximate Rust heap bytes retained by this owned icon (metadata struct + name + body).
    #[inline]
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<OwnedIconInner>()
            .saturating_add(self.0.name.len())
            .saturating_add(self.0.body.len())
    }

    /// Number of live strong references to this icon (including any cache slot and mounted views).
    #[inline]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// Monochrome coverage at `px` × `px` device pixels, matching [`super::icon_coverage`].
    pub fn coverage(&self, px: u32) -> Vec<u8> {
        super::icon_coverage_data(IconData::from_owned(self), px, 1.0)
    }

    /// Monochrome coverage at `px` × `px` device pixels with `stroke_scale`, matching
    /// [`super::icon_coverage_scaled`].
    pub fn coverage_scaled(&self, px: u32, stroke_scale: f32) -> Vec<u8> {
        let (_, scale) = super::stroke_scale::quantize(stroke_scale);
        super::icon_coverage_data(IconData::from_owned(self), px, scale)
    }

    #[inline]
    pub(crate) fn same_content(&self, other: &Self) -> bool {
        self.0.content_hash == other.0.content_hash
            && canonical_view_bits(self.0.view) == canonical_view_bits(other.0.view)
            && self.0.name.as_ref() == other.0.name.as_ref()
            && self.0.body.as_ref() == other.0.body.as_ref()
    }
}

/// Static catalog icon reference or refcounted runtime-owned icon.
///
/// Cloning or dropping [`Self::Static`] performs only a pointer copy with zero heap allocation
/// and zero atomic reference-count traffic.
#[derive(Debug)]
pub enum IconSource {
    Static(&'static Icon),
    Dynamic(OwnedIcon),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<IconSource>() == 16);

impl Clone for IconSource {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Static(ic) => Self::Static(ic),
            Self::Dynamic(owned) => Self::Dynamic(owned.clone()),
        }
    }
}

impl PartialEq for IconSource {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.same_identity(other)
    }
}

impl Eq for IconSource {}

impl From<&'static Icon> for IconSource {
    #[inline]
    fn from(icon: &'static Icon) -> Self {
        Self::Static(icon)
    }
}

impl From<&&'static Icon> for IconSource {
    #[inline]
    fn from(icon: &&'static Icon) -> Self {
        Self::Static(icon)
    }
}

impl From<OwnedIcon> for IconSource {
    #[inline]
    fn from(icon: OwnedIcon) -> Self {
        Self::Dynamic(icon)
    }
}

impl From<&OwnedIcon> for IconSource {
    #[inline]
    fn from(icon: &OwnedIcon) -> Self {
        Self::Dynamic(icon.clone())
    }
}

impl From<&IconSource> for IconSource {
    #[inline]
    fn from(source: &IconSource) -> Self {
        source.clone()
    }
}

impl IconSource {
    /// True when backed by a `&'static Icon` catalog entry.
    #[inline]
    pub const fn is_static(&self) -> bool {
        matches!(self, Self::Static(_))
    }

    /// True when backed by a runtime [`OwnedIcon`].
    #[inline]
    pub const fn is_dynamic(&self) -> bool {
        matches!(self, Self::Dynamic(_))
    }

    /// Returns the borrowed static icon if this is [`Self::Static`].
    #[inline]
    pub const fn as_static(&self) -> Option<&'static Icon> {
        match self {
            Self::Static(ic) => Some(ic),
            Self::Dynamic(_) => None,
        }
    }

    /// Returns the owned dynamic icon if this is [`Self::Dynamic`].
    #[inline]
    pub const fn as_dynamic(&self) -> Option<&OwnedIcon> {
        match self {
            Self::Static(_) => None,
            Self::Dynamic(owned) => Some(owned),
        }
    }

    /// Identity comparison used by memo reuse: pointer equality for static icons and strictly
    /// monotonic generation equality for dynamic icons.
    #[inline]
    pub fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => std::ptr::eq(*a, *b),
            (Self::Dynamic(a), Self::Dynamic(b)) => a.id() == b.id(),
            _ => false,
        }
    }

    /// Icon name.
    #[inline]
    pub fn name(&self) -> &str {
        match self {
            Self::Static(ic) => ic.name,
            Self::Dynamic(owned) => owned.name(),
        }
    }

    /// Icon square viewBox side (`0.0` when `body` carries its own root `<svg viewBox="...">`).
    #[inline]
    pub fn view(&self) -> f32 {
        match self {
            Self::Static(ic) => ic.view,
            Self::Dynamic(owned) => owned.view(),
        }
    }

    /// Icon SVG body markup.
    #[inline]
    pub fn body(&self) -> &str {
        match self {
            Self::Static(ic) => ic.body,
            Self::Dynamic(owned) => owned.body(),
        }
    }

    /// Zero-alloc `Cow::Borrowed` name for static icons, `Cow::Owned` for dynamic icons.
    #[inline]
    pub fn name_cow(&self) -> Cow<'static, str> {
        match self {
            Self::Static(ic) => Cow::Borrowed(ic.name),
            Self::Dynamic(owned) => Cow::Owned(owned.name().to_owned()),
        }
    }

    /// Zero-alloc `Cow::Borrowed` SVG body for static icons, `Cow::Owned` for dynamic icons.
    #[inline]
    pub fn body_cow(&self) -> Cow<'static, str> {
        match self {
            Self::Static(ic) => Cow::Borrowed(ic.body),
            Self::Dynamic(owned) => Cow::Owned(owned.body().to_owned()),
        }
    }

    /// Resolved `[min_x, min_y, width, height]` viewBox.
    #[inline]
    pub fn view_box(&self) -> Option<[f32; 4]> {
        match self {
            Self::Static(ic) => ic.view_box(),
            Self::Dynamic(owned) => owned.view_box(),
        }
    }

    /// Unswapped cache key (matching the playback-clock identity used by static icons).
    #[doc(hidden)]
    #[inline]
    pub fn cache_key(&self) -> IconCacheKey {
        match self {
            Self::Static(ic) => IconCacheKey::Static(std::ptr::from_ref(*ic) as usize),
            Self::Dynamic(owned) => IconCacheKey::Dynamic(owned.id()),
        }
    }

    /// Resolves any active static icon swap and returns the borrowed geometry plus cache key.
    #[inline]
    pub(crate) fn resolved(&self) -> (IconData<'_>, IconCacheKey) {
        match self {
            Self::Static(ic) => {
                let swapped = super::swapped(ic);
                (
                    IconData::from_icon(swapped),
                    IconCacheKey::Static(std::ptr::from_ref(swapped) as usize),
                )
            }
            Self::Dynamic(owned) => (
                IconData::from_owned(owned),
                IconCacheKey::Dynamic(owned.id()),
            ),
        }
    }
}

#[cfg(test)]
#[path = "dynamic_tests.rs"]
mod tests;
