use super::*;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The section table is process-wide, so tests that fill it take turns and start empty.
fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    lock_sections().clear();
    guard
}

/// The contributed sections' names, in the order they sit in the table.
fn section_names() -> Vec<&'static str> {
    lock_sections().iter().map(|(name, _)| *name).collect()
}

/// Runs `count` dumps on a thread the test can time out on: a runner that deadlocks on its own
/// table, or keeps going over what a section contributes, fails here instead of hanging the binary.
fn dumps(count: usize) -> Vec<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut outs = Vec::with_capacity(count);
        for _ in 0..count {
            let mut out = String::new();
            run_sections(&mut out);
            outs.push(out);
        }
        tx.send(outs).ok();
    });
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the section runner deadlocked or looped on its own table")
}

const OUTER: usize = 0x1000_0000;
const NESTED: usize = 0x2000_0000;

/// A host whose regions come from the heap and which asks the sampler for more from every call,
/// as a stack walk or a thread's start can. Each call is logged with whether the lock was held.
struct Fake<'a> {
    sampler: &'a Sampler,
    calls: RefCell<Vec<(&'static str, bool)>>,
    regions: RefCell<Vec<(usize, usize)>>,
    released: RefCell<Vec<(usize, usize)>>,
    fail_live: Cell<bool>,
    panic_in_capture: Cell<bool>,
    panic_in_zeroed: Cell<bool>,
}

impl<'a> Fake<'a> {
    fn new(sampler: &'a Sampler) -> Self {
        Fake {
            sampler,
            calls: RefCell::default(),
            regions: RefCell::default(),
            released: RefCell::default(),
            fail_live: Cell::new(false),
            panic_in_capture: Cell::new(false),
            panic_in_zeroed: Cell::new(false),
        }
    }

    fn call(&self, name: &'static str) {
        self.calls.borrow_mut().push((name, self.sampler.lock.load(Relaxed)));
        // Outside the mark this would spin on a lock the thread may hold, so check before asking.
        assert!(inside(), "{name} ran with the thread unmarked");
        self.sampler.allocated(self, NESTED, INTERVAL);
        self.sampler.freed(OUTER);
    }

    fn log(&self) -> Vec<(&'static str, bool)> {
        self.calls.borrow().clone()
    }

    fn layout(size: usize) -> Layout {
        Layout::from_size_align(size, 4096).unwrap()
    }
}

impl Host for Fake<'_> {
    fn capture(&self, frames: &mut [usize; FRAMES]) -> usize {
        self.call("capture");
        assert!(!self.panic_in_capture.get(), "capture failed");
        frames[..3].copy_from_slice(&[0x10, 0x20, 0x30]);
        3
    }

    fn zeroed(&self, size: usize) -> *mut u8 {
        self.call("zeroed");
        assert!(!self.panic_in_zeroed.get(), "zeroed failed while locked");
        if self.fail_live.get() && size == LIVE * size_of::<Live>() {
            return std::ptr::null_mut();
        }
        // SAFETY: a nonzero size and a valid alignment.
        let region = unsafe { alloc_zeroed(Self::layout(size)) };
        self.regions.borrow_mut().push((region as usize, size));
        region
    }

    fn release(&self, region: *mut u8, size: usize) {
        self.call("release");
        self.regions.borrow_mut().retain(|&(r, _)| r != region as usize);
        self.released.borrow_mut().push((region as usize, size));
        // SAFETY: made by `zeroed` above with this size.
        unsafe { dealloc(region, Self::layout(size)) };
    }

    fn start_dumper(&self) {
        self.call("start_dumper");
    }
}

impl Drop for Fake<'_> {
    fn drop(&mut self) {
        for &(region, size) in self.regions.borrow().iter() {
            // SAFETY: made by `zeroed` and not released; the sampler is this test's own.
            unsafe { dealloc(region as *mut u8, Self::layout(size)) };
        }
    }
}

/// The live samples, as (block, weight, its site's live bytes).
fn live(s: &Sampler) -> Vec<(usize, usize, i64)> {
    let mut out = Vec::with_capacity(16);
    let _guard = s.lock();
    // SAFETY: `_guard` holds the lock.
    let t = unsafe { &*s.tables.get() };
    for j in 0..if t.live.is_null() { 0 } else { LIVE } {
        // SAFETY: `j < LIVE` in a made table.
        let l = unsafe { *t.live.add(j) };
        if l.ptr > 1 {
            // SAFETY: a recorded site index.
            out.push((l.ptr, l.weight, unsafe { (*t.sites.add(l.site as usize)).live_bytes }));
        }
    }
    out
}

#[test]
fn a_request_made_while_sampling_passes_through_without_taking_the_lock() {
    static S: Sampler = Sampler::new();
    let host = Fake::new(&S);
    S.allocated(&host, OUTER, INTERVAL);
    assert_eq!(host.log(), [("capture", false), ("zeroed", true), ("zeroed", true), ("start_dumper", false)]);
    assert_eq!(live(&S), [(OUTER, INTERVAL, INTERVAL as i64)]);
    assert!(!inside());
    assert!(!S.lock.load(Relaxed));
}

#[test]
fn the_dumper_starts_once_after_unlocking() {
    static S: Sampler = Sampler::new();
    let host = Fake::new(&S);
    for i in 0..3 {
        S.allocated(&host, OUTER + i * 64, INTERVAL);
    }
    let calls = host.log();
    assert_eq!(calls.iter().filter(|c| c.0 == "start_dumper").collect::<Vec<_>>(), [&("start_dumper", false)]);
    assert_eq!(calls.iter().filter(|c| c.0 == "zeroed").count(), 2);
    assert!(S.ready.load(Acquire));
    assert_eq!(live(&S).len(), 3);
}

#[test]
fn a_failed_live_table_gives_back_the_site_table() {
    static S: Sampler = Sampler::new();
    let host = Fake::new(&S);
    host.fail_live.set(true);
    S.allocated(&host, OUTER, INTERVAL);
    assert!(host.regions.borrow().is_empty());
    assert_eq!(host.released.borrow().iter().map(|r| r.1).collect::<Vec<_>>(), [SITES * size_of::<Site>()]);
    assert_eq!(host.log(), [("capture", false), ("zeroed", true), ("zeroed", true), ("release", true)]);
    assert!(!S.ready.load(Acquire));
    assert!(live(&S).is_empty());

    host.fail_live.set(false);
    S.allocated(&host, OUTER, INTERVAL);
    assert_eq!(host.log().iter().filter(|c| c.0 == "start_dumper").count(), 1);
    assert_eq!(live(&S), [(OUTER, INTERVAL, INTERVAL as i64)]);
}

#[test]
fn the_mark_clears_when_sampling_unwinds() {
    static S: Sampler = Sampler::new();
    let host = Fake::new(&S);
    host.panic_in_capture.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| S.allocated(&host, OUTER, INTERVAL))).is_err());
    assert!(!inside());
    assert!(!S.lock.load(Relaxed));

    host.panic_in_capture.set(false);
    S.allocated(&host, OUTER, INTERVAL);
    assert_eq!(live(&S), [(OUTER, INTERVAL, INTERVAL as i64)]);
}

#[test]
fn sampler_guard_releases_spinlock_on_unwind_and_recovers() {
    static S: Sampler = Sampler::new();
    assert!(catch_unwind(|| {
        let _guard = S.lock();
        assert!(S.lock.load(Relaxed));
        panic!("unwind under SamplerGuard");
    })
    .is_err());
    assert!(!S.lock.load(Relaxed), "SamplerGuard must unlock on unwind");

    let host = Fake::new(&S);
    host.panic_in_zeroed.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| S.allocated(&host, OUTER, INTERVAL))).is_err());
    assert!(!S.lock.load(Relaxed), "unwind inside locked record() must release spinlock");
    assert!(!inside(), "unwind inside allocated() must clear thread-local Inside mark");

    host.panic_in_zeroed.set(false);
    S.allocated(&host, OUTER, INTERVAL);
    assert_eq!(live(&S), [(OUTER, INTERVAL, INTERVAL as i64)]);
    let sites = collect_live_sites(&S);
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].live_bytes, INTERVAL as i64);

    S.freed(OUTER);
    assert!(collect_live_sites(&S).is_empty(), "freed site with 0 live_bytes is omitted");
    assert_eq!(align_of::<AlignedFilter>(), 64);
    let filter_off = std::mem::offset_of!(Sampler, filter);
    let lock_off = std::mem::offset_of!(Sampler, lock);
    assert_eq!(filter_off % 64, 0);
    assert_ne!(lock_off / 64, filter_off / 64);
    assert!(lock_off >= filter_off + size_of::<AlignedFilter>() || lock_off + 64 <= filter_off);
}

#[test]
fn the_guard_clears_its_mark_on_unwind_and_a_nested_one_leaves_it() {
    assert!(catch_unwind(|| {
        let _inside = Inside::enter();
        panic!("unwinding");
    })
    .is_err());
    assert!(!inside());

    let outer = Inside::enter();
    assert!(outer.is_some());
    let nested = Inside::enter();
    assert!(nested.is_none());
    drop(nested);
    assert!(inside());
    drop(outer);
    assert!(!inside());
}

#[test]
fn a_freed_sample_leaves_its_site_and_others_stay() {
    static S: Sampler = Sampler::new();
    let host = Fake::new(&S);
    S.allocated(&host, OUTER, INTERVAL);
    S.allocated(&host, OUTER + 64, 2 * INTERVAL);
    S.freed(OUTER);
    S.freed(0x3000_0000);
    assert_eq!(live(&S), [(OUTER + 64, 2 * INTERVAL, 2 * INTERVAL as i64)]);
}

#[test]
fn small_requests_sample_once_per_interval() {
    // Up to a sample first, so the countdown starts full whatever this thread allocated before;
    // nothing below allocates.
    while due(1).is_none() {}
    let picked = [(); 8].map(|_| due(INTERVAL / 4));
    assert_eq!(picked, [None, None, None, Some(INTERVAL), None, None, None, Some(INTERVAL)]);
    assert_eq!(due(INTERVAL + 1), Some(INTERVAL + 1));
}

#[test]
fn a_panicking_section_leaves_the_ones_after_it_and_the_table_intact() {
    let _exclusive = exclusive();
    push_section("before", || "one\n".to_owned());
    push_section("bad", || panic!("section panicked"));
    push_section("after", || "three\n".to_owned());

    let mut out = String::new();
    run_sections(&mut out);
    assert_eq!(out, "section before\none\nsection bad\n(panicked)\nsection after\nthree\n");
    // The panic doesn't cost the table its sections: the next dump has them all again.
    assert_eq!(section_names(), ["before", "bad", "after"]);
}

#[test]
fn a_section_that_contributes_another_does_not_deadlock_and_runs_it_on_the_next_dump() {
    let _exclusive = exclusive();
    // A section reaching for the table would deadlock on the lock a naive runner holds.
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let once = Arc::new(AtomicBool::new(false));
    let flag = once.clone();
    push_section("first", move || {
        if !flag.swap(true, Relaxed) {
            push_section("added", || "added\n".to_owned());
        }
        "first\n".to_owned()
    });
    push_section("second", || "second\n".to_owned());

    let outs = dumps(2);
    assert_eq!(outs[0], "section first\nfirst\nsection second\nsecond\n");
    // What a section contributes while a dump runs goes after the ones that ran, and runs on the
    // next dump, in the order it was made.
    assert_eq!(outs[1], "section first\nfirst\nsection second\nsecond\nsection added\nadded\n");
    assert_eq!(section_names(), ["first", "second", "added"]);
}

#[test]
fn a_section_that_contributes_every_time_finishes_its_dump() {
    let _exclusive = exclusive();
    // Each dump runs the sections it took, once, whatever they add: a section that always
    // contributes another can't keep a dump (or the dumper's thread) going.
    push_section("always", || {
        push_section("again", || "again\n".to_owned());
        "always\n".to_owned()
    });
    let outs = dumps(2);
    assert_eq!(outs[0], "section always\nalways\n");
    assert_eq!(outs[1], "section always\nalways\nsection again\nagain\n");
}

#[test]
fn hashes_stay_inside_their_tables_at_this_width() {
    assert!(SITES.is_power_of_two() && LIVE.is_power_of_two() && FILTER_BITS.is_power_of_two());
    assert_eq!(GOLDEN % 2, 1);
    let ptrs = [0, 1, 16, 0xdead_bee0, OUTER, usize::MAX >> 1, usize::MAX - 15, usize::MAX];
    for ptr in ptrs {
        let (word, bit) = filter_bit(ptr);
        assert!(word < FILTER_BITS / 64);
        assert_eq!(bit.count_ones(), 1);
        assert!(live_slot(ptr) < LIVE);
        #[cfg(target_pointer_width = "64")]
        {
            let h = (ptr >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - 22);
            assert_eq!((word, bit), (h / 64, 1 << (h % 64)), "filter at {ptr:x} moved from the 64-bit formula");
            assert_eq!(live_slot(ptr), (ptr >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) & (LIVE - 1));
        }
    }
    assert_eq!(site_hash(&[]), 0xcbf2_9ce4_8422_2325 | 1);
    assert_eq!(site_hash(&[0x10, 0x20]) % 2, 1);
    assert_ne!(site_hash(&[0x10, 0x20]), site_hash(&[0x20, 0x10]));
    assert_eq!(size_of::<Live>(), 3 * size_of::<usize>());
}

#[test]
fn heap_lock_guard_skips_unlock_on_failed_lock_and_unlocks_on_drop_and_unwind() {
    let unlocks = Cell::new(0usize);
    let last_unlocked = Cell::new(0usize);
    let walked = Cell::new(0usize);
    let mut regions = [(0usize, 0u32, 0u32); 2];
    let mut big = [(0usize, 0usize); 2];

    // Failed lock must neither construct/drop a guard (no unlock) nor step the walker.
    let skipped = walk_locked_heap(
        0x1111usize,
        &mut regions,
        &mut big,
        |_| false,
        |h| {
            unlocks.set(unlocks.get() + 1);
            last_unlocked.set(h);
        },
        |_| {
            walked.set(walked.get() + 1);
            None
        },
    );
    assert_eq!(skipped, None);
    assert_eq!(unlocks.get(), 0);
    assert_eq!(walked.get(), 0);

    // Normal guard drop unlocks once with the acquired handle.
    let guard = HeapLockGuard::acquire(
        0x2222usize,
        |_| true,
        |h| {
            unlocks.set(unlocks.get() + 1);
            last_unlocked.set(h);
        },
    );
    assert!(guard.is_some());
    assert_eq!(unlocks.get(), 0);
    drop(guard);
    assert_eq!(unlocks.get(), 1);
    assert_eq!(last_unlocked.get(), 0x2222);

    // Panic during walk still runs `HeapLockGuard::drop` and unlocks once.
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        walk_locked_heap(
            0x3333usize,
            &mut regions,
            &mut big,
            |_| true,
            |h| {
                unlocks.set(unlocks.get() + 1);
                last_unlocked.set(h);
            },
            |_| panic!("simulated walk unwind"),
        )
    }));
    assert!(panicked.is_err());
    assert_eq!(unlocks.get(), 2);
    assert_eq!(last_unlocked.get(), 0x3333);
}

#[test]
fn walk_locked_heap_records_entries_without_heap_allocations() {
    let entries = [
        HeapWalkEntry { data: 0x1000, size: 0, flags: PROCESS_HEAP_REGION, committed: 4096, uncommitted: 8192 },
        // Uncommitted / unflagged entries are ignored.
        HeapWalkEntry { data: 0x2000, size: 512 << 10, flags: 0x0002, committed: 0, uncommitted: 0 },
        // Region flag takes precedence over busy flag.
        HeapWalkEntry {
            data: 0x3000,
            size: 512 << 10,
            flags: PROCESS_HEAP_REGION | PROCESS_HEAP_ENTRY_BUSY,
            committed: 16384,
            uncommitted: 0,
        },
        // One byte under the big-block threshold: counted in busy/blocks only.
        HeapWalkEntry { data: 0x4000, size: NT_HEAP_BIG_BLOCK - 1, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        // Exactly at the threshold: counted and recorded in `big`.
        HeapWalkEntry { data: 0x5000, size: NT_HEAP_BIG_BLOCK, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        // Above the threshold with extra flags set.
        HeapWalkEntry {
            data: 0x6000,
            size: NT_HEAP_BIG_BLOCK + 128,
            flags: PROCESS_HEAP_ENTRY_BUSY | 0x0010,
            committed: 0,
            uncommitted: 0,
        },
    ];
    let mut regions = [(0usize, 0u32, 0u32); 4];
    let mut big = [(0usize, 0usize); 4];
    let locked = Cell::new(false);
    let allocs_at_lock = Cell::new(0u64);
    let allocs_during_lock = Cell::new(u64::MAX);
    let mut idx = 0usize;

    let stats = walk_locked_heap(
        0xBEEFusize,
        &mut regions,
        &mut big,
        |_| {
            locked.set(true);
            allocs_at_lock.set(super::super::thread_allocations());
            true
        },
        |_| {
            allocs_during_lock.set(super::super::thread_allocations() - allocs_at_lock.get());
            locked.set(false);
        },
        |h| {
            assert_eq!(h, 0xBEEF);
            assert!(locked.get(), "next_entry ran without heap lock held");
            let item = entries.get(idx).copied();
            idx += 1;
            item
        },
    )
    .expect("lock succeeded");

    assert!(!locked.get(), "heap lock leaked after walk");
    assert_eq!(allocs_during_lock.get(), 0, "global allocator called while heap lock was held");
    assert_eq!(stats.regions_len, 2);
    assert_eq!(stats.regions_dropped, 0);
    assert_eq!(&regions[..stats.regions_len], &[(0x1000, 4096, 8192), (0x3000, 16384, 0)]);
    assert_eq!(stats.big_len, 2);
    assert_eq!(stats.big_dropped, 0);
    assert_eq!(&big[..stats.big_len], &[(0x5000, NT_HEAP_BIG_BLOCK), (0x6000, NT_HEAP_BIG_BLOCK + 128)]);
    assert_eq!(stats.blocks, 3);
    assert_eq!(stats.busy, (3 * NT_HEAP_BIG_BLOCK + 127) as u64);
}

#[test]
fn walk_locked_heap_saturates_fixed_buffers_and_preserves_scalar_totals() {
    let entries = [
        HeapWalkEntry { data: 0x10, size: 0, flags: PROCESS_HEAP_REGION, committed: 1, uncommitted: 2 },
        HeapWalkEntry { data: 0x20, size: 0, flags: PROCESS_HEAP_REGION, committed: 3, uncommitted: 4 },
        HeapWalkEntry { data: 0x30, size: 0, flags: PROCESS_HEAP_REGION, committed: 5, uncommitted: 6 },
        HeapWalkEntry { data: 0x40, size: 0, flags: PROCESS_HEAP_REGION, committed: 7, uncommitted: 8 },
        HeapWalkEntry { data: 0x100, size: 64, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        HeapWalkEntry { data: 0x200, size: NT_HEAP_BIG_BLOCK, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        HeapWalkEntry { data: 0x300, size: NT_HEAP_BIG_BLOCK * 2, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        HeapWalkEntry { data: 0x400, size: NT_HEAP_BIG_BLOCK * 3, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        HeapWalkEntry { data: 0x500, size: 32, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
    ];
    let mut regions = [(0usize, 0u32, 0u32); 2];
    let mut big = [(0usize, 0usize); 1];
    let before = Cell::new(0u64);
    let delta = Cell::new(u64::MAX);
    let mut idx = 0usize;

    let stats = walk_locked_heap(
        7usize,
        &mut regions,
        &mut big,
        |_| {
            before.set(super::super::thread_allocations());
            true
        },
        |_| delta.set(super::super::thread_allocations() - before.get()),
        |_| {
            let item = entries.get(idx).copied();
            idx += 1;
            item
        },
    )
    .expect("lock succeeded");

    assert_eq!(delta.get(), 0, "saturation path must not allocate under heap lock");
    assert_eq!(stats.regions_len, 2);
    assert_eq!(stats.regions_dropped, 2);
    assert_eq!(&regions[..stats.regions_len], &[(0x10, 1, 2), (0x20, 3, 4)]);
    assert_eq!(stats.big_len, 1);
    assert_eq!(stats.big_dropped, 2);
    assert_eq!(&big[..stats.big_len], &[(0x200, NT_HEAP_BIG_BLOCK)]);
    assert_eq!(stats.blocks, 5);
    assert_eq!(stats.busy, (6 * NT_HEAP_BIG_BLOCK + 96) as u64);

    // Scalar accumulator saturates instead of panicking on overflow under `HeapLock`.
    let mut acc = HeapWalkAcc::new(&mut regions, &mut big);
    acc.stats.busy = u64::MAX - 10;
    acc.stats.blocks = u64::MAX;
    acc.record(HeapWalkEntry { data: 0x900, size: 64, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 });
    assert_eq!(acc.stats.busy, u64::MAX);
    assert_eq!(acc.stats.blocks, u64::MAX);
}

#[test]
fn collect_nt_heap_retries_after_unlock_when_stack_scratch_saturates() {
    const {
        assert!(NT_HEAP_STACK_REGIONS > 0 && NT_HEAP_STACK_REGIONS <= NT_HEAP_MAX_REGIONS);
        assert!(NT_HEAP_STACK_BIG > 0 && NT_HEAP_STACK_BIG <= NT_HEAP_MAX_BIG);
    }

    let entries = [
        HeapWalkEntry { data: 0x1, size: 0, flags: PROCESS_HEAP_REGION, committed: 10, uncommitted: 20 },
        HeapWalkEntry { data: 0x2, size: 0, flags: PROCESS_HEAP_REGION, committed: 30, uncommitted: 40 },
        HeapWalkEntry { data: 0x3, size: 0, flags: PROCESS_HEAP_REGION, committed: 50, uncommitted: 60 },
        HeapWalkEntry { data: 0xA, size: NT_HEAP_BIG_BLOCK, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        HeapWalkEntry { data: 0xB, size: NT_HEAP_BIG_BLOCK + 1, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
        HeapWalkEntry { data: 0xC, size: NT_HEAP_BIG_BLOCK + 2, flags: PROCESS_HEAP_ENTRY_BUSY, committed: 0, uncommitted: 0 },
    ];

    // Tiny stack slices force a single unlocked retry with pre-allocated Vec slices.
    let mut stack_regions = [(0usize, 0u32, 0u32); 1];
    let mut stack_big = [(0usize, 0usize); 1];
    let passes = Cell::new(0usize);
    let locked = Cell::new(false);
    let allocs_while_locked = Cell::new(0u64);

    let full = collect_nt_heap(0x42usize, 0x42, &mut stack_regions, &mut stack_big, |h, r, b| {
        assert!(!locked.get(), "previous pass left heap lock held before retry allocation");
        passes.set(passes.get() + 1);
        let mut idx = 0usize;
        let before = Cell::new(0u64);
        walk_locked_heap(
            h,
            r,
            b,
            |_| {
                locked.set(true);
                before.set(super::super::thread_allocations());
                true
            },
            |_| {
                allocs_while_locked.set(allocs_while_locked.get() + (super::super::thread_allocations() - before.get()));
                locked.set(false);
            },
            |_| {
                let item = entries.get(idx).copied();
                idx += 1;
                item
            },
        )
    })
    .expect("first pass succeeded");

    assert!(!locked.get());
    assert_eq!(passes.get(), 2);
    assert_eq!(allocs_while_locked.get(), 0, "neither locked pass may allocate");
    assert_eq!(full.handle, 0x42);
    assert_eq!(full.regions, [(0x1, 10, 20), (0x2, 30, 40), (0x3, 50, 60)]);
    assert_eq!(full.big, [(0xA, NT_HEAP_BIG_BLOCK), (0xB, NT_HEAP_BIG_BLOCK + 1), (0xC, NT_HEAP_BIG_BLOCK + 2)]);
    assert_eq!(full.blocks, 3);
    assert_eq!(full.busy, (3 * NT_HEAP_BIG_BLOCK + 3) as u64);
    assert_eq!(full.regions_dropped, 0);
    assert_eq!(full.big_dropped, 0);

    // If the retry pass cannot re-lock the heap, keep the first-pass stack snapshot.
    let retry_passes = Cell::new(0usize);
    let fallback = collect_nt_heap(0x43usize, 0x43, &mut stack_regions, &mut stack_big, |h, r, b| {
        let pass = retry_passes.get() + 1;
        retry_passes.set(pass);
        let mut idx = 0usize;
        walk_locked_heap(
            h,
            r,
            b,
            |_| pass == 1,
            |_| {},
            |_| {
                let item = entries.get(idx).copied();
                idx += 1;
                item
            },
        )
    })
    .expect("falls back to first pass snapshot");
    assert_eq!(retry_passes.get(), 2);
    assert_eq!(fallback.regions, [(0x1, 10, 20)]);
    assert_eq!(fallback.regions_dropped, 2);
    assert_eq!(fallback.big, [(0xA, NT_HEAP_BIG_BLOCK)]);
    assert_eq!(fallback.big_dropped, 2);
    assert_eq!(fallback.blocks, 3);

    // Fast path: when stack buffers fit everything, only one pass runs.
    let mut roomy_regions = [(0usize, 0u32, 0u32); 4];
    let mut roomy_big = [(0usize, 0usize); 4];
    let single_passes = Cell::new(0usize);
    let fast = collect_nt_heap(0x44usize, 0x44, &mut roomy_regions, &mut roomy_big, |h, r, b| {
        single_passes.set(single_passes.get() + 1);
        let mut idx = 0usize;
        walk_locked_heap(h, r, b, |_| true, |_| {}, |_| {
            let item = entries.get(idx).copied();
            idx += 1;
            item
        })
    })
    .expect("fast pass succeeded");
    assert_eq!(single_passes.get(), 1);
    assert_eq!(fast.regions.len(), 3);
    assert_eq!(fast.big.len(), 3);

    // Lock failure on pass 1 returns None immediately without retrying.
    let fail_passes = Cell::new(0usize);
    let failed = collect_nt_heap(0x45usize, 0x45, &mut roomy_regions, &mut roomy_big, |_, _, _| {
        fail_passes.set(fail_passes.get() + 1);
        None
    });
    assert_eq!(failed, None);
    assert_eq!(fail_passes.get(), 1);
}
