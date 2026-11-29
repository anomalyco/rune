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
    s.lock();
    // SAFETY: under the lock.
    let t = unsafe { &*s.tables.get() };
    let mut out = Vec::new();
    for j in 0..if t.live.is_null() { 0 } else { LIVE } {
        // SAFETY: `j < LIVE` in a made table.
        let l = unsafe { *t.live.add(j) };
        if l.ptr > 1 {
            // SAFETY: a recorded site index.
            out.push((l.ptr, l.weight, unsafe { (*t.sites.add(l.site as usize)).live_bytes }));
        }
    }
    s.unlock();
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
