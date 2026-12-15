//! Backing mode (`Cpu` vs `Gpu`), dirty-rect draining, and pending-tail texel writes for
//! [`OutlineStore`].

use super::{OUTLINE_GROW_ROWS, OUTLINE_MAX_GROW_ROWS, OutlineStore, WIDTH};

/// Where an [`OutlineStore`]'s texels live after GPU upload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutlineBacking {
    /// Full `[u32; 4]` texel shadow retained on the CPU (`cpu_boot`, recordings, CPU fallback).
    #[default]
    Cpu,
    /// GPU texture owns uploaded texels; CPU retains only the un-uploaded pending tail
    /// (`texel_base..used`) and drops it to `0 B` immediately after [`OutlineStore::drain_dirty_rects`].
    Gpu,
}

impl OutlineStore {
    /// Current backing mode (`OutlineBacking::Cpu` or `OutlineBacking::Gpu`).
    #[doc(hidden)]
    #[inline]
    pub fn backing(&self) -> OutlineBacking {
        self.backing
    }

    /// Whether the full `[0..used)` texel prefix is still present in CPU memory.
    #[doc(hidden)]
    #[inline]
    pub fn has_full_cpu_texels(&self) -> bool {
        self.texel_base == 0
    }

    /// Number of leading texels already uploaded to the GPU and dropped from CPU memory.
    #[doc(hidden)]
    #[inline]
    pub fn gpu_uploaded_texels(&self) -> usize {
        self.texel_base
    }

    /// Texture rows already resident on the GPU (`ceil(gpu_uploaded_texels / WIDTH)`).
    #[doc(hidden)]
    #[inline]
    pub fn gpu_uploaded_rows(&self) -> u32 {
        (self.texel_base as u32).div_ceil(WIDTH)
    }

    /// Logical texel count filled so far (including unused texel 0 once populated).
    #[doc(hidden)]
    #[inline]
    pub fn used_len(&self) -> usize {
        self.used
    }

    /// Retained CPU heap capacity for outline texels in bytes (`~0` steady-state in `Gpu` mode).
    #[doc(hidden)]
    #[inline]
    pub fn cpu_texel_bytes(&self) -> usize {
        self.texels.capacity().saturating_mul(std::mem::size_of::<[u32; 4]>())
    }

    /// Retained CPU heap capacity for the `glyphs` and `hints` lookup tables in bytes.
    #[inline]
    pub(crate) fn cpu_table_bytes(&self) -> usize {
        self.glyphs
            .capacity()
            .saturating_mul(std::mem::size_of::<(super::Key, Option<super::Glyph>)>() + 1)
            .saturating_add(
                self.hints
                    .capacity()
                    .saturating_mul(std::mem::size_of::<([u32; 11], u32)>() + 1),
            )
    }

    /// Total retained CPU heap capacity accounted in `OUTLINE_GAUGE` (texels + lookup tables).
    #[inline]
    pub(crate) fn cpu_heap_bytes(&self) -> usize {
        self.cpu_texel_bytes().saturating_add(self.cpu_table_bytes())
    }

    /// Whether `record` (and optional 3-texel `hint`) are currently readable within live CPU
    /// `texels` (`texel_base..used`, excluding zero-filled row padding).
    #[doc(hidden)]
    pub fn has_cpu_record(&self, record: u32, hint: u32) -> bool {
        let avail_end = self.texel_base.saturating_add(self.texels.len()).min(self.used);
        let has = |idx: u32, len: usize| {
            let start = idx as usize;
            start >= self.texel_base && start.saturating_add(len) <= avail_end
        };
        record != 0 && has(record, 1) && (hint == 0 || has(hint, 3))
    }

    /// Switches between retained CPU texels ([`OutlineBacking::Cpu`]) and GPU-backed pending-only
    /// storage ([`OutlineBacking::Gpu`]).
    ///
    /// Returns `true` when switching `Gpu -> Cpu` had to clear already-dropped records so the
    /// caller can drop stale GPU-filled outline masks and let glyphs re-extract cleanly.
    #[doc(hidden)]
    pub fn set_backing(&mut self, backing: OutlineBacking) -> bool {
        if self.backing == backing {
            return false;
        }
        match backing {
            OutlineBacking::Gpu => {
                self.backing = OutlineBacking::Gpu;
                if let Some((start, raw_end)) = self.dirty_texels {
                    let avail_end = self.texel_base.saturating_add(self.texels.len());
                    let lo = if start <= 1 && self.texel_base == 0 {
                        0
                    } else {
                        start.max(self.texel_base)
                    };
                    let hi = self.used.min(avail_end);
                    let dirty_hi = raw_end.min(hi);
                    if dirty_hi > start.max(lo) {
                        let tail = self.texels[lo - self.texel_base..hi - self.texel_base].to_vec();
                        self.texels = tail;
                        self.texel_base = lo;
                        self.dirty_texels = Some((start.max(lo), dirty_hi));
                    } else {
                        self.texels = Vec::new();
                        self.texel_base = self.used;
                        self.dirty_texels = None;
                    }
                } else {
                    self.texels = Vec::new();
                    self.texel_base = self.used;
                }
                self.sync_gauge();
                false
            }
            OutlineBacking::Cpu => {
                self.backing = OutlineBacking::Cpu;
                if self.texel_base > 0 {
                    self.clear_records();
                    true
                } else {
                    if !self.texels.is_empty() && self.used > 0 {
                        let padded = self.used.next_multiple_of(WIDTH as usize);
                        if self.texels.len() < padded {
                            self.texels.resize(padded, [0; 4]);
                        }
                        self.sync_gauge();
                    }
                    false
                }
            }
        }
    }

    /// Clears all uploaded and pending records while keeping `backing`, `support`, `max_rows`, and
    /// the compiled diagram CPU LRU intact.
    pub(super) fn clear_records(&mut self) {
        self.texels = Vec::new();
        self.texel_base = 0;
        self.used = 0;
        self.glyphs.clear();
        self.empty_glyphs = 0;
        self.hints.clear();
        self.dirty_texels = None;
        self.full = false;
        self.generation = self.generation.wrapping_add(1);
        self.diagram_texels_used = 0;
        self.diagrams.clear_residents();
        self.sync_gauge();
    }

    /// Drains the exact changed texel range since the last upload as 1–3 tightly packed texture
    /// rectangles `(x, y, width, height, bytes)` in `WIDTH`-wide texture coordinates.
    ///
    /// In [`OutlineBacking::Gpu`], drops the CPU texel buffer immediately after upload so steady
    /// state retains `0 B` of CPU outline texels.
    #[doc(hidden)]
    pub fn drain_dirty_rects(&mut self, mut upload: impl FnMut(u32, u32, u32, u32, &[u8])) {
        let Some((start, raw_end)) = self.dirty_texels.take() else {
            if self.backing == OutlineBacking::Gpu && self.texels.capacity() > 0 {
                self.texels = Vec::new();
                self.texel_base = self.used;
                self.sync_gauge();
            }
            return;
        };
        let avail_end = self.texel_base.saturating_add(self.texels.len());
        let start = start.max(self.texel_base);
        let end = raw_end.min(avail_end);
        if end > start {
            let w = WIDTH as usize;
            let mut cur = start;
            let col = cur % w;
            if col != 0 {
                let take = (w - col).min(end - cur);
                let y = (cur / w) as u32;
                let lo = cur - self.texel_base;
                upload(col as u32, y, take as u32, 1, bytemuck::cast_slice(&self.texels[lo..lo + take]));
                cur += take;
            }
            let full_rows = (end - cur) / w;
            if full_rows > 0 {
                let y = (cur / w) as u32;
                let count = full_rows * w;
                let lo = cur - self.texel_base;
                upload(0, y, WIDTH, full_rows as u32, bytemuck::cast_slice(&self.texels[lo..lo + count]));
                cur += count;
            }
            if cur < end {
                let y = (cur / w) as u32;
                let rem = end - cur;
                let lo = cur - self.texel_base;
                upload(0, y, rem as u32, 1, bytemuck::cast_slice(&self.texels[lo..lo + rem]));
            }
        }
        if self.backing == OutlineBacking::Gpu {
            self.texels = Vec::new();
            self.texel_base = self.used;
            self.sync_gauge();
        }
    }

    /// The changed rows and their texels, as bytes, since the last call (`Cpu` backing only).
    #[doc(hidden)]
    pub fn take_dirty(&mut self) -> Option<(u32, &[u8])> {
        if self.texel_base != 0 {
            return None;
        }
        let (start, raw_end) = self.dirty_texels.take()?;
        let end = raw_end.min(self.texels.len());
        if end <= start { return None; }
        let y0 = (start / WIDTH as usize) as u32;
        let y1 = (end as u32).div_ceil(WIDTH).min(self.rows());
        if y1 <= y0 { return None; }
        let start_idx = (y0 * WIDTH) as usize;
        let end_idx = ((y1 * WIDTH) as usize).min(self.texels.len());
        if end_idx <= start_idx { return None; }
        Some((y0, bytemuck::cast_slice(&self.texels[start_idx..end_idx])))
    }

    /// Marks every used texel for upload (a new texture or lost staging).
    ///
    /// In [`OutlineBacking::Gpu`], once uploaded texels have been dropped from CPU memory
    /// (`texel_base > 0`), re-uploading them is impossible so the store resets cleanly and returns
    /// `true` so callers can forget stale GPU-filled outline masks.
    #[doc(hidden)]
    pub fn invalidate(&mut self) -> bool {
        if self.backing == OutlineBacking::Gpu && self.texel_base > 0 {
            self.clear_records();
            return true;
        }
        let end = self.used.min(self.texel_base.saturating_add(self.texels.len()));
        self.dirty_texels = (end > 0).then_some((self.texel_base, end));
        false
    }

    /// Returns the cached entry for `key` if present without invoking extraction or scratch.
    #[inline]
    pub(crate) fn cached_glyph(&self, key: &super::Key) -> Option<super::Found> {
        self.glyphs.get(key).map(|g| g.map_or(super::Found::Empty, super::Found::Outline))
    }

    /// Records a glyph key that produced no outline (e.g. space) in the bounded empty-glyph cache.
    #[inline]
    pub(crate) fn record_empty(&mut self, key: super::Key) {
        self.record_empty_glyph(key);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_texels(
    backing: OutlineBacking,
    buf: &mut Vec<[u32; 4]>,
    texel_base: &mut usize,
    used: &mut usize,
    dirty: &mut Option<(usize, usize)>,
    max_rows: u32,
    texels: &[[u32; 4]],
    relative: bool,
    reserve: usize,
) -> Option<u32> {
    let at = (*used).max(1);
    let end = at.checked_add(texels.len())?;
    let limit = (max_rows as usize).saturating_mul(WIDTH as usize);
    if end.checked_add(reserve)? > limit {
        return None;
    }
    match backing {
        OutlineBacking::Cpu => {
            debug_assert_eq!(*texel_base, 0);
            if end > buf.len() {
                let new_len = end.next_multiple_of(WIDTH as usize);
                if new_len > buf.capacity() {
                    let extra = (new_len / 4).clamp(
                        OUTLINE_GROW_ROWS * WIDTH as usize,
                        OUTLINE_MAX_GROW_ROWS * WIDTH as usize,
                    );
                    let target_cap = new_len
                        .saturating_add(extra)
                        .next_multiple_of(WIDTH as usize)
                        .min(limit)
                        .max(new_len);
                    buf.reserve_exact(target_cap.saturating_sub(buf.len()));
                }
                buf.resize(new_len, [0; 4]);
            }
            buf[at..end].copy_from_slice(texels);
            if relative {
                let bands = texels[0][1] as usize;
                for t in &mut buf[at..at + 1 + bands] {
                    t[0] += at as u32;
                }
            }
        }
        OutlineBacking::Gpu => {
            if buf.is_empty() && *texel_base == 0 {
                buf.push([0; 4]);
            }
            let local_at = at.saturating_sub(*texel_base);
            let local_end = end.saturating_sub(*texel_base);
            if local_end > buf.len() {
                buf.resize(local_end, [0; 4]);
            }
            buf[local_at..local_end].copy_from_slice(texels);
            if relative {
                let bands = texels[0][1] as usize;
                for t in &mut buf[local_at..local_at + 1 + bands] {
                    t[0] += at as u32;
                }
            }
        }
    }
    *used = end;
    let d = dirty.get_or_insert((at, end));
    *d = (d.0.min(at), d.1.max(end));
    Some(at as u32)
}
