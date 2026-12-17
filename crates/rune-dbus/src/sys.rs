//! Isolated OS syscall leaf for desktop-Unix D-Bus transport (`SCM_RIGHTS`, non-blocking
//! `AF_UNIX` connect with deadline, `poll(2)`, `eventfd`/`pipe` wakeups, and `geteuid(2)`).
//!
//! This is the sole module in `rune-dbus` permitted to contain `unsafe` code.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use rune_core::time::{Instant, now};

use crate::error::{Error, Result};

/// Maximum `SCM_RIGHTS` file descriptors transferred in a single `sendmsg`/`recvmsg` call.
pub(crate) const MAX_MSG_FDS: usize = 64;

pub(crate) const POLLIN: i16 = libc::POLLIN;
pub(crate) const POLLOUT: i16 = libc::POLLOUT;
pub(crate) const POLLERR: i16 = libc::POLLERR;
pub(crate) const POLLHUP: i16 = libc::POLLHUP;

#[derive(Clone, Copy, Debug)]
pub(crate) struct PollEntry {
    pub(crate) fd: RawFd,
    pub(crate) events: i16,
    pub(crate) revents: i16,
}

pub(crate) fn geteuid() -> u32 {
    // SAFETY: `geteuid(2)` takes no arguments, reads process credentials, and cannot fail.
    unsafe { libc::geteuid() }
}

/// Converts an optional monotonic `deadline` into a `poll(2)` timeout in milliseconds
/// (`-1` when `None`), returning [`Error::TimedOut`] once `deadline` has elapsed.
pub(crate) fn remaining_poll_ms(deadline: Option<Instant>) -> Result<i32> {
    let Some(deadline) = deadline else {
        return Ok(-1);
    };
    let cur = now();
    if cur >= deadline {
        return Err(Error::TimedOut);
    }
    let ms = deadline
        .saturating_duration_since(cur)
        .as_millis()
        .clamp(1, i32::MAX as u128) as i32;
    Ok(ms)
}

/// Opens a non-blocking, close-on-exec `AF_UNIX` stream socket connected to filesystem `path`,
/// waiting up to optional `deadline` via `poll(POLLOUT)` + `SO_ERROR`.
pub(crate) fn connect_unix_path(path: &str, deadline: Option<Instant>) -> Result<UnixStream> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(Error::Protocol(format!("invalid unix socket path: {path:?}")));
    }
    // SAFETY: `sockaddr_un` is a plain C struct; zero-initialization is valid.
    let mut addr: libc::sockaddr_un = unsafe { core::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if bytes.len() >= addr.sun_path.len() {
        return Err(Error::Protocol(format!("unix socket path too long: {path:?}")));
    }
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes.iter()) {
        *dst = src as libc::c_char;
    }
    let addr_len = (core::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1)
        as libc::socklen_t;
    connect_sockaddr_un(&addr, addr_len, deadline)
}

/// Opens a non-blocking, close-on-exec `AF_UNIX` stream socket connected to Linux abstract `name`,
/// waiting up to optional `deadline` via `poll(POLLOUT)` + `SO_ERROR`.
#[cfg(target_os = "linux")]
pub(crate) fn connect_unix_abstract(name: &[u8], deadline: Option<Instant>) -> Result<UnixStream> {
    // SAFETY: `sockaddr_un` is a plain C struct; zero-initialization is valid.
    let mut addr: libc::sockaddr_un = unsafe { core::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if name.len() + 1 > addr.sun_path.len() {
        return Err(Error::Protocol("Linux abstract unix socket name too long".into()));
    }
    addr.sun_path[0] = 0;
    for (dst, &src) in addr.sun_path[1..].iter_mut().zip(name.iter()) {
        *dst = src as libc::c_char;
    }
    let addr_len = (core::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + name.len())
        as libc::socklen_t;
    connect_sockaddr_un(&addr, addr_len, deadline)
}

fn connect_sockaddr_un(
    addr: &libc::sockaddr_un,
    addr_len: libc::socklen_t,
    deadline: Option<Instant>,
) -> Result<UnixStream> {
    // SAFETY: `socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0)` allocates a fresh
    // non-blocking close-on-exec socket descriptor.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if raw < 0 {
        return Err(Error::Io(io::Error::last_os_error()));
    }
    // SAFETY: `raw >= 0` is a newly created, uniquely owned descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let mut in_progress = false;
    loop {
        // SAFETY: `fd` is a valid socket and `addr` points to an initialized `sockaddr_un` of size `addr_len`.
        let rc = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&raw const *addr).cast::<libc::sockaddr>(),
                addr_len,
            )
        };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if err.raw_os_error() == Some(libc::EINPROGRESS)
            || err.kind() == io::ErrorKind::WouldBlock
        {
            in_progress = true;
            break;
        }
        return Err(Error::Io(err));
    }

    if in_progress {
        loop {
            let ms = remaining_poll_ms(deadline)?;
            let mut entry = [PollEntry { fd: fd.as_raw_fd(), events: POLLOUT, revents: 0 }];
            match poll_fds(&mut entry, ms) {
                Ok(0) => return Err(Error::TimedOut),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::Io(e)),
            }
        }
        let mut so_err: libc::c_int = 0;
        let mut opt_len = core::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `so_err` and `opt_len` are valid stack pointers for `SOL_SOCKET`/`SO_ERROR`.
        let rc = unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut so_err).cast::<libc::c_void>(),
                &raw mut opt_len,
            )
        };
        if rc < 0 {
            return Err(Error::Io(io::Error::last_os_error()));
        }
        if so_err != 0 {
            return Err(Error::Io(io::Error::from_raw_os_error(so_err)));
        }
    }

    Ok(UnixStream::from(fd))
}

pub(crate) fn send_with_fds(
    sock: BorrowedFd<'_>,
    bytes: &[u8],
    fds: &[BorrowedFd<'_>],
) -> io::Result<usize> {
    if fds.len() > MAX_MSG_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many FDs in D-Bus message",
        ));
    }
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast::<libc::c_void>(),
        iov_len: bytes.len(),
    };
    let mut raw_fds = [0 as RawFd; MAX_MSG_FDS];
    for (dst, src) in raw_fds.iter_mut().zip(fds.iter()) {
        *dst = src.as_raw_fd();
    }
    let payload_bytes = fds.len() * core::mem::size_of::<RawFd>();
    // SAFETY: `CMSG_SPACE` is a pure size calculation on `MAX_MSG_FDS * size_of::<RawFd>()`.
    let cmsg_cap =
        unsafe { libc::CMSG_SPACE((MAX_MSG_FDS * core::mem::size_of::<RawFd>()) as u32) } as usize;
    debug_assert!(cmsg_cap <= 512);
    let mut cmsg_buf = [0u64; 64]; // 512 bytes, 8-byte aligned for `cmsghdr`

    // SAFETY: `libc::msghdr` is a plain C struct; zero-initialization is valid on all Unixes.
    let mut msg: libc::msghdr = unsafe { core::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;

    if !fds.is_empty() {
        // SAFETY: `payload_bytes <= MAX_MSG_FDS * 4 <= 256`, well within `cmsg_buf` (512 bytes).
        let space = unsafe { libc::CMSG_SPACE(payload_bytes as u32) };
        msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = space as _;
        // SAFETY: `msg` points to the zeroed, 8-byte-aligned `cmsg_buf` of capacity `>= space`.
        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&raw const msg) };
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        // SAFETY: `cmsg` points within `cmsg_buf`, and `CMSG_DATA(cmsg)` has `payload_bytes` space.
        unsafe {
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(payload_bytes as u32) as _;
            core::ptr::copy_nonoverlapping(
                raw_fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                payload_bytes,
            );
        }
    }

    loop {
        // SAFETY: `sock` is a valid open `AF_UNIX` descriptor and `msg` points to live stack memory.
        let n = unsafe { libc::sendmsg(sock.as_raw_fd(), &raw const msg, libc::MSG_NOSIGNAL) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

pub(crate) fn recv_with_fds(
    sock: BorrowedFd<'_>,
    buf: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };
    let mut cmsg_buf = [0u64; 64]; // 512 bytes, 8-byte aligned
    // SAFETY: `CMSG_SPACE` is pure arithmetic; `64 * 4 = 256` fits within 512 bytes.
    let space = unsafe { libc::CMSG_SPACE((MAX_MSG_FDS * core::mem::size_of::<RawFd>()) as u32) };

    // SAFETY: `libc::msghdr` is a plain C struct; zero-initialization is valid.
    let mut msg: libc::msghdr = unsafe { core::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = space as _;

    let n = loop {
        // SAFETY: `MSG_CMSG_CLOEXEC` atomically marks every received FD `FD_CLOEXEC`.
        let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &raw mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    };

    let start_fds = fds_out.len();
    // SAFETY: kernel wrote `msg_controllen` bytes into `cmsg_buf`.
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&raw const msg) };
    while !cmsg.is_null() {
        // SAFETY: `cmsg` is validated by `CMSG_FIRSTHDR` / `CMSG_NXTHDR`.
        let hdr = unsafe { &*cmsg };
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            // SAFETY: `CMSG_LEN(0)` computes the fixed header offset before `CMSG_DATA`.
            let base_len = unsafe { libc::CMSG_LEN(0) } as usize;
            let data_bytes = (hdr.cmsg_len as usize).saturating_sub(base_len);
            let count = data_bytes / core::mem::size_of::<RawFd>();
            // SAFETY: `CMSG_DATA(cmsg)` points to `count` packed `RawFd` values inside `cmsg_buf`.
            let data_ptr = unsafe { libc::CMSG_DATA(cmsg) }.cast::<RawFd>();
            for i in 0..count {
                // SAFETY: `read_unaligned` handles arbitrary `CMSG_DATA` alignment; each FD was
                // freshly installed into our process descriptor table by `recvmsg`.
                let raw = unsafe { core::ptr::read_unaligned(data_ptr.add(i)) };
                if raw >= 0 {
                    // SAFETY: `raw` is a newly received, uniquely owned descriptor.
                    fds_out.push(unsafe { OwnedFd::from_raw_fd(raw) });
                }
            }
        }
        // SAFETY: advances to the next ancillary control message inside `msg`.
        cmsg = unsafe { libc::CMSG_NXTHDR(&raw const msg, cmsg) };
    }

    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
        fds_out.truncate(start_fds);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SCM_RIGHTS control buffer truncated",
        ));
    }
    Ok(n)
}

pub(crate) fn poll_fds(entries: &mut [PollEntry], timeout_ms: i32) -> io::Result<usize> {
    if entries.len() <= 8 {
        let mut stack = [libc::pollfd { fd: -1, events: 0, revents: 0 }; 8];
        for (dst, src) in stack.iter_mut().zip(entries.iter()) {
            dst.fd = src.fd;
            dst.events = src.events;
            dst.revents = 0;
        }
        // SAFETY: `stack` has `entries.len()` initialized `libc::pollfd` structs.
        let rc = unsafe { libc::poll(stack.as_mut_ptr(), entries.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        for (dst, src) in entries.iter_mut().zip(stack.iter()) {
            dst.revents = src.revents;
        }
        Ok(rc as usize)
    } else {
        let mut heap: Vec<libc::pollfd> = entries
            .iter()
            .map(|e| libc::pollfd { fd: e.fd, events: e.events, revents: 0 })
            .collect();
        // SAFETY: `heap` has `heap.len()` valid `libc::pollfd` structs.
        let rc = unsafe { libc::poll(heap.as_mut_ptr(), heap.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        for (dst, src) in entries.iter_mut().zip(heap.iter()) {
            dst.revents = src.revents;
        }
        Ok(rc as usize)
    }
}

/// Non-blocking, close-on-exec wakeup descriptor backed by `eventfd` on Linux and `pipe` on BSD.
#[derive(Debug)]
pub(crate) struct WakeupFd {
    #[cfg(target_os = "linux")]
    fd: OwnedFd,
    #[cfg(not(target_os = "linux"))]
    read_fd: OwnedFd,
    #[cfg(not(target_os = "linux"))]
    write_fd: OwnedFd,
}

impl WakeupFd {
    #[cfg(target_os = "linux")]
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: `eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK)` allocates a fresh kernel descriptor.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw >= 0` is a newly created, uniquely owned descriptor.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(raw) } })
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn new() -> io::Result<Self> {
        let mut fds = [0 as RawFd; 2];
        // SAFETY: `fds` is a valid 2-int array; `pipe` initializes both ends on success.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both descriptors are newly created by `pipe(2)`.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: both descriptors are newly created by `pipe(2)`.
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
            // SAFETY: valid owned pipe descriptors; setting `FD_CLOEXEC` and `O_NONBLOCK`.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: valid owned pipe descriptor; reading current file status flags.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: valid owned pipe descriptor; enabling `O_NONBLOCK`.
            if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { read_fd, write_fd })
    }

    pub(crate) fn as_fd(&self) -> BorrowedFd<'_> {
        #[cfg(target_os = "linux")]
        {
            self.fd.as_fd()
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.read_fd.as_fd()
        }
    }

    pub(crate) fn wake(&self) {
        #[cfg(target_os = "linux")]
        {
            let val = 1u64.to_ne_bytes();
            loop {
                // SAFETY: writing 8 bytes to a non-blocking `eventfd`; `EAGAIN` means already signaled.
                let rc = unsafe {
                    libc::write(self.fd.as_raw_fd(), val.as_ptr().cast::<libc::c_void>(), val.len())
                };
                if rc >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let byte = [1u8];
            loop {
                // SAFETY: writing 1 byte to a non-blocking pipe; `EAGAIN` means already non-empty.
                let rc = unsafe {
                    libc::write(
                        self.write_fd.as_raw_fd(),
                        byte.as_ptr().cast::<libc::c_void>(),
                        1,
                    )
                };
                if rc >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }

    pub(crate) fn clear(&self) {
        #[cfg(target_os = "linux")]
        {
            let mut buf = [0u8; 8];
            loop {
                // SAFETY: reading 8 bytes drains the non-blocking `eventfd` counter to zero.
                let rc = unsafe {
                    libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast::<libc::c_void>(), buf.len())
                };
                if rc > 0 {
                    continue;
                }
                if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut buf = [0u8; 64];
            loop {
                // SAFETY: draining pending wakeup bytes from the non-blocking read end of pipe.
                let rc = unsafe {
                    libc::read(
                        self.read_fd.as_raw_fd(),
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        buf.len(),
                    )
                };
                if rc > 0 {
                    continue;
                }
                if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
    }
}