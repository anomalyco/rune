//! Stack-frame transfer and shared concrete futures for `#[rune::split]` boundaries.
//!
//! Kept private to `crate::split` and re-exported as `#[doc(hidden)]` items from [`super::loader`]
//! so macro-generated wrappers keep their existing paths while [`super::loader`] stays free of
//! `unsafe`.

use core::ffi::c_void;
use core::future::Future;
use core::hint::black_box;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::ptr;
use core::task::{Context, Poll, ready};

use super::error::SplitError;
use super::loader::EnsureLoaded;

/// Stack-allocated transfer frame for multi-argument `#[rune::split]` calls.
#[doc(hidden)]
#[repr(C)]
pub struct __SyncSplitFrame<A, T> {
    /// Initialized by the caller right before `entry` runs; moved out once by `entry`.
    pub args: MaybeUninit<A>,
    /// Left uninitialized by the caller; initialized by `entry` before returning.
    pub out: MaybeUninit<T>,
}

/// Type-erased pinned heap future returned across an async `#[rune::split]` boundary.
#[doc(hidden)]
pub type __BoxedSplitFuture<T> = Pin<Box<dyn Future<Output = T> + 'static>>;

type SplitEntry = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

#[inline(never)]
fn poll_sync_entry(
    load: &mut EnsureLoaded,
    entry: &mut Option<SplitEntry>,
    cx: &mut Context<'_>,
) -> Poll<Result<SplitEntry, SplitError>> {
    match ready!(Pin::new(load).poll(cx)) {
        Err(err) => {
            *entry = None;
            Poll::Ready(Err(err))
        }
        Ok(()) => match entry.take() {
            Some(entry) => Poll::Ready(Ok(entry)),
            None => panic!("split future polled after completion"),
        },
    }
}

/// Concrete future returned by [`__call_sync_split`]; size and alignment do not depend on `T`.
#[doc(hidden)]
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct __SyncSplitFuture<T> {
    load: EnsureLoaded,
    entry: Option<SplitEntry>,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Future for __SyncSplitFuture<T> {
    type Output = Result<T, SplitError>;

    #[allow(unsafe_code)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let entry = match ready!(poll_sync_entry(&mut this.load, &mut this.entry, cx)) {
            Ok(entry) => black_box(entry),
            Err(err) => return Poll::Ready(Err(err)),
        };
        let mut out = MaybeUninit::<T>::uninit();
        // SAFETY: load succeeded, `out` is aligned and exclusively writable for `T` (including
        // ZSTs), and `entry` is taken once and promised to initialize `out` without unwinding.
        unsafe {
            entry(out.as_mut_ptr().cast::<c_void>());
            Poll::Ready(Ok(out.assume_init()))
        }
    }
}

/// Concrete future returned by [`__call_sync_split_args`]; owns unpinned `args` until load settles.
#[doc(hidden)]
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct __SyncSplitArgsFuture<A, T> {
    load: EnsureLoaded,
    entry: Option<SplitEntry>,
    args: Option<A>,
    _marker: PhantomData<fn() -> T>,
}

// `args` is moved out by value on poll and never structurally pinned, matching `core::future::Ready`.
impl<A, T> Unpin for __SyncSplitArgsFuture<A, T> {}

impl<A, T> Future for __SyncSplitArgsFuture<A, T> {
    type Output = Result<T, SplitError>;

    #[allow(unsafe_code)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let entry = match ready!(poll_sync_entry(&mut this.load, &mut this.entry, cx)) {
            Ok(entry) => black_box(entry),
            Err(err) => {
                this.args = None;
                return Poll::Ready(Err(err));
            }
        };
        let Some(args) = this.args.take() else {
            panic!("sync split args future polled after completion");
        };
        let mut frame = __SyncSplitFrame::<A, T> {
            args: MaybeUninit::new(args),
            out: MaybeUninit::uninit(),
        };
        // SAFETY: load succeeded, `frame` is aligned and exclusively writable with initialized
        // `args`, and `entry` is taken once and consumes `args` then writes `out` without unwinding.
        unsafe {
            entry(ptr::from_mut(&mut frame).cast::<c_void>());
            Poll::Ready(Ok(frame.out.assume_init()))
        }
    }
}

enum AsyncSplitState<T> {
    Waiting {
        load: EnsureLoaded,
        entry: Option<SplitEntry>,
    },
    Running(__BoxedSplitFuture<T>),
    Done,
}

/// Concrete future returned by [`__call_async_split`]; size and alignment do not depend on `T`.
#[doc(hidden)]
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct __AsyncSplitFuture<T> {
    state: AsyncSplitState<T>,
}

impl<T> Future for __AsyncSplitFuture<T> {
    type Output = Result<T, SplitError>;

    #[allow(unsafe_code)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                AsyncSplitState::Waiting { load, entry } => {
                    let polled = ready!(poll_sync_entry(load, entry, cx));
                    this.state = AsyncSplitState::Done;
                    let entry = match polled {
                        Ok(entry) => black_box(entry),
                        Err(err) => return Poll::Ready(Err(err)),
                    };
                    let mut out = MaybeUninit::<__BoxedSplitFuture<T>>::uninit();
                    // SAFETY: load succeeded, `out` is aligned and exclusively writable for
                    // `__BoxedSplitFuture<T>`, and `entry` is taken once after moving `state` to
                    // `Done` and promised to initialize `out` without unwinding.
                    let fut = unsafe {
                        entry(ptr::from_mut(&mut out).cast::<c_void>());
                        out.assume_init()
                    };
                    this.state = AsyncSplitState::Running(fut);
                }
                AsyncSplitState::Running(fut) => {
                    let out = ready!(fut.as_mut().poll(cx));
                    this.state = AsyncSplitState::Done;
                    return Poll::Ready(Ok(out));
                }
                AsyncSplitState::Done => panic!("async split future polled after completion"),
            }
        }
    }
}

enum AsyncSplitArgsState<A, T> {
    Waiting {
        load: EnsureLoaded,
        entry: Option<SplitEntry>,
        args: Option<A>,
    },
    Running(__BoxedSplitFuture<T>),
    Done,
}

/// Concrete future returned by [`__call_async_split_args`]; owns unpinned `args` until load
/// settles, then polls the single boxed split future.
#[doc(hidden)]
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct __AsyncSplitArgsFuture<A, T> {
    state: AsyncSplitArgsState<A, T>,
}

// `args` is moved out by value on poll and never structurally pinned, matching `core::future::Ready`.
impl<A, T> Unpin for __AsyncSplitArgsFuture<A, T> {}

impl<A, T> Future for __AsyncSplitArgsFuture<A, T> {
    type Output = Result<T, SplitError>;

    #[allow(unsafe_code)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                AsyncSplitArgsState::Waiting { load, entry, args } => {
                    let polled = ready!(poll_sync_entry(load, entry, cx));
                    let args = args.take();
                    this.state = AsyncSplitArgsState::Done;
                    let entry = match polled {
                        Ok(entry) => black_box(entry),
                        Err(err) => return Poll::Ready(Err(err)),
                    };
                    let Some(args) = args else {
                        panic!("async split args future polled after completion");
                    };
                    let mut frame = __SyncSplitFrame::<A, __BoxedSplitFuture<T>> {
                        args: MaybeUninit::new(args),
                        out: MaybeUninit::uninit(),
                    };
                    // SAFETY: load succeeded, `frame` is aligned and exclusively writable with
                    // initialized `args`, and `entry` is taken once after moving `state` to `Done`
                    // and consumes `args` then writes `out` without unwinding.
                    let fut = unsafe {
                        entry(ptr::from_mut(&mut frame).cast::<c_void>());
                        frame.out.assume_init()
                    };
                    this.state = AsyncSplitArgsState::Running(fut);
                }
                AsyncSplitArgsState::Running(fut) => {
                    let out = ready!(fut.as_mut().poll(cx));
                    this.state = AsyncSplitArgsState::Done;
                    return Poll::Ready(Ok(out));
                }
                AsyncSplitArgsState::Done => {
                    panic!("async split args future polled after completion")
                }
            }
        }
    }
}

/// Awaits chunk load and calls a zero-arg synchronous split entry writing into a stack slot.
///
/// # Safety
/// `entry` must be the generated zero-arg entrypoint for `T`, initializing `*mut T` without unwinding.
#[doc(hidden)]
#[allow(unsafe_code)]
#[inline]
pub unsafe fn __call_sync_split<T>(
    logical_name: &'static str,
    entry: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
) -> __SyncSplitFuture<T> {
    __SyncSplitFuture {
        load: EnsureLoaded::new(logical_name),
        entry: Some(entry),
        _marker: PhantomData,
    }
}

/// Awaits chunk load and calls a synchronous split entry via a stack [`__SyncSplitFrame`].
///
/// # Safety
/// `entry` must be the generated entrypoint for `(A, T)`, moving `args` out once and writing `out` without unwinding.
#[doc(hidden)]
#[allow(unsafe_code)]
#[inline]
pub unsafe fn __call_sync_split_args<A, T>(
    logical_name: &'static str,
    args: A,
    entry: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
) -> __SyncSplitArgsFuture<A, T> {
    __SyncSplitArgsFuture {
        load: EnsureLoaded::new(logical_name),
        entry: Some(entry),
        args: Some(args),
        _marker: PhantomData,
    }
}

/// Awaits chunk load, calls a zero-arg async split entry writing a [`__BoxedSplitFuture`] into a
/// stack slot, and polls that future to completion.
///
/// # Safety
/// `entry` must be the generated zero-arg async entrypoint for `T`, initializing
/// `*mut __BoxedSplitFuture<T>` without unwinding.
#[doc(hidden)]
#[allow(unsafe_code)]
#[inline]
pub unsafe fn __call_async_split<T>(
    logical_name: &'static str,
    entry: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
) -> __AsyncSplitFuture<T> {
    __AsyncSplitFuture {
        state: AsyncSplitState::Waiting {
            load: EnsureLoaded::new(logical_name),
            entry: Some(entry),
        },
    }
}

/// Awaits chunk load, calls an async split entry via a stack [`__SyncSplitFrame`] receiving a
/// [`__BoxedSplitFuture`], and polls that future to completion.
///
/// # Safety
/// `entry` must be the generated async entrypoint for `(A, T)`, moving `args` out once and writing
/// `out` with an initialized [`__BoxedSplitFuture`] without unwinding.
#[doc(hidden)]
#[allow(unsafe_code)]
#[inline]
pub unsafe fn __call_async_split_args<A, T>(
    logical_name: &'static str,
    args: A,
    entry: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
) -> __AsyncSplitArgsFuture<A, T> {
    __AsyncSplitArgsFuture {
        state: AsyncSplitArgsState::Waiting {
            load: EnsureLoaded::new(logical_name),
            entry: Some(entry),
            args: Some(args),
        },
    }
}
