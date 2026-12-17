//! Minimal Unix OS syscall and dynamic-loading wrappers over `libc`.
//!
//! Provides thin RAII wrappers for `errno` conversion, file descriptors, `poll(2)`, anonymous
//! shared memory and `mmap(2)`, Unix domain socket pairs with `SCM_RIGHTS` descriptor passing,
//! and `dlopen(3)` / `dlsym(3)`.
//!
//! On non-Unix targets (such as Windows) and `wasm` targets this crate compiles to an empty
//! `#![no_std]` crate with zero dependencies.

#![cfg_attr(not(all(unix, not(target_family = "wasm"))), no_std)]

#[cfg(all(unix, not(target_family = "wasm")))]
pub mod dl;
#[cfg(all(unix, not(target_family = "wasm")))]
pub mod err;
#[cfg(all(unix, not(target_family = "wasm")))]
pub mod fd;
#[cfg(all(unix, not(target_family = "wasm")))]
pub mod poll;
#[cfg(all(unix, not(target_family = "wasm")))]
pub mod shm;
#[cfg(all(unix, not(target_family = "wasm")))]
pub mod socket;

#[cfg(all(unix, not(target_family = "wasm")))]
pub use dl::Library;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use dl::Symbol;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use err::IsNeg;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use err::cv_eintr;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use err::cv_neg;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use err::last_os_error;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::BorrowedFd;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::OwnedFd;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::RawFd;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::SeekFrom;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::dup_cloexec;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::dup_cloexec_above;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::ftruncate;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::is_cloexec;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::is_nonblocking;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::lseek;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::pipe_cloexec;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::pipe_cloexec_nonblock;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::read;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::set_cloexec;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::set_nonblocking;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use fd::write;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use poll::PollFd;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use poll::PollFlags;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use poll::poll;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use poll::poll_retry;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use shm::Mmap;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use shm::MmapMut;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use shm::create_shm_file;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use shm::create_shm_file_sized;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use socket::MAX_MSG_FDS;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use socket::recv_with_fds;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use socket::send_with_fds;
#[cfg(all(unix, not(target_family = "wasm")))]
pub use socket::socketpair_cloexec;
