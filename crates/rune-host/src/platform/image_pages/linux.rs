//! Linux adapter for `platform::image_pages`: `dl_iterate_phdr` `PT_LOAD` discovery + `x86_64` /
//! `aarch64` `32 MiB` cold head, `128 KiB`-chunked `madvise(MADV_WILLNEED)`, per-thread
//! `setpriority`, and `/proc/self/pagemap` working-set capture.

use std::os::unix::fs::{FileExt, MetadataExt};

use super::{AWAY_SAMPLES, Image, Runs, SAMPLES, join, push_page};

/// Hard cap on unprofiled first-launch cold prefetch on `x86_64` and `aarch64` (32 MiB of
/// executable segment head).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const MAX_COLD_BYTES: usize = 32 * 1024 * 1024;
const ASK_JOIN: u32 = 16;
const ASK: usize = 128 * 1024;

/// Provenance-preserving base pointer of this process's mapped ELF executable.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ImageBase(*const u8);

// SAFETY: Points to this process's lifetime-mapped ELF executable.
#[allow(unsafe_code)]
unsafe impl Send for ImageBase {}
// SAFETY: Shared readers only compute byte offsets inside the process-lifetime mapped ELF image.
#[allow(unsafe_code)]
unsafe impl Sync for ImageBase {}

impl ImageBase {
    #[inline]
    #[doc(hidden)] pub const fn from_ptr(ptr: *const u8) -> Self {
        Self(ptr)
    }

    #[inline]
    #[doc(hidden)] pub fn addr(self) -> usize {
        self.0.addr()
    }

    #[inline]
    #[doc(hidden)] pub fn at(self, byte_offset: usize) -> *const u8 {
        self.0.wrapping_byte_add(byte_offset)
    }
}

/// Reads one volatile byte from a verified readable page of `image`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn read_page_byte(image: &Image, page: u32) -> u8 {
    // SAFETY: caller (`away`) verified `page < image.pages && readable(image, page)`, which lies
    // inside a readable non-writable `PT_LOAD` segment of this process's executable.
    unsafe { std::ptr::read_volatile(image.base.at(page as usize * image.page)) }
}

#[doc(hidden)] pub struct Config;

impl Config {
    #[doc(hidden)] pub fn from_env() -> Self {
        Self
    }

    #[doc(hidden)] pub fn can_touch(&self) -> bool {
        false
    }
}

#[doc(hidden)] pub fn probe_params(_has_list: bool) -> (u32, u32) {
    (SAMPLES, AWAY_SAMPLES)
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn lower_priority() {
    // SAFETY: lowers only this worker thread's niceness; a refusal leaves priority unchanged.
    unsafe {
        let _ = libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10);
    }
}

#[doc(hidden)] pub fn touch(_image: &Image, _runs: &[(u32, u32)], _config: &Config) {}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[doc(hidden)] pub fn cold_runs(image: &Image) -> Runs {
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
#[doc(hidden)] pub fn cold_runs(image: &Image) -> Runs {
    image.sections.clone()
}

/// Discovers this process's executable `PT_LOAD` segments via `dl_iterate_phdr`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn image() -> Option<Image> {
    struct Load {
        at: usize,
        len: usize,
        flags: u32,
    }
    struct Found {
        base: ImageBase,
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
            let base_ptr = if info.dlpi_phdr.is_null() {
                std::ptr::without_provenance(info.dlpi_addr as usize)
            } else {
                info.dlpi_phdr
                    .cast::<u8>()
                    .with_addr(info.dlpi_addr as usize)
            };
            found.base = ImageBase::from_ptr(base_ptr);
            if !info.dlpi_phdr.is_null() {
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
        base: ImageBase::from_ptr(std::ptr::null()),
        loads: Vec::new(),
    };
    // SAFETY: `first` only reads loader metadata and writes to `found`, which outlives the call.
    unsafe {
        libc::dl_iterate_phdr(Some(first), (&raw mut found).cast());
    }
    // SAFETY: `sysconf(_SC_PAGESIZE)` takes no pointers and returns the kernel page size.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
        .ok()
        .filter(|p| p.is_power_of_two())?;
    let end = found.loads.iter().map(|load| load.at + load.len).max()?;
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    let mut exec = Runs::new();
    let mut sections = Runs::new();
    for load in &found.loads {
        if load.len == 0 || load.flags & libc::PF_R == 0 || load.flags & libc::PF_W != 0 {
            continue;
        }
        let run = (
            (load.at / page) as u32,
            (load.at % page + load.len).div_ceil(page) as u32,
        );
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if load.flags & libc::PF_X != 0 {
            exec.push(run);
        }
        sections.push(run);
    }
    let file = std::fs::metadata("/proc/self/exe").ok()?;
    Some(Image {
        base: found.base,
        page,
        stamp: (file.mtime() as u32) ^ (file.mtime_nsec() as u32).rotate_left(16),
        size: file.len() as u32,
        pages: u32::try_from(end.div_ceil(page)).ok()?,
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
                let (from, to) = (first.max(section), (first + pages).min(section + len));
                (from < to).then(|| (from, to - from))
            })
        })
        .collect()
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn prefetch(image: &Image, runs: &[(u32, u32)], _config: &Config) {
    for (first, pages) in within(image, runs, ASK_JOIN) {
        let (mut off, end) = (
            first as usize * image.page,
            (first + pages) as usize * image.page,
        );
        while off < end {
            let len = ASK.min(end - off);
            // SAFETY: page-aligned range inside a readable non-writable `PT_LOAD` segment of this
            // process's executable (`within`); `MADV_WILLNEED` does not modify memory.
            unsafe {
                let _ = libc::madvise(
                    image.base.at(off).cast_mut().cast(),
                    len,
                    libc::MADV_WILLNEED,
                );
            }
            off += len;
        }
    }
}

/// Captures resident pages from `/proc/self/pagemap`, returning `None` if unreadable.
#[doc(hidden)] pub fn held(image: &Image) -> Option<Runs> {
    if image.sections.is_empty() {
        return None;
    }
    let pagemap = std::fs::File::open("/proc/self/pagemap").ok()?;
    let mut runs = Runs::new();
    for &(first, pages) in &image.sections {
        let mut entries = vec![0u8; pages as usize * 8];
        let at = ((image.base.addr() / image.page) as u64 + u64::from(first)) * 8;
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
