//! Loaded-module and build-ID snapshotting for macOS (Mach-O `LC_UUID`) and Linux (ELF
//! `NT_GNU_BUILD_ID`). Called strictly on normal threads (never inside a signal handler).

#![allow(unsafe_code)]

#[cfg(target_os = "linux")]
use std::ffi::c_void;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "macos")]
use std::ptr;

use super::format::{ModuleEntry, basename};

#[cfg(target_os = "macos")]
pub(super) fn snapshot_modules() -> Vec<ModuleEntry> {
    use std::ffi::{CStr, c_char, c_void};
    use super::format::encode_hex;

    const MH_MAGIC_64: u32 = 0xfeed_facf;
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

    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_header(image_index: u32) -> *const c_void;
        fn _dyld_get_image_vmaddr_slide(image_index: u32) -> isize;
        fn _dyld_get_image_name(image_index: u32) -> *const c_char;
    }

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

    // SAFETY: Called on a normal thread during startup or GPU init (never inside a signal handler).
    let count = unsafe { _dyld_image_count() }.min(2048);
    let mut out = Vec::with_capacity(count as usize);
    let hdr_size = core::mem::size_of::<MachHeader64>();

    for i in 0..count {
        // SAFETY: `i < count`; dyld returns null if an image index became invalid.
        let hdr_ptr = unsafe { _dyld_get_image_header(i) }.cast::<MachHeader64>();
        if hdr_ptr.is_null() {
            continue;
        }
        // SAFETY: `hdr_ptr` points to a mapped Mach-O header.
        let hdr = unsafe { ptr::read_unaligned(hdr_ptr) };
        if hdr.magic != MH_MAGIC_64 {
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

        let cmds_base = hdr_ptr.cast::<u8>().wrapping_add(hdr_size);
        let total = hdr.sizeofcmds as usize;
        let mut off = 0usize;
        let mut text_range: Option<(usize, usize)> = None;
        let mut uuid_buf = [0u8; 36];
        let mut uuid_len = 0usize;

        for _ in 0..hdr.ncmds {
            if off.saturating_add(core::mem::size_of::<LoadCommand>()) > total {
                break;
            }
            // SAFETY: `off + size_of::<LoadCommand>() <= sizeofcmds` inside the mapped header.
            let lc = unsafe { ptr::read_unaligned(cmds_base.add(off).cast::<LoadCommand>()) };
            let cmdsize = lc.cmdsize as usize;
            if cmdsize < core::mem::size_of::<LoadCommand>() || off.saturating_add(cmdsize) > total {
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
            }
            off += cmdsize;
        }

        if let Some((start, end)) = text_range {
            out.push(ModuleEntry::new(
                start,
                end,
                hdr_ptr as usize,
                name_bytes,
                &uuid_buf[..uuid_len],
            ));
        }
    }
    out
}

#[cfg(target_os = "linux")]
pub(super) fn snapshot_modules() -> Vec<ModuleEntry> {
    use std::ffi::CStr;
    use super::format::encode_hex;

    const NT_GNU_BUILD_ID: u32 = 3;

    struct Ctx {
        exe_name: Vec<u8>,
        entries: Vec<ModuleEntry>,
    }

    fn align_up(v: usize, align: usize) -> Option<usize> {
        let mask = align.checked_sub(1)?;
        v.checked_add(mask).map(|x| x & !mask)
    }

    unsafe fn extract_build_id(
        base: *const u8,
        phdr: &libc::Elf64_Phdr,
        out: &mut [u8; 64],
    ) -> usize {
        let size = phdr.p_memsz as usize;
        if size < 12 || size > 64 * 1024 {
            return 0;
        }
        let align = if phdr.p_align == 8 { 8 } else { 4 };
        let note_ptr = base.wrapping_add(phdr.p_vaddr as usize);
        // SAFETY: `PT_NOTE` describes a mapped read-only segment of length `p_memsz`.
        let data = unsafe { core::slice::from_raw_parts(note_ptr, size) };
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
