//! Loaded-module and build-ID resolution for macOS (Mach-O `LC_UUID`) and Linux (ELF
//! `NT_GNU_BUILD_ID`).
//!
//! - `snapshot_modules` is called strictly on normal threads (never inside a signal handler).
//! - On macOS, public `_dyld_register_func_for_add_image` / `_dyld_register_func_for_remove_image`
//!   callbacks maintain a bounded, lock-free atomic seqlock table (`DynamicTable`) for libraries
//!   loaded after `install`. `find_dynamic_module` is async-signal-safe and never blocks.
//! - On Linux, `lookup_proc_maps` reads `/proc/self/maps` with raw `open` / `read` / `close` into
//!   a stack buffer and inspects ELF headers through the caller's self-pipe `probe_read` helper,
//!   so late-loaded libraries resolve safely inside a signal handler without `dl_iterate_phdr`.

#![allow(unsafe_code)]

use std::ffi::c_void;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "macos")]
use std::ptr;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

#[cfg(target_os = "macos")]
use super::dynamic_table::DynamicTable;
use super::format::{ModuleEntry, basename, encode_hex};

#[cfg(target_os = "macos")]
const DYNAMIC_SLOTS: usize = 512;

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CStr, c_char};

    use super::*;

    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const LC_ID_DYLIB: u32 = 0x0d;
    const LC_SEGMENT_64: u32 = 0x19;
    const LC_UUID: u32 = 0x1b;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MachHeader64 {
        magic: u32,
        _cputype: i32,
        _cpusubtype: i32,
        _filetype: u32,
        ncmds: u32,
        sizeofcmds: u32,
        _flags: u32,
        _reserved: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct LoadCommand {
        cmd: u32,
        cmdsize: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SegmentCommand64 {
        cmd: u32,
        cmdsize: u32,
        segname: [u8; 16],
        vmaddr: u64,
        vmsize: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UuidCommand {
        cmd: u32,
        cmdsize: u32,
        uuid: [u8; 16],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DylibCommand {
        cmd: u32,
        cmdsize: u32,
        name_offset: u32,
        _timestamp: u32,
        _current_version: u32,
        _compatibility_version: u32,
    }

    type DyldImageCallback = unsafe extern "C" fn(mh: *const c_void, vmaddr_slide: isize);

    // Public `<mach-o/dyld.h>` functions (not private SPI).
    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_header(image_index: u32) -> *const c_void;
        fn _dyld_get_image_vmaddr_slide(image_index: u32) -> isize;
        fn _dyld_get_image_name(image_index: u32) -> *const c_char;
        fn _dyld_register_func_for_add_image(func: DyldImageCallback);
        fn _dyld_register_func_for_remove_image(func: DyldImageCallback);
    }

    static DYNAMIC_MODULES: AtomicPtr<DynamicTable> = AtomicPtr::new(ptr::null_mut());
    static REPLAYING_INITIAL: AtomicBool = AtomicBool::new(false);

    fn format_uuid(uuid: &[u8; 16], out: &mut [u8; 36]) -> usize {
        let mut hex = [0u8; 32];
        encode_hex(uuid, &mut hex);
        out[0..8].copy_from_slice(&hex[0..8]);
        out[8] = b'-';
        out[9..13].copy_from_slice(&hex[8..12]);
        out[13] = b'-';
        out[14..18].copy_from_slice(&hex[12..16]);
        out[18] = b'-';
        out[19..23].copy_from_slice(&hex[16..20]);
        out[23] = b'-';
        out[24..36].copy_from_slice(&hex[20..32]);
        36
    }

    /// Parses `__TEXT`, `LC_UUID`, and (when `name_override` is empty) `LC_ID_DYLIB` from a mapped
    /// 64-bit Mach-O header without allocating.
    ///
    /// # Safety
    ///
    /// `raw_hdr` must point to a valid, currently mapped Mach-O image header.
    unsafe fn parse_macho_entry(
        raw_hdr: *const c_void,
        slide: isize,
        name_override: &[u8],
    ) -> Option<ModuleEntry> {
        let hdr_ptr = raw_hdr.cast::<MachHeader64>();
        if hdr_ptr.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `raw_hdr` points to a mapped Mach-O header.
        let hdr = unsafe { ptr::read_unaligned(hdr_ptr) };
        if hdr.magic != MH_MAGIC_64 {
            return None;
        }

        let cmds_base = hdr_ptr.cast::<u8>().wrapping_add(core::mem::size_of::<MachHeader64>());
        let total = hdr.sizeofcmds as usize;
        let mut off = 0usize;
        let mut text_range: Option<(usize, usize)> = None;
        let mut uuid_buf = [0u8; 36];
        let mut uuid_len = 0usize;
        let mut id_name: &[u8] = &[];

        for _ in 0..hdr.ncmds {
            if off.saturating_add(core::mem::size_of::<LoadCommand>()) > total {
                break;
            }
            // SAFETY: `off + size_of::<LoadCommand>() <= sizeofcmds` inside the mapped header.
            let lc = unsafe { ptr::read_unaligned(cmds_base.add(off).cast::<LoadCommand>()) };
            let cmdsize = lc.cmdsize as usize;
            if cmdsize < core::mem::size_of::<LoadCommand>() || off.saturating_add(cmdsize) > total
            {
                break;
            }
            if lc.cmd == LC_UUID && cmdsize >= core::mem::size_of::<UuidCommand>() {
                // SAFETY: Bounds checked against `cmdsize` and `sizeofcmds`.
                let uc = unsafe { ptr::read_unaligned(cmds_base.add(off).cast::<UuidCommand>()) };
                uuid_len = format_uuid(&uc.uuid, &mut uuid_buf);
            } else if lc.cmd == LC_SEGMENT_64
                && cmdsize >= core::mem::size_of::<SegmentCommand64>()
            {
                // SAFETY: Bounds checked against `cmdsize` and `sizeofcmds`.
                let seg =
                    unsafe { ptr::read_unaligned(cmds_base.add(off).cast::<SegmentCommand64>()) };
                if seg.segname.starts_with(b"__TEXT\0") && seg.vmsize > 0 {
                    let start = (seg.vmaddr as usize).wrapping_add_signed(slide);
                    let end = start.saturating_add(seg.vmsize as usize);
                    text_range = Some((start, end));
                }
            } else if lc.cmd == LC_ID_DYLIB
                && name_override.is_empty()
                && id_name.is_empty()
                && cmdsize >= core::mem::size_of::<DylibCommand>()
            {
                // SAFETY: Bounds checked against `cmdsize` and `sizeofcmds`.
                let dc = unsafe { ptr::read_unaligned(cmds_base.add(off).cast::<DylibCommand>()) };
                let name_off = dc.name_offset as usize;
                if name_off < cmdsize {
                    let max_len = cmdsize - name_off;
                    // SAFETY: `off + name_off + max_len == off + cmdsize <= sizeofcmds` in the
                    // immutable Mach-O load-command region.
                    let raw = unsafe {
                        core::slice::from_raw_parts(cmds_base.add(off + name_off), max_len)
                    };
                    let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                    id_name = basename(&raw[..nul]);
                }
            }
            off += cmdsize;
        }

        let (start, end) = text_range?;
        let name = if name_override.is_empty() {
            id_name
        } else {
            name_override
        };
        Some(ModuleEntry::new(
            start,
            end,
            hdr_ptr as usize,
            name,
            &uuid_buf[..uuid_len],
        ))
    }

    pub(in super::super) fn snapshot_modules() -> Vec<ModuleEntry> {
        // SAFETY: Called on a normal thread during startup or GPU init (never in a signal handler).
        let count = unsafe { _dyld_image_count() }.min(2048);
        let mut out = Vec::with_capacity(count as usize);

        for i in 0..count {
            // SAFETY: `i < count`; dyld returns null if an image index became invalid.
            let hdr_ptr = unsafe { _dyld_get_image_header(i) };
            if hdr_ptr.is_null() {
                continue;
            }
            // SAFETY: Query slide and name for the same image index.
            let slide = unsafe { _dyld_get_image_vmaddr_slide(i) };
            // SAFETY: `name_ptr` is either null or a NUL-terminated C string owned by dyld.
            let name_ptr = unsafe { _dyld_get_image_name(i) };
            let name_bytes = if name_ptr.is_null() {
                &[][..]
            } else {
                // SAFETY: Valid NUL-terminated string from dyld.
                basename(unsafe { CStr::from_ptr(name_ptr) }.to_bytes())
            };
            // SAFETY: `hdr_ptr` is a non-null mapped Mach-O header returned by dyld.
            if let Some(entry) = unsafe { parse_macho_entry(hdr_ptr, slide, name_bytes) } {
                out.push(entry);
            }
        }
        out
    }

    unsafe extern "C" fn on_add_image(mh: *const c_void, slide: isize) {
        if mh.is_null() {
            return;
        }
        // Skip images already captured in the initial snapshot during dyld's synchronous replay,
        // keeping the bounded dynamic table reserved for libraries loaded after `install`.
        if REPLAYING_INITIAL.load(Ordering::Acquire)
            && super::super::platform::snapshot_contains_base(mh as usize)
        {
            return;
        }
        let table_ptr = DYNAMIC_MODULES.load(Ordering::Acquire);
        if table_ptr.is_null() {
            return;
        }
        // Scan in reverse: a newly loaded image sits at or near the end of dyld's list.
        // SAFETY: Invoked on a normal thread by dyld; falls back to `LC_ID_DYLIB` if not found.
        let count = unsafe { _dyld_image_count() }.min(4096);
        let mut name_bytes: &[u8] = &[];
        for i in (0..count).rev() {
            // SAFETY: `i < count`; dyld returns null if an index is no longer valid.
            if unsafe { _dyld_get_image_header(i) } == mh {
                // SAFETY: Returns null or a NUL-terminated string owned by dyld.
                let name_ptr = unsafe { _dyld_get_image_name(i) };
                if !name_ptr.is_null() {
                    // SAFETY: Valid NUL-terminated string from dyld.
                    name_bytes = basename(unsafe { CStr::from_ptr(name_ptr) }.to_bytes());
                }
                break;
            }
        }
        // SAFETY: `mh` is the newly loaded, mapped Mach-O header supplied by dyld.
        if let Some(entry) = unsafe { parse_macho_entry(mh, slide, name_bytes) } {
            // SAFETY: `DYNAMIC_MODULES` holds a leaked, process-lifetime `DynamicTable`.
            unsafe { (*table_ptr).insert(&entry) };
        }
    }

    unsafe extern "C" fn on_remove_image(mh: *const c_void, _slide: isize) {
        if mh.is_null() {
            return;
        }
        let table_ptr = DYNAMIC_MODULES.load(Ordering::Acquire);
        if !table_ptr.is_null() {
            // SAFETY: `DYNAMIC_MODULES` holds a leaked, process-lifetime `DynamicTable`.
            unsafe { (*table_ptr).remove(mh as usize) };
        }
    }

    pub(in super::super) fn register_image_callbacks() {
        let raw = Box::into_raw(Box::new(DynamicTable::with_capacity(DYNAMIC_SLOTS)));
        if DYNAMIC_MODULES
            .compare_exchange(ptr::null_mut(), raw, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            // SAFETY: `raw` was just allocated above and was not published.
            drop(unsafe { Box::from_raw(raw) });
            return;
        }
        REPLAYING_INITIAL.store(true, Ordering::Release);
        // SAFETY: Registers public dyld image load/unload callbacks for the process lifetime.
        unsafe {
            _dyld_register_func_for_add_image(on_add_image);
        }
        REPLAYING_INITIAL.store(false, Ordering::Release);
        // SAFETY: Registers the matching public dyld unload callback.
        unsafe {
            _dyld_register_func_for_remove_image(on_remove_image);
        }
    }

    pub(in super::super) fn find_dynamic_module(addr: usize) -> Option<ModuleEntry> {
        let table_ptr = DYNAMIC_MODULES.load(Ordering::Acquire);
        if table_ptr.is_null() {
            return None;
        }
        // SAFETY: `DYNAMIC_MODULES` holds a leaked, process-lifetime `DynamicTable`.
        unsafe { (*table_ptr).find(addr) }
    }
}

#[cfg(target_os = "macos")]
pub(super) use macos::{find_dynamic_module, register_image_callbacks, snapshot_modules};

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcMapLine<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) readable: bool,
    pub(super) offset: u64,
    pub(super) dev_major: u64,
    pub(super) dev_minor: u64,
    pub(super) inode: u64,
    pub(super) path: &'a [u8],
}

#[cfg(any(target_os = "linux", test))]
fn parse_hex_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 16 {
        return None;
    }
    let mut val = 0u64;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        val = (val << 4) | u64::from(digit);
    }
    Some(val)
}

#[cfg(any(target_os = "linux", test))]
fn parse_dec_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(val)
}

#[cfg(any(target_os = "linux", test))]
fn next_field(input: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut start = 0usize;
    while start < input.len() && input[start] == b' ' {
        start += 1;
    }
    if start >= input.len() {
        return None;
    }
    let mut end = start;
    while end < input.len() && input[end] != b' ' {
        end += 1;
    }
    Some((&input[start..end], &input[end..]))
}

/// Parses one line of Linux `/proc/self/maps` without allocating.
#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_proc_maps_line(mut line: &[u8]) -> Option<ProcMapLine<'_>> {
    while let Some(&last) = line.last() {
        if last == b'\n' || last == b'\r' {
            line = &line[..line.len() - 1];
        } else {
            break;
        }
    }
    let (range, rest) = next_field(line)?;
    let dash = range.iter().position(|&b| b == b'-')?;
    let start = usize::try_from(parse_hex_u64(&range[..dash])?).ok()?;
    let end = usize::try_from(parse_hex_u64(&range[dash + 1..])?).ok()?;
    let (perms, rest) = next_field(rest)?;
    if perms.len() < 4 {
        return None;
    }
    let readable = perms[0] == b'r';
    let (off_raw, rest) = next_field(rest)?;
    let offset = parse_hex_u64(off_raw)?;
    let (dev_raw, rest) = next_field(rest)?;
    let colon = dev_raw.iter().position(|&b| b == b':')?;
    let dev_major = parse_hex_u64(&dev_raw[..colon])?;
    let dev_minor = parse_hex_u64(&dev_raw[colon + 1..])?;
    let (ino_raw, rest) = next_field(rest)?;
    let inode = parse_dec_u64(ino_raw)?;
    let mut pstart = 0usize;
    while pstart < rest.len() && rest[pstart] == b' ' {
        pstart += 1;
    }
    let mut path = &rest[pstart..];
    if let Some(stripped) = path.strip_suffix(b" (deleted)") {
        path = stripped;
    }
    Some(ProcMapLine {
        start,
        end,
        readable,
        offset,
        dev_major,
        dev_minor,
        inode,
        path,
    })
}

#[cfg(target_os = "linux")]
fn align_up(v: usize, align: usize) -> Option<usize> {
    let mask = align.checked_sub(1)?;
    v.checked_add(mask).map(|x| x & !mask)
}

#[cfg(target_os = "linux")]
fn parse_elf_note_build_id(data: &[u8], align: usize, out: &mut [u8; 64]) -> usize {
    const NT_GNU_BUILD_ID: u32 = 3;
    let mut off = 0usize;
    while let Some(hdr) = data.get(off..off.saturating_add(12)) {
        if hdr.len() < 12 {
            break;
        }
        let namesz = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let descsz = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let ntype = u32::from_ne_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let name_start = off + 12;
        let Some(name_end) = name_start.checked_add(namesz) else {
            break;
        };
        let Some(desc_start) = align_up(name_end, align) else {
            break;
        };
        let Some(desc_end) = desc_start.checked_add(descsz) else {
            break;
        };
        if desc_end > data.len() {
            break;
        }
        if ntype == NT_GNU_BUILD_ID && namesz == 4 && &data[name_start..name_end] == b"GNU\0" {
            return encode_hex(&data[desc_start..desc_end], out);
        }
        let Some(next) = align_up(desc_end, align) else {
            break;
        };
        off = next;
    }
    0
}

#[cfg(target_os = "linux")]
fn probe_elf_base_and_build_id(
    hdr: usize,
    out: &mut [u8; 64],
    probe: &mut impl FnMut(usize, &mut [u8]) -> bool,
) -> (usize, usize) {
    #[cfg(target_pointer_width = "64")]
    {
        let mut ehdr = [0u8; 64];
        if !probe(hdr, &mut ehdr) || &ehdr[0..4] != b"\x7fELF" || ehdr[4] != 2 {
            return (hdr, 0);
        }
        let e_phoff = u64::from_ne_bytes([
            ehdr[32], ehdr[33], ehdr[34], ehdr[35], ehdr[36], ehdr[37], ehdr[38], ehdr[39],
        ]) as usize;
        let e_phentsize = u16::from_ne_bytes([ehdr[54], ehdr[55]]) as usize;
        let e_phnum = (u16::from_ne_bytes([ehdr[56], ehdr[57]]) as usize).min(64);
        if !(56..=256).contains(&e_phentsize) {
            return (hdr, 0);
        }

        let mut load_bias = hdr;
        let mut found_base = false;
        let mut notes = [(0usize, 0usize, 4usize); 4];
        let mut note_count = 0usize;

        for i in 0..e_phnum {
            let Some(ph_addr) = e_phoff
                .checked_add(i * e_phentsize)
                .and_then(|o| hdr.checked_add(o))
            else {
                break;
            };
            let mut ph = [0u8; 56];
            if !probe(ph_addr, &mut ph) {
                break;
            }
            let p_type = u32::from_ne_bytes([ph[0], ph[1], ph[2], ph[3]]);
            let p_offset = u64::from_ne_bytes([
                ph[8], ph[9], ph[10], ph[11], ph[12], ph[13], ph[14], ph[15],
            ]);
            let p_vaddr = u64::from_ne_bytes([
                ph[16], ph[17], ph[18], ph[19], ph[20], ph[21], ph[22], ph[23],
            ]) as usize;
            let p_memsz = u64::from_ne_bytes([
                ph[40], ph[41], ph[42], ph[43], ph[44], ph[45], ph[46], ph[47],
            ]) as usize;
            let p_align = u64::from_ne_bytes([
                ph[48], ph[49], ph[50], ph[51], ph[52], ph[53], ph[54], ph[55],
            ]);
            if p_type == libc::PT_LOAD && p_offset == 0 && !found_base {
                load_bias = hdr.wrapping_sub(p_vaddr);
                found_base = true;
            } else if p_type == libc::PT_NOTE && p_memsz >= 12 && note_count < notes.len() {
                let align = if p_align == 8 { 8 } else { 4 };
                notes[note_count] = (p_vaddr, p_memsz.min(1024), align);
                note_count += 1;
            }
        }

        let mut note_buf = [0u8; 1024];
        for &(p_vaddr, len, align) in &notes[..note_count] {
            let note_addr = load_bias.wrapping_add(p_vaddr);
            if probe(note_addr, &mut note_buf[..len]) {
                let id_len = parse_elf_note_build_id(&note_buf[..len], align, out);
                if id_len > 0 {
                    return (load_bias, id_len);
                }
            }
        }
        (load_bias, 0)
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        let _ = (out, probe);
        (hdr, 0)
    }
}

/// Async-signal-safe lookup of `addr` in `/proc/self/maps` for libraries loaded after the initial
/// snapshot. Uses only `open`, `read`, `close`, and `probe` (no heap allocation or loader locks).
#[cfg(target_os = "linux")]
pub(super) fn lookup_proc_maps(
    addr: usize,
    mut probe: impl FnMut(usize, &mut [u8]) -> bool,
) -> Option<ModuleEntry> {
    // SAFETY: `open` is POSIX async-signal-safe; path is a static NUL-terminated literal.
    let fd = unsafe {
        libc::open(
            c"/proc/self/maps".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }

    let mut buf = [0u8; 1024];
    let mut filled = 0usize;
    let mut discard_until_nl = false;
    // Recent `offset == 0` mappings: `(dev_major, dev_minor, inode, start, readable)`.
    let mut recent_bases = [(0u64, 0u64, 0u64, 0usize, false); 4];
    let mut recent_next = 0usize;
    struct ProcMapMatch {
        start: usize,
        end: usize,
        offset: u64,
        hdr_start: Option<usize>,
        name: [u8; super::format::MAX_MODULE_NAME],
        name_len: usize,
    }
    let mut found: Option<ProcMapMatch> = None;

    'outer: loop {
        // SAFETY: `read` is POSIX async-signal-safe; `buf[filled..]` is valid writable memory.
        let n = unsafe {
            libc::read(
                fd,
                buf[filled..].as_mut_ptr().cast::<c_void>(),
                buf.len() - filled,
            )
        };
        if n < 0 {
            // SAFETY: `__errno_location` returns the calling thread's `errno` pointer on Linux.
            if unsafe { *libc::__errno_location() } == libc::EINTR {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        filled += n as usize;

        let mut pos = 0usize;
        while let Some(rel_nl) = buf[pos..filled].iter().position(|&b| b == b'\n') {
            let nl = pos + rel_nl;
            let line = &buf[pos..nl];
            pos = nl + 1;
            if discard_until_nl {
                discard_until_nl = false;
                continue;
            }
            let Some(m) = parse_proc_maps_line(line) else {
                continue;
            };
            if m.inode == 0 || !m.path.starts_with(b"/") {
                continue;
            }
            if m.offset == 0 {
                recent_bases[recent_next] = (m.dev_major, m.dev_minor, m.inode, m.start, m.readable);
                recent_next = (recent_next + 1) % recent_bases.len();
            }
            if addr >= m.start && addr < m.end {
                let hdr_start = if m.offset == 0 && m.readable {
                    Some(m.start)
                } else {
                    recent_bases
                        .iter()
                        .find(|&&(maj, min, ino, _, readable)| {
                            readable && maj == m.dev_major && min == m.dev_minor && ino == m.inode
                        })
                        .map(|&(_, _, _, start, _)| start)
                };
                let short = basename(m.path);
                let mut name = [0u8; super::format::MAX_MODULE_NAME];
                let nlen = short.len().min(name.len());
                name[..nlen].copy_from_slice(&short[..nlen]);
                found = Some(ProcMapMatch {
                    start: m.start,
                    end: m.end,
                    offset: m.offset,
                    hdr_start,
                    name,
                    name_len: nlen,
                });
                break 'outer;
            }
        }

        if pos > 0 {
            buf.copy_within(pos..filled, 0);
            filled -= pos;
        } else if filled == buf.len() {
            // Line exceeds buffer size; skip its remainder rather than parsing a truncated line.
            filled = 0;
            discard_until_nl = true;
        }
    }

    // SAFETY: `close` is POSIX async-signal-safe.
    unsafe {
        libc::close(fd);
    }

    let ProcMapMatch {
        start,
        end,
        offset,
        hdr_start,
        name,
        name_len: nlen,
    } = found?;
    let mut build_id = [0u8; 64];
    let (base, id_len) = if let Some(hdr) = hdr_start {
        probe_elf_base_and_build_id(hdr, &mut build_id, &mut probe)
    } else {
        (start.saturating_sub(offset as usize), 0)
    };
    Some(ModuleEntry::new(
        start,
        end,
        base,
        &name[..nlen],
        &build_id[..id_len],
    ))
}

#[cfg(target_os = "linux")]
pub(super) fn snapshot_modules() -> Vec<ModuleEntry> {
    use std::ffi::CStr;

    struct Ctx {
        exe_name: Vec<u8>,
        entries: Vec<ModuleEntry>,
    }

    unsafe fn extract_build_id(
        base: *const u8,
        phdr: &libc::Elf64_Phdr,
        out: &mut [u8; 64],
    ) -> usize {
        let size = phdr.p_memsz as usize;
        if !(12..=64 * 1024).contains(&size) {
            return 0;
        }
        let align = if phdr.p_align == 8 { 8 } else { 4 };
        let note_ptr = base.wrapping_add(phdr.p_vaddr as usize);
        // SAFETY: `PT_NOTE` describes a mapped read-only segment of length `p_memsz`.
        let data = unsafe { core::slice::from_raw_parts(note_ptr, size) };
        parse_elf_note_build_id(data, align, out)
    }

    #[cfg(target_pointer_width = "64")]
    unsafe extern "C" fn visit(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut c_void,
    ) -> libc::c_int {
        // SAFETY: Dynamic linker supplies a valid `dl_phdr_info` and our `Ctx` pointer.
        let (info, ctx) = unsafe { (&*info, &mut *data.cast::<Ctx>()) };
        if ctx.entries.len() >= 2048 || info.dlpi_phdr.is_null() {
            return 0;
        }
        let base_addr = info.dlpi_addr as usize;
        let base_ptr = info.dlpi_phdr.cast::<u8>().with_addr(base_addr);
        // SAFETY: `dlpi_phdr` points to `dlpi_phnum` program headers.
        let phdrs =
            unsafe { core::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };

        let mut min_start = usize::MAX;
        let mut max_end = 0usize;
        let mut build_id = [0u8; 64];
        let mut build_id_len = 0usize;

        for ph in phdrs {
            if ph.p_type == libc::PT_LOAD && (ph.p_flags & libc::PF_X) != 0 && ph.p_memsz > 0 {
                let start = base_addr.wrapping_add(ph.p_vaddr as usize);
                let end = start.saturating_add(ph.p_memsz as usize);
                min_start = min_start.min(start);
                max_end = max_end.max(end);
            } else if ph.p_type == libc::PT_NOTE && build_id_len == 0 {
                // SAFETY: `ph` is a mapped `PT_NOTE` header belonging to this loaded ELF object.
                build_id_len = unsafe { extract_build_id(base_ptr, ph, &mut build_id) };
            }
        }

        if min_start < max_end {
            let raw_name = if info.dlpi_name.is_null() {
                &[][..]
            } else {
                // SAFETY: `dlpi_name` is a NUL-terminated string owned by the dynamic linker.
                unsafe { CStr::from_ptr(info.dlpi_name) }.to_bytes()
            };
            let name = if raw_name.is_empty() {
                ctx.exe_name.as_slice()
            } else {
                basename(raw_name)
            };
            ctx.entries.push(ModuleEntry::new(
                min_start,
                max_end,
                base_addr,
                name,
                &build_id[..build_id_len],
            ));
        }
        0
    }

    let exe_name = std::env::current_exe()
        .ok()
        .map(|p| basename(p.as_os_str().as_bytes()).to_vec())
        .unwrap_or_default();
    let mut ctx = Ctx {
        exe_name,
        entries: Vec::new(),
    };
    #[cfg(target_pointer_width = "64")]
    // SAFETY: Called on a normal thread during startup or GPU init (never inside a signal handler).
    unsafe {
        libc::dl_iterate_phdr(Some(visit), (&mut ctx as *mut Ctx).cast::<c_void>());
    }
    ctx.entries
}
