//! Anonymous shared-memory descriptors and RAII `mmap(2)` / `munmap(2)` wrappers.

#![allow(unsafe_code)]

use core::ffi::CStr;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use std::io;
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::os::fd::RawFd;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use crate::err::{cv_neg, last_os_error};
use crate::fd::ftruncate;

/// Creates an anonymous, close-on-exec shared-memory file descriptor of initial length `0`.
///
/// - On Linux and Android, calls `memfd_create` with `MFD_CLOEXEC | MFD_ALLOW_SEALING` (retrying
///   with `MFD_CLOEXEC` alone if the kernel rejects `MFD_ALLOW_SEALING` with `EINVAL`).
/// - On macOS, iOS, BSDs, and other Unix targets, creates a uniquely named POSIX shared-memory
///   object via `shm_open(O_RDWR | O_CREAT | O_EXCL, 0o600)`, immediately calls `shm_unlink`, and
///   sets `FD_CLOEXEC`.
pub fn create_shm_file(name: &CStr) -> io::Result<OwnedFd> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let raw = match memfd_raw(name, libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) {
            Ok(raw) => raw,
            Err(err) if err.raw_os_error() == Some(libc::EINVAL) => {
                memfd_raw(name, libc::MFD_CLOEXEC)?
            }
            Err(err) => return Err(err),
        };
        // SAFETY: `raw >= 0` is a freshly created, uniquely owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = name;
        shm_open_anon()
    }
}

/// Creates an anonymous shared-memory descriptor via [`create_shm_file`] and sizes it to `len`
/// zero-filled bytes via [`ftruncate`].
pub fn create_shm_file_sized(name: &CStr, len: u64) -> io::Result<OwnedFd> {
    let fd = create_shm_file(name)?;
    ftruncate(fd.as_fd(), len)?;
    Ok(fd)
}

#[cfg(all(target_os = "linux", any(target_env = "gnu", target_env = "musl")))]
fn memfd_raw(name: &CStr, flags: libc::c_uint) -> io::Result<RawFd> {
    // SAFETY: `name` is a valid NUL-terminated C string and `flags` are `MFD_*` flags.
    cv_neg(unsafe { libc::memfd_create(name.as_ptr(), flags) })
}

#[cfg(any(
    target_os = "android",
    all(target_os = "linux", not(any(target_env = "gnu", target_env = "musl")))
))]
fn memfd_raw(name: &CStr, flags: libc::c_uint) -> io::Result<RawFd> {
    // Invoke `SYS_memfd_create` directly on Android (links on API levels below 30) and
    // non-glibc/musl Linux targets (such as `uclibc`) where `libc::memfd_create` is absent.
    // SAFETY: `name` is a valid NUL-terminated C string and `flags` are `MFD_*` flags.
    let raw = cv_neg(unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), flags) })?;
    #[allow(clippy::unnecessary_cast)]
    Ok(raw as RawFd)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn shm_open_anon() -> io::Result<OwnedFd> {
    use core::sync::atomic::{AtomicU64, Ordering};
    use std::ffi::CString;

    use crate::fd::set_cloexec;

    static SHM_SEQ: AtomicU64 = AtomicU64::new(1);

    let pid = std::process::id();
    for _ in 0..128 {
        let seq = SHM_SEQ.fetch_add(1, Ordering::Relaxed);
        // Stays within 29 bytes (`/` + 3 + 8 + 1 + 16), fitting macOS `PSHMNAMLEN` (31 with NUL).
        let name = format!("/rs-{pid:x}-{seq:x}");
        let c_name = CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid shm name"))?;
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
        #[cfg(target_vendor = "apple")]
        let raw = {
            // Apple declares `shm_open` as variadic; promote `mode_t` to `c_uint`.
            let mode: libc::c_uint = 0o600;
            // SAFETY: `c_name` is a valid NUL-terminated POSIX shm name and `mode` is promoted.
            unsafe { libc::shm_open(c_name.as_ptr(), flags, mode) }
        };
        #[cfg(not(target_vendor = "apple"))]
        let raw = {
            // SAFETY: `c_name` is a valid NUL-terminated POSIX shm name.
            unsafe { libc::shm_open(c_name.as_ptr(), flags, 0o600 as libc::mode_t) }
        };
        if raw < 0 {
            let err = last_os_error();
            if err.kind() == io::ErrorKind::AlreadyExists
                || err.kind() == io::ErrorKind::Interrupted
            {
                continue;
            }
            return Err(err);
        }
        // SAFETY: `raw >= 0` is a freshly created, uniquely owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `c_name` is valid; propagate unlink failure (dropping `fd` via RAII) so a
        // named shared-memory object is never silently left behind.
        cv_neg(unsafe { libc::shm_unlink(c_name.as_ptr()) })?;
        set_cloexec(fd.as_fd(), true)?;
        return Ok(fd);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to create unique shared-memory object",
    ))
}

/// Owned, read-only memory mapping released via `munmap(2)` on [`Drop`].
pub struct Mmap {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: `Mmap` uniquely owns a read-only virtual-memory mapping whose contents are exposed only
// through shared `&[u8]` references until `Drop`.
unsafe impl Send for Mmap {}
// SAFETY: Concurrent shared reads across threads are safe under the mapping's `# Safety` contract.
unsafe impl Sync for Mmap {}

impl Mmap {
    /// Maps `len` bytes of `fd` starting at offset `0` with `PROT_READ | MAP_SHARED`.
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] if `len == 0` or `len > isize::MAX`.
    ///
    /// # Safety
    ///
    /// The backing file must remain at least `len` bytes long and must not be mutated concurrently
    /// through another mapping, descriptor, or process while this [`Mmap`] is alive.
    #[inline]
    pub unsafe fn map(fd: BorrowedFd<'_>, len: usize) -> io::Result<Self> {
        // SAFETY: forwarded to `map_shared` under the caller's safety contract.
        unsafe { Self::map_shared(fd, 0, len) }
    }

    /// Maps `len` bytes of `fd` starting at `offset` with `PROT_READ | MAP_SHARED`.
    ///
    /// # Safety
    ///
    /// `offset` must satisfy OS page alignment, and the backing range `offset..offset + len` must
    /// remain valid and free of concurrent mutation while this [`Mmap`] is alive.
    pub unsafe fn map_shared(fd: BorrowedFd<'_>, offset: u64, len: usize) -> io::Result<Self> {
        // SAFETY: forwarded to `mmap_raw` under the caller's safety contract.
        let ptr = unsafe { mmap_raw(fd, offset, len, libc::PROT_READ, libc::MAP_SHARED) }?;
        Ok(Self { ptr, len })
    }

    /// Maps `len` bytes of `fd` starting at `offset` with `PROT_READ | MAP_PRIVATE`.
    ///
    /// # Safety
    ///
    /// `offset` must satisfy OS page alignment, and the backing range `offset..offset + len` must
    /// remain valid (never truncated) and free of concurrent mutation while this [`Mmap`] is alive.
    pub unsafe fn map_private(fd: BorrowedFd<'_>, offset: u64, len: usize) -> io::Result<Self> {
        // SAFETY: forwarded to `mmap_raw` under the caller's safety contract.
        let ptr = unsafe { mmap_raw(fd, offset, len, libc::PROT_READ, libc::MAP_PRIVATE) }?;
        Ok(Self { ptr, len })
    }

    /// Returns the mapped length in bytes (always `> 0`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the mapping length is zero (always `false` for a constructed [`Mmap`]).
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns a raw pointer to the start of the mapped region.
    #[inline]
    pub const fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    /// Returns the mapped bytes as a shared slice.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to a live mapping of `self.len` (`1..=isize::MAX`) bytes kept
        // mapped until `Drop`, and the caller's `# Safety` contract forbids concurrent writes.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Deref for Mmap {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsRef<[u8]> for Mmap {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl fmt::Debug for Mmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mmap")
            .field("ptr", &self.ptr)
            .field("len", &self.len)
            .finish()
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` (`> 0`) were returned by `libc::mmap` and are unmapped
        // exactly once here.
        let _ = unsafe { libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), self.len) };
    }
}

/// Owned, readable and writable memory mapping released via `munmap(2)` on [`Drop`].
pub struct MmapMut {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: `MmapMut` uniquely owns the mapping and enforces Rust's `&self` / `&mut self` aliasing.
unsafe impl Send for MmapMut {}
// SAFETY: `&MmapMut` permits only shared reads; mutable access requires `&mut MmapMut`.
unsafe impl Sync for MmapMut {}

impl MmapMut {
    /// Maps `len` bytes of `fd` starting at offset `0` with `PROT_READ | PROT_WRITE | MAP_SHARED`.
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] if `len == 0` or `len > isize::MAX`.
    ///
    /// # Safety
    ///
    /// The caller must guarantee exclusive access to the mapped backing range `0..len` for the
    /// entire lifetime of this [`MmapMut`]: the backing file must remain at least `len` bytes long
    /// (never truncated or shrunk), and no concurrent external reads or writes may occur through
    /// another mapping, descriptor, or process while Rust `&[u8]` or `&mut [u8]` references to it
    /// exist (or while this [`MmapMut`] is alive).
    #[inline]
    pub unsafe fn map(fd: BorrowedFd<'_>, len: usize) -> io::Result<Self> {
        // SAFETY: forwarded to `map_shared` under the caller's safety contract.
        unsafe { Self::map_shared(fd, 0, len) }
    }

    /// Maps `len` bytes of `fd` starting at `offset` with `PROT_READ | PROT_WRITE | MAP_SHARED`.
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] if `len == 0`, `len > isize::MAX`, or `offset`
    /// exceeds `off_t::MAX`.
    ///
    /// # Safety
    ///
    /// `offset` must satisfy OS page alignment, and the caller must guarantee exclusive access to
    /// the mapped backing range `offset..offset + len` for the entire lifetime of this [`MmapMut`]:
    /// the backing file must remain at least `offset + len` bytes long (never truncated or shrunk),
    /// and no concurrent external reads or writes may occur through another mapping, descriptor,
    /// or process while Rust `&[u8]` or `&mut [u8]` references to it exist (or while this
    /// [`MmapMut`] is alive).
    pub unsafe fn map_shared(fd: BorrowedFd<'_>, offset: u64, len: usize) -> io::Result<Self> {
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: forwarded to `mmap_raw` under the caller's safety contract.
        let ptr = unsafe { mmap_raw(fd, offset, len, prot, libc::MAP_SHARED) }?;
        Ok(Self { ptr, len })
    }

    /// Maps `len` bytes of `fd` starting at `offset` with `PROT_READ | PROT_WRITE | MAP_PRIVATE`
    /// (copy-on-write).
    ///
    /// # Safety
    ///
    /// `offset` must satisfy OS page alignment, and the backing range `offset..offset + len` must
    /// remain valid and free of concurrent mutation while this [`MmapMut`] is alive.
    pub unsafe fn map_private(fd: BorrowedFd<'_>, offset: u64, len: usize) -> io::Result<Self> {
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: forwarded to `mmap_raw` under the caller's safety contract.
        let ptr = unsafe { mmap_raw(fd, offset, len, prot, libc::MAP_PRIVATE) }?;
        Ok(Self { ptr, len })
    }

    /// Returns the mapped length in bytes (always `> 0`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the mapping length is zero (always `false` for a constructed [`MmapMut`]).
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns a const raw pointer to the start of the mapped region.
    #[inline]
    pub const fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    /// Returns a mutable raw pointer to the start of the mapped region.
    #[inline]
    pub const fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    /// Returns the mapped bytes as a shared slice.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to a live mapping of `self.len` (`1..=isize::MAX`) bytes kept
        // mapped until `Drop`, and `&self` ensures no active `&mut` borrow.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// Returns the mapped bytes as a mutable slice.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` points to a live writable mapping of `self.len` (`1..=isize::MAX`)
        // bytes kept mapped until `Drop`, and `&mut self` grants exclusive access.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Deref for MmapMut {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl DerefMut for MmapMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl AsRef<[u8]> for MmapMut {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsMut<[u8]> for MmapMut {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl fmt::Debug for MmapMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MmapMut")
            .field("ptr", &self.ptr)
            .field("len", &self.len)
            .finish()
    }
}

impl Drop for MmapMut {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` (`> 0`) were returned by `libc::mmap` and are unmapped
        // exactly once here.
        let _ = unsafe { libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), self.len) };
    }
}

unsafe fn mmap_raw(
    fd: BorrowedFd<'_>,
    offset: u64,
    len: usize,
    prot: libc::c_int,
    flags: libc::c_int,
) -> io::Result<NonNull<u8>> {
    if len == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mmap length must be greater than zero",
        ));
    }
    if len > isize::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mmap length exceeds isize::MAX",
        ));
    }
    let off = libc::off_t::try_from(offset).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "mmap offset exceeds off_t::MAX",
        )
    })?;
    // SAFETY: `fd` is a valid borrowed descriptor, `len` is in `1..=isize::MAX`, and the caller
    // upholds the backing-file lifetime and aliasing contract.
    let raw = unsafe { libc::mmap(ptr::null_mut(), len, prot, flags, fd.as_raw_fd(), off) };
    if raw == libc::MAP_FAILED {
        return Err(last_os_error());
    }
    let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
        // SAFETY: `mmap` succeeded (`raw != MAP_FAILED`), so `raw` owns a live `len`-byte mapping
        // that cannot be represented as a non-null Rust slice.
        let _ = unsafe { libc::munmap(raw, len) };
        return Err(io::Error::other("mmap returned null address"));
    };
    Ok(ptr)
}
