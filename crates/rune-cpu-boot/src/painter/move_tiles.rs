//! Parallel row-wave and scanline pixel shifting for integer-scrolled CPU tiles.

use std::sync::Mutex;

use super::super::bin::{TILE_H, TILE_W};
use super::super::{Target, raster};

/// Minimum vertical shift (in rows) before `move_tiles` splits work into parallel row waves.
/// Smaller shifts copy sequentially with merged row spans so rows stay hot in cache without
/// paying per-wave thread-pool barriers.
const MIN_WAVE_ROWS: u32 = TILE_H * 2;

/// Bytes per `Bgra8` visible pixel in a CPU paint target.
#[cfg(any(target_os = "windows", test))]
const BYTES_PER_PIXEL: u64 = 4;

/// Maximum visible `Bgra8` client footprint (`8 MiB`) below which small per-thread vertical waves
/// stay sequential on Windows instead of paying per-wave thread-pool wake and join barriers.
#[cfg(any(target_os = "windows", test))]
const WIN_SEQ_MAX_VISIBLE_BYTES: u64 = 8 * 1024 * 1024;

/// Minimum full-width vertical wave payload per participating thread (`80 KiB`) required to fan
/// out `move_tiles` across threads on Windows while the visible client is under
/// [`WIN_SEQ_MAX_VISIBLE_BYTES`].
#[cfg(any(target_os = "windows", test))]
const WIN_SEQ_MIN_WAVE_BYTES_PER_THREAD: u64 = 80 * 1024;

/// Returns `true` when both the visible client footprint and the largest full-width vertical wave
/// per participating thread fall below Windows' barrier-amortization cutoffs, so copying
/// sequentially avoids repeated thread-pool wakes and joins.
#[cfg(any(target_os = "windows", test))]
#[inline]
fn wave_below_windows_threshold(size: (u32, u32), shift_y: u32, workers: usize) -> bool {
    let width = u64::from(size.0);
    let visible_bytes = width
        .saturating_mul(u64::from(size.1))
        .saturating_mul(BYTES_PER_PIXEL);
    if visible_bytes >= WIN_SEQ_MAX_VISIBLE_BYTES {
        return false;
    }
    let max_wave_rows = shift_y.min(size.1.saturating_sub(shift_y));
    let wave_bytes = width
        .saturating_mul(u64::from(max_wave_rows))
        .saturating_mul(BYTES_PER_PIXEL);
    let min_wave_bytes = WIN_SEQ_MIN_WAVE_BYTES_PER_THREAD.saturating_mul(workers.max(1) as u64);
    wave_bytes < min_wave_bytes
}

/// Returns `true` when a vertical or 2D `move_tiles` call should run on the calling thread rather
/// than splitting into parallel row waves.
#[inline]
fn should_move_sequentially(size: (u32, u32), shift_y: u32, workers: usize) -> bool {
    if workers <= 1 || shift_y < MIN_WAVE_ROWS {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        wave_below_windows_threshold(size, shift_y, workers)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = size;
        false
    }
}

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
/// `threads`'s workers in non-clobbering row order, or copy sequentially for small shifts (and on
/// Windows when both visible bytes and per-thread wave bytes fall below the barrier cutoffs).
pub(crate) fn move_tiles(threads: &dyn raster::Exec, target: &mut Target<'_>, size: (u32, u32), cols: u32, clean: &[bool], dx: i32, dy: i32) {
    let (sx, sy) = (dx.unsigned_abs(), dy.unsigned_abs());
    if (sx == 0 && sy == 0) || sx >= size.0 || sy >= size.1 || size.0 == 0 || size.1 == 0 { return; }
    let grid = MoveGrid { size, stride: target.stride, cols, clean };
    if sy == 0 {
        grid.move_horizontal(threads, target.pixels, dx);
        return;
    }
    if should_move_sequentially(size, sy, threads.threads()) {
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct CountingExec {
        threads: usize,
        calls: AtomicUsize,
    }

    impl CountingExec {
        fn new(threads: usize) -> Self {
            Self {
                threads,
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl raster::Exec for CountingExec {
        fn threads(&self) -> usize {
            self.threads
        }

        fn run(&self, job: &(dyn Fn() + Sync)) {
            self.calls.fetch_add(1, Ordering::Relaxed);
            job();
        }
    }

    fn clean_mask(size: (u32, u32), dy: i32) -> (u32, Vec<bool>) {
        let cols = size.0.div_ceil(TILE_W);
        let tile_rows = size.1.div_ceil(TILE_H);
        let mut clean = vec![false; (cols * tile_rows) as usize];
        for ty in 0..tile_rows {
            let (y0, y1) = (ty * TILE_H, ((ty + 1) * TILE_H).min(size.1));
            if y0 as i32 - dy >= 0 && y1 as i32 - dy <= size.1 as i32 {
                let start = (ty * cols) as usize;
                clean[start..start + cols as usize].fill(true);
            }
        }
        (cols, clean)
    }

    fn patterned_pixels(size: (u32, u32)) -> Vec<u8> {
        let len = (size.0 as usize) * (size.1 as usize) * 4;
        (0..len)
            .map(|i| ((i.wrapping_mul(131) ^ (i >> 5)) & 0xff) as u8)
            .collect()
    }

    #[test]
    fn windows_wave_threshold_gates_small_clients_and_waves() {
        // 1366x900 (4.69 MiB < 8 MiB) on 12 threads: 64 px (28.5 KiB/t) and 160 px (71.1 KiB/t)
        // stay sequential; 192 px (85.4 KiB/t >= 80 KiB/t) stays parallel.
        assert!(wave_below_windows_threshold((1366, 900), 64, 12));
        assert!(wave_below_windows_threshold((1366, 900), 160, 12));
        assert!(!wave_below_windows_threshold((1366, 900), 192, 12));
        assert!(wave_below_windows_threshold((680, 760), 64, 4));

        // Exact 8 MiB visible-bytes boundary (2048x1024x4) stays parallel; one row less is gated.
        assert!(!wave_below_windows_threshold((2048, 1024), 64, 12));
        assert!(wave_below_windows_threshold((2048, 1023), 64, 12));
        assert!(!wave_below_windows_threshold((2560, 1440), 64, 12));

        // Exact 80 KiB/thread wave boundary (1280x64x4 = 327,680 = 4 * 80 KiB).
        assert!(!wave_below_windows_threshold((1280, 1000), 64, 4));
        assert!(wave_below_windows_threshold((1280, 1000), 64, 5));

        // Shifts past half-height only copy `height - shift_y` rows in their sole wave.
        assert!(wave_below_windows_threshold((1366, 900), 836, 12));

        // Overflow guards: huge dimensions never wrap below 8 MiB; huge worker count never wraps.
        assert!(!wave_below_windows_threshold((u32::MAX, u32::MAX), 64, 12));
        assert!(wave_below_windows_threshold((1024, 1024), 64, usize::MAX));

        // Sub-MIN_WAVE_ROWS and single-thread calls are sequential on every target.
        assert!(should_move_sequentially(
            (2560, 1440),
            MIN_WAVE_ROWS - 1,
            12
        ));
        assert!(should_move_sequentially((2560, 1440), 192, 1));
    }

    #[test]
    fn move_tiles_skips_wave_barriers_below_windows_threshold_and_matches_sequential() {
        let on_windows = cfg!(target_os = "windows");

        // Just below and right at 80 KiB/thread on 4 threads (1024x79x4 vs 1024x80x4).
        for (size, dy, threads, expect_parallel) in [
            ((1024, 320), -79, 4, !on_windows),
            ((1024, 320), 79, 4, !on_windows),
            ((1024, 320), -80, 4, true),
            ((1366, 900), -64, 12, !on_windows),
            ((1366, 900), 64, 12, !on_windows),
            ((2048, 1024), -64, 12, true),
            ((2048, 1024), -32, 12, false),
        ] {
            let (cols, clean) = clean_mask(size, dy);
            let initial = patterned_pixels(size);
            let mut actual = initial.clone();
            let exec = CountingExec::new(threads);
            let mut target = Target::new(&mut actual, size.0, size.1);
            move_tiles(&exec, &mut target, size, cols, &clean, 0, dy);
            assert_eq!(
                exec.calls() > 0,
                expect_parallel,
                "size={size:?} dy={dy} threads={threads} calls={}",
                exec.calls(),
            );

            let mut expected = initial;
            let single = CountingExec::new(1);
            let mut ref_target = Target::new(&mut expected, size.0, size.1);
            move_tiles(&single, &mut ref_target, size, cols, &clean, 0, dy);
            assert_eq!(actual, expected, "pixel mismatch for size={size:?} dy={dy}");
        }
    }
}
