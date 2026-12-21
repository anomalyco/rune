//! Windows adapter for `platform::image_pages`: PE `.text`/`.rdata` discovery (`__ImageBase`),
//! multi-thread `PrefetchVirtualMemory`, optional soft-fault `touch()`, below-normal thread
//! priority, `K32QueryWorkingSetEx` working-set capture, and `warm()` standby prefetcher.
//!
//! Environment controls (`RUNE_IMAGE_PAGES_*`, falling back to `OPENCODE_RUNE_IMAGE_PAGES_*`):
//! - `RUNE_IMAGE_PAGES_TOUCH=off` leaves pages untouched, `=2` reads them on two threads.
//! - `RUNE_IMAGE_PAGES_ASK=1` asks from one thread.

use std::ffi::c_void;

use rune_win32::Win32::Foundation::HANDLE;
use rune_win32::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
use rune_win32::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetThreadPriority,
    THREAD_PRIORITY_BELOW_NORMAL,
};

use super::{AWAY_SAMPLES, Image, Runs, SAMPLES, env_with_fallback, join, push_page, readable};

const PAGE: usize = 4096;
/// Maximum bytes issued in a single `PrefetchVirtualMemory` call (`4 MiB`), releasing the Windows
/// address-space lock frequently so the main thread is never stalled behind a full-image prefetch.
const PREFETCH_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// PE/COFF section characteristic flags (`IMAGE_SECTION_HEADER::Characteristics`).
const IMAGE_SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
const ASK_JOIN_ONE: u32 = 16;
const ASK_JOIN_MANY: u32 = 6;
const ASK_THREADS: usize = 4;
const SAMPLES_NO_LIST: u32 = 512;
const AWAY_SAMPLES_NO_LIST: u32 = 4;

/// Provenance-preserving base pointer of the process-lifetime mapped PE image.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ImageBase(*const u8);

// SAFETY: Points to the process-lifetime immutable mapped PE image (`__ImageBase`).
#[allow(unsafe_code)]
unsafe impl Send for ImageBase {}
// SAFETY: Shared readers only compute byte offsets inside the process-lifetime mapped PE image.
#[allow(unsafe_code)]
unsafe impl Sync for ImageBase {}

impl ImageBase {
    #[inline]
    #[doc(hidden)] pub const fn from_ptr(ptr: *const u8) -> Self {
        Self(ptr)
    }

    #[inline]
    #[doc(hidden)] pub fn at(self, byte_offset: usize) -> *const u8 {
        self.0.wrapping_byte_add(byte_offset)
    }
}

/// Reads one volatile byte from a verified readable page of `image`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn read_page_byte(image: &Image, page: u32) -> u8 {
    // SAFETY: caller verified `page < image.pages && readable(image, page)`, which lies inside a
    // readable, non-writable, non-discardable `.text`/`.rdata` section of `__ImageBase`.
    unsafe { std::ptr::read_volatile(image.base.at(page as usize * image.page)) }
}

/// Binary-compatible layout of Win32 `PSAPI_WORKING_SET_EX_INFORMATION` (`Valid` is bit 0 of
/// `flags`).
#[repr(C)]
struct WorkingSetExInfo {
    virtual_address: *mut c_void,
    flags: usize,
}

#[allow(unsafe_code)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32QueryWorkingSetEx(h_process: HANDLE, pv: *mut c_void, cb: u32) -> i32;
}

#[allow(unsafe_code)]
unsafe extern "C" {
    /// Linker-synthesized symbol at byte 0 of the PE image this code is linked into.
    static __ImageBase: u8;
}

fn base_ptr() -> *const u8 {
    &raw const __ImageBase
}

#[doc(hidden)] pub struct Config {
    touch_threads: usize,
    ask_threads: usize,
}

impl Config {
    #[doc(hidden)] pub fn from_env() -> Self {
        let touch_threads =
            match env_with_fallback("RUNE_IMAGE_PAGES_TOUCH", "OPENCODE_RUNE_IMAGE_PAGES_TOUCH")
                .as_deref()
                .and_then(std::ffi::OsStr::to_str)
            {
                Some("off") => 0,
                Some("2") => 2,
                _ => 1,
            };
        let ask_threads =
            match env_with_fallback("RUNE_IMAGE_PAGES_ASK", "OPENCODE_RUNE_IMAGE_PAGES_ASK")
                .as_deref()
                .and_then(std::ffi::OsStr::to_str)
            {
                Some("1") => 1,
                _ => (processors() / 2).clamp(1, ASK_THREADS),
            };
        Self {
            touch_threads,
            ask_threads,
        }
    }

    #[doc(hidden)] pub fn can_touch(&self) -> bool {
        self.touch_threads > 0 && processors() >= 4
    }
}

#[doc(hidden)] pub fn probe_params(has_list: bool) -> (u32, u32) {
    if has_list {
        (SAMPLES, AWAY_SAMPLES)
    } else {
        (SAMPLES_NO_LIST, AWAY_SAMPLES_NO_LIST)
    }
}

#[doc(hidden)] pub fn cold_runs(image: &Image) -> Runs {
    image.sections.clone()
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn lower_priority() {
    // SAFETY: lowers only the calling worker thread's scheduling priority.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Update-helper standby prefetcher: asks Windows to fault the full `.text`/`.rdata` of this
/// image into the OS standby list in `4 MiB` chunks on a background thread (zero RSS cost).
#[doc(hidden)] pub fn warm() {
    if env_with_fallback("RUNE_IMAGE_PAGES", "OPENCODE_RUNE_IMAGE_PAGES")
        .is_some_and(|v| v == "off" || v == "helper-off")
    {
        return;
    }
    if !rune_core::handoff::mark_image_base_warmed(base_ptr().addr()) {
        return;
    }
    std::thread::Builder::new()
        .name("image-pages".into())
        .spawn(|| {
            lower_priority();
            if let Some(img) = image() {
                prefetch_with(&img, &img.sections, 1);
            }
        })
        .ok();
}

#[allow(unsafe_code)]
fn processors() -> usize {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: pseudo-handle of this process and two valid out-pointers that outlive the call.
    let known =
        unsafe { GetProcessAffinityMask(GetCurrentProcess(), &raw mut process, &raw mut system) }
            != 0;
    if known && process != 0 {
        return process.count_ones() as usize;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Discovers this module's PE `.text`/`.rdata` sections from `__ImageBase`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn image() -> Option<Image> {
    let base = ImageBase::from_ptr(base_ptr());
    // SAFETY: `__ImageBase` is mapped for the lifetime of the process; its first page contains
    // the DOS/PE headers and section table (verified within `PAGE` before reading).
    unsafe {
        let u16_at = |at: usize| std::ptr::read_unaligned(base.at(at).cast::<u16>());
        let u32_at = |at: usize| std::ptr::read_unaligned(base.at(at).cast::<u32>());
        let pe = u32_at(0x3c) as usize;
        if pe + 24 + 60 > PAGE || u32_at(pe) != u32::from_le_bytes(*b"PE\0\0") {
            return None;
        }
        let (count, optional) = (u16_at(pe + 6) as usize, u16_at(pe + 20) as usize);
        let table = pe + 24 + optional;
        if table + count * 40 > PAGE {
            return None;
        }
        let size = u32_at(pe + 24 + 56);
        let img_pages = size / PAGE as u32;
        let mut sections = Runs::new();
        for i in 0..count {
            let at = table + i * 40;
            let name = std::slice::from_raw_parts(base.at(at), 8);
            if !name.starts_with(b".text\0") && !name.starts_with(b".rdata\0") {
                continue;
            }
            let flags = u32_at(at + 36);
            if flags & IMAGE_SCN_MEM_READ == 0
                || flags & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_DISCARDABLE) != 0
            {
                continue;
            }
            let rva = u32_at(at + 12);
            let vsize = u32_at(at + 8);
            let first = rva / PAGE as u32;
            let pages = (rva % PAGE as u32)
                .saturating_add(vsize)
                .div_ceil(PAGE as u32);
            if pages > 0 && first.checked_add(pages).is_some_and(|end| end <= img_pages) {
                sections.push((first, pages));
            }
        }
        Some(Image {
            base,
            page: PAGE,
            stamp: u32_at(pe + 8),
            size,
            pages: img_pages,
            sections,
        })
    }
}

#[doc(hidden)] pub fn prefetch(image: &Image, runs: &[(u32, u32)], config: &Config) {
    prefetch_with(image, runs, config.ask_threads);
}

/// Splits `(offset, len)` byte ranges into contiguous chunks of at most `chunk_bytes`, skipping
/// empty ranges and clamping against `usize` overflow.
fn split_prefetch_chunks(ranges: &[(usize, usize)], chunk_bytes: usize) -> Vec<(usize, usize)> {
    if chunk_bytes == 0 {
        return Vec::new();
    }
    let mut chunks = Vec::with_capacity(ranges.len());
    for &(start, len) in ranges {
        let mut off = start;
        let mut rem = len.min(usize::MAX - start);
        while rem > 0 {
            let take = rem.min(chunk_bytes);
            chunks.push((off, take));
            rem -= take;
            off += take;
        }
    }
    chunks
}

#[allow(unsafe_code)]
fn prefetch_with(image: &Image, runs: &[(u32, u32)], threads: usize) {
    let gap = if threads > 1 {
        ASK_JOIN_MANY
    } else {
        ASK_JOIN_ONE
    };
    let base = image.base;
    let ranges: Vec<(usize, usize)> = join(runs.to_vec(), gap)
        .into_iter()
        .filter(|&(first, pages)| {
            u64::from(first)
                .checked_add(u64::from(pages))
                .and_then(|end| end.checked_mul(PAGE as u64))
                .is_some_and(|bytes| bytes <= u64::from(image.size))
        })
        .map(|(first, pages)| (first as usize * PAGE, pages as usize * PAGE))
        .collect();
    let chunks = split_prefetch_chunks(&ranges, PREFETCH_CHUNK_BYTES);
    for_each_chunk(&chunks, threads, move |part| {
        for (idx, &(off, bytes)) in part.iter().enumerate() {
            if idx > 0 {
                std::thread::yield_now();
            }
            let entry = WIN32_MEMORY_RANGE_ENTRY {
                VirtualAddress: base.at(off).cast_mut().cast(),
                NumberOfBytes: bytes,
            };
            // SAFETY: every `(off, bytes)` chunk lies inside a verified range of this process's
            // own image (`<= image.size`), and `entry` outlives the call.
            unsafe {
                let _ = PrefetchVirtualMemory(GetCurrentProcess(), 1, &raw const entry, 0);
            }
        }
    });
}

fn for_each_chunk<T: Sync>(items: &[T], threads: usize, f: impl Fn(&[T]) + Sync) {
    if items.is_empty() {
        return;
    }
    let f = &f;
    std::thread::scope(|scope| {
        let mut parts = items.chunks(items.len().div_ceil(threads.max(1)));
        let first = parts.next();
        for part in parts {
            scope.spawn(move || f(part));
        }
        if let Some(part) = first {
            f(part);
        }
    });
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn touch(image: &Image, runs: &[(u32, u32)], config: &Config) {
    let pages: Vec<u32> = runs
        .iter()
        .flat_map(|&(first, pages)| first..first + pages)
        .filter(|&page| readable(image, page))
        .collect();
    let base = image.base;
    for_each_chunk(&pages, config.touch_threads, move |pages| {
        for &page in pages {
            // SAFETY: verified readable, non-writable, non-discardable `.text`/`.rdata` page of
            // `__ImageBase`, mapped for the life of the process.
            std::hint::black_box(unsafe { std::ptr::read_volatile(base.at(page as usize * PAGE)) });
        }
    });
}

/// Captures resident `.text`/`.rdata` pages via `K32QueryWorkingSetEx`, returning `None` on error.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn held(image: &Image) -> Option<Runs> {
    if image.sections.is_empty() {
        return None;
    }
    let mut runs = Runs::new();
    for &(first, pages) in &image.sections {
        let mut info: Vec<WorkingSetExInfo> = (0..pages as usize)
            .map(|i| WorkingSetExInfo {
                virtual_address: image.base.at((first as usize + i) * PAGE).cast_mut().cast(),
                flags: 0,
            })
            .collect();
        let cb = u32::try_from(info.len().checked_mul(size_of::<WorkingSetExInfo>())?).ok()?;
        // SAFETY: `info` is an owned contiguous `WorkingSetExInfo` slice of `cb` bytes valid for
        // the duration of `K32QueryWorkingSetEx`.
        let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(), cb) };
        if ok == 0 {
            return None;
        }
        for (i, entry) in info.iter().enumerate() {
            if entry.flags & 1 == 0 {
                continue;
            }
            push_page(&mut runs, first + i as u32);
        }
    }
    Some(runs)
}

#[cfg(test)]
mod tests {
    use super::{PREFETCH_CHUNK_BYTES, split_prefetch_chunks};

    #[test]
    fn split_prefetch_chunks_respects_four_mib_bounds_and_edge_cases() {
        let c = PREFETCH_CHUNK_BYTES;
        assert_eq!(c, 4 * 1024 * 1024);
        assert!(split_prefetch_chunks(&[], c).is_empty());
        assert!(split_prefetch_chunks(&[(0, 0), (4096, 0)], c).is_empty());
        assert!(split_prefetch_chunks(&[(0, c)], 0).is_empty());
        assert_eq!(split_prefetch_chunks(&[(4096, 512)], c), vec![(4096, 512)]);
        assert_eq!(split_prefetch_chunks(&[(0, c)], c), vec![(0, c)]);
        assert_eq!(
            split_prefetch_chunks(&[(0, 2 * c)], c),
            vec![(0, c), (c, c)]
        );
        assert_eq!(
            split_prefetch_chunks(&[(4096, 2 * c + 128), (10 * c, 0), (12 * c, 64)], c),
            vec![(4096, c), (4096 + c, c), (4096 + 2 * c, 128), (12 * c, 64)]
        );
        assert_eq!(
            split_prefetch_chunks(&[(usize::MAX - 3, 10)], 2),
            vec![(usize::MAX - 3, 2), (usize::MAX - 1, 1)]
        );
    }
}
