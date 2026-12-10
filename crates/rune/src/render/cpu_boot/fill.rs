//! Windfoil's atlas masks filled on the CPU, across threads, before any renderer exists: the
//! fills the text system queued for the GPU (`text::atlas_fill`), each mask the bytes the fill's
//! shader writes for it (`outline.wgsl`'s `outline_glyph`, through `text::outline::fill_shared`,
//! its CPU form).
//!
//! A filled mask becomes one the CPU drew (`Residency::Uploaded`) and its rectangle is marked for
//! upload: a renderer that arrives later uploads these texels and samples them, never filling
//! them again, so text at the hand-over is the same texels on both sides.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::text::{Atlas, QueuedFill, outline};

/// Tells the text system its masks will be filled from outlines, as a Windfoil renderer's
/// `attach_text` does, so the first frame's glyphs queue fills for [`fill_masks`] instead of
/// filling them one by one on the thread that lays the frame out.
pub fn attach_text(atlas: &mut Atlas) {
    atlas.outlines.set_support(outline::Support::Drawn);
}

/// How a `fill_masks` went.
#[derive(Clone, Debug, Default)]
pub struct FillReport {
    pub threads: usize,
    pub masks: usize,
    pub texels: u64,
    /// Computing every texel's coverage, all threads, wall clock.
    pub cover_ns: u64,
    /// Copying the masks into their pages.
    pub copy_ns: u64,
}

/// Fills every mask the text system queued for the GPU (`attach_text`), on `threads` threads.
pub fn fill_masks(atlas: &mut Atlas, threads: usize) -> FillReport {
    fill_with(atlas, &|n| super::raster::Spawn(n.min(threads.max(1))))
}

/// Texels a thread fills before another is worth waking: about 50 µs of work (a parked pool
/// thread wakes in a few µs; one made for the job costs tens).
pub(super) const TEXELS_PER_THREAD: u64 = 1_500;

/// `fill_masks` on the threads `exec` gives for this many.
pub(super) fn fill_with<E: super::raster::Exec>(atlas: &mut Atlas, exec: &dyn Fn(usize) -> E) -> FillReport {
    let started = crate::time::now();
    let pages = atlas.take_cpu_fills();
    let total_fills: usize = pages.iter().map(|(_, f)| f.len()).sum();
    let mut fills: Vec<(usize, QueuedFill)> = Vec::with_capacity(total_fills);
    for (page, f) in pages {
        fills.extend(f.into_iter().map(|q| (page, q)));
    }
    let queued: Vec<QueuedFill> = fills.iter().map(|f| f.1).collect();
    // Masks of one glyph at several x phases share their rows (`outline::share_rows`): a group is
    // one piece of work. The biggest first, so the last ones a thread picks up are small.
    let mut groups = outline::share_rows(&queued);
    let size = |g: &Vec<u32>| g.iter().map(|&i| u64::from(queued[i as usize].rect[2] * queued[i as usize].rect[3])).sum::<u64>();
    groups.sort_unstable_by_key(|g| std::cmp::Reverse(size(g)));
    let texels: u64 = groups.iter().map(size).sum();
    let next = AtomicUsize::new(0);
    let done: Vec<Mutex<Vec<Vec<u8>>>> = groups.iter().map(|_| Mutex::new(Vec::new())).collect();
    let store = &atlas.outlines;
    let worker = || loop {
        let k = next.fetch_add(1, Ordering::Relaxed);
        let Some(group) = groups.get(k) else { break };
        let mut masks: Vec<Vec<u8>> = group.iter().map(|&i| Vec::with_capacity((queued[i as usize].rect[2] * queued[i as usize].rect[3]) as usize)).collect();
        outline::fill_shared::<outline::F4>(store, &queued, group, &mut masks, None);
        *done[k].lock().unwrap_or_else(|e| e.into_inner()) = masks;
    };
    let exec = exec(texels.div_ceil(TEXELS_PER_THREAD).max(1) as usize);
    let threads = exec.threads();
    if !fills.is_empty() { exec.run(&worker); }
    let covered = crate::time::now();
    for (group, masks) in groups.iter().zip(done) {
        for (&i, mask) in group.iter().zip(masks.into_inner().unwrap_or_else(|e| e.into_inner())) {
            let (page, q) = &fills[i as usize];
            atlas.write_cpu_fill(*page, q.rect, &mask);
        }
    }
    let end = crate::time::now();
    FillReport { threads, masks: fills.len(), texels, cover_ns: super::ns(covered - started), copy_ns: super::ns(end - covered) }
}