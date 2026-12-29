//! Per-surface direct-sample, YCbCr source, copy, and blit target pools of the
//! [`Importer`](super::Importer).

use super::super::abi::{AhbCacheKey, AhbSlotRing, CacheLookup};
use super::super::blit_target::BlitTarget;
use super::super::ycbcr_blit::CachedBlitSource;
use super::super::ycbcr_direct::DirectYcbcrBinding;
use super::Importer;
use crate::native_surface::{ColorInfo, pipeline};
use std::sync::{Arc, Weak};

/// Owned copy/blit targets kept per active surface to avoid stalling against in-flight frames.
const COPY_SLOTS: usize = 3;

#[derive(Clone)]
pub(super) struct DirectAhbEntry {
    pub(super) texture: rune_gpu::Texture,
    pub(super) raw_image: rune_gpu::vk::Image,
}

pub(super) struct DirectAhbPool {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) ahb_format: u32,
    pub(super) slots: AhbSlotRing<DirectAhbEntry>,
}

#[derive(Clone)]
pub(super) struct DirectYcbcrEntry {
    pub(super) explicit_color: Option<ColorInfo>,
    pub(super) explicit_full_range: Option<bool>,
    pub(super) texture: rune_gpu::Texture,
    pub(super) raw_image: rune_gpu::vk::Image,
    pub(super) binding: DirectYcbcrBinding,
}

pub(super) struct DirectYcbcrPool {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) ahb_format: u32,
    pub(super) slots: AhbSlotRing<DirectYcbcrEntry>,
}

#[derive(Clone)]
pub(super) struct BlitSourceEntry {
    pub(super) explicit_color: Option<ColorInfo>,
    pub(super) explicit_full_range: Option<bool>,
    pub(super) source: Arc<CachedBlitSource>,
}

pub(super) struct BlitSourcePool {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) ahb_format: u32,
    pub(super) slots: AhbSlotRing<BlitSourceEntry>,
}

pub(super) struct CopySlot {
    pub(super) texture: rune_gpu::Texture,
    pub(super) in_use: Weak<()>,
}

pub(super) struct CopyPool {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) format: rune_gpu::TextureFormat,
    pub(super) needs_render_target: bool,
    pub(super) slots: Vec<CopySlot>,
}

pub(super) struct BlitSlot {
    pub(super) target: BlitTarget,
    pub(super) in_use: Weak<()>,
}

pub(super) struct BlitPool {
    pub(super) surface: usize,
    pub(super) size: [u32; 2],
    pub(super) format: rune_gpu::TextureFormat,
    pub(super) slots: Vec<BlitSlot>,
}

impl Importer {
    pub(super) fn lookup_direct_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
    ) -> CacheLookup<DirectAhbEntry> {
        let Some(pool) = self.direct_cache.iter_mut().find(|p| p.surface == surface) else {
            return CacheLookup::Miss;
        };
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
            return CacheLookup::Miss;
        }
        pool.slots.lookup(cache_key, |_| true)
    }

    pub(super) fn insert_direct_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        entry: DirectAhbEntry,
    ) -> Option<Arc<()>> {
        let i = match self.direct_cache.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.direct_cache.push(DirectAhbPool {
                    surface,
                    size,
                    ahb_format,
                    slots: AhbSlotRing::new(),
                });
                self.direct_cache.len() - 1
            }
        };
        let pool = &mut self.direct_cache[i];
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
        }
        pool.slots.insert(cache_key, entry)
    }

    pub(super) fn lookup_direct_ycbcr_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        explicit_color: Option<ColorInfo>,
        explicit_full_range: Option<bool>,
    ) -> CacheLookup<DirectYcbcrEntry> {
        let Some(pool) = self.direct_ycbcr_cache.iter_mut().find(|p| p.surface == surface) else {
            return CacheLookup::Miss;
        };
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
            return CacheLookup::Miss;
        }
        pool.slots.lookup(cache_key, |e| {
            e.explicit_color == explicit_color && e.explicit_full_range == explicit_full_range
        })
    }

    pub(super) fn insert_direct_ycbcr_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        entry: DirectYcbcrEntry,
    ) -> Option<Arc<()>> {
        let i = match self.direct_ycbcr_cache.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.direct_ycbcr_cache.push(DirectYcbcrPool {
                    surface,
                    size,
                    ahb_format,
                    slots: AhbSlotRing::new(),
                });
                self.direct_ycbcr_cache.len() - 1
            }
        };
        let pool = &mut self.direct_ycbcr_cache[i];
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
        }
        pool.slots.insert(cache_key, entry)
    }

    pub(super) fn lookup_blit_source_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        explicit_color: Option<ColorInfo>,
        explicit_full_range: Option<bool>,
    ) -> CacheLookup<BlitSourceEntry> {
        let Some(pool) = self.blit_sources.iter_mut().find(|p| p.surface == surface) else {
            return CacheLookup::Miss;
        };
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
            return CacheLookup::Miss;
        }
        pool.slots.lookup(cache_key, |e| {
            e.explicit_color == explicit_color && e.explicit_full_range == explicit_full_range
        })
    }

    pub(super) fn insert_blit_source_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        entry: BlitSourceEntry,
    ) -> Option<Arc<()>> {
        let i = match self.blit_sources.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.blit_sources.push(BlitSourcePool {
                    surface,
                    size,
                    ahb_format,
                    slots: AhbSlotRing::new(),
                });
                self.blit_sources.len() - 1
            }
        };
        let pool = &mut self.blit_sources[i];
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
        }
        pool.slots.insert(cache_key, entry)
    }

    pub(super) fn acquire_copy(
        &mut self,
        surface: usize,
        size: [u32; 2],
        format: rune_gpu::TextureFormat,
        needs_render_target: bool,
    ) -> (rune_gpu::Texture, Option<Arc<()>>) {
        let i = match self.copies.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.copies.push(CopyPool {
                    surface,
                    size,
                    format,
                    needs_render_target,
                    slots: Vec::new(),
                });
                self.copies.len() - 1
            }
        };
        let pool = &mut self.copies[i];
        if pool.size != size
            || pool.format != format
            || (needs_render_target && !pool.needs_render_target)
        {
            pool.size = size;
            pool.format = format;
            pool.needs_render_target = needs_render_target;
            pool.slots.clear();
        }
        if let Some(idx) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(idx);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let tex = slot.texture.clone();
            pool.slots.push(slot);
            return (tex, Some(lease));
        }
        let mut desc = pipeline::descriptor(size[0], size[1], format);
        desc.usage |= if needs_render_target {
            rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            rune_gpu::TextureUsages::COPY_DST
        };
        let tex = self.device.create_texture(&desc);
        if pool.slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            pool.slots.push(CopySlot { texture: tex.clone(), in_use: Arc::downgrade(&lease) });
            (tex, Some(lease))
        } else {
            (tex, None)
        }
    }

    pub(super) fn acquire_blit_target(
        &mut self,
        surface: usize,
        size: [u32; 2],
        format: rune_gpu::TextureFormat,
    ) -> Result<(rune_gpu::Texture, rune_gpu::vk::Framebuffer, Option<Arc<()>>), String> {
        let i = match self.blits.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.blits.push(BlitPool { surface, size, format, slots: Vec::new() });
                self.blits.len() - 1
            }
        };
        let pool = &mut self.blits[i];
        if pool.size != size || pool.format != format {
            pool.size = size;
            pool.format = format;
            pool.slots.clear();
        }
        if let Some(idx) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(idx);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let tex = slot.target.texture.clone();
            let fb = slot.target.framebuffer;
            pool.slots.push(slot);
            return Ok((tex, fb, Some(lease)));
        }
        let target = self.ycbcr.create_target(size, format)?;
        let tex = target.texture.clone();
        let fb = target.framebuffer;
        if self.blits[i].slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            self.blits[i].slots.push(BlitSlot { target, in_use: Arc::downgrade(&lease) });
            Ok((tex, fb, Some(lease)))
        } else {
            Ok((tex, fb, None))
        }
    }
}
