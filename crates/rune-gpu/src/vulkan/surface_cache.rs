//! Bounded per-instance cache of Wayland `VkSurfaceKHR` query results.
//!
//! On Wayland, drivers such as Mesa WSI create a fresh `wl_registry` (plus protocol bindings and
//! synchronous roundtrips) inside each `vkGetPhysicalDeviceSurface*KHR` call. Without `wl_fixes`
//! and `wl_shm` release support, those objects accumulate until disconnect. Caching query results
//! per `(VkPhysicalDevice, wl_display)` avoids repeating them across `get_capabilities`, initial
//! `configure`, resizes, and sibling surfaces on the same display, while leaving non-Wayland
//! surfaces (XCB, Xlib, Android, and raw `VkSurfaceKHR` wrappers) uncached.
//!
//! The generic [`SurfaceQueryCache`] core stays free of `rune-vk-ffi` types so its eviction,
//! invalidation, and retry invariants unit-test on every host target without a Vulkan loader.

#![cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]

use core::mem::size_of;
use core::num::NonZeroUsize;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

/// Maximum cached `(physical_device, wl_display)` capability/format/present-mode entries.
pub(crate) const MAX_INFO_ENTRIES: usize = 8;
/// Maximum cached `(physical_device, wl_display, queue_family)` presentation-support entries.
pub(crate) const MAX_SUPPORT_ENTRIES: usize = 16;
/// Maximum retained byte budget across all cached surface-info entries.
pub(crate) const MAX_INFO_BYTES: usize = 64 * 1024;

/// Opaque cache key identifying a Vulkan physical device and a live `wl_display` address.
///
/// `display` is recorded strictly via pointer address (never dereferenced).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DisplayKey {
    pub(crate) physical_device: u64,
    pub(crate) display: NonZeroUsize,
}

/// Opaque cache key for `vkGetPhysicalDeviceSurfaceSupportKHR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SupportKey {
    pub(crate) display: DisplayKey,
    pub(crate) queue_family: u32,
}

/// Cached surface query snapshot for one `(physical_device, wl_display)` pair.
#[derive(Debug)]
struct CachedSurfaceInfo<C, F, M> {
    /// Stored only when the driver reports an unconstrained (`u32::MAX × u32::MAX`)
    /// `current_extent` and a non-zero `max_image_extent`.
    caps: Option<C>,
    formats: Arc<[F]>,
    present_modes: Arc<[M]>,
}

impl<C: Copy, F, M> Clone for CachedSurfaceInfo<C, F, M> {
    fn clone(&self) -> Self {
        Self {
            caps: self.caps,
            formats: Arc::clone(&self.formats),
            present_modes: Arc::clone(&self.present_modes),
        }
    }
}

impl<C, F, M> CachedSurfaceInfo<C, F, M> {
    fn byte_size(&self) -> usize {
        let fmt_bytes = self.formats.len().saturating_mul(size_of::<F>());
        let mode_bytes = self.present_modes.len().saturating_mul(size_of::<M>());
        size_of::<Self>().saturating_add(fmt_bytes).saturating_add(mode_bytes)
    }
}

/// Result of a surface-info lookup or driver query.
#[derive(Clone, Debug)]
pub(crate) struct SurfaceInfo<C, F, M> {
    pub(crate) caps: C,
    pub(crate) formats: Arc<[F]>,
    pub(crate) present_modes: Arc<[M]>,
    /// `true` when at least `formats` and `present_modes` came from the cache.
    pub(crate) from_cache: bool,
}

/// Returns `true` when `VkSurfaceCapabilitiesKHR` leaves swapchain sizing to the client
/// (`currentExtent == (u32::MAX, u32::MAX)`) and reports a non-zero maximum extent.
#[inline]
#[must_use]
pub(crate) const fn extent_is_unconstrained(
    current_width: u32,
    current_height: u32,
    max_width: u32,
    max_height: u32,
) -> bool {
    current_width == u32::MAX
        && current_height == u32::MAX
        && max_width > 0
        && max_height > 0
}

struct InfoSlot<C, F, M> {
    key: DisplayKey,
    value: CachedSurfaceInfo<C, F, M>,
    bytes: usize,
}

struct CacheInner<C, F, M> {
    info: VecDeque<InfoSlot<C, F, M>>,
    info_bytes: usize,
    support: VecDeque<(SupportKey, bool)>,
    /// Incremented on every invalidation so in-flight queries started before an invalidation
    /// cannot write stale snapshots back into the cache.
    epoch: u64,
}

impl<C, F, M> CacheInner<C, F, M> {
    const fn new() -> Self {
        Self {
            info: VecDeque::new(),
            info_bytes: 0,
            support: VecDeque::new(),
            epoch: 0,
        }
    }

    fn remove_info(&mut self, key: DisplayKey) {
        if let Some(pos) = self.info.iter().position(|slot| slot.key == key) {
            if let Some(removed) = self.info.remove(pos) {
                self.info_bytes = self.info_bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

/// Thread-safe, entry- and byte-bounded LRU cache for Wayland surface queries.
///
/// The internal mutex is a strict leaf lock and is never held across driver or Wayland calls.
pub(crate) struct SurfaceQueryCache<C, F, M> {
    inner: Mutex<CacheInner<C, F, M>>,
}

impl<C: Copy, F, M> SurfaceQueryCache<C, F, M> {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self { inner: Mutex::new(CacheInner::new()) }
    }

    #[inline]
    fn lock(&self) -> MutexGuard<'_, CacheInner<C, F, M>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns `(supported, from_cache)` for `key`, querying `fetch` outside the lock on a miss.
    pub(crate) fn get_or_query_support<E>(
        &self,
        key: Option<SupportKey>,
        force_refresh: bool,
        fetch: impl FnOnce() -> Result<bool, E>,
    ) -> Result<(bool, bool), E> {
        let Some(key) = key else {
            return fetch().map(|ok| (ok, false));
        };
        let (hit, epoch) = {
            let mut inner = self.lock();
            let hit = if force_refresh {
                None
            } else if let Some(pos) = inner.support.iter().position(|(k, _)| *k == key) {
                let entry = inner.support.remove(pos);
                if let Some(item) = entry {
                    let supported = item.1;
                    inner.support.push_back(item);
                    Some(supported)
                } else {
                    None
                }
            } else {
                None
            };
            (hit, inner.epoch)
        };
        if let Some(supported) = hit {
            return Ok((supported, true));
        }
        let supported = fetch()?;
        let mut inner = self.lock();
        if inner.epoch == epoch {
            if let Some(pos) = inner.support.iter().position(|(k, _)| *k == key) {
                inner.support.remove(pos);
            }
            while inner.support.len() >= MAX_SUPPORT_ENTRIES {
                inner.support.pop_front();
            }
            inner.support.push_back((key, supported));
        }
        Ok((supported, false))
    }

    /// Returns surface capabilities, formats, and present modes for `key`, executing any needed
    /// driver queries strictly outside the cache lock.
    ///
    /// When a cached entry has `caps == None` (the driver previously reported a fixed
    /// `current_extent` or zero `max_image_extent`), `query_caps` is called fresh while `formats`
    /// and `present_modes` remain cached.
    pub(crate) fn get_or_query_info<E>(
        &self,
        key: Option<DisplayKey>,
        force_refresh: bool,
        query_caps: impl FnOnce() -> Result<C, E>,
        query_formats: impl FnOnce() -> Result<Vec<F>, E>,
        query_modes: impl FnOnce() -> Result<Vec<M>, E>,
        caps_cacheable: impl FnOnce(&C) -> bool,
    ) -> Result<SurfaceInfo<C, F, M>, E> {
        let Some(key) = key else {
            return Ok(SurfaceInfo {
                caps: query_caps()?,
                formats: Arc::from(query_formats()?),
                present_modes: Arc::from(query_modes()?),
                from_cache: false,
            });
        };

        let (hit, epoch) = {
            let mut inner = self.lock();
            let hit = if force_refresh {
                None
            } else if let Some(pos) = inner.info.iter().position(|slot| slot.key == key) {
                if let Some(slot) = inner.info.remove(pos) {
                    let value = slot.value.clone();
                    inner.info.push_back(slot);
                    Some(value)
                } else {
                    None
                }
            } else {
                None
            };
            (hit, inner.epoch)
        };

        if let Some(cached) = hit {
            if let Some(caps) = cached.caps {
                return Ok(SurfaceInfo {
                    caps,
                    formats: cached.formats,
                    present_modes: cached.present_modes,
                    from_cache: true,
                });
            }
            let caps = match query_caps() {
                Ok(caps) => caps,
                Err(err) => {
                    self.invalidate(key);
                    return Err(err);
                }
            };
            if caps_cacheable(&caps) {
                let mut inner = self.lock();
                if inner.epoch == epoch {
                    if let Some(slot) = inner.info.iter_mut().find(|slot| slot.key == key) {
                        slot.value.caps = Some(caps);
                    }
                }
            }
            return Ok(SurfaceInfo {
                caps,
                formats: cached.formats,
                present_modes: cached.present_modes,
                from_cache: true,
            });
        }

        let caps = query_caps()?;
        let formats: Arc<[F]> = Arc::from(query_formats()?);
        let present_modes: Arc<[M]> = Arc::from(query_modes()?);
        if !formats.is_empty() {
            let value = CachedSurfaceInfo {
                caps: caps_cacheable(&caps).then_some(caps),
                formats: Arc::clone(&formats),
                present_modes: Arc::clone(&present_modes),
            };
            self.insert_info_if_epoch(key, epoch, value);
        }
        Ok(SurfaceInfo { caps, formats, present_modes, from_cache: false })
    }

    fn insert_info_if_epoch(&self, key: DisplayKey, epoch: u64, value: CachedSurfaceInfo<C, F, M>) {
        let bytes = value.byte_size();
        let mut inner = self.lock();
        if inner.epoch != epoch {
            return;
        }
        inner.remove_info(key);
        if bytes > MAX_INFO_BYTES {
            return;
        }
        while inner.info.len() >= MAX_INFO_ENTRIES
            || inner.info_bytes.saturating_add(bytes) > MAX_INFO_BYTES
        {
            let Some(evicted) = inner.info.pop_front() else {
                break;
            };
            inner.info_bytes = inner.info_bytes.saturating_sub(evicted.bytes);
        }
        inner.info_bytes = inner.info_bytes.saturating_add(bytes);
        inner.info.push_back(InfoSlot { key, value, bytes });
    }

    /// Queries support and surface info, then runs `plan`. When a cached entry reports unsupported
    /// presentation or causes `plan` to fail with an error matching `is_unsupported`, invalidates
    /// `key` and retries once against fresh queries.
    pub(crate) fn plan_with_retry<T, E>(
        &self,
        key: Option<DisplayKey>,
        queue_family: u32,
        mut query_support: impl FnMut() -> Result<bool, E>,
        mut query_caps: impl FnMut() -> Result<C, E>,
        mut query_formats: impl FnMut() -> Result<Vec<F>, E>,
        mut query_modes: impl FnMut() -> Result<Vec<M>, E>,
        mut caps_cacheable: impl FnMut(&C) -> bool,
        unsupported_queue: impl FnOnce() -> E,
        is_unsupported: impl Fn(&E) -> bool,
        mut plan: impl FnMut(&C, &[F], &[M]) -> Result<T, E>,
    ) -> Result<T, E> {
        let support_key = key.map(|display| SupportKey { display, queue_family });
        let (mut supported, support_cached) =
            self.get_or_query_support(support_key, false, &mut query_support)?;
        if !supported && support_cached {
            if let Some(k) = key {
                self.invalidate(k);
            }
            supported = self.get_or_query_support(support_key, true, &mut query_support)?.0;
        }
        if !supported {
            return Err(unsupported_queue());
        }

        let info = self.get_or_query_info(
            key,
            false,
            &mut query_caps,
            &mut query_formats,
            &mut query_modes,
            &mut caps_cacheable,
        )?;
        match plan(&info.caps, &info.formats, &info.present_modes) {
            Err(err) if info.from_cache && is_unsupported(&err) => {
                if let Some(k) = key {
                    self.invalidate(k);
                }
                let fresh = self.get_or_query_info(
                    key,
                    true,
                    &mut query_caps,
                    &mut query_formats,
                    &mut query_modes,
                    &mut caps_cacheable,
                )?;
                plan(&fresh.caps, &fresh.formats, &fresh.present_modes)
            }
            other => other,
        }
    }

    /// Drops cached surface info and presentation support for one `(physical_device, wl_display)`.
    pub(crate) fn invalidate(&self, key: DisplayKey) {
        let mut inner = self.lock();
        inner.remove_info(key);
        inner.support.retain(|(k, _)| k.display != key);
        inner.epoch = inner.epoch.wrapping_add(1);
    }

    /// Drops cached surface info and presentation support for every physical device on `display`.
    pub(crate) fn invalidate_display(&self, display: NonZeroUsize) {
        let mut inner = self.lock();
        let mut removed_bytes = 0usize;
        inner.info.retain(|slot| {
            if slot.key.display == display {
                removed_bytes = removed_bytes.saturating_add(slot.bytes);
                false
            } else {
                true
            }
        });
        inner.info_bytes = inner.info_bytes.saturating_sub(removed_bytes);
        inner.support.retain(|(k, _)| k.display.display != display);
        inner.epoch = inner.epoch.wrapping_add(1);
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (usize, usize, usize) {
        let inner = self.lock();
        (inner.info.len(), inner.info_bytes, inner.support.len())
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod vk_queries {
    use super::{DisplayKey, SupportKey, SurfaceInfo, SurfaceQueryCache, extent_is_unconstrained};
    use crate::vulkan::VulkanError;
    use crate::vulkan::instance::VulkanInstanceShared;
    use crate::vulkan::surface::VulkanSurfaceHandle;
    use crate::vulkan::vk_ffi as vk;

    pub(crate) type WaylandSurfaceCache =
        SurfaceQueryCache<vk::SurfaceCapabilitiesKHR, vk::SurfaceFormatKHR, vk::PresentModeKHR>;

    #[inline]
    fn display_key(
        physical_device: vk::PhysicalDevice,
        surface: &VulkanSurfaceHandle,
    ) -> Option<DisplayKey> {
        surface.wayland_display.map(|display| DisplayKey {
            physical_device: physical_device.as_raw(),
            display,
        })
    }

    #[inline]
    const fn vk_caps_cacheable(caps: &vk::SurfaceCapabilitiesKHR) -> bool {
        extent_is_unconstrained(
            caps.current_extent.width,
            caps.current_extent.height,
            caps.max_image_extent.width,
            caps.max_image_extent.height,
        )
    }

    /// Queries `vkGetPhysicalDeviceSurfaceSupportKHR`, reusing cached Wayland results.
    pub(crate) fn query_surface_support(
        instance: &VulkanInstanceShared,
        physical_device: vk::PhysicalDevice,
        queue_family: u32,
        surface: &VulkanSurfaceHandle,
    ) -> Result<bool, VulkanError> {
        if !instance.raw.has_surface() {
            return Err(VulkanError::Unsupported("VK_KHR_surface"));
        }
        let key = display_key(physical_device, surface)
            .map(|display| SupportKey { display, queue_family });
        let raw = surface.raw;
        instance
            .wayland_surface_cache
            .get_or_query_support(key, false, || {
                // SAFETY: `physical_device` and `raw` belong to `instance`, and `queue_family` is
                // a valid queue family index on `physical_device`.
                unsafe {
                    instance.raw.get_physical_device_surface_support(
                        physical_device,
                        queue_family,
                        raw,
                    )
                }
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceSupportKHR", e))
            })
            .map(|(supported, _)| supported)
    }

    /// Queries capabilities, formats, and present modes, reusing cached Wayland results.
    pub(crate) fn query_surface_info(
        instance: &VulkanInstanceShared,
        physical_device: vk::PhysicalDevice,
        surface: &VulkanSurfaceHandle,
    ) -> Result<
        SurfaceInfo<vk::SurfaceCapabilitiesKHR, vk::SurfaceFormatKHR, vk::PresentModeKHR>,
        VulkanError,
    > {
        if !instance.raw.has_surface() {
            return Err(VulkanError::Unsupported("VK_KHR_surface"));
        }
        let key = display_key(physical_device, surface);
        let raw = surface.raw;
        instance.wayland_surface_cache.get_or_query_info(
            key,
            false,
            || {
                // SAFETY: `physical_device` and `raw` are live handles on `instance`.
                unsafe {
                    instance.raw.get_physical_device_surface_capabilities(physical_device, raw)
                }
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", e))
            },
            || {
                // SAFETY: `physical_device` and `raw` are live handles on `instance`.
                unsafe { instance.raw.get_physical_device_surface_formats(physical_device, raw) }
                    .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceFormatsKHR", e))
            },
            || {
                // SAFETY: `physical_device` and `raw` are live handles on `instance`.
                unsafe {
                    instance.raw.get_physical_device_surface_present_modes(physical_device, raw)
                }
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfacePresentModesKHR", e))
            },
            vk_caps_cacheable,
        )
    }

    /// Queries presentation support and surface info for swapchain creation, retrying once with
    /// fresh driver queries if a cached Wayland entry rejects the requested configuration.
    pub(crate) fn with_swapchain_surface_info<T>(
        instance: &VulkanInstanceShared,
        physical_device: vk::PhysicalDevice,
        queue_family: u32,
        surface: &VulkanSurfaceHandle,
        plan: impl FnMut(
            &vk::SurfaceCapabilitiesKHR,
            &[vk::SurfaceFormatKHR],
            &[vk::PresentModeKHR],
        ) -> Result<T, VulkanError>,
    ) -> Result<T, VulkanError> {
        if !instance.raw.has_surface() {
            return Err(VulkanError::Unsupported("VK_KHR_surface"));
        }
        let key = display_key(physical_device, surface);
        let raw = surface.raw;
        instance.wayland_surface_cache.plan_with_retry(
            key,
            queue_family,
            || {
                // SAFETY: `physical_device` and `raw` belong to `instance`, and `queue_family` is
                // valid on `physical_device`.
                unsafe {
                    instance.raw.get_physical_device_surface_support(
                        physical_device,
                        queue_family,
                        raw,
                    )
                }
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceSupportKHR", e))
            },
            || {
                // SAFETY: `physical_device` and `raw` are live handles on `instance`.
                unsafe {
                    instance.raw.get_physical_device_surface_capabilities(physical_device, raw)
                }
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", e))
            },
            || {
                // SAFETY: `physical_device` and `raw` are live handles on `instance`.
                unsafe { instance.raw.get_physical_device_surface_formats(physical_device, raw) }
                    .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceFormatsKHR", e))
            },
            || {
                // SAFETY: `physical_device` and `raw` are live handles on `instance`.
                unsafe {
                    instance.raw.get_physical_device_surface_present_modes(physical_device, raw)
                }
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfacePresentModesKHR", e))
            },
            vk_caps_cacheable,
            || VulkanError::Unsupported("graphics queue family does not support presenting to surface"),
            |err| matches!(err, VulkanError::Unsupported(_)),
            plan,
        )
    }

    /// Invalidates cached Wayland surface queries for `(physical_device, surface.wayland_display)`.
    #[inline]
    pub(crate) fn invalidate_surface(
        instance: &VulkanInstanceShared,
        surface: &VulkanSurfaceHandle,
        physical_device: vk::PhysicalDevice,
    ) {
        if let Some(key) = display_key(physical_device, surface) {
            instance.wayland_surface_cache.invalidate(key);
        }
    }

    /// Invalidates cached Wayland surface queries across all physical devices for `surface`'s display.
    #[inline]
    pub(crate) fn invalidate_display(
        instance: &VulkanInstanceShared,
        surface: &VulkanSurfaceHandle,
    ) {
        if let Some(display) = surface.wayland_display {
            instance.wayland_surface_cache.invalidate_display(display);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) use self::vk_queries::{
    WaylandSurfaceCache, invalidate_display, invalidate_surface, query_surface_info,
    query_surface_support, with_swapchain_surface_info,
};

#[cfg(test)]
#[path = "surface_cache_tests.rs"]
mod tests;
