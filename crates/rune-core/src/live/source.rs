//! Atomic live value [`Source`], coalesced window [`Wake`], and append-only [`Subscription`] list.

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use super::Linear;
use super::seqlock::{KIND_SET, LiveSlot, Snapshot};
use crate::Waker;

#[doc(hidden)]
pub struct Wake {
    // differs from dev: the writer that makes the state both visible and pending
    // owns the callback. Separate atomics let both writers see the other's change.
    flags: AtomicU8,
    callback: Waker,
}

impl Wake {
    pub(super) const PENDING: u8 = 1;
    pub(super) const HIDDEN: u8 = 2;

    pub fn new(callback: Waker) -> Arc<Self> {
        Arc::new(Self {
            flags: AtomicU8::new(0),
            callback,
        })
    }

    pub fn visible(&self, visible: bool) {
        self.change_visibility(visible, || {});
    }

    pub(super) fn change_visibility(&self, visible: bool, after_write: impl FnOnce()) {
        let old = self.set_visible(visible);
        after_write();
        self.wake_after_visibility(visible, old);
    }

    pub fn notify(&self) {
        self.publish(|| {});
    }

    pub(super) fn publish(&self, after_write: impl FnOnce()) {
        let old = self.set_pending();
        after_write();
        self.wake_after_publish(old);
    }

    // The steps above, one at a time, so a test can interleave another writer between them.
    pub(super) fn set_visible(&self, visible: bool) -> u8 {
        if visible {
            self.flags.fetch_and(!Self::HIDDEN, Ordering::AcqRel)
        } else {
            self.flags.fetch_or(Self::HIDDEN, Ordering::AcqRel)
        }
    }

    pub(super) fn set_pending(&self) -> u8 {
        self.flags.fetch_or(Self::PENDING, Ordering::AcqRel)
    }

    pub(super) fn wake_after_visibility(&self, visible: bool, old: u8) {
        if visible && old == (Self::HIDDEN | Self::PENDING) {
            (self.callback)();
        }
    }

    pub(super) fn wake_after_publish(&self, old: u8) {
        // differs from dev: dev woke whenever it made the work pending and the window was
        // visible by the time it looked, so a publisher that began while hidden woke the host
        // after a show had already delivered that wake. Only a publisher that found an idle,
        // visible window, and is still visible, wakes; a hidden one leaves it to the show.
        if old == 0 && self.flags.load(Ordering::Acquire) & Self::HIDDEN == 0 {
            (self.callback)();
        }
    }

    // Only the host changes visibility, and it checks visibility before taking a wake.
    #[inline]
    pub fn take_visible(&self) -> bool {
        self.flags.swap(0, Ordering::AcqRel) != 0
    }

    #[inline]
    pub fn visible_pending(&self) -> bool {
        self.flags.load(Ordering::Acquire) == Self::PENDING
    }

    #[cfg(test)]
    pub(super) fn probe(&self) -> (bool, bool) {
        let flags = self.flags.load(Ordering::Acquire);
        (flags & Self::HIDDEN == 0, flags & Self::PENDING != 0)
    }
}

#[doc(hidden)]
pub struct Subscription {
    pub source_id: u64,
    pub active: AtomicBool,
    pub(super) wake: Weak<Wake>,
}

struct Listener {
    subscription: Arc<Subscription>,
    next: *mut Listener,
}

#[doc(hidden)]
pub struct Source {
    pub(super) linear: Option<Linear>,
    id: u64,
    slot: LiveSlot,
    listeners: AtomicPtr<Listener>,
    mode: u8,
}

impl Source {
    pub fn new(value: u128) -> Arc<Self> {
        Self::new_with_kind(value, KIND_SET)
    }

    pub(super) fn new_with_kind(value: u128, initial_kind: u64) -> Arc<Self> {
        Self::new_with_kind_and_mode(value, initial_kind, super::Bound::MODE_LIVE)
    }

    pub(super) fn new_with_kind_and_mode(value: u128, initial_kind: u64, mode: u8) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            slot: LiveSlot::new(value, initial_kind),
            listeners: AtomicPtr::new(std::ptr::null_mut()),
            linear: None,
            mode,
        })
    }

    #[inline]
    pub(super) fn mode(&self) -> u8 {
        self.mode
    }

    #[inline]
    pub(super) fn snapshot(&self) -> Snapshot {
        self.slot.snapshot()
    }

    #[inline]
    pub(super) fn load_value(&self) -> u128 {
        self.slot.load_value()
    }

    #[inline]
    pub(super) fn load_kind(&self) -> u64 {
        self.slot.load_kind()
    }

    #[inline]
    pub(super) fn publish_set(&self, bits: u128) -> bool {
        self.slot.publish_set(bits)
    }

    #[inline]
    pub(super) fn publish_snap(&self, bits: u128) -> bool {
        self.slot.publish_snap(bits)
    }

    #[inline]
    pub(super) fn publish_moving(&self, bits: u128, velocity: u128) {
        self.slot.publish_moving(bits, velocity);
    }

    #[inline]
    pub(super) fn publish_pulse(&self, active_bits: u128, rest_bits: u128, hold_ns: u64) {
        self.slot.publish_pulse(active_bits, rest_bits, hold_ns);
    }

    #[inline]
    pub(super) fn store_quiet(&self, bits: u128) {
        self.slot.store_quiet(bits);
    }

    #[inline]
    pub(super) fn bump_text_rev(&self, kind: u64) {
        self.slot.bump_text_rev(kind);
    }

    // Append-only immutable list: no reclamation can race a publisher. One cell per
    // source/runtime pair (not per view rebuild); all cells reclaimed with the source.
    #[allow(unsafe_code)]
    pub fn subscribe(&self, wake: &Arc<Wake>) -> Arc<Subscription> {
        let mut head = self.listeners.load(Ordering::Acquire);
        let mut p = head;
        while !p.is_null() {
            // SAFETY: nodes are published with release and only freed by exclusive Drop.
            let node = unsafe { &*p };
            if node.subscription.wake.ptr_eq(&Arc::downgrade(wake)) {
                node.subscription.active.store(true, Ordering::Release);
                return node.subscription.clone();
            }
            p = node.next;
        }
        let subscription = Arc::new(Subscription {
            source_id: self.id,
            active: AtomicBool::new(true),
            wake: Arc::downgrade(wake),
        });
        let p = Box::into_raw(Box::new(Listener {
            subscription: subscription.clone(),
            next: head,
        }));
        loop {
            match self.listeners.compare_exchange_weak(
                head,
                p,
                Ordering::Release,
                Ordering::Acquire,
            ) {
                Ok(_) => return subscription,
                Err(current) => {
                    head = current;
                    // SAFETY: p is unpublished, owned exclusively by this call.
                    unsafe {
                        (*p).next = head;
                    }
                }
            }
        }
    }

    #[allow(unsafe_code)]
    pub fn notify(&self) {
        let mut p = self.listeners.load(Ordering::Acquire);
        while !p.is_null() {
            // SAFETY: this source is alive through the caller's Arc; list is immutable.
            let node = unsafe { &*p };
            if node.subscription.active.load(Ordering::Acquire)
                && let Some(wake) = node.subscription.wake.upgrade()
            {
                wake.notify();
            }
            p = node.next;
        }
    }

    /// Returns `true` when this source is backed by a linear [`Tween`](super::Tween) or has any
    /// live active visual `El::live_*` subscription in a living window.
    #[allow(unsafe_code)]
    #[inline]
    pub fn has_active_subscribers(&self) -> bool {
        if self.linear.is_some() {
            return true;
        }
        let mut p = self.listeners.load(Ordering::Acquire);
        while !p.is_null() {
            // SAFETY: nodes are published with release and only freed by exclusive Drop.
            let node = unsafe { &*p };
            if node.subscription.active.load(Ordering::Acquire)
                && node.subscription.wake.strong_count() > 0
            {
                return true;
            }
            p = node.next;
        }
        false
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Source {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let mut p = *self.listeners.get_mut();
        while !p.is_null() {
            // SAFETY: last source Arc is gone, so no publisher/subscriber can access it.
            let node = unsafe { Box::from_raw(p) };
            p = node.next;
        }
    }
}
