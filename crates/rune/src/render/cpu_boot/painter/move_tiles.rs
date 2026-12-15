//! Parallel row-wave and scanline pixel shifting for integer-scrolled CPU tiles.

use std::sync::Mutex;

use super::super::bin::{TILE_H, TILE_W};
use super::super::{Target, raster};

/// Minimum vertical shift (in rows) before `move_tiles` splits work into parallel row waves.
/// Smaller shifts copy sequentially with merged row spans so rows stay hot in cache without
/// paying per-wave thread-pool barriers.
const MIN_WAVE_ROWS: u32 = TILE_H * 2;

struct MoveGrid<'a> {
    size: (u32, u32),
    stride: usize,
    cols: u32,
    clean: &'a [bool],
}

impl MoveGrid<'_> {
    fn row_clean(&self, ty: u32) -> &[bool] {
        let a = (ty * self.cols) as usize;
        &self.clean[a..a + self.cols as usize]
    }

    fn any_clean_in_rows(&self, y0: u32, y1: u32) -> bool {
        let a = ((y0 / TILE_H) * self.cols) as usize;
        let b = (y1.div_ceil(TILE_H) * self.cols) as usize;
        self.clean[a..b].iter().any(|&c| c)
    }

    /// Copies every contiguous run of clean tiles in tile-row `ty` from `src_row` to `dst_row`,
    /// reading `dx` pixels back horizontally (safe for any `dx` because `src_row` and `dst_row`
    /// are disjoint scanlines).
    fn copy_spans(&self, dst_row: &mut [u8], src_row: &[u8], ty: u32, dx: i32) {
        let row_clean = self.row_clean(ty);
        let mut tx = 0u32;
        while tx < self.cols {
            if !row_clean[tx as usize] { tx += 1; continue; }
            let start = tx;
            while tx < self.cols && row_clean[tx as usize] { tx += 1; }
            let (dst_x0, dst_x1) = (start * TILE_W, (tx * TILE_W).min(self.size.0));
            let (src_b0, src_b1) = ((dst_x0 as i32 - dx) as usize * 4, (dst_x1 as i32 - dx) as usize * 4);
            let (dst_b0, dst_b1) = (dst_x0 as usize * 4, dst_x1 as usize * 4);
            dst_row[dst_b0..dst_b1].copy_from_slice(&src_row[src_b0..src_b1]);
        }
    }

    /// Shifts every clean tile span in scanline `row` horizontally by `dx` in place via
    /// `copy_within`: right-to-left when `dx > 0` and left-to-right when `dx < 0` so no span
    /// overwrites source pixels still needed by a later span on the same row.
    fn copy_row_horiz(&self, row: &mut [u8], ty: u32, dx: i32) {
        let row_clean = self.row_clean(ty);
        let shift_span = |row: &mut [u8], start: u32, end: u32| {
            let (dst_x0, dst_x1) = (start * TILE_W, (end * TILE_W).min(self.size.0));
            let (src_b0, src_b1) = ((dst_x0 as i32 - dx) as usize * 4, (dst_x1 as i32 - dx) as usize * 4);
            row.copy_within(src_b0..src_b1, dst_x0 as usize * 4);
        };
        if dx > 0 {
            let mut tx = self.cols;
            while tx > 0 {
                if !row_clean[(tx - 1) as usize] { tx -= 1; continue; }
                let end = tx;
                while tx > 0 && row_clean[(tx - 1) as usize] { tx -= 1; }
                shift_span(row, tx, end);
            }
        } else {
            let mut tx = 0u32;
            while tx < self.cols {
                if !row_clean[tx as usize] { tx += 1; continue; }
                let start = tx;
                while tx < self.cols && row_clean[tx as usize] { tx += 1; }
                shift_span(row, start, tx);
            }
        }
    }

    /// Shifts clean tiles horizontally (`dy == 0`) across independent scanlines, parallelizing row
    /// bands across `exec` when multiple threads are available.
    fn move_horizontal(&self, exec: &dyn raster::Exec, pixels: &mut [u8], dx: i32) {
        let row_bytes = self.size.0 as usize * 4;
        let used_bytes = (self.size.1 as usize - 1) * self.stride + row_bytes;
        let active = &mut pixels[..used_bytes];
        if exec.threads() <= 1 {
            let tile_rows = self.size.1.div_ceil(TILE_H);
            for ty in 0..tile_rows {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b {
                    let at = y as usize * self.stride;
                    self.copy_row_horiz(&mut active[at..at + row_bytes], ty, dx);
                }
            }
            return;
        }
        let stride = self.stride;
        let total = self.size.1 as usize;
        let workers = exec.threads().max(1);
        let band = (total / (workers * 2)).max(8).min(total.max(1));
        let work = Mutex::new((0u32, active.chunks_mut(band * stride)));
        exec.run(&|| loop {
            let next = {
                let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.next().map(|chunk| {
                    let y = guard.0;
                    guard.0 += chunk.len().div_ceil(stride) as u32;
                    (y, chunk)
                })
            };
            let Some((y_start, chunk)) = next else { break };
            for (i, dst_row) in chunk.chunks_mut(stride).enumerate() {
                let ty = (y_start + i as u32) / TILE_H;
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                self.copy_row_horiz(dst_row, ty, dx);
            }
        });
    }

    /// Copies one disjoint wave of destination rows starting at `dst_start` from `src_buf` (whose
    /// first byte is row `src_origin`) across `exec`'s threads.
    #[allow(clippy::too_many_arguments)]
    fn copy_wave(
        &self,
        exec: &dyn raster::Exec,
        dst_buf: &mut [u8],
        src_buf: &[u8],
        dst_start: u32,
        src_origin: u32,
        dx: i32,
        dy: i32,
    ) {
        let stride = self.stride;
        let row_bytes = self.size.0 as usize * 4;
        let shift = dy.unsigned_abs();
        let total = dst_buf.len().div_ceil(stride);
        let workers = exec.threads().max(1);
        let band = (total / (workers * 2)).max(8).min(total.max(1));
        let work = Mutex::new((dst_start, dst_buf.chunks_mut(band * stride)));
        exec.run(&|| loop {
            let next = {
                let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.next().map(|chunk| {
                    let y = guard.0;
                    guard.0 += chunk.len().div_ceil(stride) as u32;
                    (y, chunk)
                })
            };
            let Some((y_start, chunk)) = next else { break };
            for (i, dst_row) in chunk.chunks_mut(stride).enumerate() {
                let y = y_start + i as u32;
                let ty = y / TILE_H;
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let src_y = if dy > 0 { y - shift } else { y + shift };
                let src_at = (src_y - src_origin) as usize * stride;
                let src_row = &src_buf[src_at..src_at + row_bytes];
                self.copy_spans(dst_row, src_row, ty, dx);
            }
        });
    }

    /// Copies clean tile runs row by row in-place via `copy_within` (`dy != 0`), merging adjacent
    /// clean tiles into contiguous horizontal spans.
    fn move_sequential(&self, pixels: &mut [u8], dx: i32, dy: i32) {
        let tile_rows = self.size.1.div_ceil(TILE_H);
        let shift = dy.unsigned_abs();
        let copy_row = |pixels: &mut [u8], ty: u32, y: u32, src_y: u32| {
            let row_clean = self.row_clean(ty);
            let (dst_row, src_row) = (y as usize * self.stride, src_y as usize * self.stride);
            let mut tx = 0u32;
            while tx < self.cols {
                if !row_clean[tx as usize] { tx += 1; continue; }
                let start = tx;
                while tx < self.cols && row_clean[tx as usize] { tx += 1; }
                let (dst_x0, dst_x1) = (start * TILE_W, (tx * TILE_W).min(self.size.0));
                let (src_b0, src_b1) = ((dst_x0 as i32 - dx) as usize * 4, (dst_x1 as i32 - dx) as usize * 4);
                pixels.copy_within(src_row + src_b0..src_row + src_b1, dst_row + dst_x0 as usize * 4);
            }
        };
        if dy > 0 {
            for ty in (0..tile_rows).rev() {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in (a..b).rev() { copy_row(pixels, ty, y, y - shift); }
            }
        } else {
            for ty in 0..tile_rows {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b { copy_row(pixels, ty, y, y + shift); }
            }
        }
    }
}

/// Moves the tiles the shift left clean by `(dx, dy)` (right/down when positive): each takes what
/// was `(dx, dy)` pixels back. Pure horizontal shifts (`dy == 0`) parallelize directly across
/// independent scanlines with direction-safe `copy_within` spans; vertical and 2D shifts (`dy != 0`)
/// split large vertical moves (`|dy| >= MIN_WAVE_ROWS`) into disjoint `|dy|`-row waves across
/// `threads`'s workers in non-clobbering row order, or copy sequentially for small shifts.
pub(in crate::render::cpu_boot) fn move_tiles(threads: &dyn raster::Exec, target: &mut Target<'_>, size: (u32, u32), cols: u32, clean: &[bool], dx: i32, dy: i32) {
    let (sx, sy) = (dx.unsigned_abs(), dy.unsigned_abs());
    if (sx == 0 && sy == 0) || sx >= size.0 || sy >= size.1 || size.0 == 0 || size.1 == 0 { return; }
    let grid = MoveGrid { size, stride: target.stride, cols, clean };
    if sy == 0 {
        grid.move_horizontal(threads, target.pixels, dx);
        return;
    }
    if threads.threads() <= 1 || sy < MIN_WAVE_ROWS {
        grid.move_sequential(target.pixels, dx, dy);
        return;
    }
    if dy > 0 {
        let mut dst_end = size.1;
        while dst_end > sy {
            let dst_start = dst_end.saturating_sub(sy).max(sy);
            if grid.any_clean_in_rows(dst_start, dst_end) {
                let split = dst_start as usize * grid.stride;
                let (src_buf, dst_rest) = target.pixels.split_at_mut(split);
                let wave_bytes = ((dst_end - dst_start) as usize * grid.stride).min(dst_rest.len());
                grid.copy_wave(threads, &mut dst_rest[..wave_bytes], src_buf, dst_start, 0, dx, dy);
            }
            dst_end = dst_start;
        }
    } else {
        let limit = size.1 - sy;
        let mut dst_start = 0u32;
        while dst_start < limit {
            let dst_end = (dst_start + sy).min(limit);
            if grid.any_clean_in_rows(dst_start, dst_end) {
                let split = dst_end as usize * grid.stride;
                let (dst_all, src_buf) = target.pixels.split_at_mut(split);
                let dst_buf = &mut dst_all[dst_start as usize * grid.stride..];
                grid.copy_wave(threads, dst_buf, src_buf, dst_start, dst_end, dx, dy);
            }
            dst_start = dst_end;
        }
    }
}
