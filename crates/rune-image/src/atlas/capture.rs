//! Scoped, bounded CPU page readback for synchronous one-shot subtree captures.

use std::sync::Arc;
use std::time::Duration;

use super::ImageAtlas;
use super::upload::LiveSlotResult;
use crate::pixels::{FrameData, FrameInner, GpuOnlyRgbaBytes};
use crate::shelf::PendingFullIndex;
use crate::slots::Slot;
use crate::{Decoded, GpuOnlyImage};

struct DecodedWait {
    handle: Arc<GpuOnlyImage>,
    can_release: bool,
    started: bool,
}

struct PixelReload {
    inner: Arc<FrameInner>,
    can_release: bool,
}

/// Releases CPU pixel buffers that were reloaded solely for a one-shot capture once the capture
/// pages are copied (or if a later page fails).
#[derive(Default)]
struct ReleaseGuard {
    decoded: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)>,
    pixels: Vec<Arc<GpuOnlyRgbaBytes>>,
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        for (handle, decoded) in self.decoded.drain(..) {
            handle.release_capture_reload(&decoded);
        }
        for rgba in self.pixels.drain(..) {
            let _ = rgba.release();
        }
    }
}

#[inline]
fn rect_overlaps(x: u32, y: u32, w: u32, h: u32, rects: &[[u32; 4]]) -> bool {
    let x1 = x.saturating_add(w);
    let y1 = y.saturating_add(h);
    rects.iter().any(|&[rx0, ry0, rx1, ry1]| x < rx1 && x1 > rx0 && y < ry1 && y1 > ry0)
}

fn push_decoded_wait(list: &mut Vec<DecodedWait>, handle: Arc<GpuOnlyImage>, can_release: bool) {
    if let Some(existing) = list.iter_mut().find(|e| Arc::ptr_eq(&e.handle, &handle)) {
        existing.can_release &= can_release;
    } else {
        list.push(DecodedWait { handle, can_release, started: false });
    }
}

fn push_pixel_reload(list: &mut Vec<PixelReload>, inner: Arc<FrameInner>, can_release: bool) {
    if let Some(existing) = list.iter_mut().find(|e| Arc::ptr_eq(&e.inner, &inner)) {
        existing.can_release &= can_release;
    } else {
        list.push(PixelReload { inner, can_release });
    }
}

fn missing_source_gpu_only(page: &crate::shelf::ImagePage) -> Option<Arc<GpuOnlyImage>> {
    let inner = page.source_live.as_ref()?.upgrade()?;
    let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
    match &frame.data {
        FrameData::GpuOnly { handle, decoded: None } => Some(Arc::clone(handle)),
        _ => None,
    }
}

impl ImageAtlas {
    #[cold]
    #[inline(never)]
    pub(super) fn read_pages_rgba_for_capture_impl(
        &self,
        requests: &[(usize, Vec<[u32; 4]>)],
        timeout: Duration,
    ) -> Result<Vec<(usize, Vec<u8>)>, String> {
        let mut decoded_waits: Vec<DecodedWait> = Vec::new();
        let mut pixel_reloads: Vec<PixelReload> = Vec::new();

        // Pass 1: gather only released `gpu_only` entries overlapping the requested texel rects.
        for (index, rects) in requests {
            let index = *index;
            let Some(page) = self.pages.get(index) else { continue };
            if !page.is_active() || !page.data().is_empty() || rects.is_empty() {
                continue;
            }
            let page_resident = page.gpu_uploaded && !page.full_upload && !page.pending_adopt;
            if page.is_block() {
                let Some(meta) = page.block_meta() else { continue };
                if self.find_block_decoded(index).is_some() {
                    continue;
                }
                if crate::blocks::checked_rgba_bytes(page.width, page.height, meta.max_alloc)
                    .is_err()
                {
                    continue;
                }
                if let Some(handle) = missing_source_gpu_only(page) {
                    push_decoded_wait(&mut decoded_waits, handle, page_resident);
                }
                continue;
            }
            if page.is_standalone_rgba() {
                if self.find_standalone_decoded(index).is_some() {
                    continue;
                }
                if let Some(handle) = missing_source_gpu_only(page) {
                    push_decoded_wait(&mut decoded_waits, handle, page_resident);
                }
                continue;
            }
            let pending_index = PendingFullIndex::new(&page.pending);
            let mut inspect_slot = |slot: &Slot| {
                if slot.page != index
                    || slot.x + slot.w > page.width
                    || slot.y + slot.h > page.height
                    || pending_index.has_full_slot(slot.x, slot.y, slot.w, slot.h)
                    || !rect_overlaps(slot.x, slot.y, slot.w, slot.h, rects)
                {
                    return;
                }
                let Some(inner) = slot.live.upgrade() else { return };
                let slot_resident = page_resident && slot.generation != 0;
                enum Missing {
                    Decoded(Arc<GpuOnlyImage>),
                    Pixels { fresh: bool },
                    None,
                }
                let missing = {
                    let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                    match &frame.data {
                        FrameData::GpuOnly { handle, decoded: None } => {
                            Missing::Decoded(Arc::clone(handle))
                        }
                        FrameData::RgbaGpuOnly { bytes: None, .. } => {
                            Missing::Pixels { fresh: !frame.reload_episode }
                        }
                        _ => Missing::None,
                    }
                };
                match missing {
                    Missing::Decoded(handle) => {
                        push_decoded_wait(&mut decoded_waits, handle, slot_resident);
                    }
                    Missing::Pixels { fresh } => {
                        push_pixel_reload(&mut pixel_reloads, inner, slot_resident && fresh);
                    }
                    Missing::None => {}
                }
            };
            self.for_each_capture_slot(page, |_, slot| inspect_slot(slot));
        }

        // Pass 2: kick off all needed reloads together so native workers decode them in parallel,
        // then wait up to `timeout` (or fail closed when an async reload is still pending).
        for entry in &mut decoded_waits {
            if entry.can_release {
                entry.started = entry.handle.request_reload_for_capture();
            } else {
                entry.handle.request_reload();
            }
        }
        for entry in &pixel_reloads {
            entry.inner.request_gpu_only_reload();
        }

        let mut guard = ReleaseGuard::default();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !decoded_waits.is_empty() {
            let now = rune_core::time::now();
            let deadline = now.checked_add(timeout).unwrap_or(now + Duration::from_secs(60));
            for entry in &decoded_waits {
                match entry.handle.wait_for_reload(deadline) {
                    crate::gpu_only::ReloadWait::Ready(decoded) => {
                        if entry.started && entry.can_release {
                            guard.decoded.push((Arc::clone(&entry.handle), decoded));
                        }
                    }
                    crate::gpu_only::ReloadWait::TimedOut => {
                        return Err("gpu_only image reload is still pending (timed out)".to_owned());
                    }
                    crate::gpu_only::ReloadWait::Unavailable => {
                        return Err("gpu_only image pixels are unavailable".to_owned());
                    }
                }
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let _ = timeout;
            for entry in &decoded_waits {
                match entry.handle.snapshot() {
                    Some(decoded) => {
                        if entry.started && entry.can_release {
                            guard.decoded.push((Arc::clone(&entry.handle), decoded));
                        }
                    }
                    None => {
                        return Err("gpu_only image reload is pending".to_owned());
                    }
                }
            }
        }

        for entry in &pixel_reloads {
            let restored = {
                let frame = entry.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                match &frame.data {
                    FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } => {
                        Some(Some(Arc::clone(rgba)))
                    }
                    FrameData::RgbaGpuOnly { bytes: None, .. } => None,
                    _ => Some(None),
                }
            };
            match restored {
                Some(Some(rgba)) => {
                    if entry.can_release {
                        guard.pixels.push(rgba);
                    }
                }
                Some(None) => {}
                None => {
                    return Err("gpu_only image pixels are pending reload".to_owned());
                }
            }
        }

        // Pass 3: materialize only the requested pages and overlapping shelf slots without
        // triggering reloads for unrelated `gpu_only` images.
        let mut out_pages = Vec::with_capacity(requests.len());
        for (index, rects) in requests {
            let index = *index;
            let Some(page) = self.pages.get(index) else { continue };
            if !page.is_active() || !page.data().is_empty() || rects.is_empty() {
                continue;
            }
            if page.is_block() {
                let Some(meta) = page.block_meta() else { continue };
                if let Some(rgba) = self.try_read_block_page_rgba(index) {
                    out_pages.push((index, rgba));
                } else if self.find_block_decoded(index).is_some()
                    || crate::blocks::checked_rgba_bytes(page.width, page.height, meta.max_alloc)
                        .is_err()
                {
                    out_pages.push((index, Vec::new()));
                } else if missing_source_gpu_only(page).is_some() {
                    return Err("gpu_only image pixels are pending reload".to_owned());
                } else {
                    out_pages.push((index, vec![0u8; page.pixel_bytes()]));
                }
                continue;
            }
            if page.is_standalone_rgba() {
                if let Some(rgba) = self.try_read_standalone_page_rgba(index) {
                    out_pages.push((index, rgba));
                } else if missing_source_gpu_only(page).is_some() {
                    return Err("gpu_only image pixels are pending reload".to_owned());
                } else {
                    out_pages.push((index, vec![0u8; page.pixel_bytes()]));
                }
                continue;
            }
            let rgba = self.read_shelf_page_rects(index, page, rects)?;
            out_pages.push((index, rgba));
        }

        drop(guard);
        Ok(out_pages)
    }

    fn for_each_capture_slot(
        &self,
        page: &crate::shelf::ImagePage,
        mut f: impl FnMut(crate::slots::SlotKey, &Slot),
    ) {
        if self.gpu_budget_active()
            && !self.budget_indices_dirty
            && !page.is_tail_page()
            && !page.is_standalone_image()
        {
            for &key in &self.unmanaged_slots {
                if let Some(slot) = self.slots.get(&key) {
                    f(key, slot);
                }
            }
        } else {
            for (&key, slot) in self.slots.iter() {
                f(key, slot);
            }
        }
    }

    fn read_shelf_page_rects(
        &self,
        index: usize,
        page: &crate::shelf::ImagePage,
        rects: &[[u32; 4]],
    ) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; page.pixel_bytes()];
        let stride = page.width as usize * 4;
        let blit = |out: &mut [u8], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]| {
            let row_bytes = w as usize * 4;
            for line in 0..h as usize {
                let dst = (y as usize + line) * stride + x as usize * 4;
                let src = line * row_bytes;
                out[dst..dst + row_bytes].copy_from_slice(&bytes[src..src + row_bytes]);
            }
        };
        let pending_index = PendingFullIndex::new(&page.pending);
        let mut still_missing = false;
        self.for_each_capture_slot(page, |key, slot| {
            if still_missing
                || slot.page != index
                || slot.x + slot.w > page.width
                || slot.y + slot.h > page.height
                || pending_index.has_full_slot(slot.x, slot.y, slot.w, slot.h)
                || !rect_overlaps(slot.x, slot.y, slot.w, slot.h, rects)
            {
                return;
            }
            match Self::read_live_slot(slot, key.1, false, |b| {
                blit(&mut out, slot.x, slot.y, slot.w, slot.h, b);
            }) {
                LiveSlotResult::GpuOnlyMissing(_) | LiveSlotResult::RgbaGpuOnlyMissing(_) => {
                    still_missing = true;
                }
                _ => {}
            }
        });
        if still_missing {
            return Err("gpu_only image pixels are pending reload".to_owned());
        }
        for p in &page.pending {
            if p.data.is_patch()
                && !pending_index.has_full_same_slot(p.slot_x, p.slot_y, p.slot_w)
            {
                continue;
            }
            if p.x + p.w <= page.width
                && p.y + p.h <= page.height
                && rect_overlaps(p.x, p.y, p.w, p.h, rects)
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                blit(&mut out, p.x, p.y, p.w, p.h, bytes);
            }
        }
        Ok(out)
    }
}
