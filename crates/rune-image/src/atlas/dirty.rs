//! Dirty atlas-rectangle summarization and in-place static-RGBA slot refresh for [`ImageAtlas`].

use std::sync::atomic::Ordering;

use super::{ImageAtlas, ImagePage};
use crate::pixels::FrameData;

/// Modified atlas-texel rectangle `[x, y, w, h]` on an [`ImagePage`] alongside its owning slot
/// `[x, y, w, h]`, used to localize partial damage to the affected `KIND_IMAGE` instances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyAtlasRect {
    pub page: usize,
    pub rect: [u32; 4],
    pub slot: [u32; 4],
}

/// Summary of dirty image atlas writes pending GPU upload, used by partial-damage planning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirtyImages {
    /// No image page has pending dirty texels.
    None,
    /// Only these bounded atlas-texel rectangles were updated since the last upload.
    Rects(Vec<DirtyAtlasRect>),
    /// An atlas page was evicted, dropped, reset, or invalidated; callers must fall back to a
    /// whole-frame redraw.
    Whole,
}

impl DirtyImages {
    #[inline]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    #[inline]
    pub fn is_whole(&self) -> bool {
        matches!(self, Self::Whole)
    }

    #[inline]
    pub fn as_rects(&self) -> &[DirtyAtlasRect] {
        match self {
            Self::Rects(rects) => rects.as_slice(),
            Self::None | Self::Whole => &[],
        }
    }
}

impl ImageAtlas {
    /// Summarizes dirty image atlas writes pending upload for partial-damage planning.
    ///
    /// Active pages that require a full upload, pre-uploaded adoption, or overflowed the per-page
    /// dirty-rect bound emit a page-scoped [`DirtyAtlasRect`] covering `[0, 0, width, height]` on
    /// `page_idx` so only `KIND_IMAGE` instances sampling that page are invalidated while already-
    /// resident pages remain untouched. Append-only shelf height growth preserves `0..old_h`
    /// texels and emits only the newly-written rectangles when bounded. Retired empty pages
    /// (`live_slots == 0`, inactive or truncated) are skipped because no live quad samples them
    /// and `Damage::plan` already diffs unmounted quads; full resets, clears, and in-place page
    /// reclaims (`dirty_whole`) still return [`DirtyImages::Whole`].
    #[doc(hidden)]
    pub fn dirty_images(&self) -> DirtyImages {
        const MAX_GROW_PENDING_RECTS: usize = 64;
        if self.dirty_whole {
            return DirtyImages::Whole;
        }
        let mut rects: Option<Vec<DirtyAtlasRect>> = None;
        for &page_idx in &self.dirty_pages {
            let Some(page) = self.pages.get(page_idx) else {
                continue;
            };
            if !page.is_active() {
                continue;
            }
            if page.dirty.is_none() && !page.pending_adopt {
                continue;
            }
            if page.pending_adopt || page.full_upload || page.dirty_overflow {
                if page.width == 0 || page.height == 0 {
                    return DirtyImages::Whole;
                }
                let full = [0, 0, page.width, page.height];
                rects
                    .get_or_insert_with(Vec::new)
                    .push(DirtyAtlasRect { page: page_idx, rect: full, slot: full });
                continue;
            }
            if !page.dirty_rects.is_empty() {
                let out = rects.get_or_insert_with(Vec::new);
                for &(rect, slot) in &page.dirty_rects {
                    out.push(DirtyAtlasRect { page: page_idx, rect, slot });
                }
                continue;
            }
            if page.resized
                && page.data().is_empty()
                && !page.pending.is_empty()
                && page.pending.len() <= MAX_GROW_PENDING_RECTS
            {
                let out = rects.get_or_insert_with(Vec::new);
                let before = out.len();
                for w in &page.pending {
                    if w.w > 0 && w.h > 0 {
                        out.push(DirtyAtlasRect {
                            page: page_idx,
                            rect: [w.x, w.y, w.w, w.h],
                            slot: [w.slot_x, w.slot_y, w.slot_w, w.slot_h],
                        });
                    }
                }
                if out.len() > before {
                    continue;
                }
            }
            if page.width == 0 || page.height == 0 {
                return DirtyImages::Whole;
            }
            let full = [0, 0, page.width, page.height];
            rects
                .get_or_insert_with(Vec::new)
                .push(DirtyAtlasRect { page: page_idx, rect: full, slot: full });
        }
        match rects {
            Some(v) if !v.is_empty() => DirtyImages::Rects(v),
            _ => DirtyImages::None,
        }
    }

    /// Refreshes every changed shown static-RGBA slot in place when all shown slots keep their
    /// existing atlas placement, dimensions, straight-RGBA storage, and colour gamut.
    ///
    /// Returns `Some(updated)` containing `(pixels_id, new_generation)` for each refreshed slot,
    /// or `None` without mutating any slot or page when a full `build()` pass is required.
    #[doc(hidden)]
    pub fn try_refresh_shown_in_place(&mut self) -> Option<Vec<(u64, u64)>> {
        if !self.deferred_this_frame.is_empty() || !self.deferred_prev_frame.is_empty() {
            return None;
        }
        let limit = super::max_side();
        let mut pending: Vec<(crate::slots::SlotKey, u64, FrameData, Option<Vec<[u32; 4]>>)> = Vec::new();
        for &key @ (id, level) in &self.shown_slots {
            let Some(slot) = self.slots.get(&key) else { continue };
            if !slot.shown {
                continue;
            }
            if slot.frame != 0
                || slot.relocate
                || slot.w == 0
                || slot.h == 0
                || slot.w > limit
                || slot.h > limit
                || self.starts.contains_key(&id)
                || !self.pages.get(slot.page).is_some_and(ImagePage::is_active)
            {
                return None;
            }
            let inner = slot.live.upgrade()?;
            let gen_now = inner.generation.load(Ordering::Acquire);
            if gen_now == slot.generation {
                continue;
            }
            if !slot.static_rgba || level != 0 || slot.generation == 0 {
                return None;
            }
            let (generation, data, dirty_rects) = {
                let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                if frame.width != slot.w || frame.height != slot.h {
                    return None;
                }
                let same_format = matches!(
                    &frame.data,
                    FrameData::Rgba(_, g) | FrameData::SharedRgba(_, g) if *g == slot.gamut
                );
                if !same_format || frame.data.slice(0, 0, slot.w, slot.h).is_none() {
                    return None;
                }
                let dirty_rects = match &frame.data {
                    FrameData::Rgba(..) if slot.generation != frame.generation => {
                        frame.dirty.rects_since(slot.generation, frame.width, frame.height)
                    }
                    _ => None,
                };
                (frame.generation, frame.data.clone(), dirty_rects)
            };
            pending.push((key, generation, data, dirty_rects));
        }
        let mut updated = Vec::with_capacity(pending.len());
        for (key @ (id, _), generation, data, dirty_rects) in pending {
            let Some(slot) = self.slots.get_mut(&key) else { continue };
            let Some(page) = self.pages.get_mut(slot.page) else { continue };
            let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
            let slot_rect = [sx, sy, sw, sh];
            if !page.data().is_empty() {
                let Some(bytes) = data.slice(0, 0, sw, sh) else { continue };
                if let Some(rects) = dirty_rects {
                    for r in rects {
                        page.copy_subrect_cpu(slot_rect, r, bytes, |_| {});
                    }
                } else {
                    page.copy_subrect_cpu(slot_rect, [0, 0, sw, sh], bytes, |_| {});
                }
            } else if let Some(rects) = dirty_rects {
                let Some(bytes) = data.slice(0, 0, sw, sh) else { continue };
                for r in rects {
                    let [rx, ry, rw, rh] = r;
                    let patch = crate::pixels::extract_subrect(bytes, sw, r);
                    page.queue_pending(crate::shelf::PendingWrite {
                        x: sx + rx, y: sy + ry, w: rw, h: rh,
                        slot_x: sx, slot_y: sy, slot_w: sw, slot_h: sh,
                        level: 0, frame: 0, disjoint: false, data: crate::shelf::PendingData::Patch(patch),
                    });
                    page.mark_dirty_rows(sy + ry, sy + ry + rh);
                }
            } else {
                page.queue_pending(crate::shelf::PendingWrite {
                    x: sx, y: sy, w: sw, h: sh,
                    slot_x: sx, slot_y: sy, slot_w: sw, slot_h: sh,
                    level: 0, frame: 0, disjoint: false, data: crate::shelf::PendingData::Frame(data),
                });
                page.mark_dirty_rows(sy, sy + sh);
            }
            let page_idx = slot.page;
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            slot.upload_rev = self.next_upload_rev;
            slot.generation = generation;
            slot.last_frame = self.frame;
            #[cfg(debug_assertions)]
            {
                self.copies += 1;
            }
            self.mark_page_dirty(page_idx);
            updated.push((id, generation));
        }
        if !updated.is_empty() {
            self.sync_gauge();
        }
        Some(updated)
    }
}

#[cfg(test)]
#[path = "dirty_tests.rs"]
mod tests;
