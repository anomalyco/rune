//! Single-`pthread_key_t` thread-local bank used on Android (and compiled under Unix unit tests).
//!
//! Each [`LocalKey`] lazily claims one dense `u32` slot index (`0` = unassigned, `idx + 1` once
//! assigned). Each thread lazily allocates one [`BankInner`] stored behind a single POSIX
//! `pthread_key_t`. Individual slot values are boxed so `&T` references stay valid even when
//! `BankInner::slots` reallocates or when nested/re-entrant `.with()` calls execute.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::ffi::c_void;
use std::fmt;
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

const MAX_DESTRUCTOR_PASSES: usize = 4;
const ACCESS_PANIC: &str = "cannot access a Thread Local Storage value during or after destruction";

static BANK_KEY: OnceLock<libc::pthread_key_t> = OnceLock::new();
static NEXT_SLOT: AtomicU32 = AtomicU32::new(1);
static ASSIGN_LOCK: Mutex<()> = Mutex::new(());

/// Error returned by [`LocalKey::try_with`] when a thread-local slot is accessed during its own
/// initialization or during or after its destruction.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AccessError {
    _private: (),
}

impl AccessError {
    #[inline]
    const fn new() -> Self {
        Self { _private: () }
    }
}

impl fmt::Debug for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessError").finish_non_exhaustive()
    }
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("already destroyed")
    }
}

impl Error for AccessError {}

struct Entry {
    ptr: NonNull<u8>,
    drop_fn: unsafe fn(NonNull<u8>),
}

enum Slot {
    Uninit,
    Initializing,
    Ready(Entry),
    Destroyed,
}

#[derive(Default)]
struct BankInner {
    slots: Vec<Slot>,
    dtor_stack: Vec<u32>,
}

struct InitGuard {
    bank: *mut BankInner,
    idx: usize,
    armed: bool,
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // SAFETY: `self.bank` belongs exclusively to the current thread and remains live until
        // `destroy_bank` runs at thread exit. `init_slot` released its borrow of `BankInner`
        // before invoking `(self.init)()`, so no other reference aliases `self.bank`.
        let inner = unsafe { &mut *self.bank };
        if let Some(slot @ Slot::Initializing) = inner.slots.get_mut(self.idx) {
            *slot = Slot::Uninit;
        }
    }
}

/// # Safety
/// `ptr` must have been produced by `NonNull::from(Box::leak(Box::new(val))).cast::<u8>()` for
/// the exact same concrete type `T`, must have no live borrows, and must be dropped at most once.
unsafe fn drop_boxed<T>(ptr: NonNull<u8>) {
    // SAFETY: caller guarantees `ptr` originated from `Box::leak(Box::new::<T>(...))` and is
    // uniquely owned for this single destruction.
    drop(unsafe { Box::from_raw(ptr.cast::<T>().as_ptr()) });
}

#[inline]
fn tls_key() -> libc::pthread_key_t {
    *BANK_KEY.get_or_init(|| {
        let mut key: libc::pthread_key_t = 0;
        // SAFETY: `key` points to valid, aligned storage and `destroy_bank` matches POSIX's
        // `extern "C" fn(*mut c_void)` destructor ABI.
        let rc = unsafe { libc::pthread_key_create(&mut key, Some(destroy_bank)) };
        assert_eq!(
            rc, 0,
            "pthread_key_create failed for Rune TLS bank (errno={rc})"
        );
        key
    })
}

#[cold]
#[inline(never)]
fn assign_slot(slot: &AtomicU32) -> usize {
    let _guard = ASSIGN_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let current = slot.load(Ordering::Relaxed);
    if current != 0 {
        return (current - 1) as usize;
    }
    let assigned = NEXT_SLOT.load(Ordering::Relaxed);
    assert!(
        assigned < u32::MAX,
        "Rune TLS bank exhausted u32 slot indices"
    );
    NEXT_SLOT.store(assigned + 1, Ordering::Relaxed);
    slot.store(assigned, Ordering::Relaxed);
    (assigned - 1) as usize
}

#[inline]
fn bank_ptr() -> *mut BankInner {
    let key = tls_key();
    // SAFETY: `key` was created by `pthread_key_create` in `tls_key()` and is never deleted.
    let raw = unsafe { libc::pthread_getspecific(key) };
    if !raw.is_null() {
        return raw.cast::<BankInner>();
    }
    init_bank(key)
}

#[cold]
#[inline(never)]
fn init_bank(key: libc::pthread_key_t) -> *mut BankInner {
    let raw = Box::into_raw(Box::new(BankInner::default()));
    // SAFETY: `key` is the live process-wide bank key and `raw` is a unique heap allocation whose
    // ownership transfers to this thread's TLS slot on success.
    let rc = unsafe { libc::pthread_setspecific(key, raw.cast::<c_void>().cast_const()) };
    if rc != 0 {
        // SAFETY: `pthread_setspecific` failed, so ownership of `raw` remains local and no
        // destructor will observe it.
        drop(unsafe { Box::from_raw(raw) });
        panic!("pthread_setspecific failed for Rune TLS bank (errno={rc})");
    }
    raw
}

/// # Safety
/// Registered as the POSIX destructor for [`tls_key`]. Called once per exiting thread by the C
/// runtime with the `*mut BankInner` stored via `pthread_setspecific`, after clearing the key to
/// null.
unsafe extern "C" fn destroy_bank(raw: *mut c_void) {
    if raw.is_null() {
        return;
    }
    let bank = raw.cast::<BankInner>();
    let key = tls_key();

    for _ in 0..MAX_DESTRUCTOR_PASSES {
        // SAFETY: `bank` is owned exclusively by this exiting thread and no other reference to
        // `BankInner` exists while taking the pending destructor batch.
        let mut batch = unsafe {
            let inner = &mut *bank;
            if inner.dtor_stack.is_empty() {
                break;
            }
            mem::take(&mut inner.dtor_stack)
        };

        // Re-install the bank while destructors execute so a newer slot's destructor can still
        // inspect older live slots in this bank instead of allocating a fresh bank.
        // SAFETY: `key` is the live bank key and `raw` remains valid until freed after the loop.
        let _ = unsafe { libc::pthread_setspecific(key, raw.cast_const()) };

        while let Some(idx) = batch.pop() {
            // SAFETY: no borrow of `BankInner` is active between pops; mark the slot destroyed and
            // release the mutable reference before running `drop_fn`.
            let entry = unsafe {
                let inner = &mut *bank;
                match inner.slots.get_mut(idx as usize) {
                    Some(slot) => match mem::replace(slot, Slot::Destroyed) {
                        Slot::Ready(entry) => Some(entry),
                        Slot::Uninit | Slot::Initializing | Slot::Destroyed => None,
                    },
                    None => None,
                }
            };
            if let Some(entry) = entry {
                // SAFETY: `entry` was moved out of `Slot::Ready` and replaced with
                // `Slot::Destroyed`, so it is dropped once with no live borrows.
                unsafe { (entry.drop_fn)(entry.ptr) };
            }
        }
    }

    // SAFETY: `key` is the live bank key; clearing it ensures no dangling pointer stays installed
    // once `bank` is freed below.
    let _ = unsafe { libc::pthread_setspecific(key, ptr::null()) };
    // SAFETY: `bank` came from `Box::into_raw` in `init_bank`, the TLS slot is cleared, and no
    // references into `BankInner` remain. Any entries added past `MAX_DESTRUCTOR_PASSES` stay
    // intentionally leaked, matching POSIX `PTHREAD_DESTRUCTOR_ITERATIONS`.
    drop(unsafe { Box::from_raw(bank) });
}

/// A thread-local storage key stored in Rune's single-`pthread_key_t` Android bank.
pub struct LocalKey<T: 'static> {
    slot: AtomicU32,
    init: fn() -> T,
}

impl<T: 'static> fmt::Debug for LocalKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalKey").finish_non_exhaustive()
    }
}

impl<T: 'static> LocalKey<T> {
    #[doc(hidden)]
    pub const fn __new(init: fn() -> T) -> Self {
        Self {
            slot: AtomicU32::new(0),
            init,
        }
    }

    #[inline]
    fn slot_index(&self) -> usize {
        // `Relaxed` is sufficient: `slot` carries only a dense index into the calling thread's own
        // `BankInner`, and competing initializers synchronize via `ASSIGN_LOCK`.
        let raw = self.slot.load(Ordering::Relaxed);
        if raw != 0 {
            (raw - 1) as usize
        } else {
            assign_slot(&self.slot)
        }
    }

    /// Acquires a reference to the value in this TLS key, initializing it on first access.
    ///
    /// # Panics
    /// Panics if the key is accessed during its own initialization or during/after destruction.
    #[inline]
    #[track_caller]
    pub fn with<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        self.try_with(f).expect(ACCESS_PANIC)
    }

    /// Acquires a reference to the value in this TLS key, returning [`Err`] if it is currently
    /// being initialized or has already begun destruction.
    #[inline]
    pub fn try_with<F, R>(&'static self, f: F) -> Result<R, AccessError>
    where
        F: FnOnce(&T) -> R,
    {
        let idx = self.slot_index();
        let bank = bank_ptr();
        // SAFETY: `bank` belongs exclusively to this thread; the shared reference ends before `f`
        // or `init_slot` runs.
        let existing = unsafe {
            let inner = &*bank;
            match inner.slots.get(idx) {
                Some(Slot::Ready(entry)) => Ok(Some(entry.ptr)),
                Some(Slot::Initializing | Slot::Destroyed) => Err(AccessError::new()),
                None | Some(Slot::Uninit) => Ok(None),
            }
        }?;
        let ptr = match existing {
            Some(ptr) => ptr,
            None => self.init_slot(bank, idx),
        };
        // SAFETY: `ptr` points to the heap-boxed `T` owned by this thread's slot `idx`. Its
        // address stays stable across `BankInner::slots` reallocations, and it is not dropped
        // until `destroy_bank` runs after `f` returns.
        let value = unsafe { ptr.cast::<T>().as_ref() };
        Ok(f(value))
    }

    #[cold]
    #[inline(never)]
    fn init_slot(&'static self, bank: *mut BankInner, idx: usize) -> NonNull<u8> {
        // SAFETY: `bank` belongs exclusively to this thread and no other reference to `BankInner`
        // is active. The mutable borrow is dropped before `(self.init)()` runs.
        unsafe {
            let inner = &mut *bank;
            if inner.slots.len() <= idx {
                inner.slots.resize_with(idx + 1, || Slot::Uninit);
            }
            inner.slots[idx] = Slot::Initializing;
        }

        let mut guard = InitGuard {
            bank,
            idx,
            armed: true,
        };
        let val = (self.init)();
        guard.armed = false;
        drop(guard);

        let ptr = NonNull::from(Box::leak(Box::new(val))).cast::<u8>();
        let entry = Entry {
            ptr,
            drop_fn: drop_boxed::<T>,
        };

        // SAFETY: `bank` belongs exclusively to this thread, `(self.init)()` has returned so no
        // other reference to `BankInner` exists, and `slots` only ever grows so `idx` is in bounds.
        unsafe {
            let inner = &mut *bank;
            inner.slots[idx] = Slot::Ready(entry);
            inner.dtor_stack.push(idx as u32);
        }
        ptr
    }
}

impl<T: 'static> LocalKey<Cell<T>> {
    /// Returns a copy of the contained value.
    #[inline]
    #[track_caller]
    pub fn get(&'static self) -> T
    where
        T: Copy,
    {
        self.with(Cell::get)
    }

    /// Sets or initializes the contained value.
    #[inline]
    #[track_caller]
    pub fn set(&'static self, value: T) {
        self.with(|cell| cell.set(value));
    }

    /// Replaces the contained value with `value`, returning the previous value.
    #[inline]
    #[track_caller]
    pub fn replace(&'static self, value: T) -> T {
        self.with(|cell| cell.replace(value))
    }

    /// Takes the contained value, leaving `Default::default()` in its place.
    #[inline]
    #[track_caller]
    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(Cell::take)
    }
}

impl<T: 'static> LocalKey<RefCell<T>> {
    /// Immutably borrows the wrapped value and passes it to `f`.
    #[inline]
    #[track_caller]
    pub fn with_borrow<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        self.with(|cell| f(&cell.borrow()))
    }

    /// Mutably borrows the wrapped value and passes it to `f`.
    #[inline]
    #[track_caller]
    pub fn with_borrow_mut<F, R>(&'static self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        self.with(|cell| f(&mut cell.borrow_mut()))
    }

    /// Sets or initializes the wrapped value, dropping the previous value outside the borrow.
    #[inline]
    #[track_caller]
    pub fn set(&'static self, value: T) {
        drop(self.replace(value));
    }

    /// Replaces the wrapped value with `value`, returning the previous value.
    #[inline]
    #[track_caller]
    pub fn replace(&'static self, value: T) -> T {
        self.with(|cell| cell.replace(value))
    }

    /// Takes the wrapped value, leaving `Default::default()` in its place.
    #[inline]
    #[track_caller]
    pub fn take(&'static self) -> T
    where
        T: Default,
    {
        self.with(RefCell::take)
    }
}
