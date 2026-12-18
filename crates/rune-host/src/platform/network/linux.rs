//! Linux network reachability monitor backed by a non-blocking `AF_NETLINK` (`NETLINK_ROUTE`)
//! socket on a lightweight background thread with a `pipe2` shutdown channel, probing
//! `/proc/net/route`, `/proc/net/ipv6_route`, and `/sys/class/net/*`.

#![allow(unsafe_code)]

use std::ffi::CStr;
use std::fs::File;
use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::ptr;
use std::thread::JoinHandle;

use crate::NetworkStatus;

use super::{
    LinuxIfaceInfo, NetworkEmit, NetworkGate, classify_linux_active_path, fingerprint_active_path,
};

/// Upper bound on bytes read from any procfs or sysfs file.
const MAX_SYSFS_READ_BYTES: u64 = 64 * 1024;
/// Maximum netlink datagrams drained per `poll` wake to bound per-burst work.
const MAX_NETLINK_DRAIN: usize = 64;

fn read_capped(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_SYSFS_READ_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn read_uevent_devtype(path: &Path) -> Option<String> {
    let text = read_capped(path)?;
    for line in text.lines() {
        if let Some(val) = line.strip_prefix("DEVTYPE=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn collect_iface_addrs(iface_name: &str) -> Vec<IpAddr> {
    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from a successful `getifaddrs` call and is freed once.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }
    let mut head: *mut libc::ifaddrs = ptr::null_mut();
    // SAFETY: `head` is a valid writable out pointer for `getifaddrs`.
    if unsafe { libc::getifaddrs(&mut head) } != 0 || head.is_null() {
        return Vec::new();
    }
    let _guard = IfAddrsGuard(head);
    let target = iface_name.as_bytes();
    let mut addrs = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` walks the valid linked list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_name` is a non-null NUL-terminated interface name owned by `getifaddrs`.
        if unsafe { CStr::from_ptr(ifa.ifa_name) }.to_bytes() != target {
            continue;
        }
        // SAFETY: `ifa_addr` is a non-null `sockaddr` pointer owned by `getifaddrs`.
        match i32::from(unsafe { (*ifa.ifa_addr).sa_family }) {
            libc::AF_INET => {
                // SAFETY: `sa_family == AF_INET` selects `sockaddr_in`; `read_unaligned` avoids alignment assumptions.
                let sin = unsafe { ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
                addrs.push(IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes())));
            }
            libc::AF_INET6 => {
                // SAFETY: `sa_family == AF_INET6` selects `sockaddr_in6`; `read_unaligned` avoids alignment assumptions.
                let sin6 = unsafe { ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in6>()) };
                addrs.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
            }
            _ => {}
        }
    }
    addrs
}

fn probe_linux_network() -> (NetworkStatus, u64) {
    let routes_v4 = read_capped(Path::new("/proc/net/route")).unwrap_or_default();
    let routes_v6 = read_capped(Path::new("/proc/net/ipv6_route")).unwrap_or_default();
    let mut ifaces = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let dir = entry.path();
            let operstate = read_capped(&dir.join("operstate"))
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let carrier = read_capped(&dir.join("carrier"))
                .and_then(|s| s.trim().parse::<u8>().ok())
                .map(|v| v != 0);
            let arp_type = read_capped(&dir.join("type"))
                .and_then(|s| s.trim().parse::<u32>().ok());
            let has_wireless = dir.join("wireless").exists() || dir.join("phy80211").exists();
            let devtype = read_uevent_devtype(&dir.join("uevent"));
            let has_device = dir.join("device").exists();
            ifaces.push(LinuxIfaceInfo {
                name,
                operstate,
                carrier,
                arp_type,
                has_wireless,
                devtype,
                has_device,
            });
        }
    }
    let (status, active_iface, gateways) =
        classify_linux_active_path(&routes_v4, &routes_v6, &ifaces);
    if !status.is_online() {
        return (status, 0);
    }
    let Some(iface) = active_iface else {
        return (status, 0);
    };
    let addrs = collect_iface_addrs(&iface);
    let gw_refs: Vec<&[u8]> = gateways.iter().map(String::as_bytes).collect();
    let fp = fingerprint_active_path(iface.as_bytes(), &gw_refs, &addrs);
    (status, fp)
}

#[doc(hidden)] pub struct OwnedFd(libc::c_int);

impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: `self.0` is an open file descriptor exclusively owned by `OwnedFd`.
            let rc = unsafe { libc::close(self.0) };
            debug_assert!(rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR));
        }
    }
}

fn open_netlink_route_socket() -> Option<OwnedFd> {
    // SAFETY: Creates a non-blocking, close-on-exec `NETLINK_ROUTE` raw socket.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return None;
    }
    let sock = OwnedFd(fd);
    // SAFETY: `libc::sockaddr_nl` is a plain-old-data C struct valid when zero-initialized.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = 0;
    addr.nl_groups = (libc::RTMGRP_LINK
        | libc::RTMGRP_IPV4_ROUTE
        | libc::RTMGRP_IPV6_ROUTE
        | libc::RTMGRP_IPV4_IFADDR
        | libc::RTMGRP_IPV6_IFADDR) as u32;
    // SAFETY: `addr` is a properly initialized `sockaddr_nl` and `sock.0` is our open netlink fd.
    let rc = unsafe {
        libc::bind(
            sock.0,
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return None;
    }
    Some(sock)
}

fn open_shutdown_pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid writable `[c_int; 2]` for `pipe2`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } < 0 {
        return None;
    }
    Some((OwnedFd(fds[0]), OwnedFd(fds[1])))
}

fn drain_netlink(fd: libc::c_int) {
    let mut buf = [0u8; 4096];
    for _ in 0..MAX_NETLINK_DRAIN {
        // SAFETY: `fd` is our open non-blocking netlink socket and `buf` is a writable buffer.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
        if n <= 0 {
            let err = std::io::Error::last_os_error().raw_os_error();
            if n < 0 && err == Some(libc::EINTR) {
                continue;
            }
            break;
        }
    }
}

fn watch_loop(netlink: OwnedFd, shutdown_read: OwnedFd, emit: NetworkEmit) {
    let mut gate = NetworkGate::new();
    let (initial_status, initial_fp) = probe_linux_network();
    if let Some(initial) = gate.observe_path(initial_status, initial_fp) {
        emit(initial);
    }

    let mut pfds = [
        libc::pollfd {
            fd: netlink.0,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: shutdown_read.0,
            events: libc::POLLIN,
            revents: 0,
        },
    ];

    loop {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: `pfds` holds two valid open file descriptors for the duration of `poll`.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if pfds[1].revents != 0 {
            break;
        }
        if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
        if pfds[0].revents & libc::POLLIN != 0 {
            drain_netlink(netlink.0);
            let (next_status, next_fp) = probe_linux_network();
            if let Some(changed) = gate.observe_path(next_status, next_fp) {
                emit(changed);
            }
        }
    }
}

/// Active Linux `NETLINK_ROUTE` network monitor. Signals the shutdown pipe and joins the worker
/// thread cleanly on `Drop`.
#[doc(hidden)] pub struct LinuxNetworkWatch {
    shutdown_write: Option<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl LinuxNetworkWatch {
    #[doc(hidden)] pub fn new(emit: NetworkEmit) -> Option<Self> {
        let netlink = open_netlink_route_socket()?;
        let (shutdown_read, shutdown_write) = open_shutdown_pipe()?;
        let thread = std::thread::Builder::new()
            .name("rune-net-watch".into())
            .spawn(move || watch_loop(netlink, shutdown_read, emit))
            .ok()?;
        Some(Self {
            shutdown_write: Some(shutdown_write),
            thread: Some(thread),
        })
    }
}

impl Drop for LinuxNetworkWatch {
    fn drop(&mut self) {
        if let Some(write_fd) = self.shutdown_write.take() {
            let byte = 1u8;
            // SAFETY: `write_fd.0` is an open non-blocking pipe write end; writing 1 byte wakes
            // `poll` immediately, and dropping `write_fd` closes the write end (EOF).
            _ = unsafe { libc::write(write_fd.0, (&raw const byte).cast(), 1) };
            drop(write_fd);
        }
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("rune: Linux network watcher thread panicked");
            }
        }
    }
}
