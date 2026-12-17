//! Owned dynamic icon handles and bounded dynamic icon cache stubs.

use std::borrow::Cow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_image::{SanitizedSvg, SvgDiagnostic, SvgLimits, admit_icon_svg, sanitize_svg};

use super::icon::Icon;

static NEXT_OWNED_ICON_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconCacheKey {
    Static(usize),
    Dynamic(u64),
}

#[derive(Debug)]
struct OwnedIconInner {
    id: NonZeroU64,
    name: Arc<str>,
    view: f32,
    body: Arc<str>,
    content_hash: u64,
}

#[derive(Clone, Debug)]
pub struct OwnedIcon(Arc<OwnedIconInner>);

impl PartialEq for OwnedIcon {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}
impl Eq for OwnedIcon {}

impl OwnedIcon {
    pub fn from_restricted_svg(name: impl Into<Arc<str>>, raw_svg: &str) -> Result<Self, SvgDiagnostic> {
        admit_icon_svg(raw_svg).map(|clean| Self::from_sanitized(name, clean))
    }

    pub fn from_restricted_svg_with_limits(
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        limits: &SvgLimits,
    ) -> Result<Self, SvgDiagnostic> {
        sanitize_svg(raw_svg, limits).map(|clean| Self::from_sanitized(name, clean))
    }

    pub fn from_sanitized(name: impl Into<Arc<str>>, svg: SanitizedSvg) -> Self {
        Self::from_parts(name, svg.view, svg.body)
    }

    pub fn from_parts(name: impl Into<Arc<str>>, view: f32, body: impl Into<Arc<str>>) -> Self {
        let name: Arc<str> = name.into();
        let body: Arc<str> = body.into();
        let mut h = rune_core::FxHasher::default();
        name.hash(&mut h);
        view.to_bits().hash(&mut h);
        body.hash(&mut h);
        let content_hash = h.finish();
        let raw = NEXT_OWNED_ICON_ID.fetch_add(1, Ordering::Relaxed).max(1);
        let id = NonZeroU64::new(raw).unwrap_or(NonZeroU64::MIN);
        Self(Arc::new(OwnedIconInner { id, name, view, body, content_hash }))
    }

    pub fn svg(name: impl Into<Arc<str>>, body: impl Into<Arc<str>>) -> Self {
        Self::from_parts(name, 0.0, body)
    }

    pub fn id(&self) -> u64 { self.0.id.get() }
    pub fn name(&self) -> &str { &self.0.name }
    pub fn view(&self) -> f32 { self.0.view }
    pub fn body(&self) -> &str { &self.0.body }
    pub fn name_arc(&self) -> &Arc<str> { &self.0.name }
    pub fn body_arc(&self) -> &Arc<str> { &self.0.body }
    pub fn content_hash(&self) -> u64 { self.0.content_hash }
    pub fn view_box(&self) -> Option<[f32; 4]> {
        (self.0.view.is_finite() && self.0.view > 0.0).then_some([0.0, 0.0, self.0.view, self.0.view])
    }
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<OwnedIconInner>() + self.0.name.len() + self.0.body.len()
    }
    pub fn strong_count(&self) -> usize { Arc::strong_count(&self.0) }
    pub fn coverage(&self, _px: u32) -> Vec<u8> { Vec::new() }
    pub fn coverage_scaled(&self, _px: u32, _stroke_scale: f32) -> Vec<u8> { Vec::new() }
}

#[derive(Debug)]
pub enum IconSource {
    Static(&'static Icon),
    Dynamic(OwnedIcon),
}

impl Clone for IconSource {
    fn clone(&self) -> Self {
        match self {
            Self::Static(ic) => Self::Static(ic),
            Self::Dynamic(owned) => Self::Dynamic(owned.clone()),
        }
    }
}

impl PartialEq for IconSource {
    fn eq(&self, other: &Self) -> bool {
        self.same_identity(other)
    }
}
impl Eq for IconSource {}

impl From<&'static Icon> for IconSource {
    fn from(icon: &'static Icon) -> Self { Self::Static(icon) }
}
impl From<&&'static Icon> for IconSource {
    fn from(icon: &&'static Icon) -> Self { Self::Static(icon) }
}
impl From<OwnedIcon> for IconSource {
    fn from(icon: OwnedIcon) -> Self { Self::Dynamic(icon) }
}
impl From<&OwnedIcon> for IconSource {
    fn from(icon: &OwnedIcon) -> Self { Self::Dynamic(icon.clone()) }
}
impl From<&IconSource> for IconSource {
    fn from(icon: &IconSource) -> Self { icon.clone() }
}

impl IconSource {
    pub const fn is_static(&self) -> bool { matches!(self, Self::Static(_)) }
    pub const fn is_dynamic(&self) -> bool { matches!(self, Self::Dynamic(_)) }
    pub const fn as_static(&self) -> Option<&'static Icon> {
        match self {
            Self::Static(ic) => Some(ic),
            Self::Dynamic(_) => None,
        }
    }
    pub const fn as_dynamic(&self) -> Option<&OwnedIcon> {
        match self {
            Self::Static(_) => None,
            Self::Dynamic(owned) => Some(owned),
        }
    }
    pub fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => std::ptr::eq(*a, *b),
            (Self::Dynamic(a), Self::Dynamic(b)) => a.id() == b.id(),
            _ => false,
        }
    }
    pub fn name(&self) -> &str {
        match self { Self::Static(ic) => ic.name, Self::Dynamic(o) => o.name() }
    }
    pub fn view(&self) -> f32 {
        match self { Self::Static(ic) => ic.view, Self::Dynamic(o) => o.view() }
    }
    pub fn body(&self) -> &str {
        match self { Self::Static(ic) => ic.body, Self::Dynamic(o) => o.body() }
    }
    pub fn name_cow(&self) -> Cow<'static, str> {
        match self { Self::Static(ic) => Cow::Borrowed(ic.name), Self::Dynamic(o) => Cow::Owned(o.name().to_owned()) }
    }
    pub fn body_cow(&self) -> Cow<'static, str> {
        match self { Self::Static(ic) => Cow::Borrowed(ic.body), Self::Dynamic(o) => Cow::Owned(o.body().to_owned()) }
    }
    pub fn view_box(&self) -> Option<[f32; 4]> {
        match self { Self::Static(ic) => ic.view_box(), Self::Dynamic(o) => o.view_box() }
    }
    pub fn cache_key(&self) -> IconCacheKey {
        match self {
            Self::Static(ic) => IconCacheKey::Static(std::ptr::from_ref(*ic).addr()),
            Self::Dynamic(o) => IconCacheKey::Dynamic(o.id()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DynamicIconId {
    slot: u32,
    generation: u64,
}

impl DynamicIconId {
    pub const fn slot(self) -> u32 { self.slot }
    pub const fn generation(self) -> u64 { self.generation }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicIconLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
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
    fn default() -> Self { Self::DEFAULT }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DynamicIconError {
    InvalidSvg(SvgDiagnostic),
    ExceedsByteBudget { bytes: usize, max_bytes: usize },
    ZeroCapacity,
}

impl From<SvgDiagnostic> for DynamicIconError {
    fn from(diag: SvgDiagnostic) -> Self { Self::InvalidSvg(diag) }
}
impl fmt::Display for DynamicIconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Debug::fmt(self, f) }
}
impl std::error::Error for DynamicIconError {}

pub struct DynamicIconCache {
    limits: DynamicIconLimits,
    entries: Vec<(DynamicIconId, OwnedIcon)>,
    bytes: usize,
    next_gen: u64,
}

impl Default for DynamicIconCache {
    fn default() -> Self { Self::new(DynamicIconLimits::DEFAULT) }
}

impl DynamicIconCache {
    pub fn new(limits: DynamicIconLimits) -> Self {
        Self { limits, entries: Vec::new(), bytes: 0, next_gen: 1 }
    }
    pub const fn limits(&self) -> DynamicIconLimits { self.limits }
    pub const fn len(&self) -> usize { self.entries.len() }
    pub const fn is_empty(&self) -> bool { self.entries.is_empty() }
    pub const fn bytes(&self) -> usize { self.bytes }
    pub const fn evictions(&self) -> u64 { 0 }
    pub fn slot_capacity(&self) -> usize { self.entries.capacity() }

    pub fn register_svg(&mut self, name: impl Into<Arc<str>>, raw_svg: &str) -> Result<DynamicIconId, DynamicIconError> {
        self.register_svg_with_limits(name, raw_svg, &SvgLimits::DEFAULT_ICON)
    }

    pub fn register_svg_with_limits(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        svg_limits: &SvgLimits,
    ) -> Result<DynamicIconId, DynamicIconError> {
        let icon = OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, svg_limits)?;
        self.register_owned(icon)
    }

    pub fn register_parts(
        &mut self,
        name: impl Into<Arc<str>>,
        view: f32,
        body: impl Into<Arc<str>>,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.register_owned(OwnedIcon::from_parts(name, view, body))
    }

    pub fn register_owned(&mut self, icon: OwnedIcon) -> Result<DynamicIconId, DynamicIconError> {
        if self.limits.max_entries == 0 {
            return Err(DynamicIconError::ZeroCapacity);
        }
        let bytes = icon.approx_bytes();
        if bytes > self.limits.max_bytes {
            return Err(DynamicIconError::ExceedsByteBudget { bytes, max_bytes: self.limits.max_bytes });
        }
        let id = DynamicIconId { slot: self.entries.len() as u32, generation: self.next_gen };
        self.next_gen = self.next_gen.wrapping_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push((id, icon));
        Ok(id)
    }

    pub fn get(&mut self, id: DynamicIconId) -> Option<OwnedIcon> { self.peek(id).cloned() }
    pub fn peek(&self, id: DynamicIconId) -> Option<&OwnedIcon> {
        self.entries.iter().find(|(k, _)| *k == id).map(|(_, v)| v)
    }
    pub fn contains(&self, id: DynamicIconId) -> bool { self.peek(id).is_some() }
    pub fn remove(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        let pos = self.entries.iter().position(|(k, _)| *k == id)?;
        let (_, icon) = self.entries.remove(pos);
        self.bytes = self.bytes.saturating_sub(icon.approx_bytes());
        Some(icon)
    }
    pub fn retain(&mut self, mut keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool) {
        self.entries.retain(|(id, icon)| keep(*id, icon));
        self.bytes = self.entries.iter().map(|(_, i)| i.approx_bytes()).sum();
    }
    pub fn set_limits(&mut self, limits: DynamicIconLimits) { self.limits = limits; }
    pub fn clear(&mut self) { self.entries.clear(); self.bytes = 0; }
    pub fn trim(&mut self) { self.entries.shrink_to(self.limits.shrink_min_capacity); }
}
