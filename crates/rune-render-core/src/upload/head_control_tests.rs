//! Unit tests for [`ManagedHeadTexture`] `Send + Sync` guarantees and lock-free thread-pinned
//! `wasm32` head texture ownership and disposal.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::ThreadId;

use rune_image::BlockFormat;

use super::{
    GpuHeadControl, ManagedHeadTexture, MipGroupProbe, OwnedMipGroupControl, OwnedMipGroupLease,
    PinnedBudgetAtlases, checked_block_phys_dims, checked_block_write_layout,
    checked_rgba_write_layout, max_mip_level_count, pinned,
};

/// `!Send + !Sync` mock GPU texture verifying every destroy and drop executes strictly on its
/// owning thread.
struct NonSendTex {
    _not_send: PhantomData<Rc<()>>,
    owner_tid: ThreadId,
    destroyed: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

impl NonSendTex {
    fn new(
        owner_tid: ThreadId,
        destroyed: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            _not_send: PhantomData,
            owner_tid,
            destroyed,
            dropped,
        }
    }
}

impl Drop for NonSendTex {
    fn drop(&mut self) {
        assert_eq!(
            std::thread::current().id(),
            self.owner_tid,
            "NonSendTex must only drop on its owning thread"
        );
        self.dropped.fetch_add(1, Ordering::AcqRel);
    }
}

fn destroy_non_send_tex(tex: NonSendTex) {
    assert_eq!(
        std::thread::current().id(),
        tex.owner_tid,
        "NonSendTex must only destroy on its owning thread"
    );
    tex.destroyed.fetch_add(1, Ordering::AcqRel);
    drop(tex);
}

struct PinnedTestControl {
    inbox: Arc<pinned::OwnerInbox>,
    id: u64,
    live: AtomicBool,
    supports_purgeable: bool,
    dispose: fn(&Arc<pinned::OwnerInbox>, u64, pinned::Disposition),
}

impl PinnedTestControl {
    fn new(
        inbox: Arc<pinned::OwnerInbox>,
        id: u64,
        supports_purgeable: bool,
        dispose: fn(&Arc<pinned::OwnerInbox>, u64, pinned::Disposition),
    ) -> Self {
        Self {
            inbox,
            id,
            live: AtomicBool::new(true),
            supports_purgeable,
            dispose,
        }
    }
}

impl GpuHeadControl for PinnedTestControl {
    fn set_volatile(&self) -> bool {
        false
    }

    fn make_non_volatile(&self) -> bool {
        if !self.live.load(Ordering::Acquire) {
            return false;
        }
        !self.supports_purgeable
    }

    fn purge_empty_for_test(&self) -> bool {
        false
    }

    fn release(&self) {
        if self.live.swap(false, Ordering::AcqRel) {
            (self.dispose)(&self.inbox, self.id, pinned::Disposition::Destroy);
        }
    }
}

impl Drop for PinnedTestControl {
    fn drop(&mut self) {
        if self.live.swap(false, Ordering::AcqRel) {
            (self.dispose)(&self.inbox, self.id, pinned::Disposition::DropOnly);
        }
    }
}

#[test]
fn managed_head_texture_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ManagedHeadTexture>();
    assert_send_sync::<PinnedBudgetAtlases>();
    assert_send_sync::<pinned::OwnerInbox>();
    assert_send_sync::<PinnedTestControl>();
}

#[test]
fn pinned_same_thread_release_and_drop_only() {
    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
    }
    fn dispose_entry(inbox: &Arc<pinned::OwnerInbox>, id: u64, disp: pinned::Disposition) {
        pinned::dispose(&OWNER, destroy_non_send_tex, inbox, id, disp);
    }

    let tid = std::thread::current().id();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));

    // 1. Explicit `release()` destroys and drops once on the owning thread.
    let (inbox1, id1) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    let h1: Arc<dyn GpuHeadControl> =
        Arc::new(PinnedTestControl::new(Arc::clone(&inbox1), id1, false, dispose_entry));
    assert!(inbox1.is_alive());
    assert!(!h1.set_volatile());
    assert!(!h1.purge_empty_for_test());
    assert!(h1.make_non_volatile());

    h1.release();
    assert_eq!(destroyed.load(Ordering::Acquire), 1);
    assert_eq!(dropped.load(Ordering::Acquire), 1);
    assert!(!h1.make_non_volatile());

    // Second release and final Drop are idempotent.
    h1.release();
    drop(h1);
    assert_eq!(destroyed.load(Ordering::Acquire), 1);
    assert_eq!(dropped.load(Ordering::Acquire), 1);

    // 2. Dropping without `release()` drops the handle without destroying the texture.
    let (inbox2, id2) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    assert_eq!(inbox1.thread_key(), inbox2.thread_key());
    let h2: Arc<dyn GpuHeadControl> =
        Arc::new(PinnedTestControl::new(Arc::clone(&inbox2), id2, true, dispose_entry));
    assert!(!h2.make_non_volatile());
    drop(h2);
    assert_eq!(destroyed.load(Ordering::Acquire), 1);
    assert_eq!(dropped.load(Ordering::Acquire), 2);
    assert_eq!(inbox1.pending_count(), 0);
}

#[test]
fn pinned_explicit_clear_reclaims_without_tls_drop_and_allows_recreation() {
    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
    }
    fn dispose_entry(inbox: &Arc<pinned::OwnerInbox>, id: u64, disp: pinned::Disposition) {
        pinned::dispose(&OWNER, destroy_non_send_tex, inbox, id, disp);
    }

    let tid = std::thread::current().id();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));

    let (inbox1, id1) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    let (_, id2) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    let h1: Arc<dyn GpuHeadControl> =
        Arc::new(PinnedTestControl::new(Arc::clone(&inbox1), id1, false, dispose_entry));

    // Simulate a queued off-thread `Destroy` for `id2` while `h1` stays live.
    inbox1.push(id2, pinned::Disposition::Destroy);
    assert_eq!(inbox1.pending_count(), 1);

    // Explicit owner teardown drains queued destroys and drops remaining handles immediately.
    pinned::clear_current_thread(&OWNER);
    assert!(!inbox1.is_alive());
    assert_eq!(inbox1.pending_count(), 0);
    assert_eq!(destroyed.load(Ordering::Acquire), 1);
    assert_eq!(dropped.load(Ordering::Acquire), 2);

    // Late release on the cleared handle is a safe no-op and does not enqueue.
    h1.release();
    drop(h1);
    assert_eq!(inbox1.pending_count(), 0);
    assert_eq!(destroyed.load(Ordering::Acquire), 1);
    assert_eq!(dropped.load(Ordering::Acquire), 2);

    // Creating a new texture on the same thread lazily initializes a fresh owner table/inbox.
    let (inbox2, id3) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    assert_ne!(inbox1.thread_key(), inbox2.thread_key());
    assert!(inbox2.is_alive());
    let h3: Arc<dyn GpuHeadControl> =
        Arc::new(PinnedTestControl::new(Arc::clone(&inbox2), id3, false, dispose_entry));
    h3.release();
    drop(h3);
    assert_eq!(destroyed.load(Ordering::Acquire), 2);
    assert_eq!(dropped.load(Ordering::Acquire), 3);
    pinned::clear_current_thread(&OWNER);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_off_thread_release_defers_destroy_to_owner_thread() {
    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
    }
    fn dispose_entry(inbox: &Arc<pinned::OwnerInbox>, id: u64, disp: pinned::Disposition) {
        pinned::dispose(&OWNER, destroy_non_send_tex, inbox, id, disp);
    }

    let tid = std::thread::current().id();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let (inbox, id) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    let ctrl: Arc<dyn GpuHeadControl> =
        Arc::new(PinnedTestControl::new(Arc::clone(&inbox), id, false, dispose_entry));

    let worker = std::thread::spawn(move || {
        assert!(ctrl.make_non_volatile());
        ctrl.release();
        assert!(!ctrl.make_non_volatile());
        drop(ctrl);
    });
    worker.join().unwrap();

    // Off-thread release never touched the `!Send` payload; it pushed onto the lock-free inbox.
    assert_eq!(destroyed.load(Ordering::Acquire), 0);
    assert_eq!(dropped.load(Ordering::Acquire), 0);
    assert_eq!(inbox.pending_count(), 1);

    pinned::drain_current_thread(&OWNER, destroy_non_send_tex);
    assert_eq!(destroyed.load(Ordering::Acquire), 1);
    assert_eq!(dropped.load(Ordering::Acquire), 1);
    assert_eq!(inbox.pending_count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_off_thread_drop_without_release_drops_without_destroy() {
    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
    }
    fn dispose_entry(inbox: &Arc<pinned::OwnerInbox>, id: u64, disp: pinned::Disposition) {
        pinned::dispose(&OWNER, destroy_non_send_tex, inbox, id, disp);
    }

    let tid = std::thread::current().id();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let (inbox, id) = pinned::insert(
        &OWNER,
        destroy_non_send_tex,
        NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
    );
    let ctrl: Arc<dyn GpuHeadControl> =
        Arc::new(PinnedTestControl::new(Arc::clone(&inbox), id, false, dispose_entry));

    std::thread::spawn(move || {
        drop(ctrl);
    })
    .join()
    .unwrap();

    assert_eq!(destroyed.load(Ordering::Acquire), 0);
    assert_eq!(dropped.load(Ordering::Acquire), 0);
    assert_eq!(inbox.pending_count(), 1);

    pinned::drain_current_thread(&OWNER, destroy_non_send_tex);
    assert_eq!(destroyed.load(Ordering::Acquire), 0);
    assert_eq!(dropped.load(Ordering::Acquire), 1);
    assert_eq!(inbox.pending_count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_owner_thread_exit_reclaims_and_ignores_late_off_thread_release() {
    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
    }
    fn dispose_entry(inbox: &Arc<pinned::OwnerInbox>, id: u64, disp: pinned::Disposition) {
        pinned::dispose(&OWNER, destroy_non_send_tex, inbox, id, disp);
    }

    let d1_destroyed = Arc::new(AtomicUsize::new(0));
    let d1_dropped = Arc::new(AtomicUsize::new(0));
    let d2_destroyed = Arc::new(AtomicUsize::new(0));
    let d2_dropped = Arc::new(AtomicUsize::new(0));

    let (tx_handles, rx_handles) = std::sync::mpsc::channel();
    let (tx_exit, rx_exit) = std::sync::mpsc::channel();

    let owner_handle = std::thread::spawn({
        let d1_destroyed = Arc::clone(&d1_destroyed);
        let d1_dropped = Arc::clone(&d1_dropped);
        let d2_destroyed = Arc::clone(&d2_destroyed);
        let d2_dropped = Arc::clone(&d2_dropped);
        move || {
            let tid = std::thread::current().id();
            let (inbox1, id1) = pinned::insert(
                &OWNER,
                destroy_non_send_tex,
                NonSendTex::new(tid, d1_destroyed, d1_dropped),
            );
            let (inbox2, id2) = pinned::insert(
                &OWNER,
                destroy_non_send_tex,
                NonSendTex::new(tid, d2_destroyed, d2_dropped),
            );
            let h1: Arc<dyn GpuHeadControl> =
                Arc::new(PinnedTestControl::new(Arc::clone(&inbox1), id1, false, dispose_entry));
            let h2: Arc<dyn GpuHeadControl> =
                Arc::new(PinnedTestControl::new(inbox2, id2, false, dispose_entry));
            tx_handles.send((inbox1, h1, h2)).unwrap();
            rx_exit.recv().unwrap();
        }
    });

    let (inbox, h1, h2) = rx_handles.recv().unwrap();
    h1.release();
    drop(h1);
    assert_eq!(inbox.pending_count(), 1);
    assert_eq!(d1_destroyed.load(Ordering::Acquire), 0);
    assert_eq!(d1_dropped.load(Ordering::Acquire), 0);

    tx_exit.send(()).unwrap();
    owner_handle.join().unwrap();

    assert!(!inbox.is_alive());
    assert_eq!(d1_destroyed.load(Ordering::Acquire), 1);
    assert_eq!(d1_dropped.load(Ordering::Acquire), 1);
    assert_eq!(d2_destroyed.load(Ordering::Acquire), 0);
    assert_eq!(d2_dropped.load(Ordering::Acquire), 1);
    assert_eq!(inbox.pending_count(), 0);

    // Late off-thread release/drop after owner exit must neither panic nor enqueue.
    h2.release();
    drop(h2);
    assert_eq!(d2_destroyed.load(Ordering::Acquire), 0);
    assert_eq!(d2_dropped.load(Ordering::Acquire), 1);
    assert_eq!(inbox.pending_count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_concurrent_workers_lock_free_push_and_drain() {
    rune_core::tls::thread_local! {
        static OWNER: RefCell<Option<pinned::OwnerTable<NonSendTex>>> = const { RefCell::new(None) };
    }
    fn dispose_entry(inbox: &Arc<pinned::OwnerInbox>, id: u64, disp: pinned::Disposition) {
        pinned::dispose(&OWNER, destroy_non_send_tex, inbox, id, disp);
    }

    const WORKERS: usize = 4;
    const PER_WORKER: usize = 32;

    let tid = std::thread::current().id();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut batches: Vec<Vec<(Arc<dyn GpuHeadControl>, bool)>> = Vec::with_capacity(WORKERS);
    let mut inbox_ref = None;

    for _ in 0..WORKERS {
        let mut batch = Vec::with_capacity(PER_WORKER);
        for i in 0..PER_WORKER {
            let (inbox, id) = pinned::insert(
                &OWNER,
                destroy_non_send_tex,
                NonSendTex::new(tid, Arc::clone(&destroyed), Arc::clone(&dropped)),
            );
            inbox_ref = Some(Arc::clone(&inbox));
            let ctrl: Arc<dyn GpuHeadControl> =
                Arc::new(PinnedTestControl::new(inbox, id, false, dispose_entry));
            batch.push((ctrl, i % 2 == 0));
        }
        batches.push(batch);
    }

    let handles: Vec<_> = batches
        .into_iter()
        .map(|batch| {
            std::thread::spawn(move || {
                for (ctrl, do_release) in batch {
                    if do_release {
                        ctrl.release();
                    }
                    drop(ctrl);
                }
            })
        })
        .collect();

    // Concurrently drain on the owning thread while workers push onto the Treiber stack.
    for _ in 0..16 {
        pinned::drain_current_thread(&OWNER, destroy_non_send_tex);
        std::thread::yield_now();
    }
    for h in handles {
        h.join().unwrap();
    }
    pinned::drain_current_thread(&OWNER, destroy_non_send_tex);

    let total = WORKERS * PER_WORKER;
    assert_eq!(destroyed.load(Ordering::Acquire), total / 2);
    assert_eq!(dropped.load(Ordering::Acquire), total);
    assert_eq!(inbox_ref.unwrap().pending_count(), 0);
}

#[test]
fn checked_copy_layouts_reject_invalid_astc_zero_dims_u32_max_overflow_and_short_slices() {
    assert_eq!(max_mip_level_count(0, 0), 0);
    assert_eq!(max_mip_level_count(0, 16), 0);
    assert_eq!(max_mip_level_count(16, 0), 0);
    assert_eq!(max_mip_level_count(1, 1), 1);
    assert_eq!(max_mip_level_count(2, 1), 2);
    assert_eq!(max_mip_level_count(4, 4), 3);
    assert_eq!(max_mip_level_count(8, 4), 4);
    assert_eq!(max_mip_level_count(u32::MAX, 1), 32);

    for invalid in [
        BlockFormat::Astc { w: 0, h: 0 },
        BlockFormat::Astc { w: 0, h: 4 },
        BlockFormat::Astc { w: 3, h: 3 },
        BlockFormat::Astc { w: 7, h: 7 },
        BlockFormat::Astc { w: 16, h: 16 },
    ] {
        assert_eq!(checked_block_phys_dims(invalid, 4, 4, 8192), None);
        assert_eq!(checked_block_write_layout(invalid, 4, 4, 8192, 1024), None);
    }

    assert_eq!(checked_block_phys_dims(BlockFormat::Bc7, 0, 4, 8192), None);
    assert_eq!(checked_block_phys_dims(BlockFormat::Bc7, 4, 0, 8192), None);
    assert_eq!(checked_block_phys_dims(BlockFormat::Bc7, u32::MAX, 4, u32::MAX), None);
    assert_eq!(checked_block_phys_dims(BlockFormat::Bc7, 4, u32::MAX, u32::MAX), None);
    assert_eq!(
        checked_block_phys_dims(BlockFormat::Astc { w: 12, h: 12 }, u32::MAX, 12, u32::MAX),
        None
    );
    assert_eq!(checked_block_phys_dims(BlockFormat::Astc { w: 12, h: 12 }, 13, 12, 16), None);
    assert_eq!(checked_block_phys_dims(BlockFormat::Bc7, 1, 1, 8), Some((4, 4)));
    assert_eq!(checked_block_phys_dims(BlockFormat::Astc { w: 6, h: 6 }, 13, 7, 64), Some((18, 12)));

    // Block row-byte overflow (`(0xFFFF_FFFC / 4) * 16` overflows `u32`).
    assert_eq!(
        checked_block_write_layout(BlockFormat::Bc7, u32::MAX - 3, 4, u32::MAX, usize::MAX),
        None
    );
    assert_eq!(checked_block_write_layout(BlockFormat::Bc7, 8, 8, 64, 63), None);
    assert_eq!(checked_block_write_layout(BlockFormat::Bc7, 8, 8, 64, 64), Some((8, 8, 32, 2)));
    assert_eq!(
        checked_block_write_layout(BlockFormat::Astc { w: 6, h: 6 }, 13, 7, 64, 95),
        None
    );
    assert_eq!(
        checked_block_write_layout(BlockFormat::Astc { w: 6, h: 6 }, 13, 7, 64, 96),
        Some((18, 12, 48, 2))
    );

    assert_eq!(checked_rgba_write_layout(0, 4, 64, 64), None);
    assert_eq!(checked_rgba_write_layout(4, 0, 64, 64), None);
    assert_eq!(checked_rgba_write_layout(65, 1, 64, 1024), None);
    assert_eq!(checked_rgba_write_layout(0x4000_0000, 1, u32::MAX, usize::MAX), None);
    assert_eq!(checked_rgba_write_layout(u32::MAX, 1, u32::MAX, usize::MAX), None);
    assert_eq!(checked_rgba_write_layout(0x3FFF_FFFF, 0xFFFF_FFFF, u32::MAX, 16), None);
    assert_eq!(checked_rgba_write_layout(8, 4, 64, 127), None);
    assert_eq!(checked_rgba_write_layout(8, 4, 64, 128), Some(32));
    assert_eq!(checked_rgba_write_layout(8, 4, 64, 256), Some(32));
}

#[test]
fn owned_mip_group_lease_disarms_on_sibling_mip_growth_and_releases_all_on_budget_evict() {
    struct ProbeState {
        destroyed: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        #[cfg(not(target_arch = "wasm32"))]
        volatile: Arc<AtomicBool>,
    }
    fn make_probe() -> (MipGroupProbe, ProbeState) {
        let destroyed = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        #[cfg(not(target_arch = "wasm32"))]
        let volatile = Arc::new(AtomicBool::new(false));
        let probe = MipGroupProbe {
            destroyed: Arc::clone(&destroyed),
            dropped: Arc::clone(&dropped),
            #[cfg(not(target_arch = "wasm32"))]
            volatile: Arc::clone(&volatile),
        };
        (
            probe,
            ProbeState {
                destroyed,
                dropped,
                #[cfg(not(target_arch = "wasm32"))]
                volatile,
            },
        )
    }

    let group = OwnedMipGroupControl::new(true);
    let (p0, s0) = make_probe();
    assert_eq!(group.upsert_probe_for_test(0, p0, 100), 100);
    let lease0 = OwnedMipGroupLease::new(Arc::clone(&group));

    // Growing the group with sibling mip 1 disarms lease0 before replacing the attachment.
    let (p1, s1) = make_probe();
    assert_eq!(group.upsert_probe_for_test(1, p1, 40), 140);
    assert_eq!((group.mip_count_for_test(), group.total_bytes_for_test()), (2, 140));
    let lease1 = OwnedMipGroupLease::new(Arc::clone(&group));
    lease0.disarm_for_replace();

    // Superseded lease callbacks are no-ops and leave both sibling mips live and non-volatile.
    lease0.release();
    assert!(!lease0.set_volatile());
    assert!(!lease0.make_non_volatile());
    assert!(!lease0.purge_empty_for_test());
    assert_eq!((s0.destroyed.load(Ordering::Acquire), s0.dropped.load(Ordering::Acquire)), (0, 0));
    assert_eq!((s1.destroyed.load(Ordering::Acquire), s1.dropped.load(Ordering::Acquire)), (0, 0));

    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(!s0.volatile.load(Ordering::Acquire) && !s1.volatile.load(Ordering::Acquire));
        assert!(lease1.set_volatile());
        assert!(s0.volatile.load(Ordering::Acquire) && s1.volatile.load(Ordering::Acquire));
        assert!(lease1.make_non_volatile());
        assert!(!s0.volatile.load(Ordering::Acquire) && !s1.volatile.load(Ordering::Acquire));
    }

    // Replacing mip 0 destroys only the displaced mip 0 entry; sibling mip 1 stays alive.
    let (p0b, s0b) = make_probe();
    assert_eq!(group.upsert_probe_for_test(0, p0b, 120), 160);
    assert_eq!((s0.destroyed.load(Ordering::Acquire), s0.dropped.load(Ordering::Acquire)), (1, 1));
    assert_eq!((s0b.destroyed.load(Ordering::Acquire), s1.destroyed.load(Ordering::Acquire)), (0, 0));

    // Removing mip 1 drops its handle without destroying mip 1 or sibling mip 0.
    assert_eq!(group.remove_mip(1), (true, Some(120)));
    assert_eq!(group.remove_mip(9), (false, Some(120)));
    assert_eq!((s1.destroyed.load(Ordering::Acquire), s1.dropped.load(Ordering::Acquire)), (0, 1));
    assert_eq!(s0b.destroyed.load(Ordering::Acquire), 0);

    // Real eviction through the active lease destroys every remaining mip in the group.
    let (p2, s2) = make_probe();
    assert_eq!(group.upsert_probe_for_test(2, p2, 25), 145);
    lease1.release();
    lease1.release();
    assert_eq!((s0b.destroyed.load(Ordering::Acquire), s0b.dropped.load(Ordering::Acquire)), (1, 1));
    assert_eq!((s2.destroyed.load(Ordering::Acquire), s2.dropped.load(Ordering::Acquire)), (1, 1));
    assert_eq!(group.mip_count_for_test(), 0);
    assert_eq!(group.remove_mip(0), (false, None));

    // Non-purgeable group returns false from set_volatile, true from make_non_volatile while live.
    let group2 = OwnedMipGroupControl::new(false);
    let (p3, s3) = make_probe();
    assert_eq!(group2.upsert_probe_for_test(0, p3, 64), 64);
    let lease2 = OwnedMipGroupLease::new(Arc::clone(&group2));
    assert!(!lease2.set_volatile());
    assert!(lease2.make_non_volatile());
    assert_eq!(group2.remove_mip(0), (true, None));
    assert_eq!((s3.destroyed.load(Ordering::Acquire), s3.dropped.load(Ordering::Acquire)), (0, 1));
    assert!(!lease2.make_non_volatile());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn owned_mip_group_control_with_slot_evicts_once_on_active_release() {
    let group = OwnedMipGroupControl::new_with_slot(true, None, 42);
    let destroyed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let probe = MipGroupProbe {
        destroyed: Arc::clone(&destroyed),
        dropped: Arc::clone(&dropped),
        volatile: Arc::new(AtomicBool::new(false)),
    };
    assert_eq!(group.upsert_probe_for_test(0, probe, 128), 128);
    let old_lease = OwnedMipGroupLease::new(Arc::clone(&group));
    let active_lease = OwnedMipGroupLease::new(Arc::clone(&group));
    old_lease.disarm_for_replace();
    old_lease.release();
    assert_eq!(group.evict_count_for_test(), 0);
    assert_eq!(destroyed.load(Ordering::Acquire), 0);

    active_lease.release();
    active_lease.release();
    assert_eq!(group.evict_count_for_test(), 1);
    assert_eq!((destroyed.load(Ordering::Acquire), dropped.load(Ordering::Acquire)), (1, 1));
    assert_eq!(group.mip_count_for_test(), 0);
}
