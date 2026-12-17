//! Static and runtime-owned SVG icon descriptors, swap registry, and viewBox resolution.

use std::borrow::Cow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[doc(hidden)]
pub mod view_box;

pub use rune_core::svg_sanitize::{
    SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg,
};

/// Callback implementing monochrome raster coverage for [`OwnedIcon::coverage`] and
/// [`OwnedIcon::coverage_scaled`] (`stroke_scale == None` uses unscaled `1.0`).
pub type OwnedCoverageHook = fn(&OwnedIcon, u32, Option<f32>) -> Vec<u8>;

static OWNED_COVERAGE_HOOK: OnceLock<OwnedCoverageHook> = OnceLock::new();

/// Registers the rasterizer hook backing [`OwnedIcon::coverage`] and [`OwnedIcon::coverage_scaled`].
#[doc(hidden)]
pub fn register_owned_coverage_hook(hook: OwnedCoverageHook) {
    let _ = OWNED_COVERAGE_HOOK.set(hook);
}

/// An SVG icon body as found in `@opencode/ui`'s catalog, drawn in its element's colour.
///
/// For square `0 0 view view` fragments, set `view` and pass the inner elements in `body`. For a
/// non-square or non-zero-origin viewBox, wrap `body` in a root `<svg viewBox="min-x min-y w h">`
/// (or use [`Icon::svg`]): Rune fits and centres it inside the icon's square box following SVG's
/// default `preserveAspectRatio="xMidYMid meet"`. A body that names its own colours (`fill="#…"`,
/// gradients), such as a file-type badge, draws in them instead, as full SVG (`use`, clips,
/// gradients).
#[derive(Debug)]
pub struct Icon {
    pub name: &'static str,
    pub view: f32,
    pub body: &'static str,
}

impl Icon {
    /// An SVG icon whose `body` is a root `<svg viewBox="...">...</svg>` (square, non-square, or
    /// with a non-zero origin). Equivalent to `Icon { name, view: 0.0, body }`.
    pub const fn svg(name: &'static str, body: &'static str) -> Self {
        Self { name, view: 0.0, body }
    }

    /// The resolved `[min_x, min_y, width, height]` viewBox used to map this icon into its square
    /// box: parsed from a root `<svg viewBox="...">` in `body` when present, otherwise
    /// `[0.0, 0.0, self.view, self.view]`. Returns `None` if the viewBox is missing, malformed,
    /// non-positive, or exceeds the viewBox dimension cap.
    pub fn view_box(&self) -> Option<[f32; 4]> {
        view_box::resolve(self.body, self.view)
    }

    /// Validates an untrusted restricted icon SVG through [`admit_icon_svg`] and returns an
    /// owned, refcounted [`OwnedIcon`] backed by `Arc<str>` (zero `Box::leak`).
    pub fn from_restricted_svg(
        name: impl Into<std::sync::Arc<str>>,
        raw_svg: &str,
    ) -> Result<OwnedIcon, SvgDiagnostic> {
        OwnedIcon::from_restricted_svg(name, raw_svg)
    }

    /// Like [`Self::from_restricted_svg`], enforcing caller-supplied [`SvgLimits`].
    pub fn from_restricted_svg_with_limits(
        name: impl Into<std::sync::Arc<str>>,
        raw_svg: &str,
        limits: &SvgLimits,
    ) -> Result<OwnedIcon, SvgDiagnostic> {
        OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, limits)
    }
}

/// What draws in place of each icon: an app's alternative icon set (`set_icon_swap`).
type Swap = fn(&Icon) -> Option<&'static Icon>;

static SWAP: std::sync::RwLock<Option<Swap>> = std::sync::RwLock::new(None);
/// Fast-path flag: false when no swap is installed, avoiding `SWAP.read()` on every icon lookup.
static SWAP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Draws each icon `swap` gives another for as that one, and every icon as itself with `None`:
/// an alternative icon set an app's setting turns on, such as Desktop's New icons. Every window
/// draws its next frame with it; an icon keeps its element's size unless [set_icon_swap_size]
/// gives swapped ones another.
pub fn set_icon_swap(swap: Option<Swap>) {
    *SWAP.write().unwrap_or_else(std::sync::PoisonError::into_inner) = swap;
    SWAP_ACTIVE.store(swap.is_some(), Ordering::Release);
}

/// The size a swapped icon's element takes for the size it's asked for (`set_icon_swap_size`).
type SwapSize = fn(f32) -> f32;

static SWAP_SIZE: std::sync::RwLock<Option<SwapSize>> = std::sync::RwLock::new(None);

/// Sizes the elements of the icons the swap draws others for: `size` takes the points asked for
/// and gives the element's, such as Desktop's New icons, drawn on a 16 pt grid, which stay 16 pt
/// where the icons they replace shrink to 14. Elements made after the call take it, and views
/// build again (every `memo` included) once it or the swap changes. Icons the swap leaves alone
/// keep their size.
pub fn set_icon_swap_size(size: Option<SwapSize>) {
    *SWAP_SIZE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = size;
}

/// `icon`, or what the icon swap draws in its place.
#[inline]
#[doc(hidden)]
pub fn swapped(icon: &'static Icon) -> &'static Icon {
    if !SWAP_ACTIVE.load(Ordering::Acquire) {
        return icon;
    }
    let swap = *SWAP.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    swap.and_then(|f| f(icon)).unwrap_or(icon)
}

/// The points an element for `icon` takes when asked for `size` (`set_icon_swap_size`).
#[doc(hidden)]
pub fn swapped_size(icon: &'static Icon, size: f32) -> f32 {
    let Some(grow) = *SWAP_SIZE.read().unwrap_or_else(std::sync::PoisonError::into_inner) else { return size };
    if std::ptr::eq(swapped(icon), icon) { size } else { grow(size) }
}

/// Which icon swap and swap size are on, for memos to build again when either changes.
#[doc(hidden)]
pub fn swap_state() -> (usize, usize) {
    (swap_id(), SWAP_SIZE.read().unwrap_or_else(std::sync::PoisonError::into_inner).map_or(0, |f| f as usize))
}

/// Which icon swap is on, for a cached layer's paint state.
#[doc(hidden)]
pub fn swap_id() -> usize {
    if !SWAP_ACTIVE.load(Ordering::Acquire) {
        return 0;
    }
    SWAP.read().unwrap_or_else(std::sync::PoisonError::into_inner).map_or(0, |f| f as usize)
}

/// Which way an icon's drawing faces.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    /// As drawn.
    Upright,
    /// Mirrored left to right: a directional icon in a right-to-left element (`El::mirror_in_rtl`).
    Mirrored,
}

/// Classification of an icon on the hot paint path (single cached lookup).
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconKind {
    /// Static monochrome icon drawn from the glyph atlas.
    Mono,
    /// Monochrome SMIL animated icon drawn from double-buffered glyph atlas tiles.
    AnimatedMono,
    /// Static multi-colour icon drawn via `color_icon`.
    Color,
}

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
    let mut h = rune_core::fx::FxHasher::default();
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
#[doc(hidden)]
pub struct IconData<'a> {
    pub name: &'a str,
    pub view: f32,
    pub body: &'a str,
}

impl<'a> IconData<'a> {
    #[inline]
    pub const fn from_icon(icon: &'a Icon) -> Self {
        Self {
            name: icon.name,
            view: icon.view,
            body: icon.body,
        }
    }

    #[inline]
    pub fn from_owned(icon: &'a OwnedIcon) -> Self {
        Self {
            name: icon.name(),
            view: icon.view(),
            body: icon.body(),
        }
    }

    #[inline]
    pub fn view_box(self) -> Option<[f32; 4]> {
        view_box::resolve(self.body, self.view)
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
        view_box::resolve(&self.0.body, self.0.view)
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

    /// Monochrome coverage at `px` × `px` device pixels, matching `icon_coverage`.
    pub fn coverage(&self, px: u32) -> Vec<u8> {
        OWNED_COVERAGE_HOOK.get().map_or_else(Vec::new, |f| f(self, px, None))
    }

    /// Monochrome coverage at `px` × `px` device pixels with `stroke_scale`, matching
    /// `icon_coverage_scaled`.
    pub fn coverage_scaled(&self, px: u32, stroke_scale: f32) -> Vec<u8> {
        OWNED_COVERAGE_HOOK.get().map_or_else(Vec::new, |f| f(self, px, Some(stroke_scale)))
    }

    #[inline]
    #[doc(hidden)]
    pub fn same_content(&self, other: &Self) -> bool {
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
            Self::Static(ic) => IconCacheKey::Static(std::ptr::from_ref(*ic).addr()),
            Self::Dynamic(owned) => IconCacheKey::Dynamic(owned.id()),
        }
    }

    /// Resolves any active static icon swap and returns the borrowed geometry plus cache key.
    #[inline]
    #[doc(hidden)]
    pub fn resolved(&self) -> (IconData<'_>, IconCacheKey) {
        match self {
            Self::Static(ic) => {
                let swapped = swapped(ic);
                (
                    IconData::from_icon(swapped),
                    IconCacheKey::Static(std::ptr::from_ref(swapped).addr()),
                )
            }
            Self::Dynamic(owned) => (
                IconData::from_owned(owned),
                IconCacheKey::Dynamic(owned.id()),
            ),
        }
    }
}

/// Generation-fenced handle identifying an entry inside a [`DynamicIconCache`].
///
/// Any removal, LRU eviction, or cache clear advances the cache's strictly monotonic generation
/// counter so stale handles always resolve to `None`, even after slot reuse or table shrinking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DynamicIconId {
    slot: u32,
    generation: NonZeroU64,
}

impl DynamicIconId {
    /// Constructs a generation-fenced identifier from raw `(slot, generation)` components.
    #[doc(hidden)]
    #[inline]
    pub const fn from_raw(slot: u32, generation: NonZeroU64) -> Self {
        Self { slot, generation }
    }

    /// Zero-based slot index within the owning cache.
    #[inline]
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Strictly monotonic non-zero generation assigned when the entry was inserted.
    #[inline]
    pub const fn generation(self) -> u64 {
        self.generation.get()
    }
}

/// Entry-count, byte-budget, and shrink hysteresis caps for [`DynamicIconCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicIconLimits {
    /// Maximum live entries retained before LRU eviction.
    pub max_entries: usize,
    /// Maximum total [`OwnedIcon::approx_bytes`] retained before LRU eviction.
    pub max_bytes: usize,
    /// Minimum backing table capacity preserved during hysteresis shrinking (`trim`).
    pub shrink_min_capacity: usize,
}

impl DynamicIconLimits {
    pub const DEFAULT_MAX_ENTRIES: usize = 512;
    pub const DEFAULT_MAX_BYTES: usize = 4 * 1024 * 1024;
    pub const DEFAULT_SHRINK_MIN_CAPACITY: usize = 32;

    pub const DEFAULT: Self = Self {
        max_entries: Self::DEFAULT_MAX_ENTRIES,
        max_bytes: Self::DEFAULT_MAX_BYTES,
        shrink_min_capacity: Self::DEFAULT_SHRINK_MIN_CAPACITY,
    };
}

impl Default for DynamicIconLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Failure returned when registering an icon in [`DynamicIconCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DynamicIconError {
    /// Raw SVG failed fail-closed restricted-icon admission.
    InvalidSvg(SvgDiagnostic),
    /// The single icon alone exceeds `DynamicIconLimits::max_bytes`.
    ExceedsByteBudget { bytes: usize, max_bytes: usize },
    /// `DynamicIconLimits::max_entries` is zero.
    ZeroCapacity,
}

impl From<SvgDiagnostic> for DynamicIconError {
    fn from(err: SvgDiagnostic) -> Self {
        Self::InvalidSvg(err)
    }
}

impl fmt::Display for DynamicIconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSvg(diag) => write!(f, "invalid icon SVG: {diag}"),
            Self::ExceedsByteBudget { bytes, max_bytes } => {
                write!(
                    f,
                    "dynamic icon size {bytes} bytes exceeds cache budget {max_bytes} bytes"
                )
            }
            Self::ZeroCapacity => f.write_str("dynamic icon cache capacity is zero"),
        }
    }
}

impl std::error::Error for DynamicIconError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSvg(diag) => Some(diag),
            Self::ExceedsByteBudget { .. } | Self::ZeroCapacity => None,
        }
    }
}
