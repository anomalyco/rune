#[cfg(not(target_arch = "wasm32"))]
use core::ffi::c_void;
#[cfg(not(target_arch = "wasm32"))]
use core::future::Future;
use core::marker::PhantomPinned;
#[cfg(not(target_arch = "wasm32"))]
use core::mem::MaybeUninit;
use core::mem::{align_of, size_of};
#[cfg(not(target_arch = "wasm32"))]
use core::pin::Pin;
#[cfg(not(target_arch = "wasm32"))]
use core::task::{Context, Poll, Waker};
#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use super::error::SplitError;
#[cfg(not(target_arch = "wasm32"))]
use super::hook;
use super::loader::{
    CallerId, ChunkState, EnsureLoaded, SplitEffect, SplitLoader, __SyncSplitArgsFuture,
    __SyncSplitFuture,
};
#[cfg(not(target_arch = "wasm32"))]
use super::loader::{__SyncSplitFrame, __call_sync_split, __call_sync_split_args};

#[cfg(not(target_arch = "wasm32"))]
fn poll_once<F: Future>(fut: Pin<&mut F>) -> Poll<F::Output> {
    let mut cx = Context::from_waker(Waker::noop());
    fut.poll(&mut cx)
}

#[cfg(not(target_arch = "wasm32"))]
struct TrackedGate {
    gate: Rc<Cell<Option<Result<(), SplitError>>>>,
    drops: Rc<Cell<usize>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Future for TrackedGate {
    type Output = Result<(), SplitError>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.gate.take() {
            Some(res) => Poll::Ready(res),
            None => Poll::Pending,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TrackedGate {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn sync_split_future_layout_is_independent_of_output_type_and_unpin() {
    #[repr(align(64))]
    struct Aligned64;
    struct NotUnpin {
        _pin: PhantomPinned,
    }
    fn assert_unpin<T: Unpin>() {}

    assert_eq!(size_of::<__SyncSplitFuture<[u8; 256]>>(), size_of::<__SyncSplitFuture<u8>>());
    assert_eq!(size_of::<__SyncSplitFuture<()>>(), size_of::<__SyncSplitFuture<u8>>());
    assert_eq!(align_of::<__SyncSplitFuture<Aligned64>>(), align_of::<__SyncSplitFuture<u8>>());
    assert_eq!(
        size_of::<__SyncSplitArgsFuture<u32, [u8; 256]>>(),
        size_of::<__SyncSplitArgsFuture<u32, u8>>()
    );
    assert_eq!(
        align_of::<__SyncSplitArgsFuture<u32, Aligned64>>(),
        align_of::<__SyncSplitArgsFuture<u32, u8>>()
    );
    assert_unpin::<EnsureLoaded>();
    assert_unpin::<__SyncSplitFuture<NotUnpin>>();
    assert_unpin::<__SyncSplitArgsFuture<NotUnpin, NotUnpin>>();
}

#[test]
fn split_loader_marks_loaded_chunk_for_fast_path_without_new_caller() {
    const BUILD: &str = "0123456789abcdef";
    let mut loader = SplitLoader::new(BUILD);
    assert!(!loader.is_loaded("chart"));
    let first = loader.next_caller();
    assert_eq!(first, CallerId(1));
    let attempt = loader
        .request(first, "chart", 1.0)
        .into_iter()
        .find_map(|fx| match fx {
            SplitEffect::StartFetch { attempt, .. } => Some(attempt),
            _ => None,
        })
        .expect("expected StartFetch effect");
    let resolved: Vec<_> = loader.complete("chart", attempt, BUILD).into_iter().collect();
    assert_eq!(resolved.len(), 1);
    assert!(loader.is_loaded("chart"));
    assert_eq!(loader.state("chart"), ChunkState::Loaded);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn ensure_loaded_is_lazy_runs_hooks_and_drops_cancelled_hook() {
    let mut direct = EnsureLoaded::new("cached");
    assert_eq!(poll_once(Pin::new(&mut direct)), Poll::Ready(Ok(())));

    let calls = Rc::new(Cell::new(0usize));
    let drops = Rc::new(Cell::new(0usize));
    let gate = Rc::new(Cell::new(None));
    let (calls_h, drops_h, gate_h) = (Rc::clone(&calls), Rc::clone(&drops), Rc::clone(&gate));
    let _guard = hook::install_async(move |name| {
        assert_eq!(name, "lazy");
        calls_h.set(calls_h.get() + 1);
        TrackedGate {
            gate: Rc::clone(&gate_h),
            drops: Rc::clone(&drops_h),
        }
    });

    // Dropping before the first poll does not invoke the hook.
    drop(EnsureLoaded::new("lazy"));
    assert_eq!(calls.get(), 0);
    assert_eq!(drops.get(), 0);

    // Dropping while pending cancels and drops the active hook future.
    {
        let mut pending = EnsureLoaded::new("lazy");
        assert_eq!(poll_once(Pin::new(&mut pending)), Poll::Pending);
        assert_eq!(calls.get(), 1);
        assert_eq!(drops.get(), 0);
    }
    assert_eq!(drops.get(), 1);

    // Completing across polls transitions from Pending to Ready and drops the hook future once.
    let mut ok_fut = EnsureLoaded::new("lazy");
    assert_eq!(poll_once(Pin::new(&mut ok_fut)), Poll::Pending);
    gate.set(Some(Ok(())));
    assert_eq!(poll_once(Pin::new(&mut ok_fut)), Poll::Ready(Ok(())));
    assert_eq!(drops.get(), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[allow(unsafe_code)]
fn sync_split_args_handles_not_unpin_and_drops_on_cancel_or_error() {
    struct NotUnpinDrop {
        value: u32,
        drops: Rc<Cell<usize>>,
        _pin: PhantomPinned,
    }
    impl Drop for NotUnpinDrop {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    unsafe extern "C" fn add_one(raw: *mut c_void) -> *mut c_void {
        let frame = raw.cast::<__SyncSplitFrame<(NotUnpinDrop,), u32>>();
        // SAFETY: caller supplies an aligned frame with initialized `args` and writable `out`.
        let (arg,) = unsafe { (&raw const (*frame).args).read().assume_init() };
        let out = arg.value + 1;
        drop(arg);
        // SAFETY: `frame.out` is exclusively writable and uninitialized.
        unsafe { (&raw mut (*frame).out).write(MaybeUninit::new(out)) };
        core::ptr::null_mut()
    }

    unsafe extern "C" fn unreachable_zero(_raw: *mut c_void) -> *mut c_void {
        unreachable!("zero-arg entry must not run on cancelled or failed load")
    }

    let make = |value: u32, drops: &Rc<Cell<usize>>| NotUnpinDrop {
        value,
        drops: Rc::clone(drops),
        _pin: PhantomPinned,
    };

    let arg_drops = Rc::new(Cell::new(0usize));
    let gate = Rc::new(Cell::new(None));
    let hook_drops = Rc::new(Cell::new(0usize));
    let (gate_h, hook_drops_h) = (Rc::clone(&gate), Rc::clone(&hook_drops));
    let _guard = hook::install_async(move |_| TrackedGate {
        gate: Rc::clone(&gate_h),
        drops: Rc::clone(&hook_drops_h),
    });

    // Pending -> Ready transfer of a `!Unpin` argument across polls.
    // SAFETY: `add_one` consumes `(NotUnpinDrop,)` once and writes `u32` without unwinding.
    let mut ok_fut = unsafe {
        __call_sync_split_args::<(NotUnpinDrop,), u32>("m", (make(41, &arg_drops),), add_one)
    };
    assert_eq!(poll_once(Pin::new(&mut ok_fut)), Poll::Pending);
    assert_eq!(arg_drops.get(), 0);
    gate.set(Some(Ok(())));
    assert_eq!(poll_once(Pin::new(&mut ok_fut)), Poll::Ready(Ok(42)));
    assert_eq!(arg_drops.get(), 1);

    // Load failure drops `args` before `poll` returns (even while the future remains alive).
    // SAFETY: `add_one` is never called when the hook returns `Err`.
    let mut err_fut = unsafe {
        __call_sync_split_args::<(NotUnpinDrop,), u32>("m", (make(9, &arg_drops),), add_one)
    };
    gate.set(Some(Err(SplitError::Compile)));
    assert_eq!(poll_once(Pin::new(&mut err_fut)), Poll::Ready(Err(SplitError::Compile)));
    assert_eq!(arg_drops.get(), 2);
    drop(err_fut);
    assert_eq!(arg_drops.get(), 2);

    // Dropping before poll or while pending drops `args` and never invokes `entry`.
    // SAFETY: cancelled futures never invoke `entry`.
    drop(unsafe {
        __call_sync_split_args::<(NotUnpinDrop,), u32>("m", (make(3, &arg_drops),), add_one)
    });
    assert_eq!(arg_drops.get(), 3);
    {
        // SAFETY: cancelled future never invokes `entry`.
        let mut pending = unsafe {
            __call_sync_split_args::<(NotUnpinDrop,), u32>("m", (make(4, &arg_drops),), add_one)
        };
        assert_eq!(poll_once(Pin::new(&mut pending)), Poll::Pending);
        // SAFETY: cancelled zero-arg future never invokes `unreachable_zero`.
        let mut zero = unsafe { __call_sync_split::<u32>("m", unreachable_zero) };
        assert_eq!(poll_once(Pin::new(&mut zero)), Poll::Pending);
    }
    assert_eq!(arg_drops.get(), 4);
    assert_eq!(hook_drops.get(), 4);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[should_panic(expected = "polled after completion")]
fn ensure_loaded_panics_when_polled_after_completion() {
    let mut fut = EnsureLoaded::new("done");
    assert_eq!(poll_once(Pin::new(&mut fut)), Poll::Ready(Ok(())));
    assert!(poll_once(Pin::new(&mut fut)).is_ready());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[allow(unsafe_code)]
#[should_panic(expected = "polled after completion")]
fn sync_split_future_panics_when_polled_after_completion() {
    unsafe extern "C" fn write_one(out: *mut c_void) -> *mut c_void {
        // SAFETY: caller passes an aligned `*mut u32` stack slot.
        unsafe { out.cast::<u32>().write(1) };
        core::ptr::null_mut()
    }
    // SAFETY: `write_one` initializes `u32` without unwinding.
    let mut fut = unsafe { __call_sync_split::<u32>("done", write_one) };
    assert_eq!(poll_once(Pin::new(&mut fut)), Poll::Ready(Ok(1)));
    assert!(poll_once(Pin::new(&mut fut)).is_ready());
}
