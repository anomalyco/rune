//! Lightweight dynamic icon cache backed by `rune_text_types::icon` handle PODs.

use std::num::NonZeroU64;
use std::sync::Arc;

use rune_text_types::icon::SvgLimits;
pub use rune_text_types::icon::{
    DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey, IconSource, OwnedIcon,
};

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
        let gen_nz = NonZeroU64::new(self.next_gen).unwrap_or(NonZeroU64::MIN);
        let id = DynamicIconId::from_raw(self.entries.len() as u32, gen_nz);
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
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
