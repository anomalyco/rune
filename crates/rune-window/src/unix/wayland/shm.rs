//! Minimal `wl_shm` anonymous-file buffer allocation without `memmap2` or `rustix`.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::linux_wayland::QueueHandle;
use rune_core::linux_wayland::protocol::wl_buffer::WlBuffer;
use rune_core::linux_wayland::protocol::wl_shm::{Format, WlShm};

use super::state::WaylandState;

static SHM_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Validates positive 32bpp SHM dimensions against `wl_shm.create_pool`'s signed `i32` pool
/// size limit and verifies `src_len` covers `width * height * 4` bytes.
///
/// Returns `(stride, pool_size, byte_len)`.
pub(crate) fn checked_shm_layout(
    width: i32,
    height: i32,
    src_len: usize,
) -> io::Result<(i32, i32, usize)> {
    if width <= 0 || height <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "non-positive shm buffer dimensions",
        ));
    }
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "shm stride overflow"))?;
    let pool_size = stride
        .checked_mul(height)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "shm pool size overflow"))?;
    let byte_len = pool_size as usize;
    if src_len < byte_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shm source slice shorter than width * height * 4",
        ));
    }
    Ok((stride, pool_size, byte_len))
}

/// Owned `wl_buffer` backed by an anonymous `wl_shm_pool` allocation.
#[derive(Debug)]
pub(crate) struct ShmBuffer {
    buffer: WlBuffer,
}

impl ShmBuffer {
    /// Uploads pre-encoded little-endian premultiplied ARGB8888 pixels into a new `wl_buffer`.
    pub(crate) fn new_argb8888(
        shm: &WlShm,
        qh: &QueueHandle<WaylandState>,
        width: i32,
        height: i32,
        argb_bytes: &[u8],
    ) -> io::Result<Self> {
        let (stride, pool_size, byte_len) = checked_shm_layout(width, height, argb_bytes.len())?;
        let src = &argb_bytes[..byte_len];

        let fd = create_shm_fd(byte_len)?;
        // SAFETY: `fd` is an open, `byte_len`-sized anonymous shared-memory file descriptor.
        let map_ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                byte_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if map_ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `map_ptr` points to `byte_len` writable bytes; `src` has exact length `byte_len`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), map_ptr.cast::<u8>(), byte_len);
            libc::munmap(map_ptr, byte_len);
        }

        let pool = shm.create_pool(fd.as_fd(), pool_size, qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, Format::Argb8888, qh, ());
        // Per `wl_shm_pool.destroy`, destroying the pool immediately leaves `wl_buffer` valid.
        pool.destroy();
        Ok(Self { buffer })
    }

    /// Uploads unpremultiplied 32bpp RGBA pixels as premultiplied ARGB8888.
    pub(crate) fn from_rgba(
        shm: &WlShm,
        qh: &QueueHandle<WaylandState>,
        width: i32,
        height: i32,
        rgba: &[u8],
    ) -> io::Result<Self> {
        let (_, _, byte_len) = checked_shm_layout(width, height, rgba.len())?;
        let mut argb = vec![0u8; byte_len];
        rgba_to_premultiplied_argb8888(&rgba[..byte_len], &mut argb);
        Self::new_argb8888(shm, qh, width, height, &argb)
    }

    #[inline]
    pub(crate) fn wl_buffer(&self) -> &WlBuffer {
        &self.buffer
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

/// Converts unpremultiplied RGBA8888 bytes into premultiplied little-endian ARGB8888 (`BGRA`).
pub(crate) fn rgba_to_premultiplied_argb8888(rgba: &[u8], out: &mut [u8]) {
    for (dst, src) in out.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
        let a = u32::from(src[3]);
        let r = (u32::from(src[0]) * a + 127) / 255;
        let g = (u32::from(src[1]) * a + 127) / 255;
        let b = (u32::from(src[2]) * a + 127) / 255;
        let pixel = (a << 24) | (r << 16) | (g << 8) | b;
        dst.copy_from_slice(&pixel.to_le_bytes());
    }
}

fn create_shm_fd(len: usize) -> io::Result<OwnedFd> {
    let fd = open_anonymous_fd()?;
    // SAFETY: `fd` is a valid newly-created writable file descriptor.
    let rc = unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn open_anonymous_fd() -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    {
        let name = c"rune-window-shm";
        // SAFETY: `name` is a valid static C string; `MFD_CLOEXEC` is a valid `memfd_create` flag.
        let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if raw >= 0 {
            // SAFETY: `raw` is a fresh owned file descriptor returned by `memfd_create`.
            return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
        }
    }

    let dir = rune_core::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|| String::from("/tmp"));
    let pid = std::process::id();
    for _ in 0..16 {
        let seq = SHM_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = format!("{dir}/rune-window-shm-{pid}-{seq}");
        let Ok(cpath) = CString::new(path) else {
            continue;
        };
        // SAFETY: `cpath` is a NUL-terminated path; we unlink immediately after exclusive create.
        let raw = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                0o600,
            )
        };
        if raw >= 0 {
            // SAFETY: `cpath` is valid; unlinking keeps the fd anonymous.
            unsafe { libc::unlink(cpath.as_ptr()) };
            // SAFETY: `raw` is a fresh owned file descriptor returned by `open`.
            return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "failed to create unique shm temp file"))
}