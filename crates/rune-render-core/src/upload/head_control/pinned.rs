//! Lock-free per-owner-thread disposal inbox and thread-local handle table used on `wasm32` (and
//! in multi-threaded unit tests) so `!Send + !Sync` `wgpu::Texture` handles remain strictly pinned
//! to the thread that owns the WebGPU/WebGL2 device without blocking locks (`memory.atomic.wait`
//! is forbidden on browser main threads under `wasm32 +atomics`).

use std::cell::RefCell;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use rune_core::tls::LocalKey;

use rune_core::fx::FxHashMap;

static NEXT_THREAD_KEY: AtomicU64 = AtomicU64::new(1);
static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Disposition {
    /// Explicit `GpuHeadControl::release()`: retire/destroy the GPU texture on its owning thread.
    Destroy,
    /// Dropped without `release()`: drop the cloned handle on its owning thread without destroying
    /// a texture that `Renderer` may still be drawing.
    DropOnly,
}

struct DropNode {
    id: u64,
    disposition: Disposition,
    next: *mut DropNode,
}

/// Lock-free per-owner-thread disposal inbox (`Send + Sync`, zero `Mutex`, zero `atomic.wait`).
///
/// Off-thread producers push `(id, disposition)` nodes via a lock-free Treiber stack CAS loop. The
/// owning thread drains the entire chain in one wait-free `swap(null, AcqRel)` (immune to ABA
/// because nodes are never popped individually).
pub(super) struct OwnerInbox {
    thread_key: u64,
    alive: AtomicBool,
    head: AtomicPtr<DropNode>,
    #[cfg(test)]
    pending_count: AtomicUsize,
}

impl OwnerInbox {
    fn new() -> Self {
        Self {
            thread_key: NEXT_THREAD_KEY.fetch_add(1, Ordering::Relaxed),
            alive: AtomicBool::new(true),
            head: AtomicPtr::new(ptr::null_mut()),
            #[cfg(test)]
            pending_count: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub(super) fn thread_key(&self) -> u64 {
        self.thread_key
    }

    #[inline]
    fn has_pending(&self) -> bool {
        !self.head.load(Ordering::Acquire).is_null()
    }

    /// Enqueues a deferred off-thread disposal without blocking (`memory.atomic.wait` is never
    /// called, so browser main threads and workers cannot trap or deadlock).
    #[allow(unsafe_code)]
    pub(super) fn push(&self, id: u64, disposition: Disposition) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        #[cfg(test)]
        self.pending_count.fetch_add(1, Ordering::Release);
        let node = Box::into_raw(Box::new(DropNode {
            id,
            disposition,
            next: ptr::null_mut(),
        }));
        let mut cur = self.head.load(Ordering::Relaxed);
        loop {
            // SAFETY: `node` was just allocated via `Box::into_raw` and is uniquely owned by this
            // thread until `compare_exchange_weak` publishes it into `self.head`.
            unsafe {
                (*node).next = cur;
            }
            match self.head.compare_exchange_weak(
                cur,
                node,
                Ordering::Release,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically detaches and reclaims every queued node in wait-free O(1) atomic work.
    #[allow(unsafe_code)]
    fn take_all(&self) -> Vec<(u64, Disposition)> {
        let mut head = self.head.swap(ptr::null_mut(), Ordering::AcqRel);
        if head.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        while !head.is_null() {
            // SAFETY: `self.head.swap(null, AcqRel)` transferred exclusive ownership of this
            // singly-linked chain of `Box::into_raw`-allocated `DropNode`s to this call.
            let node = unsafe { Box::from_raw(head) };
            head = node.next;
            out.push((node.id, node.disposition));
        }
        #[cfg(test)]
        self.pending_count.fetch_sub(out.len(), Ordering::AcqRel);
        out
    }

    fn close_and_take_all(&self) -> Vec<(u64, Disposition)> {
        self.alive.store(false, Ordering::Release);
        self.take_all()
    }

    #[cfg(test)]
    pub(super) fn pending_count(&self) -> usize {
        self.pending_count.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Drop for OwnerInbox {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let mut head = *self.head.get_mut();
        while !head.is_null() {
            // SAFETY: `&mut self` guarantees exclusive access on `Drop`; every node still in
            // `self.head` was allocated via `Box::into_raw` in `push` and has not been freed.
            let node = unsafe { Box::from_raw(head) };
            head = node.next;
        }
    }
}

pub(super) struct OwnerTable<T> {
    inbox: Arc<OwnerInbox>,
    items: FxHashMap<u64, T>,
    destroy: fn(T),
}

impl<T> OwnerTable<T> {
    fn new(destroy: fn(T)) -> Self {
        Self {
            inbox: Arc::new(OwnerInbox::new()),
            items: FxHashMap::default(),
            destroy,
        }
    }

    #[inline]
    fn inbox(&self) -> &Arc<OwnerInbox> {
        &self.inbox
    }

    #[inline]
    fn thread_key(&self) -> u64 {
        self.inbox.thread_key()
    }

    fn insert(&mut self, id: u64, item: T) {
        self.items.insert(id, item);
    }

    fn remove(&mut self, id: u64) -> Option<T> {
        self.items.remove(&id)
    }

    fn take_batch(&mut self, pending: Vec<(u64, Disposition)>) -> Vec<(T, Disposition)> {
        let mut out = Vec::with_capacity(pending.len());
        for (id, disp) in pending {
            if let Some(item) = self.items.remove(&id) {
                out.push((item, disp));
            }
        }
        out
    }
}

impl<T> Drop for OwnerTable<T> {
    fn drop(&mut self) {
        let pending = self.inbox.close_and_take_all();
        let destroy = self.destroy;
        for (id, disp) in pending {
            if let Some(item) = self.items.remove(&id) {
                match disp {
                    Disposition::Destroy => destroy(item),
                    Disposition::DropOnly => drop(item),
                }
            }
        }
        self.items.clear();
    }
}

pub(super) fn drain_current_thread<T: 'static>(
    owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
    destroy: fn(T),
) {
    let Ok(Some(inbox)) = owner.try_with(|cell| {
        let borrow = cell.borrow();
        let table = borrow.as_ref()?;
        table.inbox().has_pending().then(|| Arc::clone(table.inbox()))
    }) else {
        return;
    };
    let pending = inbox.take_all();
    if pending.is_empty() {
        return;
    }
    let batch = owner
        .try_with(|cell| {
            cell.borrow_mut()
                .as_mut()
                .map(|table| table.take_batch(pending))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    for (item, disp) in batch {
        match disp {
            Disposition::Destroy => destroy(item),
            Disposition::DropOnly => drop(item),
        }
    }
}

/// Explicitly closes and drops the current thread's [`OwnerTable`], running pending `Destroy`
/// disposals and dropping any remaining handles on the owning thread without waiting for Wasm TLS
/// destructors.
pub(super) fn clear_current_thread<T: 'static>(
    owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
) {
    let taken = owner
        .try_with(|cell| cell.borrow_mut().take())
        .ok()
        .flatten();
    drop(taken);
}

pub(super) fn insert<T: 'static>(
    owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
    destroy: fn(T),
    item: T,
) -> (Arc<OwnerInbox>, u64) {
    drain_current_thread(owner, destroy);
    let id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
    let inbox = owner.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let table = borrow.get_or_insert_with(|| OwnerTable::new(destroy));
        table.insert(id, item);
        Arc::clone(table.inbox())
    });
    (inbox, id)
}

pub(super) fn dispose<T: 'static>(
    owner: &'static LocalKey<RefCell<Option<OwnerTable<T>>>>,
    destroy: fn(T),
    inbox: &Arc<OwnerInbox>,
    id: u64,
    disposition: Disposition,
) {
    let on_owner_thread = owner
        .try_with(|cell| {
            cell.borrow()
                .as_ref()
                .is_some_and(|table| table.thread_key() == inbox.thread_key())
        })
        .unwrap_or(false);
    if on_owner_thread {
        drain_current_thread(owner, destroy);
        let item = owner
            .try_with(|cell| cell.borrow_mut().as_mut().and_then(|table| table.remove(id)))
            .ok()
            .flatten();
        if let Some(item) = item {
            match disposition {
                Disposition::Destroy => destroy(item),
                Disposition::DropOnly => drop(item),
            }
        }
    } else {
        inbox.push(id, disposition);
    }
}
