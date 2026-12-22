//! Fast lifecycle and large-slice parity tests for `SpliceClassifyScratch`.

#![forbid(unsafe_code)]

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::*;

fn assert_static<T: 'static>() {}

fn scratch_stats() -> Option<[(usize, usize); 4]> {
    SPLICE_CLASSIFY_SCRATCH.with(|cell| {
        cell.borrow().as_ref().map(|s| [
            (s.dirty_found.len(), s.dirty_found.capacity()),
            (s.dirty_paragraphs.len(), s.dirty_paragraphs.capacity()),
            (s.new_shared.len(), s.new_shared.capacity()),
            (s.old_shared.len(), s.old_shared.capacity()),
        ])
    })
}

fn rest_epoch() -> u64 { SPLICE_REST_EPOCH.with(Cell::get) }

fn shaped(len: usize, layout: &Rc<crate::BrokenParagraph>, with_extra: bool) -> Paragraph {
    let extra = if with_extra { Paragraph::pack_extra(Vec::new().into_boxed_slice(), [4.0, 0.0]) } else { None };
    Paragraph::shaped_record(0, len, 0.0, 0.0, 16.0, [40.0, 40.0], 1, extra, Rc::clone(layout), 0, Flow::Ltr, true)
}

fn waiting(len: usize, layout: &Rc<crate::BrokenParagraph>) -> Paragraph {
    Paragraph::waiting_record(0, len, 0.0, 16.0, 40.0, 2, None, Rc::clone(layout), 1, 0, Flow::Ltr, false)
}

fn run_classify_scratch_tests() {
    assert_static::<SpliceClassifyScratch>();
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    // Empty returns never park an empty scratch struct.
    drop(take_dirty_found());
    drop(take_dirty_paragraphs(0));
    with_shared_maps(|nm, om| { assert!(nm.is_empty() && om.is_empty()); });
    assert!(scratch_stats().is_none());

    // Oversized dirty vectors shrink to `MAX_DIRTY_SCRATCH_CAP` on park instead of discarding.
    let empty_bp = Rc::new(crate::BrokenParagraph::default());
    let mut found = take_dirty_found();
    found.reserve(MAX_DIRTY_SCRATCH_CAP + 128);
    found.push((0, 3, Flow::Ltr, 1, Vec::new().into_boxed_slice(), None));
    drop(found);

    let mut paras = take_dirty_paragraphs(MAX_DIRTY_SCRATCH_CAP + 128);
    paras.push(waiting(3, &empty_bp));
    drop(paras);

    let st = scratch_stats().expect("parked dirty vecs");
    assert_eq!(st[0].0, 0);
    assert!(st[0].1 > 0 && st[0].1 <= MAX_DIRTY_SCRATCH_CAP);
    assert_eq!(st[1].0, 0);
    assert!(st[1].1 > 0 && st[1].1 <= MAX_DIRTY_SCRATCH_CAP);

    // Oversized shared maps shrink to `hash_usable_cap(MAX_SHARED_MAP_CAP)` on park.
    let (max_m, trim_m) = (crate::hash_usable_cap(MAX_SHARED_MAP_CAP), crate::hash_usable_cap(TRIM_SHARED_MAP_CAP));
    assert!(trim_m < max_m);
    with_shared_maps(|nm, om| {
        nm.reserve(max_m + 64);
        nm.insert(1, (1, 10, 2));
        om.reserve(max_m + 64);
        om.insert(1, 10);
    });
    let st = scratch_stats().expect("parked all four buffers");
    assert!(st[2].0 == 0 && st[2].1 > trim_m && st[2].1 <= max_m);
    assert!(st[3].0 == 0 && st[3].1 > trim_m && st[3].1 <= max_m);

    // Trim shrinks shared maps to `hash_usable_cap(256)` and stays idempotent.
    let ep_before = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), ep_before.wrapping_add(1));
    let trimmed = scratch_stats().expect("trimmed stays parked");
    assert!(trimmed[0].1 > 0 && trimmed[0].1 <= MAX_DIRTY_SCRATCH_CAP);
    assert!(trimmed[1].1 > 0 && trimmed[1].1 <= MAX_DIRTY_SCRATCH_CAP);
    assert!(trimmed[2].1 > 0 && trimmed[2].1 <= trim_m);
    assert!(trimmed[3].1 > 0 && trimmed[3].1 <= trim_m);
    run_thread_trim_hooks();
    assert_eq!(scratch_stats(), Some(trimmed));

    // Rest hook drops everything to `0 B` and bumps epoch.
    let ep_before = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), ep_before.wrapping_add(1));
    assert!(scratch_stats().is_none());

    // Large `mid_shaped_cost_delta` (`> 16`) parity while dirty vecs are checked out concurrently.
    let retained = Rc::new(crate::BrokenParagraph::default());
    let outside = Rc::new(crate::BrokenParagraph::default());
    let dup_new = Rc::new(crate::BrokenParagraph::default());
    let mut old_mid: Vec<Paragraph> = (0..18).map(|_| {
        let u = Rc::new(crate::BrokenParagraph::default());
        shaped(5, &u, false)
    }).collect();
    old_mid.push(shaped(7, &retained, false));
    old_mid.push(shaped(4, &outside, false));
    old_mid.push(waiting(9, &empty_bp));

    let mut new_mid: Vec<Paragraph> = (0..18).map(|_| {
        let u = Rc::new(crate::BrokenParagraph::default());
        shaped(6, &u, false)
    }).collect();
    new_mid.push(shaped(7, &retained, false));
    new_mid.push(shaped(4, &outside, false));
    new_mid.push(shaped(11, &dup_new, false));
    new_mid.push(shaped(11, &dup_new, false));
    new_mid.push(waiting(8, &empty_bp));
    let out_addr = Some(Rc::as_ptr(&outside).addr());
    drop(dup_new);
    let held_found = take_dirty_found();
    let held_paras = take_dirty_paragraphs(4);
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, out_addr), (90, 18, 119, 19, false));
    // Re-running reuses the pooled maps with cleared lengths.
    let cap_after_first = scratch_stats().expect("maps parked while dirty vecs held")[2].1;
    assert!(cap_after_first > 0);
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, out_addr), (90, 18, 119, 19, false));
    assert_eq!(scratch_stats().expect("maps reused")[2], (0, cap_after_first));
    // External clone on `dup_new` makes the delta ambiguous and still clears pooled maps.
    let pin_dup = Rc::clone(&new_mid[20].layout);
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, out_addr), (0, 0, 0, 0, true));
    assert_eq!(scratch_stats().expect("cleared after ambiguous")[2].0, 0);
    drop(pin_dup);
    // Shared record still present in both `old_mid` and `new_mid` stays exact without `out_addr`.
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, None), (90, 18, 119, 19, false));
    // Dropping a shared `old_mid` record with an external ref (and no `out_addr`) is ambiguous.
    let saved_outside = new_mid.remove(19);
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, None), (0, 0, 0, 0, true));
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, out_addr), (90, 18, 119, 19, false));
    new_mid.insert(19, saved_outside);
    // Non-empty `extra` reports ambiguous.
    let saved_first = std::mem::replace(&mut new_mid[0], shaped(6, &Rc::new(crate::BrokenParagraph::default()), true));
    assert_eq!(mid_shaped_cost_delta(&old_mid, &new_mid, out_addr), (0, 0, 0, 0, true));
    new_mid[0] = saved_first;
    drop(held_found);
    drop(held_paras);

    // Interleaved per-checkout epochs across rest and trim for both `dirty_found` and
    // `dirty_paragraphs`: stale A is always dropped and fresh B always parks in either order.
    for hook in [run_thread_rest_hooks as fn(), run_thread_trim_hooks as fn()] {
        run_thread_rest_hooks();
        let mut a = take_dirty_found(); a.reserve(40);
        hook();
        let mut b = take_dirty_found(); b.reserve(80);
        let (ptr_b, cap_b) = (b.as_ptr(), b.capacity());
        drop(a);
        assert!(scratch_stats().is_none(), "stale dirty_found A must not park");
        drop(b);
        assert_eq!(scratch_stats().expect("fresh dirty_found B parks")[0], (0, cap_b));
        let reused = take_dirty_found();
        assert_eq!(reused.as_ptr(), ptr_b);
        drop(reused);

        run_thread_rest_hooks();
        let mut a = take_dirty_found(); a.reserve(40);
        hook();
        let mut b = take_dirty_found(); b.reserve(80);
        let (ptr_b, cap_b) = (b.as_ptr(), b.capacity());
        drop(b);
        assert_eq!(scratch_stats().expect("fresh dirty_found B parks first")[0], (0, cap_b));
        drop(a);
        assert_eq!(scratch_stats().expect("stale dirty_found A must not replace B")[0], (0, cap_b));
        let reused = take_dirty_found();
        assert_eq!(reused.as_ptr(), ptr_b);
        drop(reused);

        run_thread_rest_hooks();
        let a = take_dirty_paragraphs(40);
        hook();
        let b = take_dirty_paragraphs(80);
        let (ptr_b, cap_b) = (b.as_ptr(), b.capacity());
        drop(a);
        assert!(scratch_stats().is_none(), "stale dirty_paragraphs A must not park");
        drop(b);
        assert_eq!(scratch_stats().expect("fresh dirty_paragraphs B parks")[1], (0, cap_b));
        let reused = take_dirty_paragraphs(80);
        assert_eq!(reused.as_ptr(), ptr_b);
        drop(reused);

        run_thread_rest_hooks();
        let a = take_dirty_paragraphs(40);
        hook();
        let b = take_dirty_paragraphs(80);
        let (ptr_b, cap_b) = (b.as_ptr(), b.capacity());
        drop(b);
        assert_eq!(scratch_stats().expect("fresh dirty_paragraphs B parks first")[1], (0, cap_b));
        drop(a);
        assert_eq!(scratch_stats().expect("stale dirty_paragraphs A must not replace B")[1], (0, cap_b));
        let reused = take_dirty_paragraphs(80);
        assert_eq!(reused.as_ptr(), ptr_b);
        drop(reused);
    }

    with_shared_maps(|nm, om| {
        nm.insert(1, (1, 1, 1));
        om.insert(2, 2);
        run_thread_rest_hooks();
    });
    assert!(scratch_stats().is_none());

    // Re-entrancy and borrow contention skip cleanly.
    with_shared_maps(|nm_out, _| {
        nm_out.insert(7, (1, 1, 1));
        with_shared_maps(|nm_in, _| {
            assert!(nm_in.is_empty());
            nm_in.insert(8, (1, 1, 1));
        });
        assert!(nm_out.contains_key(&7));
    });
    SPLICE_CLASSIFY_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        with_shared_maps(|nm, _| { nm.insert(9, (1, 1, 1)); });
    });

    #[cfg(panic = "unwind")]
    {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        run_thread_rest_hooks();
        let res = catch_unwind(AssertUnwindSafe(|| {
            with_shared_maps(|nm, om| {
                nm.insert(1, (1, 1, 1));
                om.insert(2, 2);
                panic!("splice scratch unwind");
            });
        }));
        assert!(res.is_err());
        assert!(scratch_stats().is_none(), "unwind must discard shared maps");

        let res_f = catch_unwind(AssertUnwindSafe(|| {
            let mut g = take_dirty_found();
            g.reserve(48);
            panic!("dirty_found unwind");
        }));
        assert!(res_f.is_err());
        assert!(scratch_stats().is_none(), "unwind must discard dirty_found");

        let res_p = catch_unwind(AssertUnwindSafe(|| {
            let _g = take_dirty_paragraphs(48);
            panic!("dirty_paragraphs unwind");
        }));
        assert!(res_p.is_err());
        assert!(scratch_stats().is_none(), "unwind must discard dirty_paragraphs");
    }
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());
}

#[test]
fn splice_classify_scratch_lifecycle_and_parity() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(run_classify_scratch_tests).join().expect("thread joined");
    #[cfg(target_arch = "wasm32")]
    run_classify_scratch_tests();
}
