//! Unix domain socket pairs and `SCM_RIGHTS` file descriptor passing.

#![allow(unsafe_code)]

use core::mem::{size_of, zeroed};
use core::ptr;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

use crate::err::{cv_eintr, cv_neg};

/// Maximum number of `SCM_RIGHTS` file descriptors sent or received in a single message.
pub const MAX_MSG_FDS: usize = 64;

/// Inline control-message buffer size in bytes (`cmsghdr` + `64 * 4` bytes + alignment <= 512).
const CMSG_BUF_BYTES: usize = 512;

const _: () = assert!(MAX_MSG_FDS * size_of::<RawFd>() <= u32::MAX as usize);

/// Linux `SOL_SOCKET` ancillary type carrying a single `pidfd` (`include/linux/socket.h`, Linux
/// 6.5+). Not exposed by `libc` 0.2.191; value `0x04` across all Linux architectures.
#[cfg(any(target_os = "linux", target_os = "android"))]
const SCM_PIDFD: libc::c_int = 0x04;

#[cfg(not(target_vendor = "apple"))]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(target_vendor = "apple")]
const SEND_FLAGS: libc::c_int = 0;

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "illumos",
    target_os = "hurd",
))]
const RECV_FLAGS: libc::c_int = libc::MSG_CMSG_CLOEXEC;
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "illumos",
    target_os = "hurd",
)))]
const RECV_FLAGS: libc::c_int = 0;

/// `cmsghdr`-aligned stack buffer for `sendmsg(2)` / `recvmsg(2)` ancillary control data.
#[repr(C)]
struct CmsgBuf {
    _align: [libc::cmsghdr; 0],
    bytes: [u8; CMSG_BUF_BYTES],
}

impl CmsgBuf {
    const fn zeroed() -> Self {
        Self {
            _align: [],
            bytes: [0u8; CMSG_BUF_BYTES],
        }
    }
}

/// Creates a connected pair of close-on-exec `AF_UNIX` `SOCK_STREAM` sockets.
///
/// Uses `SOCK_CLOEXEC` atomically where supported, and falls back to `fcntl(F_SETFD, FD_CLOEXEC)`
/// (plus `SO_NOSIGPIPE` on Apple targets) otherwise.
pub fn socketpair_cloexec() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds: [libc::c_int; 2] = [-1, -1];
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "hurd",
    ))]
    {
        let sock_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
        // SAFETY: `fds` is a valid 2-element output buffer for `socketpair(2)`.
        cv_neg(unsafe { libc::socketpair(libc::AF_UNIX, sock_type, 0, fds.as_mut_ptr()) })?;
        // SAFETY: `socketpair(2)` succeeded and returned two uniquely owned descriptors.
        let a = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: `socketpair(2)` succeeded and returned two uniquely owned descriptors.
        let b = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        Ok((a, b))
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "hurd",
    )))]
    {
        use std::os::fd::AsFd;

        use crate::fd::set_cloexec;

        // SAFETY: `fds` is a valid 2-element output buffer for `socketpair(2)`.
        cv_neg(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) })?;
        // SAFETY: `socketpair(2)` succeeded and returned two uniquely owned descriptors.
        let a = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: `socketpair(2)` succeeded and returned two uniquely owned descriptors.
        let b = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_cloexec(a.as_fd(), true)?;
        set_cloexec(b.as_fd(), true)?;
        #[cfg(target_vendor = "apple")]
        {
            set_so_nosigpipe(a.as_fd())?;
            set_so_nosigpipe(b.as_fd())?;
        }
        Ok((a, b))
    }
}

#[cfg(target_vendor = "apple")]
fn set_so_nosigpipe(sock: BorrowedFd<'_>) -> io::Result<()> {
    let one: libc::c_int = 1;
    let len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `sock` is a valid socket descriptor and `one` holds `len` readable bytes.
    cv_neg(unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const one).cast::<libc::c_void>(),
            len,
        )
    })?;
    Ok(())
}

/// Sends `bytes` along with up to [`MAX_MSG_FDS`] file descriptors as `SCM_RIGHTS` ancillary data
/// over an `AF_UNIX` socket, retrying on `EINTR`.
///
/// On POSIX `SOCK_STREAM` sockets, callers should pass at least one byte in `bytes` whenever `fds`
/// is non-empty so the kernel delivers the ancillary message.
pub fn send_with_fds(
    sock: BorrowedFd<'_>,
    bytes: &[u8],
    fds: &[BorrowedFd<'_>],
) -> io::Result<usize> {
    if fds.len() > MAX_MSG_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many file descriptors for SCM_RIGHTS",
        ));
    }

    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast::<libc::c_void>(),
        iov_len: bytes.len(),
    };
    let mut raw_fds: [RawFd; MAX_MSG_FDS] = [0; MAX_MSG_FDS];
    for (dst, src) in raw_fds.iter_mut().zip(fds.iter()) {
        *dst = src.as_raw_fd();
    }
    let mut cmsg_buf = CmsgBuf::zeroed();

    // SAFETY: `libc::msghdr` is a plain C struct; all-zero initialization is valid on Unix.
    let mut msg: libc::msghdr = unsafe { zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;

    if !fds.is_empty() {
        let payload_bytes = fds.len() * size_of::<RawFd>();
        let payload_u32 = payload_bytes as u32;
        // SAFETY: `CMSG_SPACE` performs pure size arithmetic on `payload_u32`.
        let space = unsafe { libc::CMSG_SPACE(payload_u32) };
        if (space as usize) > CMSG_BUF_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SCM_RIGHTS control buffer exceeds inline capacity",
            ));
        }
        msg.msg_control = cmsg_buf.bytes.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = space as _;
        // SAFETY: `msg` points to the zeroed, `cmsghdr`-aligned `cmsg_buf` of size `>= space`.
        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&raw const msg) };
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        // SAFETY: `cmsg` lies within `cmsg_buf` and `CMSG_DATA(cmsg)` has `payload_bytes` room.
        unsafe {
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(payload_u32) as _;
            ptr::copy_nonoverlapping(
                raw_fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                payload_bytes,
            );
        }
    }


    let sent = cv_eintr(|| {
        // SAFETY: `sock` is a valid borrowed descriptor and `msg` points to live stack storage.
        cv_neg(unsafe { libc::sendmsg(sock.as_raw_fd(), &raw const msg, SEND_FLAGS) })
    })?;
    Ok(sent as usize)
}

/// Receives bytes into `buf` and appends any `SCM_RIGHTS` descriptors to `fds_out`, retrying on
/// `EINTR`.
///
/// Marks every received descriptor `FD_CLOEXEC` (atomically via `MSG_CMSG_CLOEXEC` where
/// supported, and via `fcntl(F_SETFD, FD_CLOEXEC)` otherwise). On Linux and Android, any
/// unsolicited `SCM_PIDFD` descriptor installed by the kernel is closed immediately so it cannot
/// leak. If the kernel sets `MSG_CTRUNC`, all descriptors received during this call are closed and
/// [`io::ErrorKind::InvalidData`] is returned.
pub fn recv_with_fds(
    sock: BorrowedFd<'_>,
    buf: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };
    let mut cmsg_buf = CmsgBuf::zeroed();
    let max_payload = (MAX_MSG_FDS * size_of::<RawFd>()) as u32;
    // SAFETY: `CMSG_SPACE` performs pure size arithmetic on `max_payload`.
    let space = unsafe { libc::CMSG_SPACE(max_payload) };
    if (space as usize) > CMSG_BUF_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SCM_RIGHTS control buffer exceeds inline capacity",
        ));
    }

    // SAFETY: `libc::msghdr` is a plain C struct; all-zero initialization is valid on Unix.
    let mut msg: libc::msghdr = unsafe { zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.bytes.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = space as _;


    let received = cv_eintr(|| {
        // SAFETY: `sock` is a valid borrowed descriptor and `msg` points to live writable storage.
        cv_neg(unsafe { libc::recvmsg(sock.as_raw_fd(), &raw mut msg, RECV_FLAGS) })
    })?;

    let start_fds = fds_out.len();
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "hurd",
    )))]
    let mut cloexec_err: Option<io::Error> = None;

    let buf_base = cmsg_buf.bytes.as_ptr().addr();
    #[allow(clippy::unnecessary_cast)]
    let control_len = (msg.msg_controllen as usize).min(space as usize);

    // SAFETY: `recvmsg` succeeded and populated `msg.msg_controllen` bytes in `cmsg_buf`.
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&raw const msg) };
    while !cmsg.is_null() {
        // SAFETY: `cmsg` is validated non-null and in-bounds by `CMSG_FIRSTHDR` / `CMSG_NXTHDR`.
        let (level, ty, raw_cmsg_len) =
            unsafe { ((*cmsg).cmsg_level, (*cmsg).cmsg_type, (*cmsg).cmsg_len) };
        #[allow(clippy::unnecessary_cast)]
        let cmsg_len = raw_cmsg_len as usize;
        if level == libc::SOL_SOCKET {
            // SAFETY: `CMSG_LEN(0)` performs pure header-size arithmetic.
            let base_len = unsafe { libc::CMSG_LEN(0) } as usize;
            let cmsg_off = cmsg.cast::<u8>().addr().saturating_sub(buf_base);
            let avail = control_len.saturating_sub(cmsg_off);
            let data_bytes = cmsg_len.min(avail).saturating_sub(base_len);
            if ty == libc::SCM_RIGHTS {
                let count = data_bytes / size_of::<RawFd>();
                // SAFETY: `CMSG_DATA(cmsg)` points to `count` packed `RawFd` values within
                // `cmsg_buf`.
                let data_ptr = unsafe { libc::CMSG_DATA(cmsg) }.cast::<RawFd>();
                for i in 0..count {
                    // SAFETY: `i < count` stays inside `cmsg_buf` and `read_unaligned` handles
                    // alignment.
                    let raw = unsafe { ptr::read_unaligned(data_ptr.add(i)) };
                    if raw >= 0 {
                        // SAFETY: `raw` is a freshly installed, uniquely owned descriptor.
                        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
                        #[cfg(not(any(
                            target_os = "linux",
                            target_os = "android",
                            target_os = "freebsd",
                            target_os = "openbsd",
                            target_os = "netbsd",
                            target_os = "dragonfly",
                            target_os = "illumos",
                            target_os = "hurd",
                        )))]
                        if cloexec_err.is_none() {
                            use std::os::fd::AsFd;

                            if let Err(err) = crate::fd::set_cloexec(owned.as_fd(), true) {
                                cloexec_err = Some(err);
                            }
                        }
                        fds_out.push(owned);
                    }
                }
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if ty == SCM_PIDFD && data_bytes >= size_of::<RawFd>() {
                // SAFETY: `CMSG_DATA(cmsg)` holds a `RawFd` pidfd within `cmsg_buf`.
                let raw = unsafe { ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>()) };
                if raw >= 0 {
                    // SAFETY: `raw` is a newly installed pidfd that this API does not return;
                    // close it immediately to prevent descriptor leaks (including on `MSG_CTRUNC`).
                    drop(unsafe { OwnedFd::from_raw_fd(raw) });
                }
            }
        }
        // SAFETY: advances to the next ancillary header inside `msg` (or returns null).
        cmsg = unsafe { libc::CMSG_NXTHDR(&raw const msg, cmsg) };
    }

    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
        fds_out.truncate(start_fds);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SCM_RIGHTS control buffer truncated",
        ));
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "hurd",
    )))]
    if let Some(err) = cloexec_err {
        fds_out.truncate(start_fds);
        return Err(err);
    }

    Ok(received as usize)
}
