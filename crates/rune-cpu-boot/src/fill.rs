//! Windfoil's atlas masks filled on the CPU, across threads, before any renderer exists: the
//! fills the text system queued for the GPU (`text::atlas_fill`), each mask the bytes the fill's
//! shader writes for it (`outline.wgsl`'s `outline_glyph`, through `text::outline::fill_shared_arena`,
//! its CPU form).
//!
//! A filled mask becomes one the CPU drew (`Residency::Uploaded`) and its rectangle is marked for
//! upload: a renderer that arrives later uploads these texels and samples them, never filling
//! them again, so text at the hand-over is the same texels on both sides.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_text::{Atlas, QueuedFill, outline};

/// Tells the text system its masks will be filled in batch by [`fill_masks`]
/// (`Support::MasksOnly`), so glyphs queue fills instead of filling one by one on the layout
/// thread, while moving text keeps cached atlas masks and fast scroll shifts instead of falling
/// back to per-pixel CPU outline rasterization.
pub fn attach_text(atlas: &mut Atlas) {
    atlas.outlines.set_support(outline::Support::MasksOnly);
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

/// Per-mask byte budget used to cap each group's flat mask buffer across periodic active trims.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
const MAX_RETAINED_MASK_BYTES: usize = 4096;
/// Upper mask count kept per group across periodic active trims.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
const MAX_RETAINED_GROUP_MASKS: usize = 8;

/// Completion boundary for one per-group mask buffer slot so a panicked worker never publishes a
/// partially filled mask to `atlas.write_cpu_fill`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GroupState {
    #[default]
    Pending,
    Ready,
}

#[derive(Default)]
struct GroupBuf {
    state: GroupState,
    /// Contiguous filled mask texels for one row-sharing group.
    bytes: Vec<u8>,
    /// CSR byte bounds (`group.len() + 1`) indexing `bytes` for each mask in the group.
    offsets: Vec<usize>,
}

/// Reusable scratch buffers for [`fill_with_scratch`], retained on
/// [`CpuPainter`](super::CpuPainter) across glyph-fill batches and released on trim/rest.
#[derive(Default)]
pub(super) struct FillScratch {
    fills: Vec<(usize, QueuedFill)>,
    queued: Vec<QueuedFill>,
    groups: outline::RowGroupsScratch,
    done: Vec<Mutex<GroupBuf>>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    used_since_trim: bool,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_fills: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_groups: usize,
}

impl FillScratch {
    /// Clears contents while keeping warm capacity across buffer swaps (`CpuPainter::forget`).
    pub(super) fn clear(&mut self) {
        self.fills.clear();
        self.queued.clear();
        self.groups.clear();
        for slot in &mut self.done {
            let buf = slot.get_mut().unwrap_or_else(|e| e.into_inner());
            buf.state = GroupState::Pending;
            buf.bytes.clear();
            buf.offsets.clear();
        }
    }

    /// Periodic soft trim during active drawing: drops all fill buffers when no masks filled
    /// since the previous trim, otherwise shrinks post-burst slack with 2× hysteresis.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        if !self.used_since_trim {
            self.release_all();
            return;
        }
        self.used_since_trim = false;
        super::shrink_hysteresis(&mut self.fills, self.peak_fills);
        super::shrink_hysteresis(&mut self.queued, self.peak_fills);
        self.groups.trim_hysteresis(self.peak_fills, self.peak_groups);
        let peak_groups = self.peak_groups;
        self.done.truncate(peak_groups);
        if self.done.capacity() > peak_groups.saturating_mul(2) {
            self.done.shrink_to(peak_groups);
        }
        let max_bytes = MAX_RETAINED_GROUP_MASKS * MAX_RETAINED_MASK_BYTES;
        let max_offsets = MAX_RETAINED_GROUP_MASKS + 1;
        for slot in &mut self.done {
            let buf = slot.get_mut().unwrap_or_else(|e| e.into_inner());
            buf.state = GroupState::Pending;
            buf.bytes.clear();
            if buf.bytes.capacity() > max_bytes {
                buf.bytes.shrink_to(max_bytes);
            }
            super::shrink_hysteresis(&mut buf.offsets, max_offsets);
        }
        self.peak_fills = 0;
        self.peak_groups = 0;
    }

    /// Releases every retained fill buffer to zero capacity on window rest.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
        allow(dead_code)
    )]
    pub(super) fn release_all(&mut self) {
        super::clear_and_release(&mut self.fills);
        super::clear_and_release(&mut self.queued);
        self.groups.release();
        super::clear_and_release(&mut self.done);
        self.used_since_trim = false;
        self.peak_fills = 0;
        self.peak_groups = 0;
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&mut self) -> usize {
        let mut done_inner = 0usize;
        for slot in &mut self.done {
            let buf = slot.get_mut().unwrap_or_else(|e| e.into_inner());
            done_inner += buf.bytes.capacity() + buf.offsets.capacity() * std::mem::size_of::<usize>();
        }
        self.fills.capacity() * std::mem::size_of::<(usize, QueuedFill)>()
            + self.queued.capacity() * std::mem::size_of::<QueuedFill>()
            + self.groups.retained_bytes()
            + self.done.capacity() * std::mem::size_of::<Mutex<GroupBuf>>()
            + done_inner
    }
}

/// `fill_masks` on the threads `exec` gives for this many.
pub(super) fn fill_with<E: super::raster::Exec>(
    atlas: &mut Atlas,
    exec: &dyn Fn(usize) -> E,
) -> FillReport {
    fill_with_scratch(atlas, exec, &mut FillScratch::default())
}

/// `fill_masks` on `exec`'s threads, reusing `scratch` across batches.
pub(super) fn fill_with_scratch<E: super::raster::Exec>(
    atlas: &mut Atlas,
    exec: &dyn Fn(usize) -> E,
    scratch: &mut FillScratch,
) -> FillReport {
    let pages = atlas.take_cpu_fills();
    if pages.is_empty() {
        return FillReport { threads: exec(1).threads(), ..FillReport::default() };
    }
    let started = rune_core::time::now();
    scratch.used_since_trim = true;
    let total_fills: usize = pages.iter().map(|(_, f)| f.len()).sum();
    scratch.fills.clear();
    scratch.fills.reserve(total_fills);
    for (page, f) in pages {
        scratch.fills.extend(f.into_iter().map(|q| (page, q)));
    }
    scratch.queued.clear();
    scratch.queued.reserve(scratch.fills.len());
    scratch.queued.extend(scratch.fills.iter().map(|f| f.1));
    scratch.peak_fills = scratch.peak_fills.max(scratch.fills.len());
    // Masks of one glyph at several x phases share their rows (`outline::share_rows_into`): a group
    // is one piece of work. The biggest first, so the last ones a thread picks up are small.
    outline::share_rows_into(&scratch.queued, &mut scratch.groups);
    let queued: &[QueuedFill] = &scratch.queued;
    let size = |g: &[u32]| {
        g.iter()
            .map(|&i| {
                u64::from(queued[i as usize].rect[2] * queued[i as usize].rect[3])
            })
            .sum::<u64>()
    };
    scratch.groups.sort_by_key(|g| std::cmp::Reverse(size(g)));
    let texels: u64 = scratch.groups.iter().map(size).sum();
    let group_count = scratch.groups.len();
    scratch.peak_groups = scratch.peak_groups.max(group_count);
    if scratch.done.len() < group_count {
        scratch.done.resize_with(group_count, || Mutex::new(GroupBuf::default()));
    }
    for slot in &mut scratch.done[..group_count] {
        slot.get_mut().unwrap_or_else(|e| e.into_inner()).state = GroupState::Pending;
    }
    let next = AtomicUsize::new(0);
    let store = &atlas.outlines;
    let groups = &scratch.groups;
    debug_assert!(
        queued.iter().all(|q| store.has_cpu_record(q.fill.record, q.fill.hint)),
        "take_cpu_fills must not yield fills whose CPU outline records were dropped",
    );
    let done: &[Mutex<GroupBuf>] = &scratch.done[..group_count];
    let worker = || loop {
        let k = next.fetch_add(1, Ordering::Relaxed);
        let Some(group) = groups.get(k) else { break };
        let mut guard = done[k].lock().unwrap_or_else(|e| e.into_inner());
        let buf = &mut *guard;
        buf.state = GroupState::Pending;
        buf.bytes.clear();
        buf.offsets.clear();
        if !group.is_empty() {
            // `fill_shared_arena` appends to `bytes`, replaces `offsets` with `group.len() + 1`
            // bounds, and reserves the checked `w * h` byte sum once per group.
            outline::fill_shared_arena::<outline::F8>(
                store,
                queued,
                group,
                &mut buf.bytes,
                &mut buf.offsets,
                None,
            );
        }
        buf.state = GroupState::Ready;
    };
    let exec = exec(texels.div_ceil(TEXELS_PER_THREAD).max(1) as usize);
    let threads = exec.threads();
    if !scratch.fills.is_empty() {
        exec.run(&worker);
    }
    let covered = rune_core::time::now();
    for (group, slot) in scratch.groups.iter().zip(scratch.done.iter_mut()) {
        let buf = slot.get_mut().unwrap_or_else(|e| e.into_inner());
        if buf.state != GroupState::Ready {
            continue;
        }
        for (m, &i) in group.iter().enumerate() {
            let (page, q) = &scratch.fills[i as usize];
            atlas.write_cpu_fill(*page, q.rect, &buf.bytes[buf.offsets[m]..buf.offsets[m + 1]]);
        }
    }
    let end = rune_core::time::now();
    FillReport {
        threads,
        masks: scratch.fills.len(),
        texels,
        cover_ns: super::ns(covered - started),
        copy_ns: super::ns(end - covered),
    }
}

impl<'a> crate::Scene<'a> {
    /// Overrides the outline store sampled by direct-outline `Kind::Glyph` instances for this
    /// scene (for example, a caller-owned scratch store holding on-demand re-extracted tooltip
    /// outlines without mutating the shared atlas).
    #[doc(hidden)]
    #[inline]
    pub fn with_outlines(mut self, outlines: &'a outline::OutlineStore) -> Self {
        self.outlines = Some(outlines);
        self
    }
}

#[cfg(test)]
#[path = "fill_tests.rs"]
mod tests;
