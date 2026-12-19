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
static BUSY_SENTINEL: u8 = 0;

#[inline]
fn busy_ptr() -> *const c_void {
    ptr::from_ref(&BUSY_SENTINEL).cast::<c_void>()
}

/// Error returned by [`LocalKey::try_with`] when a thread-local slot is accessed during its own
/// initialization, during a re-entrant bank allocation, or during or after its destruction.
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

/// Installs [`busy_ptr`] in the current thread's TLS slot while allocating or growing `BankInner`
/// so a global allocator re-entering `try_with` fails closed with [`AccessError`] instead of
/// aliasing `&mut BankInner` or recursing infinitely.
struct BusyGuard {
    key: libc::pthread_key_t,
    restore: *const c_void,
    active: bool,
}

impl BusyGuard {
    #[inline]
    fn enter(key: libc::pthread_key_t, restore: *const c_void) -> Result<Self, AccessError> {
        // SAFETY: `key` is the live bank key and `busy_ptr()` is a static sentinel address that
        // is never dereferenced (checked by pointer identity in `bank_ptr` and `destroy_bank`).
        if unsafe { libc::pthread_setspecific(key, busy_ptr()) } != 0 {
            return Err(AccessError::new());
        }
        Ok(Self {
            key,
            restore,
            active: true,
        })
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        // SAFETY: `self.key` is the live bank key; restoring `self.restore` returns this thread's
        // TLS slot to its prior pointer (null or the thread's `*const BankInner`).
        if unsafe { libc::pthread_setspecific(self.key, self.restore) } != 0 {
            // `enter` already bound `self.key` on this thread; failing to restore would leave the
            // busy sentinel stuck and leak the bank (and aborting avoids double-panic on unwind).
            std::process::abort();
        }
    }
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
        // `destroy_bank` runs at thread exit. No other reference aliases `self.bank` while this
        // guard drops, and this method performs no allocations.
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
fn bank_ptr(key: libc::pthread_key_t) -> Result<*mut BankInner, AccessError> {
    // SAFETY: `key` was created by `pthread_key_create` in `tls_key()` and is never deleted.
    let raw = unsafe { libc::pthread_getspecific(key) };
    if raw.is_null() {
        return init_bank(key);
    }
    if ptr::eq(raw.cast_const(), busy_ptr()) {
        return Err(AccessError::new());
    }
    Ok(raw.cast::<BankInner>())
}

#[cold]
#[inline(never)]
fn init_bank(key: libc::pthread_key_t) -> Result<*mut BankInner, AccessError> {
    let mut guard = BusyGuard::enter(key, ptr::null())?;
    let raw = Box::into_raw(Box::new(BankInner::default()));
    // SAFETY: `key` is the live process-wide bank key and `raw` is a unique heap allocation whose
    // ownership transfers to this thread's TLS slot on success.
    if unsafe { libc::pthread_setspecific(key, raw.cast::<c_void>().cast_const()) } != 0 {
        // Free while `guard` still holds `busy_ptr()` so a re-entrant deallocator cannot recurse
        // back into `init_bank`; dropping `guard` afterwards restores `ptr::null()`.
        // SAFETY: `pthread_setspecific` failed, so ownership of `raw` remains local and no
        // destructor will observe it.
        drop(unsafe { Box::from_raw(raw) });
        return Err(AccessError::new());
    }
    guard.active = false;
    Ok(raw)
}

/// # Safety
/// `bank` must be the calling thread's live `*mut BankInner` currently installed under `key`, with
/// no active `&BankInner` or `&mut BankInner` borrows held by the caller.
#[cold]
#[inline(never)]
unsafe fn grow_slots(
    key: libc::pthread_key_t,
    bank: *mut BankInner,
    min_len: usize,
) -> Result<(), AccessError> {
    let _busy = BusyGuard::enter(key, bank.cast::<c_void>().cast_const())?;
    // SAFETY: `bank` belongs exclusively to this thread, no caller borrow is active, and
    // `busy_ptr()` is installed so any re-entrant call from the global allocator inside
    // `resize_with` returns `Err(AccessError)` without aliasing `inner`.
    let inner = unsafe { &mut *bank };
    if inner.slots.len() < min_len {
        inner.slots.resize_with(min_len, || Slot::Uninit);
    }
    Ok(())
}

/// # Safety
/// `bank` must be the calling thread's live `*mut BankInner` currently installed under `key`, with
/// no active `&BankInner` or `&mut BankInner` borrows held by the caller.
#[cold]
#[inline(never)]
unsafe fn reserve_dtor_slot(
    key: libc::pthread_key_t,
    bank: *mut BankInner,
) -> Result<(), AccessError> {
    let _busy = BusyGuard::enter(key, bank.cast::<c_void>().cast_const())?;
    // SAFETY: `bank` belongs exclusively to this thread, no caller borrow is active, and
    // `busy_ptr()` is installed so any re-entrant call from the global allocator inside
    // `reserve` returns `Err(AccessError)` without aliasing `inner`.
    let inner = unsafe { &mut *bank };
    inner.dtor_stack.reserve(1);
    Ok(())
}

/// # Safety
/// `bank` must be the calling thread's live `*mut BankInner` currently installed under `key`, with
/// no active borrows and `slots.get(idx)` currently `None` or `Some(Slot::Uninit)`.
unsafe fn begin_init_slot(
    key: libc::pthread_key_t,
    bank: *mut BankInner,
    idx: usize,
) -> Result<(), AccessError> {
    // SAFETY: `bank` belongs exclusively to this thread and is not busy; borrow ends before any
    // allocation.
    let needs_slots = unsafe {
        let inner = &*bank;
        inner.slots.len() <= idx
    };
    if needs_slots {
        // SAFETY: `bank` is the live TLS bank installed under `key` with no active borrow.
        unsafe { grow_slots(key, bank, idx + 1) }?;
    }
    // SAFETY: `bank` belongs exclusively to this thread, no borrow is active, and
    // `idx < slots.len()`.
    unsafe {
        let inner = &mut *bank;
        inner.slots[idx] = Slot::Initializing;
    }
    Ok(())
}

/// # Safety
/// `bank` must be the calling thread's live `*mut BankInner` currently installed under `key`, with
/// no active borrows and `slots[idx]` currently set to `Slot::Initializing`.
unsafe fn finish_init_slot<T>(
    key: libc::pthread_key_t,
    bank: *mut BankInner,
    idx: usize,
    val: T,
) -> Result<NonNull<u8>, AccessError> {
    let mut guard = InitGuard {
        bank,
        idx,
        armed: true,
    };
    let boxed = Box::new(val);
    // SAFETY: `bank` belongs exclusively to this thread and no borrow is active.
    let needs_dtor = unsafe {
        let inner = &*bank;
        inner.dtor_stack.len() == inner.dtor_stack.capacity()
    };
    if needs_dtor {
        // SAFETY: `bank` is the live TLS bank installed under `key` with no active borrow.
        unsafe { reserve_dtor_slot(key, bank) }?;
    }
    guard.armed = false;
    let ptr = NonNull::from(Box::leak(boxed)).cast::<u8>();
    let entry = Entry {
        ptr,
        drop_fn: drop_boxed::<T>,
    };
    // SAFETY: `bank` belongs exclusively to this thread, no borrow is active,
    // `idx < slots.len()`, and `dtor_stack` has spare capacity so `push` cannot invoke the
    // global allocator.
    unsafe {
        let inner = &mut *bank;
        inner.slots[idx] = Slot::Ready(entry);
        inner.dtor_stack.push(idx as u32);
    }
    Ok(ptr)
}

/// # Safety
/// Registered as the POSIX destructor for [`tls_key`]. Called once per exiting thread by the C
/// runtime with the `*mut BankInner` stored via `pthread_setspecific`, after clearing the key to
/// null.
unsafe extern "C" fn destroy_bank(raw: *mut c_void) {
    if raw.is_null() || ptr::eq(raw.cast_const(), busy_ptr()) {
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
        // inspect older live slots in this bank instead of allocating a fresh bank. If re-install
        // fails, stop draining rather than risking a duplicate bank allocation.
        // SAFETY: `key` is the live bank key and `raw` remains valid until freed after the loop.
        if unsafe { libc::pthread_setspecific(key, raw.cast_const()) } != 0 {
            break;
        }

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
    // once `bank` is freed below. If clearing fails, fail closed by leaving `bank` leaked rather
    // than leaving a dangling pointer in the thread's TLS slot.
    if unsafe { libc::pthread_setspecific(key, ptr::null()) } == 0 {
        // SAFETY: `bank` came from `Box::into_raw` in `init_bank`, the TLS slot is cleared, and no
        // references into `BankInner` remain. Any entries added past `MAX_DESTRUCTOR_PASSES` or
        // skipped after a failed re-install stay intentionally leaked, matching POSIX
        // `PTHREAD_DESTRUCTOR_ITERATIONS`.
        drop(unsafe { Box::from_raw(bank) });
    }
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
    /// being initialized, if a bank allocation is in progress on this thread, or if the slot has
    /// already begun destruction.
    #[inline]
    pub fn try_with<F, R>(&'static self, f: F) -> Result<R, AccessError>
    where
        F: FnOnce(&T) -> R,
    {
        let idx = self.slot_index();
        let key = tls_key();
        let bank = bank_ptr(key)?;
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
            None => self.init_slot(key, bank, idx)?,
        };
        // SAFETY: `ptr` points to the heap-boxed `T` owned by this thread's slot `idx`. Its
        // address stays stable across `BankInner::slots` reallocations, and it is not dropped
        // until `destroy_bank` runs after `f` returns.
        let value = unsafe { ptr.cast::<T>().as_ref() };
        Ok(f(value))
    }

    #[cold]
    #[inline(never)]
    fn init_slot(
        &'static self,
        key: libc::pthread_key_t,
        bank: *mut BankInner,
        idx: usize,
    ) -> Result<NonNull<u8>, AccessError> {
        // SAFETY: `try_with` verified `bank` is live, unborrowed, and `idx` is uninitialized.
        unsafe { begin_init_slot(key, bank, idx) }?;
        let mut guard = InitGuard {
            bank,
            idx,
            armed: true,
        };
        let val = (self.init)();
        guard.armed = false;
        // SAFETY: `begin_init_slot` set `slots[idx]` to `Initializing` and `(self.init)()`
        // returned with no active borrow of `bank`.
        unsafe { finish_init_slot(key, bank, idx, val) }
    }

    #[inline]
    fn set_or_update<U>(
        &'static self,
        value: U,
        update: impl FnOnce(&T, U),
        wrap: impl FnOnce(U) -> T,
    ) -> Result<(), AccessError> {
        let idx = self.slot_index();
        let key = tls_key();
        let bank = bank_ptr(key)?;
        // SAFETY: `bank` belongs exclusively to this thread; the shared reference ends before
        // `update` or `insert_slot` runs.
        let existing = unsafe {
            let inner = &*bank;
            match inner.slots.get(idx) {
                Some(Slot::Ready(entry)) => Ok(Some(entry.ptr)),
                Some(Slot::Initializing | Slot::Destroyed) => Err(AccessError::new()),
                None | Some(Slot::Uninit) => Ok(None),
            }
        }?;
        if let Some(ptr) = existing {
            // SAFETY: `ptr` points to this thread's live boxed `T` for slot `idx`; no `BankInner`
            // borrow is active while `update` runs.
            let slot_ref = unsafe { ptr.cast::<T>().as_ref() };
            update(slot_ref, value);
            return Ok(());
        }
        Self::insert_slot(key, bank, idx, wrap(value))
    }

    #[cold]
    #[inline(never)]
    fn insert_slot(
        key: libc::pthread_key_t,
        bank: *mut BankInner,
        idx: usize,
        val: T,
    ) -> Result<(), AccessError> {
        // SAFETY: `set_or_update` verified `bank` is live, unborrowed, and `idx` is uninitialized.
        unsafe { begin_init_slot(key, bank, idx) }?;
        // SAFETY: `begin_init_slot` set `slots[idx]` to `Initializing` with no active borrow.
        unsafe { finish_init_slot(key, bank, idx, val) }?;
        Ok(())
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

    /// Sets or initializes the contained value without running the initializer on first use.
    #[inline]
    #[track_caller]
    pub fn set(&'static self, value: T) {
        self.set_or_update(value, Cell::set, Cell::new)
            .expect(ACCESS_PANIC);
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

    /// Sets or initializes the wrapped value without running the initializer on first use,
    /// dropping any previous value outside the `RefCell` borrow.
    #[inline]
    #[track_caller]
    pub fn set(&'static self, value: T) {
        self.set_or_update(
            value,
            |cell, next| {
                drop(cell.replace(next));
            },
            RefCell::new,
        )
        .expect(ACCESS_PANIC);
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

#[cfg(all(test, not(panic = "abort")))]
pub(super) fn run_while_busy<R>(f: impl FnOnce() -> R) -> R {
    let key = tls_key();
    // SAFETY: `key` is the live bank key and is never deleted.
    let prior = unsafe { libc::pthread_getspecific(key) }.cast_const();
    let _busy = BusyGuard::enter(key, prior).expect("enter busy sentinel");
    f()
}
