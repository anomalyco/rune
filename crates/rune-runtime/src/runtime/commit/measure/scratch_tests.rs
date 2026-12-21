#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::{
    KB_INSET_POOL, KB_INSET_POOL_CAP, KB_INSET_TRIM_KEEP, SHADER_READS_CAP, SHADER_READS_SCRATCH,
    SHADER_READS_TRIM, ScratchBuf, ScratchSlot, acquire_keyboard_inset_read,
    recycle_shader_status_reads, rest_slot, shader_status_reads_epoch, take_shader_status_reads,
    take_slot, trim_slot, vec_cap_bytes,
};

fn run_isolated(f: impl FnOnce() + Send + 'static) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::spawn(f).join().expect("isolated scratch test thread panicked");
    }
    #[cfg(target_arch = "wasm32")]
    {
        f();
    }
}

#[derive(Default)]
struct TestBuf {
    items: Vec<usize>,
}

impl ScratchBuf for TestBuf {
    fn clear(&mut self) {
        self.items.clear();
    }
    fn cap(&mut self) {
        crate::runtime::rest::shrink_clear(&mut self.items, 16);
    }
    fn trim(&mut self) {
        crate::runtime::rest::shrink_clear(&mut self.items, 4);
    }
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.items)
    }
}

rune_core::tls::thread_local! {
    static TEST_SLOT: RefCell<ScratchSlot<TestBuf>> = const { RefCell::new(ScratchSlot::new()) };
}

fn rest_test_slot() {
    rest_slot(&TEST_SLOT);
}

fn trim_test_slot() {
    trim_slot(&TEST_SLOT);
}

fn kb_pool_count() -> usize {
    KB_INSET_POOL.with(|c| c.borrow().slots.iter().filter(|s| s.is_some()).count())
}

fn test_slot_cap() -> usize {
    TEST_SLOT.with(|c| c.borrow().buf.as_ref().map_or(0, |b| b.items.capacity()))
}

#[test]
fn keyboard_inset_read_reuses_unique_rc_and_resets_flag() {
    run_isolated(|| {
        let first = acquire_keyboard_inset_read();
        assert!(!first.get());
        first.set(true);
        let ptr = Rc::as_ptr(&first);
        drop(first);

        let second = acquire_keyboard_inset_read();
        assert!(!second.get(), "reused cell must reset to false");
        assert!(std::ptr::eq(Rc::as_ptr(&second), ptr), "unique pooled Rc must be reused");
        drop(second);

        run_thread_rest_hooks();
        assert_eq!(kb_pool_count(), 0);
        KB_INSET_POOL.with(|c| assert_eq!(c.borrow().lease.bytes(), 0));
    });
}

#[test]
fn keyboard_inset_read_isolates_concurrent_escaped_and_weak_refs() {
    run_isolated(|| {
        let a = acquire_keyboard_inset_read();
        let b = acquire_keyboard_inset_read();
        assert!(!Rc::ptr_eq(&a, &b));
        a.set(true);
        assert!(!b.get());

        // Escaped strong clone prevents reuse until reclaimed.
        let escaped = Rc::clone(&a);
        drop(a);
        let c = acquire_keyboard_inset_read();
        assert!(!Rc::ptr_eq(&c, &escaped));
        assert!(!Rc::ptr_eq(&c, &b));

        // Escaped Weak handle also prevents reuse.
        let weak = Rc::downgrade(&b);
        drop(b);
        let d = acquire_keyboard_inset_read();
        assert!(!weak.upgrade().is_some_and(|w| Rc::ptr_eq(&w, &d)));

        // Overflow past pool capacity still allocates a distinct handle safely.
        let e = acquire_keyboard_inset_read();
        assert!(!Rc::ptr_eq(&e, &c));
        assert!(!Rc::ptr_eq(&e, &d));
        assert_eq!(kb_pool_count(), KB_INSET_POOL_CAP);

        drop((c, d, e));
        run_thread_trim_hooks();
        assert!(kb_pool_count() <= KB_INSET_TRIM_KEEP);
        assert_eq!(Rc::strong_count(&escaped), 1, "trim must drop escaped slot from pool");

        run_thread_rest_hooks();
        assert_eq!(kb_pool_count(), 0);
        assert!(weak.upgrade().is_none());
        drop(escaped);
    });
}

#[test]
fn scratch_slot_reuses_caps_handles_reentrancy_unwind_and_hooks() {
    run_isolated(|| {
        let mut g = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
        g.items.extend(0..8);
        let ptr = g.items.as_ptr();
        drop(g);

        let mut g2 = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
        assert!(g2.items.is_empty());
        assert_eq!(g2.items.as_ptr(), ptr);

        // Nested take never panics and yields a disjoint buffer.
        {
            let mut inner = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
            assert!(inner.items.is_empty());
            inner.items.extend(0..64);
            assert!(g2.items.is_empty());
        }
        // Inner spike was capped to 16 on drop.
        let cap_after_inner = test_slot_cap();
        assert!(cap_after_inner > 0 && cap_after_inner <= 16);

        // Outer guard grows to 4 and drops; slot retains the larger capped buffer.
        g2.items.extend(0..4);
        drop(g2);
        assert_eq!(test_slot_cap(), cap_after_inner);

        // Trim hook while guard is live shrinks the returning buffer to its trim floor (4).
        let g3 = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
        run_thread_trim_hooks();
        drop(g3);
        assert!(test_slot_cap() > 0 && test_slot_cap() <= 4);

        // Rest hook while guard is live drops the returning buffer to 0.
        let g4 = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
        run_thread_rest_hooks();
        drop(g4);
        assert_eq!(test_slot_cap(), 0);

        // Panic unwind still clears and caps the buffer cleanly.
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut gp = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
                gp.items.extend(0..32);
                panic!("intentional unwind");
            }))
            .is_err()
        );
        let gp2 = take_slot(&TEST_SLOT, rest_test_slot, trim_test_slot);
        assert!(gp2.items.is_empty());
        assert!(gp2.items.capacity() <= 16);
        drop(gp2);
        run_thread_rest_hooks();
        assert_eq!(test_slot_cap(), 0);
    });
}

fn shader_slot_cap() -> usize {
    SHADER_READS_SCRATCH.with(|c| c.borrow().buf.as_ref().map_or(0, Vec::capacity))
}

#[test]
fn shader_status_reads_roundtrip_caps_and_rests() {
    run_isolated(|| {
        let (empty, epoch) = take_shader_status_reads();
        let epoch = epoch.expect("checkout epoch on live thread");
        recycle_shader_status_reads(empty, epoch);
        assert_eq!(shader_slot_cap(), 0);

        let mut v = Vec::with_capacity(SHADER_READS_CAP * 2);
        v.extend(1..=10);
        recycle_shader_status_reads(v, epoch);

        let (reused, epoch2) = take_shader_status_reads();
        let epoch2 = epoch2.expect("checkout epoch on live thread");
        assert!(reused.is_empty());
        assert!(reused.capacity() > 0 && reused.capacity() <= SHADER_READS_CAP);
        recycle_shader_status_reads(reused, epoch2);

        run_thread_rest_hooks();
        SHADER_READS_SCRATCH.with(|c| {
            let slot = c.borrow();
            assert!(slot.buf.is_none());
            assert_eq!(slot.lease.bytes(), 0);
        });
    });
}

#[test]
fn shader_status_reads_drops_when_rested_during_checkout() {
    run_isolated(|| {
        let (mut v, epoch) = take_shader_status_reads();
        let epoch = epoch.expect("checkout epoch on live thread");
        v.reserve(SHADER_READS_CAP);
        v.push(42);
        run_thread_rest_hooks();
        recycle_shader_status_reads(v, epoch);
        SHADER_READS_SCRATCH.with(|c| {
            let slot = c.borrow();
            assert!(slot.buf.is_none(), "rest-stale shader_status_reads must be dropped");
            assert_eq!(slot.lease.bytes(), 0);
        });
    });
}

#[test]
fn shader_status_reads_shrinks_when_trimmed_during_checkout() {
    run_isolated(|| {
        let (mut v, epoch) = take_shader_status_reads();
        let epoch = epoch.expect("checkout epoch on live thread");
        v.reserve(SHADER_READS_CAP * 2);
        v.push(7);
        run_thread_trim_hooks();
        recycle_shader_status_reads(v, epoch);
        let cap = shader_slot_cap();
        assert!(
            cap > 0 && cap <= SHADER_READS_TRIM,
            "trim-stale shader_status_reads must shrink to warm floor (got {cap})",
        );
        run_thread_rest_hooks();
        assert_eq!(shader_slot_cap(), 0);
    });
}

#[test]
fn shader_status_reads_epoch_registers_hooks_before_first_take() {
    run_isolated(|| {
        let epoch = shader_status_reads_epoch().expect("epoch on live thread");
        let v = Vec::with_capacity(SHADER_READS_CAP);
        run_thread_rest_hooks();
        recycle_shader_status_reads(v, epoch);
        assert_eq!(shader_slot_cap(), 0);
    });
}
