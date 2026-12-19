use super::alloc;
use std::alloc::{GlobalAlloc, Layout};
use std::sync::{Arc, Barrier, mpsc};

fn tag_of(h: &alloc::Heap, name: &str) -> i64 {
    h.tags.iter().find(|(n, _)| *n == name).map_or(0, |&(_, v)| v)
}

#[test]
#[allow(unsafe_code)]
fn sharded_counters_reconcile_across_threads_tags_and_wraparound() {
    // 1. Cross-thread producer/consumer: allocate on tagged producer, free on tagged consumer,
    //    and verify producer credit, consumer debit, monotonicity, and non-negative live bytes.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let producer = std::thread::spawn(move || {
        alloc::tag_thread("pw-shard-prod");
        tx.send(std::hint::black_box(vec![7u8; 512 << 10])).unwrap();
    });
    let received = rx.recv().unwrap();
    producer.join().unwrap();
    let h_mid = alloc::heap().unwrap();
    assert!(h_mid.peak >= h_mid.live, "peak {} < live {}", h_mid.peak, h_mid.live);
    assert!(h_mid.largest >= (512 << 10));
    assert!(tag_of(&h_mid, "pw-shard-prod") >= (512 << 10));
    let consumer = std::thread::spawn(move || {
        alloc::tag_thread("pw-shard-cons");
        drop(received);
    });
    consumer.join().unwrap();
    let h_after = alloc::heap().unwrap();
    assert!(tag_of(&h_after, "pw-shard-cons") <= -(512 << 10) + (64 << 10));
    assert!(h_after.peak >= h_mid.peak, "peak must be monotonically non-decreasing");
    assert!(alloc::live_bytes().unwrap() >= 0);

    // 2. Repeated `tag_thread` calls between sub-64 KiB allocs must not suppress peak flushing
    //    (drop `held` BEFORE calling `heap()` so peak must have been captured via `FLUSH_STEP`).
    let repeated = std::thread::spawn(|| {
        let mut held = Vec::new();
        for _ in 0..96 {
            alloc::tag_thread("pw-repeat-tag");
            held.push(std::hint::black_box(Vec::<u8>::with_capacity(32 << 10)));
        }
        drop(held);
        alloc::heap().unwrap().peak
    });
    let peak_after_drop = repeated.join().unwrap();
    assert!(
        peak_after_drop >= (3 << 20) - (128 << 10),
        "repeated tag_thread must not suppress peak flush (got {peak_after_drop})"
    );

    // 3. Explicit same-size, grow, shrink, and BIG-boundary realloc accounting (untouched pages).
    let allocator = alloc::Counting::system();
    let t0 = alloc::thread_traffic().unwrap();
    // SAFETY: valid layouts, checked allocations, each freed once with its final layout.
    unsafe {
        let l1 = Layout::from_size_align(128, 8).unwrap();
        let p = allocator.alloc(l1);
        assert!(!p.is_null());
        let p = allocator.realloc(p, l1, 128);
        assert!(!p.is_null());
        let p = allocator.realloc(p, l1, 256);
        assert!(!p.is_null());
        let l2 = Layout::from_size_align(256, 8).unwrap();
        let p = allocator.realloc(p, l2, 64);
        assert!(!p.is_null());
        allocator.dealloc(p, Layout::from_size_align(64, 8).unwrap());
    }
    let dt = alloc::thread_traffic().unwrap().delta_since(t0);
    assert_eq!(dt.requests, 4);
    assert_eq!(dt.alloc_bytes(), 128 + 128 + 256 + 64);
    assert_eq!(dt.dealloc_bytes, 128 + 256 + 64 + 128);
    assert_eq!(dt.net_bytes(), 0);

    // BIG boundary: cross below -> >= BIG -> stay >= BIG -> drop (no other procwatch test
    // allocates >= 64 MiB, so `big_blocks` and `big_live` reconcile strictly).
    let h_big0 = alloc::heap().unwrap();
    // SAFETY: valid layouts, checked allocations, freed once with final layout.
    unsafe {
        let below = Layout::from_size_align(alloc::BIG - 4096, 8).unwrap();
        let p = allocator.alloc(below);
        assert!(!p.is_null());
        assert_eq!(alloc::heap().unwrap().big_blocks, h_big0.big_blocks);
        let p = allocator.realloc(p, below, alloc::BIG);
        assert!(!p.is_null());
        let h_big1 = alloc::heap().unwrap();
        assert_eq!(h_big1.big_blocks, h_big0.big_blocks + 1);
        assert_eq!(h_big1.big_live, h_big0.big_live + alloc::BIG as i64);
        let at_big = Layout::from_size_align(alloc::BIG, 8).unwrap();
        let p = allocator.realloc(p, at_big, alloc::BIG + 4096);
        assert!(!p.is_null());
        let h_big2 = alloc::heap().unwrap();
        assert_eq!(h_big2.big_blocks, h_big0.big_blocks + 1);
        assert_eq!(h_big2.big_live, h_big0.big_live + (alloc::BIG + 4096) as i64);
        allocator.dealloc(p, Layout::from_size_align(alloc::BIG + 4096, 8).unwrap());
    }
    let h_big3 = alloc::heap().unwrap();
    assert_eq!(h_big3.big_blocks, h_big0.big_blocks);
    assert_eq!(h_big3.big_live, h_big0.big_live);

    // 4. Barrier-synchronized 72 threads forcing overlapping writes across wrapped SHARDS=64,
    //    plus negative shard-balance cross-thread drops, concurrent same-tag registration, and
    //    tag switching.
    let barrier = Arc::new(Barrier::new(72));
    let allocs0 = alloc::heap().unwrap().allocations;
    let handles: Vec<_> = (0..72)
        .map(|i| {
            let b = Arc::clone(&barrier);
            let gift = if i >= 64 { Some(Vec::<u8>::with_capacity(256 << 10)) } else { None };
            std::thread::spawn(move || {
                b.wait();
                drop(gift);
                if i % 8 == 0 {
                    alloc::tag_thread("pw-shared-tag");
                }
                let before = alloc::thread_traffic().unwrap();
                for _ in 0..32 {
                    let mut v = Vec::<u8>::with_capacity(64);
                    v.reserve(192);
                    v.shrink_to(32);
                    std::hint::black_box(&v);
                }
                let delta = alloc::thread_traffic().unwrap().delta_since(before);
                if i % 16 == 0 {
                    alloc::tag_thread("pw-shared-tag-2");
                }
                assert!(alloc::live_bytes().unwrap() >= 0);
                delta
            })
        })
        .collect();
    for h in handles {
        let d = h.join().unwrap();
        assert_eq!(d.net_bytes(), 0);
        assert!(d.requests >= 64);
    }
    let h_end = alloc::heap().unwrap();
    assert!(h_end.allocations.wrapping_sub(allocs0) >= 72 * 64);
    assert_eq!(h_end.tags.iter().filter(|(n, _)| *n == "pw-shared-tag").count(), 1);
}
