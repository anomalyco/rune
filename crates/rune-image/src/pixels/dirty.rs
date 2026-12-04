//! Dirty sub-rectangle clipping, coalescing, and bounded history for [`super::Pixels::update_rects`].

/// Maximum retained dirty sub-rectangles per `Pixels` handle across coalesced updates and
/// lagging atlases. Exceeding this trims oldest generations and falls back to full upload.
const MAX_DIRTY_RECTS: usize = 64;

/// Whether `outer` (`[x, y, w, h]`) completely contains `inner`.
pub(crate) fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[0].saturating_add(inner[2]) <= outer[0].saturating_add(outer[2])
        && inner[1].saturating_add(inner[3]) <= outer[1].saturating_add(outer[3])
}

/// Bounded log of recent partial-update rectangles (`[x, y, w, h]` in texels) so multiple windows
/// or coalesced producer updates each upload only the regions changed since their `slot.generation`,
/// falling back to a full upload after a full replace, slot relocation, or history overflow.
pub(crate) struct DirtyHistory {
    base_generation: u64,
    entries: Vec<(u64, [u32; 4])>,
}

impl DirtyHistory {
    pub(crate) fn full(generation: u64) -> Self {
        Self { base_generation: generation, entries: Vec::new() }
    }

    pub(crate) fn reset_full(&mut self, generation: u64) {
        self.base_generation = generation;
        self.entries.clear();
    }

    pub(crate) fn record(&mut self, generation: u64, rects: &[[u32; 4]], frame_w: u32, frame_h: u32) {
        if rects.len() > MAX_DIRTY_RECTS {
            self.reset_full(generation);
            return;
        }
        let full_area = u64::from(frame_w) * u64::from(frame_h);
        let added_area: u64 = rects.iter().map(|r| u64::from(r[2]) * u64::from(r[3])).sum();
        if added_area >= full_area {
            self.reset_full(generation);
            return;
        }
        // Drop older entries completely covered by any new rect so repeated updates to the same
        // region (e.g. a blinking cursor or clock) do not overflow the bounded log.
        self.entries.retain(|&(_, old)| !rects.iter().any(|&new| rect_contains(new, old)));
        while self.entries.len() + rects.len() > MAX_DIRTY_RECTS {
            let Some(&(drop_gen, _)) = self.entries.first() else { break };
            let cut = self.entries.partition_point(|&(g, _)| g == drop_gen);
            self.entries.drain(..cut);
            self.base_generation = drop_gen;
        }
        for &r in rects {
            self.entries.push((generation, r));
        }
    }

    /// Deduplicated dirty rectangles modified after `since_generation`, or `None` when the caller
    /// must upload the full frame (first upload, relocated slot, full replace, or overflow).
    pub(crate) fn rects_since(&self, since_generation: u64, frame_w: u32, frame_h: u32) -> Option<Vec<[u32; 4]>> {
        if since_generation < self.base_generation {
            return None;
        }
        let start = self.entries.partition_point(|&(g, _)| g <= since_generation);
        let tail = &self.entries[start..];
        if tail.is_empty() {
            return None;
        }
        let mut out: Vec<[u32; 4]> = Vec::with_capacity(tail.len());
        let mut area: u64 = 0;
        let full_area = u64::from(frame_w) * u64::from(frame_h);
        for &(_, r) in tail {
            if out.iter().any(|&o| rect_contains(o, r)) {
                continue;
            }
            out.retain(|&o| {
                if rect_contains(r, o) {
                    area -= u64::from(o[2]) * u64::from(o[3]);
                    false
                } else {
                    true
                }
            });
            area += u64::from(r[2]) * u64::from(r[3]);
            out.push(r);
            if area >= full_area {
                return None;
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// Clips `rects` (`[x, y, w, h]`) against `(width, height)`, dropping empty/out-of-bounds entries
/// and contained duplicates (while count stays within `MAX_DIRTY_RECTS`).
pub(crate) fn clip_rects(width: u32, height: u32, rects: &[[u32; 4]]) -> Vec<[u32; 4]> {
    let mut out: Vec<[u32; 4]> = Vec::with_capacity(rects.len().min(MAX_DIRTY_RECTS));
    let mut dedup = true;
    for &[x, y, rw, rh] in rects {
        if x >= width || y >= height || rw == 0 || rh == 0 {
            continue;
        }
        let r = [x, y, rw.min(width - x), rh.min(height - y)];
        if dedup {
            if out.iter().any(|&o| rect_contains(o, r)) {
                continue;
            }
            out.retain(|&o| !rect_contains(r, o));
            if out.len() >= MAX_DIRTY_RECTS {
                dedup = false;
            }
        }
        out.push(r);
    }
    out
}

/// Copies clipped `rects` from full-frame `src` into same-sized `dst` (`width * height * 4` bytes).
pub(crate) fn copy_subrects(dst: &mut [u8], src: &[u8], width: u32, rects: &[[u32; 4]]) {
    let stride = width as usize * 4;
    for &[rx, ry, rw, rh] in rects {
        if rx == 0 && rw == width {
            let start = ry as usize * stride;
            let len = rh as usize * stride;
            dst[start..start + len].copy_from_slice(&src[start..start + len]);
            continue;
        }
        let x_bytes = rx as usize * 4;
        let row_bytes = rw as usize * 4;
        for line in 0..rh as usize {
            let at = (ry as usize + line) * stride + x_bytes;
            dst[at..at + row_bytes].copy_from_slice(&src[at..at + row_bytes]);
        }
    }
}

/// Extracts a tightly packed RGBA8 buffer for `[rx, ry, rw, rh]` from a `src_width`-wide frame.
pub(crate) fn extract_subrect(src: &[u8], src_width: u32, [rx, ry, rw, rh]: [u32; 4]) -> Vec<u8> {
    let stride = src_width as usize * 4;
    let row_bytes = rw as usize * 4;
    if rx == 0 && rw == src_width {
        let start = ry as usize * stride;
        let len = rh as usize * stride;
        return src[start..start + len].to_vec();
    }
    let mut out = Vec::with_capacity(row_bytes * rh as usize);
    let x_bytes = rx as usize * 4;
    for line in 0..rh as usize {
        let at = (ry as usize + line) * stride + x_bytes;
        out.extend_from_slice(&src[at..at + row_bytes]);
    }
    out
}