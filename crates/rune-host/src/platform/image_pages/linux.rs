//! Linux adapter for `platform::image_pages`: `dl_iterate_phdr` `PT_LOAD` discovery + `x86_64` /
//! `aarch64` `32 MiB` cold head, `128 KiB`-chunked `madvise(MADV_WILLNEED)`, per-thread
//! `setpriority`, and `/proc/self/pagemap` working-set capture.

use std::os::unix::fs::{FileExt, MetadataExt};

use super::{AWAY_SAMPLES, Image, Runs, SAMPLES, join, push_page, readable};

/// Hard cap on unprofiled first-launch cold prefetch on `x86_64` and `aarch64` (32 MiB of
/// executable segment head).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const MAX_COLD_BYTES: usize = 32 * 1024 * 1024;
const ASK_JOIN: u32 = 16;
const ASK: usize = 128 * 1024;

/// Provenance-preserving base pointer of this process's mapped ELF executable.
#[derive(Clone, Copy)]
pub(super) struct ImageBase(*const u8);

// SAFETY: Points to this process's lifetime-mapped ELF executable.
#[allow(unsafe_code)]
unsafe impl Send for ImageBase {}
// SAFETY: Shared readers only compute byte offsets inside the process-lifetime mapped ELF image.
#[allow(unsafe_code)]
unsafe impl Sync for ImageBase {}

impl ImageBase {
    /// # Safety
    /// `ptr` must be the load-bias base pointer of this process's lifetime-mapped ELF executable
    /// derived from `dl_iterate_phdr`.
    #[inline]
    #[allow(unsafe_code)]
    const unsafe fn from_ptr(ptr: *const u8) -> Self {
        Self(ptr)
    }

    #[inline]
    fn addr(self) -> usize {
        self.0.addr()
    }

    #[inline]
    fn at(self, byte_offset: usize) -> *const u8 {
        self.0.wrapping_byte_add(byte_offset)
    }
}

/// Reads one volatile byte from a verified readable page of `image`.
#[allow(unsafe_code)]
pub(super) fn read_page_byte(image: &Image, page: u32) -> Option<u8> {
    let base = image.base?;
    if image.page == 0 || page >= image.pages || !readable(image, page) {
        return None;
    }
    let offset = (page as usize).checked_mul(image.page)?;
    // SAFETY: `base` comes from `image()` (`dl_iterate_phdr`), and `page < image.pages &&
    // readable(image, page)` guarantees `offset` lies inside a readable non-writable `PT_LOAD`
    // segment of this process's executable.
    Some(unsafe { std::ptr::read_volatile(base.at(offset)) })
}

pub(super) struct Config;

impl Config {
    pub(super) fn from_env() -> Self {
        Self
    }

    pub(super) fn can_touch(&self) -> bool {
        false
    }
}

pub(super) fn probe_params(_has_list: bool) -> (u32, u32) {
    (SAMPLES, AWAY_SAMPLES)
}

#[allow(unsafe_code)]
fn current_tid() -> Option<libc::id_t> {
    // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's Linux TID.
    // Call the syscall directly instead of `libc::gettid`, which requires glibc 2.30+.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    libc::id_t::try_from(tid).ok().filter(|&tid| tid > 0)
}

#[allow(unsafe_code)]
pub(super) fn lower_priority() {
    let Some(tid) = current_tid() else {
        return;
    };
    // SAFETY: lowers only this worker thread's niceness; a refusal leaves priority unchanged.
    unsafe {
        let _ = libc::setpriority(libc::PRIO_PROCESS, tid, 10);
    }
}

pub(super) fn touch(_image: &Image, _runs: &[(u32, u32)], _config: &Config) {}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(super) fn cold_runs(image: &Image) -> Runs {
    if image.page == 0 {
        return Runs::new();
    }
    let source = if image.exec.is_empty() {
        &image.sections
    } else {
        &image.exec
    };
    let mut out = Runs::new();
    let mut rem = (MAX_COLD_BYTES / image.page).max(1) as u32;
    for &(first, len) in source {
        if rem == 0 {
            break;
        }
        let take = len.min(rem);
        if take > 0 {
            out.push((first, take));
            rem -= take;
        }
    }
    out
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(super) fn cold_runs(image: &Image) -> Runs {
    image.sections.clone()
}

/// Discovers this process's executable `PT_LOAD` segments via `dl_iterate_phdr`.
#[allow(unsafe_code)]
pub(super) fn image() -> Option<Image> {
    struct Load {
        at: usize,
        len: usize,
        flags: u32,
    }
    struct Found {
        base: Option<ImageBase>,
        loads: Vec<Load>,
    }
    unsafe extern "C" fn first(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: the loader passes a valid `dl_phdr_info` for the first object (the main
        // executable) with `dlpi_phnum` headers at `dlpi_phdr`, and `data` points to `Found`.
        unsafe {
            let (info, found) = (&*info, &mut *data.cast::<Found>());
            if !info.dlpi_phdr.is_null() {
                let base_ptr = info
                    .dlpi_phdr
                    .cast::<u8>()
                    .with_addr(info.dlpi_addr as usize);
                found.base = Some(ImageBase::from_ptr(base_ptr));
                found.loads = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize)
                    .iter()
                    .filter(|header| header.p_type == libc::PT_LOAD)
                    .map(|header| Load {
                        at: header.p_vaddr as usize,
                        len: header.p_memsz as usize,
                        flags: header.p_flags,
                    })
                    .collect();
            }
        }
        1
    }
    let mut found = Found {
        base: None,
        loads: Vec::new(),
    };
    // SAFETY: `first` only reads loader metadata and writes to `found`, which outlives the call.
    unsafe {
        libc::dl_iterate_phdr(Some(first), (&raw mut found).cast());
    }
    let base = found.base?;
    // SAFETY: `sysconf(_SC_PAGESIZE)` takes no pointers and returns the kernel page size.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
        .ok()
        .filter(|p| p.is_power_of_two())?;
    let end = found
        .loads
        .iter()
        .filter_map(|load| load.at.checked_add(load.len))
        .max()?;
    let pages = u32::try_from(end.div_ceil(page)).ok()?;
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    let mut exec = Runs::new();
    let mut sections = Runs::new();
    for load in &found.loads {
        if load.len == 0 || load.flags & libc::PF_R == 0 || load.flags & libc::PF_W != 0 {
            continue;
        }
        let Ok(first) = u32::try_from(load.at / page) else {
            continue;
        };
        let Some(len) = (load.at % page)
            .checked_add(load.len)
            .and_then(|bytes| u32::try_from(bytes.div_ceil(page)).ok())
        else {
            continue;
        };
        if len == 0 || !first.checked_add(len).is_some_and(|e| e <= pages) {
            continue;
        }
        let run = (first, len);
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if load.flags & libc::PF_X != 0 {
            exec.push(run);
        }
        sections.push(run);
    }
    let file = std::fs::metadata("/proc/self/exe").ok()?;
    Some(Image {
        base: Some(base),
        page,
        stamp: (file.mtime() as u32) ^ (file.mtime_nsec() as u32).rotate_left(16),
        size: file.len() as u32,
        pages,
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        exec,
        sections,
    })
}

fn within(image: &Image, runs: &[(u32, u32)], gap: u32) -> Runs {
    join(runs.to_vec(), gap)
        .into_iter()
        .flat_map(|(first, pages)| {
            image.sections.iter().filter_map(move |&(section, len)| {
                let (from, to) = (
                    first.max(section),
                    first.saturating_add(pages).min(section.saturating_add(len)),
                );
                (from < to).then(|| (from, to - from))
            })
        })
        .collect()
}

#[allow(unsafe_code)]
pub(super) fn prefetch(image: &Image, runs: &[(u32, u32)], _config: &Config) {
    let Some(base) = image.base else {
        return;
    };
    if image.page == 0 {
        return;
    }
    for (first, pages) in within(image, runs, ASK_JOIN) {
        let Some(end_page) = first.checked_add(pages) else {
            continue;
        };
        let (Some(mut off), Some(end)) = (
            (first as usize).checked_mul(image.page),
            (end_page as usize).checked_mul(image.page),
        ) else {
            continue;
        };
        while off < end {
            let len = ASK.min(end - off);
            // SAFETY: page-aligned range inside a readable non-writable `PT_LOAD` segment of this
            // process's executable (`within`); `MADV_WILLNEED` does not modify memory.
            unsafe {
                let _ = libc::madvise(base.at(off).cast_mut().cast(), len, libc::MADV_WILLNEED);
            }
            off += len;
        }
    }
}

/// Captures resident pages from `/proc/self/pagemap`, returning `None` if unreadable.
pub(super) fn held(image: &Image) -> Option<Runs> {
    let base = image.base?;
    if image.sections.is_empty() || image.page == 0 {
        return None;
    }
    let pagemap = std::fs::File::open("/proc/self/pagemap").ok()?;
    let mut runs = Runs::new();
    for &(first, pages) in &image.sections {
        let mut entries = vec![0u8; (pages as usize).checked_mul(8)?];
        let at = ((base.addr() / image.page) as u64)
            .checked_add(u64::from(first))?
            .checked_mul(8)?;
        pagemap.read_exact_at(&mut entries, at).ok()?;
        for (i, entry) in entries.chunks_exact(8).enumerate() {
            if entry[7] & 0x80 == 0 {
                continue;
            }
            push_page(&mut runs, first + i as u32);
        }
    }
    Some(runs)
}

#[cfg(test)]
mod tests {
    use super::current_tid;

    #[test]
    fn current_tid_is_positive_and_distinct_per_thread() {
        let main_tid = current_tid().expect("SYS_gettid returns a positive TID");
        assert!(main_tid > 0);
        let worker_tid = std::thread::spawn(current_tid)
            .join()
            .expect("worker thread joins")
            .expect("worker SYS_gettid returns a positive TID");
        assert_ne!(main_tid, worker_tid);
    }
}
