//! Parallel `pixel_bounds` computation across visible non-scope instance runs separated by
//! `Kind::Layer` / `Kind::LayerEnd` markers.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::{Scene, backdrop, raster};
use super::{TOP, covers_any_full_tile, non_scope_bounds, region_tiles};
use crate::render::Kind;

/// Minimum total visible non-scope instances across all runs before `pixel_bounds` fans out
/// across pool workers.
const PARALLEL_BIN_MIN: usize = 1024;
/// Target non-scope instances per parallel work batch.
const BIN_CHUNK: usize = 256;

/// One contiguous visible non-scope instance run sharing the same enclosing clip and layer target.
#[derive(Clone, Copy)]
pub(super) struct BoundsRun {
    pub start: u32,
    pub end: u32,
    pub inside: Option<[i32; 4]>,
    pub within_val: u32,
    pub stack_empty: bool,
}

struct Batch<'a> {
    first: usize,
    last: usize,
    runs: &'a [BoundsRun],
    bounds: &'a mut [[i32; 4]],
    within: &'a mut [u32],
}

/// Safe disjoint work cursor over ascending `BoundsRun` spans, handing each worker a batch of up
/// to `BIN_CHUNK` non-scope instances with disjoint mutable slices into `bounds` and `within`.
struct RunCursor<'a> {
    runs: &'a [BoundsRun],
    run_idx: usize,
    at: usize,
    bounds_rest: &'a mut [[i32; 4]],
    within_rest: &'a mut [u32],
}

impl<'a> RunCursor<'a> {
    fn new(runs: &'a [BoundsRun], bounds: &'a mut [[i32; 4]], within: &'a mut [u32]) -> Self {
        Self {
            runs,
            run_idx: 0,
            at: 0,
            bounds_rest: bounds,
            within_rest: within,
        }
    }

    fn next_batch(&mut self) -> Option<Batch<'a>> {
        let run0 = loop {
            let &r = self.runs.get(self.run_idx)?;
            if r.end > r.start {
                break r;
            }
            self.run_idx += 1;
        };
        let start0 = (run0.start as usize).max(self.at);
        if start0 > self.at {
            let skip = start0 - self.at;
            let (_, b_tail) = std::mem::take(&mut self.bounds_rest).split_at_mut(skip);
            let (_, w_tail) = std::mem::take(&mut self.within_rest).split_at_mut(skip);
            self.bounds_rest = b_tail;
            self.within_rest = w_tail;
            self.at = start0;
        }

        let batch_run_start = self.run_idx;
        let first = self.at;
        let mut taken = 0usize;
        let mut cur_idx = self.run_idx;
        let mut cur_at = self.at;
        let mut last = first;

        while let Some(&r) = self.runs.get(cur_idx) {
            let rs = (r.start as usize).max(cur_at);
            let re = r.end as usize;
            if re <= rs {
                cur_idx += 1;
                continue;
            }
            let avail = re - rs;
            let budget = BIN_CHUNK.saturating_sub(taken);
            if avail > budget && taken > 0 {
                break;
            }
            let step = avail.min(budget);
            last = rs + step;
            taken += step;
            cur_at = last;
            if last == re {
                cur_idx += 1;
            }
            if taken >= BIN_CHUNK {
                break;
            }
        }

        let batch_run_end =
            if cur_idx < self.runs.len() && cur_at > self.runs[cur_idx].start as usize {
                cur_idx + 1
            } else {
                cur_idx
            };
        let span_len = last - first;
        let (b_chunk, b_tail) = std::mem::take(&mut self.bounds_rest).split_at_mut(span_len);
        let (w_chunk, w_tail) = std::mem::take(&mut self.within_rest).split_at_mut(span_len);
        self.bounds_rest = b_tail;
        self.within_rest = w_tail;
        self.run_idx = cur_idx;
        self.at = last;

        Some(Batch {
            first,
            last,
            runs: &self.runs[batch_run_start..batch_run_end],
            bounds: b_chunk,
            within: w_chunk,
        })
    }
}

/// Computes `bounds` and `within` for every non-scope run in `runs`, collects top-level
/// `BackdropBlur` plans into `blurs`/`quiet`, and records full-tile `Rect`/`Effect` candidates in
/// `full_tile`, fanning out across `wide` whenever `total_non_scope >= PARALLEL_BIN_MIN`.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_bounds(
    scene: &Scene<'_>,
    runs: &[BoundsRun],
    total_non_scope: usize,
    size: (u32, u32),
    cols: u32,
    rows: u32,
    wide: Option<&dyn raster::Exec>,
    bounds: &mut [[i32; 4]],
    within: &mut [u32],
    quiet: &mut [bool],
    blurs: &mut Vec<(u32, backdrop::Record)>,
    full_tile: &mut Vec<u32>,
) {
    let (w, h) = size;
    let (wi, hi) = (w as i32, h as i32);
    if let Some(exec) = wide
        && exec.threads() > 1
        && total_non_scope >= PARALLEL_BIN_MIN
    {
        let saw_blur = AtomicBool::new(false);
        let saw_full = AtomicBool::new(false);
        let work = Mutex::new(RunCursor::new(runs, bounds, within));
        exec.run(&|| loop {
            let next = work.lock().unwrap_or_else(|e| e.into_inner()).next_batch();
            let Some(batch) = next else { break };
            let mut local_blur = false;
            let mut local_full = false;
            for r in batch.runs {
                let lo = (r.start as usize).max(batch.first);
                let hi_idx = (r.end as usize).min(batch.last);
                if hi_idx <= lo {
                    continue;
                }
                let rel_lo = lo - batch.first;
                let rel_hi = hi_idx - batch.first;
                if r.within_val != TOP {
                    batch.within[rel_lo..rel_hi].fill(r.within_val);
                }
                let track_full = r.within_val == TOP;
                for (slot, i) in batch.bounds[rel_lo..rel_hi]
                    .iter_mut()
                    .zip(&scene.instances[lo..hi_idx])
                {
                    let kind = i.kind();
                    if kind == Some(Kind::BackdropBlur) {
                        if r.stack_empty {
                            local_blur = true;
                        }
                        *slot = [0; 4];
                        continue;
                    }
                    let b = non_scope_bounds(i, wi, hi, r.inside);
                    *slot = b;
                    if track_full
                        && matches!(kind, Some(Kind::Rect | Kind::Effect))
                        && covers_any_full_tile(b, w, h, cols, rows)
                    {
                        local_full = true;
                    }
                }
            }
            if local_blur {
                saw_blur.store(true, Ordering::Relaxed);
            }
            if local_full {
                saw_full.store(true, Ordering::Relaxed);
            }
        });
        if saw_blur.load(Ordering::Relaxed) {
            for r in runs {
                if !r.stack_empty {
                    continue;
                }
                let (start, end) = (r.start as usize, r.end as usize);
                for (off, i) in scene.instances[start..end].iter().enumerate() {
                    if i.kind() != Some(Kind::BackdropBlur) {
                        continue;
                    }
                    let at = start + off;
                    bounds[at] = backdrop::bounds(i, (w, h));
                    if let Some(rec) = backdrop::plan(i, (w, h)) {
                        for t in region_tiles(rec.region, cols, rows) {
                            quiet[t] = true;
                        }
                        blurs.push((at as u32, rec));
                    }
                }
            }
        }
        if saw_full.load(Ordering::Relaxed) {
            for r in runs {
                if r.within_val != TOP {
                    continue;
                }
                let (start, end) = (r.start as usize, r.end as usize);
                for (off, (b, i)) in bounds[start..end]
                    .iter()
                    .zip(&scene.instances[start..end])
                    .enumerate()
                {
                    if covers_any_full_tile(*b, w, h, cols, rows)
                        && matches!(i.kind(), Some(Kind::Rect | Kind::Effect))
                    {
                        full_tile.push((start + off) as u32);
                    }
                }
            }
        }
        return;
    }

    for r in runs {
        let (start, end) = (r.start as usize, r.end as usize);
        if r.within_val != TOP {
            within[start..end].fill(r.within_val);
        }
        let track_full = r.within_val == TOP;
        for (off, (slot, i)) in bounds[start..end]
            .iter_mut()
            .zip(&scene.instances[start..end])
            .enumerate()
        {
            let idx = start + off;
            let kind = i.kind();
            if kind == Some(Kind::BackdropBlur) {
                // A backdrop blur nested inside a layer scope cannot split the rasterizer's
                // phase loop without resetting open layer scratch tiles; in degraded fallback
                // mode skip the blur record so the element paints unblurred.
                if r.stack_empty {
                    *slot = backdrop::bounds(i, (w, h));
                    if let Some(rec) = backdrop::plan(i, (w, h)) {
                        for t in region_tiles(rec.region, cols, rows) {
                            quiet[t] = true;
                        }
                        blurs.push((idx as u32, rec));
                    }
                }
                continue;
            }
            let b = non_scope_bounds(i, wi, hi, r.inside);
            *slot = b;
            if track_full
                && matches!(kind, Some(Kind::Rect | Kind::Effect))
                && covers_any_full_tile(b, w, h, cols, rows)
            {
                full_tile.push(idx as u32);
            }
        }
    }
}
