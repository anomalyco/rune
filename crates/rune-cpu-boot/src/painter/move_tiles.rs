//! Parallel row-wave and scanline pixel shifting for integer-scrolled CPU tiles.

use std::sync::Mutex;

use rune_core::SmallVec;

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

/// Inline CSR row-offset capacity: `128` tile rows plus the trailing sentinel (`4096 px` tall at
/// `TILE_H = 32`), covering 4K (`68` tile rows), 5K (`90`), and portrait 4K (`120`) without
/// heap allocation.
const INLINE_ROW_OFFS: usize = 129;

/// Inline merged clean-span capacity (`128 × 24 B = 3 KiB` on 64-bit targets), covering 4K/5K
/// single-run scroll masks with zero heap allocation before spilling to `Vec`.
const INLINE_SPANS: usize = 128;

/// One merged horizontal run of contiguous clean tiles within a tile row, stored as byte offsets
/// and length within a `Bgra8` (`4` bytes per pixel) scanline.
#[derive(Clone, Copy, Default)]
struct CleanSpan {
    dst_b0: usize,
    src_b0: usize,
    len: usize,
}

/// Compressed sparse row table of merged clean horizontal byte spans indexed by tile row `ty`.
///
/// Spans in each row stay in strictly ascending destination-column order; rightward in-place
/// horizontal shifts (`dy == 0 && dx > 0`) iterate `row(ty).iter().rev()` so no span overwrites
/// source pixels still needed by a later span on the same scanline.
struct RowSpans {
    offs: SmallVec<u32, INLINE_ROW_OFFS>,
    spans: SmallVec<CleanSpan, INLINE_SPANS>,
}

impl RowSpans {
    /// Precomputes merged contiguous clean byte spans once for every tile row in `0..tile_rows`.
    fn build(size: (u32, u32), cols: u32, clean: &[bool], dx: i32) -> Self {
        let tile_rows = size.1.div_ceil(TILE_H) as usize;
        let row_stride = cols as usize;
        let scan_cols = row_stride.min(size.0.div_ceil(TILE_W) as usize);
        let mut offs = SmallVec::with_capacity(tile_rows + 1);
        let mut spans = SmallVec::new();
        offs.push(0u32);
        for ty in 0..tile_rows {
            let row_start = ty * row_stride;
            let row_clean = &clean[row_start..row_start + row_stride];
            let mut tx = 0usize;
            while tx < scan_cols {
                if !row_clean[tx] { tx += 1; continue; }
                let start = tx;
                while tx < scan_cols && row_clean[tx] { tx += 1; }
                let dst_x0 = start as u32 * TILE_W;
                let dst_x1 = (tx as u32).saturating_mul(TILE_W).min(size.0);
                let src_x0 = (i64::from(dst_x0) - i64::from(dx)) as usize;
                spans.push(CleanSpan {
                    dst_b0: dst_x0 as usize * 4,
                    src_b0: src_x0 * 4,
                    len: (dst_x1 - dst_x0) as usize * 4,
                });
            }
            offs.push(u32::try_from(spans.len()).expect("clean span count exceeds u32::MAX"));
        }
        Self { offs, spans }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    #[inline]
    fn row(&self, ty: u32) -> &[CleanSpan] {
        let idx = ty as usize;
        let a = self.offs[idx] as usize;
        let b = self.offs[idx + 1] as usize;
        &self.spans[a..b]
    }

    #[inline]
    fn any_in_rows(&self, y0: u32, y1: u32) -> bool {
        let a = (y0 / TILE_H) as usize;
        let b = y1.div_ceil(TILE_H) as usize;
        self.offs[b] > self.offs[a]
    }
}

struct MoveGrid {
    size: (u32, u32),
    stride: usize,
    spans: RowSpans,
}

impl MoveGrid {
    fn new(size: (u32, u32), stride: usize, cols: u32, clean: &[bool], dx: i32) -> Self {
        Self {
            size,
            stride,
            spans: RowSpans::build(size, cols, clean, dx),
        }
    }

    #[inline]
    fn any_clean_in_rows(&self, y0: u32, y1: u32) -> bool {
        self.spans.any_in_rows(y0, y1)
    }

    /// Copies every precomputed clean-tile span from `src_row` to `dst_row` (safe for any `dx`
    /// because `src_row` and `dst_row` are disjoint scanlines).
    #[inline]
    fn copy_spans(dst_row: &mut [u8], src_row: &[u8], spans: &[CleanSpan]) {
        for span in spans {
            dst_row[span.dst_b0..span.dst_b0 + span.len]
                .copy_from_slice(&src_row[span.src_b0..span.src_b0 + span.len]);
        }
    }

    /// Shifts every precomputed clean-tile span in scanline `row` horizontally by `dx` in place via
    /// `copy_within`: right-to-left when `dx > 0` and left-to-right when `dx < 0` so no span
    /// overwrites source pixels still needed by a later span on the same row.
    #[inline]
    fn copy_row_horiz(row: &mut [u8], spans: &[CleanSpan], dx: i32) {
        if dx > 0 {
            for span in spans.iter().rev() {
                row.copy_within(span.src_b0..span.src_b0 + span.len, span.dst_b0);
            }
        } else {
            for span in spans {
                row.copy_within(span.src_b0..span.src_b0 + span.len, span.dst_b0);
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
                let row_spans = self.spans.row(ty);
                if row_spans.is_empty() { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b {
                    let at = y as usize * self.stride;
                    Self::copy_row_horiz(&mut active[at..at + row_bytes], row_spans, dx);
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
                let row_spans = self.spans.row((y_start + i as u32) / TILE_H);
                if row_spans.is_empty() { continue; }
                Self::copy_row_horiz(dst_row, row_spans, dx);
            }
        });
    }

    /// Copies one disjoint wave of destination rows starting at `dst_start` from `src_buf` (whose
    /// first byte is row `src_origin`) across `exec`'s threads.
    fn copy_wave(
        &self,
        exec: &dyn raster::Exec,
        dst_buf: &mut [u8],
        src_buf: &[u8],
        dst_start: u32,
        src_origin: u32,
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
                let row_spans = self.spans.row(y / TILE_H);
                if row_spans.is_empty() { continue; }
                let src_y = if dy > 0 { y - shift } else { y + shift };
                let src_at = (src_y - src_origin) as usize * stride;
                let src_row = &src_buf[src_at..src_at + row_bytes];
                Self::copy_spans(dst_row, src_row, row_spans);
            }
        });
    }

    /// Copies clean tile runs row by row in-place via `copy_within` (`dy != 0`), reusing each
    /// tile row's precomputed merged horizontal spans across all of its scanlines.
    fn move_sequential(&self, pixels: &mut [u8], dy: i32) {
        let tile_rows = self.size.1.div_ceil(TILE_H);
        let shift = dy.unsigned_abs();
        let copy_row = |pixels: &mut [u8], row_spans: &[CleanSpan], y: u32, src_y: u32| {
            let (dst_row, src_row) = (y as usize * self.stride, src_y as usize * self.stride);
            for span in row_spans {
                pixels.copy_within(
                    src_row + span.src_b0..src_row + span.src_b0 + span.len,
                    dst_row + span.dst_b0,
                );
            }
        };
        if dy > 0 {
            for ty in (0..tile_rows).rev() {
                let row_spans = self.spans.row(ty);
                if row_spans.is_empty() { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in (a..b).rev() { copy_row(pixels, row_spans, y, y - shift); }
            }
        } else {
            for ty in 0..tile_rows {
                let row_spans = self.spans.row(ty);
                if row_spans.is_empty() { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b { copy_row(pixels, row_spans, y, y + shift); }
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
    if (sx == 0 && sy == 0) || sx >= size.0 || sy >= size.1 || size.0 == 0 || size.1 == 0 || cols == 0 { return; }
    let grid = MoveGrid::new(size, target.stride, cols, clean, dx);
    if grid.spans.is_empty() { return; }
    if sy == 0 {
        grid.move_horizontal(threads, target.pixels, dx);
        return;
    }
    if should_move_sequentially(size, sy, threads.threads()) {
        grid.move_sequential(target.pixels, dy);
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
                grid.copy_wave(threads, &mut dst_rest[..wave_bytes], src_buf, dst_start, 0, dy);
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
                grid.copy_wave(threads, dst_buf, src_buf, dst_start, dst_end, dy);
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

    fn reference_move(initial: &[u8], size: (u32, u32), cols: u32, clean: &[bool], dx: i32, dy: i32) -> Vec<u8> {
        let stride = size.0 as usize * 4;
        let tile_rows = size.1.div_ceil(TILE_H);
        let mut expected = initial.to_vec();
        for ty in 0..tile_rows {
            let (y0, y1) = (ty * TILE_H, ((ty + 1) * TILE_H).min(size.1));
            for tx in 0..cols {
                if !clean[(ty * cols + tx) as usize] { continue; }
                let (dx0, dx1) = (tx * TILE_W, ((tx + 1) * TILE_W).min(size.0));
                let len = (dx1 - dx0) as usize * 4;
                let src_b0 = (i64::from(dx0) - i64::from(dx)) as usize * 4;
                let dst_b0 = dx0 as usize * 4;
                for y in y0..y1 {
                    let src_at = (i64::from(y) - i64::from(dy)) as usize * stride + src_b0;
                    let dst_at = y as usize * stride + dst_b0;
                    expected[dst_at..dst_at + len].copy_from_slice(&initial[src_at..src_at + len]);
                }
            }
        }
        expected
    }

    #[test]
    fn row_spans_inline_at_4k_and_spill_past_inline_capacity() {
        let (cols_4k, clean_4k) = clean_mask((3840, 2160), -32);
        let spans_4k = RowSpans::build((3840, 2160), cols_4k, &clean_4k, 0);
        assert!(!spans_4k.offs.spilled());
        assert!(!spans_4k.spans.spilled());
        assert!(RowSpans::build((128, 64), 2, &[false; 4], 8).is_empty());

        // Single tile row right at and one past `INLINE_SPANS` (`spans` spills, `offs` stays inline).
        for (count, expect_spill) in [(INLINE_SPANS, false), (INLINE_SPANS + 1, true)] {
            let cols = (count * 2 + 2) as u32;
            let size = (cols * TILE_W, TILE_H);
            let mut clean = vec![false; cols as usize];
            for tx in (2..2 + count * 2).step_by(2) {
                clean[tx] = true;
            }
            let built = RowSpans::build(size, cols, &clean, 8);
            assert!(!built.offs.spilled());
            assert_eq!(built.spans.spilled(), expect_spill);
            assert_eq!(built.row(0).len(), count);
            if expect_spill {
                let initial = patterned_pixels(size);
                let expected = reference_move(&initial, size, cols, &clean, 8, 0);
                for threads in [1usize, 4] {
                    let mut actual = initial.clone();
                    let exec = CountingExec::new(threads);
                    let mut target = Target::new(&mut actual, size.0, size.1);
                    move_tiles(&exec, &mut target, size, cols, &clean, 8, 0);
                    assert_eq!(actual, expected, "span spill mismatch threads={threads}");
                }
            }
        }

        // `INLINE_ROW_OFFS` tile rows (`INLINE_ROW_OFFS + 1` offsets) spill `offs`, and with one
        // clean 1-px right-edge tile per row also spill `spans`.
        let tile_rows = INLINE_ROW_OFFS as u32;
        let size = (TILE_W + 1, tile_rows * TILE_H);
        let cols = 2u32;
        let mut clean = vec![false; (cols * tile_rows) as usize];
        for ty in 0..tile_rows {
            clean[(ty * cols + 1) as usize] = true;
        }
        let built = RowSpans::build(size, cols, &clean, 1);
        assert!(built.offs.spilled());
        assert!(built.spans.spilled());
        assert!(built.any_in_rows(0, TILE_H));
        let initial = patterned_pixels(size);
        let mut vclean = clean.clone();
        vclean[((tile_rows - 2) * cols) as usize..].fill(false);
        for (mask, dy) in [(&clean, 0i32), (&vclean, -64i32)] {
            let expected = reference_move(&initial, size, cols, mask, 1, dy);
            for threads in [1usize, 4] {
                let mut actual = initial.clone();
                let exec = CountingExec::new(threads);
                let mut target = Target::new(&mut actual, size.0, size.1);
                move_tiles(&exec, &mut target, size, cols, mask, 1, dy);
                assert_eq!(actual, expected, "row spill mismatch dy={dy} threads={threads}");
            }
        }
    }

    #[test]
    fn move_tiles_horizontal_overlap_and_empty_masks() {
        // Rightward (`dx = 96 > TILE_W`) and leftward (`dx = -96`) multi-span overlap across a
        // partial right-edge tile (`520 % 64 = 8`) and partial bottom tile (`65 % 32 = 1`).
        let size = (520u32, 65u32);
        let cols = size.0.div_ceil(TILE_W);
        let tile_rows = size.1.div_ceil(TILE_H);
        let initial = patterned_pixels(size);

        // Zero columns and all-dirty masks leave pixels untouched without dispatching workers.
        for (c, mask) in [(0u32, Vec::new()), (cols, vec![false; (cols * tile_rows) as usize])] {
            let mut actual = initial.clone();
            let exec = CountingExec::new(4);
            let mut target = Target::new(&mut actual, size.0, size.1);
            move_tiles(&exec, &mut target, size, c, &mask, 16, 0);
            assert_eq!(actual, initial);
            assert_eq!(exec.calls(), 0);
        }

        for (dx, active_cols) in [(96i32, &[2u32, 4, 6, 7, 8][..]), (-96i32, &[0u32, 1, 3, 5][..])] {
            let mut clean = vec![false; (cols * tile_rows) as usize];
            for ty in 0..tile_rows {
                for &tx in active_cols {
                    clean[(ty * cols + tx) as usize] = true;
                }
            }
            let expected = reference_move(&initial, size, cols, &clean, dx, 0);
            for threads in [1usize, 4] {
                let mut actual = initial.clone();
                let exec = CountingExec::new(threads);
                let mut target = Target::new(&mut actual, size.0, size.1);
                move_tiles(&exec, &mut target, size, cols, &clean, dx, 0);
                assert_eq!(actual, expected, "overlap mismatch dx={dx} threads={threads}");
            }
        }
    }
}
