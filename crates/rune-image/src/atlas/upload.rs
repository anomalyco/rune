//! Backing-mode switching, dirty-rect upload draining, and CPU page readback for [`ImageAtlas`].

use super::{Backing, ImageAtlas, ImagePage};
use crate::pixels::FrameData;
use crate::slots::Slot;

impl ImageAtlas {
    /// Current page-backing mode (`Backing::Cpu` or `Backing::Gpu`).
    pub fn backing(&self) -> Backing {
        self.backing
    }

    /// Switches how the atlas stages pixel data. `Backing::Gpu` drops all retained
    /// `ImagePage::data` buffers immediately and uploads future dirty rectangles directly from
    /// `Pixels`. `Backing::Cpu` materializes `ImagePage::data` for active pages so the CPU
    /// painter can borrow them directly.
    pub fn set_backing(&mut self, backing: Backing) {
        self.backing = backing;
        match backing {
            Backing::Gpu => {
                for page in &mut self.pages {
                    if !page.data.is_empty() {
                        if page.dirty.is_some() { page.full_upload = true; }
                        page.drop_cpu_data();
                    }
                }
            }
            Backing::Cpu => {
                for index in 0..self.pages.len() {
                    if self.pages[index].is_active() && self.pages[index].data.is_empty() {
                        let buf = self.read_page_rgba(index);
                        self.pages[index].data = buf;
                    }
                }
            }
        }
    }

    /// Releases all retained `ImagePage::data` CPU buffers and switches to `Backing::Gpu`.
    pub fn release_cpu_pages(&mut self) {
        self.set_backing(Backing::Gpu);
    }

    /// Total CPU heap bytes currently retained in `ImagePage::data` buffers across all pages.
    pub fn cpu_bytes(&self) -> usize {
        self.pages.iter().map(ImagePage::cpu_bytes).sum()
    }

    /// Clears pending upload state on an inactive or oversized page.
    pub fn clear_page_uploads(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = false;
            page.pending.clear();
        }
    }

    /// Calls `upload(x, y, width, height, rgba_bytes)` for every rectangle on active page `index`
    /// that needs to reach the GPU texture, then clears that page's pending/dirty upload state.
    /// When `force_full` is true (new/resized texture, wake from hide, or device loss) or the page
    /// was invalidated, uploads every live slot directly from `Pixels` (plus any in-frame pending
    /// snapshots) without needing a retained `ImagePage::data` buffer.
    pub fn drain_page_uploads(
        &mut self,
        index: usize,
        force_full: bool,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) {
        let Some(page) = self.pages.get_mut(index) else { return };
        if !page.is_active() {
            page.dirty = None;
            page.full_upload = false;
            page.pending.clear();
            return;
        }
        let (page_w, page_h) = (page.width, page.height);
        if !page.data.is_empty() {
            let rows = if force_full || page.full_upload {
                page.dirty = None;
                Some((0, page_h))
            } else {
                page.dirty.take()
            };
            page.full_upload = false;
            page.pending.clear();
            if let Some((y0, y1)) = rows {
                let row_bytes = page_w as usize * 4;
                let max_y = (page.data.len() / row_bytes.max(1)) as u32;
                let y1 = y1.min(page_h).min(max_y);
                if y1 > y0 {
                    upload(0, y0, page_w, y1 - y0, &page.data[(y0 as usize * row_bytes)..(y1 as usize * row_bytes)]);
                }
            }
            return;
        }
        let need_full = force_full || page.full_upload || (page.dirty.is_some() && page.pending.is_empty());
        let pending = std::mem::take(&mut page.pending);
        page.full_upload = false;
        page.dirty = None;
        if need_full {
            for (&(_, level), slot) in self.slots.iter_mut() {
                if slot.page != index || slot.x + slot.w > page_w || slot.y + slot.h > page_h {
                    continue;
                }
                if pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h)) {
                    continue;
                }
                let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
                Self::upload_live_slot(slot, level, |bytes| upload(sx, sy, sw, sh, bytes));
            }
        }
        for p in &pending {
            if need_full
                && p.data.is_patch()
                && !pending.iter().any(|q| !q.data.is_patch() && q.same_slot(p.slot_x, p.slot_y, p.slot_w))
            {
                continue;
            }
            if p.x + p.w <= page_w && p.y + p.h <= page_h
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                upload(p.x, p.y, p.w, p.h, bytes);
            }
        }
    }

    /// Reconstructs a full tightly packed RGBA8 buffer (`width * height * 4` bytes) for active
    /// page `index` from its live slots and pending writes, for CPU painting after `data` was
    /// released on GPU upload.
    pub fn read_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        if !page.is_active() { return Vec::new(); }
        if !page.data.is_empty() { return page.data.clone(); }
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
        for (&(_, level), slot) in self.slots.iter() {
            if slot.page != index || slot.x + slot.w > page.width || slot.y + slot.h > page.height {
                continue;
            }
            if page.pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h)) {
                continue;
            }
            self.with_live_slot_bytes(slot, level, |bytes| blit(&mut out, slot.x, slot.y, slot.w, slot.h, bytes));
        }
        for p in &page.pending {
            if p.data.is_patch()
                && !page.pending.iter().any(|q| !q.data.is_patch() && q.same_slot(p.slot_x, p.slot_y, p.slot_w))
            {
                continue;
            }
            if p.x + p.w <= page.width && p.y + p.h <= page.height
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                blit(&mut out, p.x, p.y, p.w, p.h, bytes);
            }
        }
        out
    }

    fn with_live_slot_bytes(&self, slot: &Slot, level: usize, f: impl FnOnce(&[u8])) {
        let _ = Self::read_live_slot(slot, level, false, f);
    }

    fn upload_live_slot(slot: &mut Slot, level: usize, f: impl FnOnce(&[u8])) {
        if let Some(actual_frame) = Self::read_live_slot(slot, level, true, f) {
            slot.frame = actual_frame;
        }
    }

    /// Calls `f` with the bytes for `slot` at mip `level`. For streamed animations whose
    /// previously uploaded frame was trimmed or superseded, falls back to the currently held
    /// streamed frame (or frame 0), notifies the stream's live source when `notify_fallback` is
    /// set, and returns `Some(actual_frame)` so the caller can keep `slot.frame` accurate.
    fn read_live_slot(
        slot: &Slot,
        level: usize,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
        notify_fallback: bool,
        f: impl FnOnce(&[u8]),
    ) -> Option<usize> {
        let inner = slot.live.upgrade()?;
        let (frame_w, frame_h, data) = {
            let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        let need = (slot.w as usize).checked_mul(slot.h as usize)?.checked_mul(4)?;
        fn check_mip(mips: &[crate::Mip], level: usize, w: u32, h: u32, need: usize) -> Option<&[u8]> {
            let mip = mips.get(level)?;
            (mip.width == w && mip.height == h && mip.pixels.len() == need)
                .then_some(mip.pixels.as_slice())
        }
        match &data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba, _) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_slice());
                }
                None
            }
            FrameData::SharedRgba(rgba, _) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_ref());
                }
                None
            }
            FrameData::Mips(decoded) => match &decoded.motion {
                None => {
                    if slot.frame == 0 && let Some(bytes) = check_mip(&decoded.mips, level, slot.w, slot.h, need) {
                        f(bytes);
                    }
                    None
                }
                Some(motion) => match motion.reconstruct_frame(&decoded.mips, slot.frame)? {
                    crate::animated::ReconstructedFrame::Borrowed(mips) => {
                        if let Some(bytes) = check_mip(mips, level, slot.w, slot.h, need) { f(bytes); }
                        None
                    }
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    crate::animated::ReconstructedFrame::StreamExact(mips) => {
                        if let Some(bytes) = check_mip(&mips, level, slot.w, slot.h, need) { f(bytes); }
                        None
                    }
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    crate::animated::ReconstructedFrame::StreamFallback { actual_frame, mips } => {
                        let slice = mips.as_deref().map_or(decoded.mips.as_slice(), Vec::as_slice);
                        if let Some(bytes) = check_mip(slice, level, slot.w, slot.h, need) {
                            f(bytes);
                        }
                        if notify_fallback {
                            motion.notify_stream();
                        }
                        Some(actual_frame)
                    }
                },
            },
        }
    }

    /// Marks every row for upload (a new texture or lost device).
    pub fn invalidate(&mut self) {
        for page in &mut self.pages {
            if page.is_active() {
                page.full_upload = true;
                page.dirty = Some((0, page.height));
            }
        }
    }
}
