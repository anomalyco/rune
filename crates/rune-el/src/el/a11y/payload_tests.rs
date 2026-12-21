use std::borrow::Cow;
use std::mem::size_of;
use std::num::NonZeroU32;

use super::payload::A11yPayload;
use super::{A11y, A11yIndex, A11yMore, A11yMoreBox, LiveRegion};
use crate::el::{ElColdSlot, el};

fn rc_payload_bytes() -> usize {
    2 * size_of::<usize>() + size_of::<A11yPayload>()
}

#[test]
fn sizes_stay_within_target_bounds() {
    assert_eq!(size_of::<A11yMoreBox>(), size_of::<usize>());
    assert_eq!(size_of::<Option<A11yMoreBox>>(), size_of::<usize>());
    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<A11yPayload>() <= 16);
        assert!(size_of::<A11yIndex>() <= 64);
        assert!(size_of::<A11y>() <= 24);
        assert!(size_of::<crate::el::ElCold>() <= 160);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert!(size_of::<A11yPayload>() <= 12);
        assert!(size_of::<A11yIndex>() <= 52);
        assert!(size_of::<A11y>() <= 20);
    }
}

#[test]
fn compact_index_setters_skip_full_a11y_more_allocation() {
    assert_eq!(A11y::EMPTY.heap_bytes(), 0);
    assert_eq!(el().cold.a11y.heap_bytes(), 0);

    let set_el = el().position_in_set(2, 7);
    assert_eq!(set_el.cold.a11y.set(), Some((2, 7)));
    assert_eq!(set_el.cold.a11y.heap_bytes(), rc_payload_bytes());
    assert!(set_el.cold.a11y.heap_bytes() <= 64);
    assert!(!set_el.cold.a11y.more.as_ref().unwrap().is_full());
    assert!(set_el.cold.a11y.more.as_ref().unwrap().full().is_none());

    let table = el().row_count(10).column_count(4);
    assert_eq!(table.cold.a11y.row_count(), Some(10));
    assert_eq!(table.cold.a11y.column_count(), Some(4));
    assert_eq!(table.cold.a11y.heap_bytes(), rc_payload_bytes());

    let table_rev = el().column_count(4).row_count(10);
    assert_eq!(table.cold.a11y, table_rev.cold.a11y);
    assert_eq!(table_rev.cold.a11y.heap_bytes(), rc_payload_bytes());

    let row = el().row_index(3);
    assert_eq!(row.cold.a11y.row_index(), Some(3));
    assert_eq!(row.cold.a11y.heap_bytes(), rc_payload_bytes());

    let col = el().column_index(2);
    assert_eq!(col.cold.a11y.column_index(), Some(2));
    assert_eq!(col.cold.a11y.heap_bytes(), rc_payload_bytes());

    let cell = el().row_index(3).column_index(2);
    let cell_rev = el().column_index(2).row_index(3);
    assert_eq!(cell.cold.a11y.row_index(), Some(3));
    assert_eq!(cell.cold.a11y.column_index(), Some(2));
    assert_eq!(cell.cold.a11y, cell_rev.cold.a11y);
    assert_eq!(cell.cold.a11y.heap_bytes(), rc_payload_bytes());

    // Overwriting an existing compact slot updates in place without spilling.
    let updated = cell.row_index(9).column_index(5);
    assert_eq!(updated.cold.a11y.row_index(), Some(9));
    assert_eq!(updated.cold.a11y.column_index(), Some(5));
    assert_eq!(updated.cold.a11y.heap_bytes(), rc_payload_bytes());

    // Spans and mixed combinations spill to `Box<A11yIndex>`, still far smaller than `A11yMore`.
    let spanned = el().row_index(1).column_index(2).row_span(3).column_span(4);
    assert_eq!(spanned.cold.a11y.row_index(), Some(1));
    assert_eq!(spanned.cold.a11y.column_index(), Some(2));
    assert_eq!(spanned.cold.a11y.row_span(), NonZeroU32::new(3));
    assert_eq!(spanned.cold.a11y.column_span(), NonZeroU32::new(4));
    assert_eq!(
        spanned.cold.a11y.heap_bytes(),
        rc_payload_bytes() + size_of::<A11yIndex>(),
    );
    assert!(spanned.cold.a11y.heap_bytes() < size_of::<A11yMore>());
    assert!(!spanned.cold.a11y.more.as_ref().unwrap().is_full());

    let mixed = el().row_count(5).position_in_set(1, 5).row_index(2);
    assert_eq!(mixed.cold.a11y.row_count(), Some(5));
    assert_eq!(mixed.cold.a11y.set(), Some((1, 5)));
    assert_eq!(mixed.cold.a11y.row_index(), Some(2));
    assert_eq!(
        mixed.cold.a11y.heap_bytes(),
        rc_payload_bytes() + size_of::<A11yIndex>(),
    );
    assert!(!mixed.cold.a11y.more.as_ref().unwrap().is_full());

    // `u32::MAX` counts/indices remain lossless (no sentinel collision).
    let max_idx = el().row_count(usize::MAX).row_index(0);
    assert_eq!(max_idx.cold.a11y.row_count(), Some(u32::MAX));
    assert_eq!(max_idx.cold.a11y.row_index(), Some(0));

    // Full 64-bit `position_in_set` coordinates spill without truncation.
    #[cfg(target_pointer_width = "64")]
    {
        let huge_pos = (u32::MAX as usize) + 1;
        let huge = el().position_in_set(huge_pos, usize::MAX);
        assert_eq!(huge.cold.a11y.set(), Some((huge_pos, usize::MAX)));
        assert_eq!(
            huge.cold.a11y.heap_bytes(),
            rc_payload_bytes() + size_of::<A11yIndex>(),
        );
    }
}

#[test]
fn clone_shares_rc_and_mutation_detaches_without_aliasing() {
    let base = el().position_in_set(1, 4).cold.a11y.clone();
    let shared = base.clone();
    let base_box = base.more.as_ref().unwrap();
    let shared_box = shared.more.as_ref().unwrap();
    assert_eq!(base_box.rc_addr(), shared_box.rc_addr());
    assert_eq!(base_box.strong_count(), 2);

    // Mutating an index field detaches the clone and leaves the original intact.
    let mut updated = shared.clone();
    assert_eq!(base.more.as_ref().unwrap().strong_count(), 3);
    updated.set_position_in_set(3, 4);
    assert_ne!(
        base.more.as_ref().unwrap().rc_addr(),
        updated.more.as_ref().unwrap().rc_addr(),
    );
    assert_eq!(base.more.as_ref().unwrap().strong_count(), 2);
    assert_eq!(updated.more.as_ref().unwrap().strong_count(), 1);
    assert_eq!(base.set(), Some((1, 4)));
    assert_eq!(updated.set(), Some((3, 4)));

    // Promoting a shared compact clone to `Full` preserves indices and leaves original compact.
    let mut promoted = shared;
    promoted.more().set_invalid(true);
    assert!(!base.more.as_ref().unwrap().is_full());
    assert!(promoted.more.as_ref().unwrap().is_full());
    assert_eq!(base.more.as_ref().unwrap().strong_count(), 1);
    assert_eq!(promoted.more.as_ref().unwrap().strong_count(), 1);
    assert_eq!(promoted.set(), Some((1, 4)));
    assert!(promoted.more.as_deref().unwrap().invalid());

    // Cloning a `Full` `A11y` shares the `Rc` and CoW-splits on index or full mutation.
    let mut promoted_clone = promoted.clone();
    assert_eq!(
        promoted.more.as_ref().unwrap().rc_addr(),
        promoted_clone.more.as_ref().unwrap().rc_addr(),
    );
    assert_eq!(promoted.more.as_ref().unwrap().strong_count(), 2);
    promoted_clone.set_row_index(7);
    assert_ne!(
        promoted.more.as_ref().unwrap().rc_addr(),
        promoted_clone.more.as_ref().unwrap().rc_addr(),
    );
    assert_eq!(promoted.row_index(), None);
    assert_eq!(promoted_clone.row_index(), Some(7));
    assert!(promoted_clone.more.as_deref().unwrap().invalid());

    // No-op index setters preserve both `ElColdSlot` and `A11yMoreBox` sharing.
    let item = el().row_index(2).column_index(3);
    let same = item.clone().row_index(2).column_index(3);
    assert!(ElColdSlot::cold_ptr_eq(&item.cold, &same.cold));
    assert_eq!(
        item.cold.a11y.more.as_ref().unwrap().rc_addr(),
        same.cold.a11y.more.as_ref().unwrap().rc_addr(),
    );
}

#[test]
fn partial_eq_and_promotion_match_across_representations() {
    let compact = el().position_in_set(2, 5).cold.a11y.clone();
    let boxed_index = A11y {
        more: Some(A11yMoreBox::new(A11yPayload::Index(Box::new(A11yIndex {
            set: Some((2, 5)),
            ..Default::default()
        })))),
        ..A11y::EMPTY
    };
    assert_eq!(compact, boxed_index);
    assert_eq!(boxed_index, compact);

    // Setting and clearing `Full` fields keeps equality with the compact `Index` representation.
    let toggled_flag = el().position_in_set(2, 5).invalid(true).invalid(false);
    assert!(toggled_flag.cold.a11y.more.as_ref().unwrap().is_full());
    assert_eq!(compact, toggled_flag.cold.a11y);
    assert_eq!(toggled_flag.cold.a11y, compact);

    let cleared_str = el()
        .position_in_set(2, 5)
        .role_description("chip")
        .role_description("")
        .test_id("item-2")
        .test_id("");
    assert!(cleared_str.cold.a11y.more.as_ref().unwrap().is_full());
    assert_eq!(compact, cleared_str.cold.a11y);

    let mut cleared_desc = compact.clone();
    cleared_desc.more().description = Some(Cow::Borrowed("note"));
    assert_ne!(compact, cleared_desc);
    cleared_desc.more().description = None;
    assert_eq!(compact, cleared_desc);

    // `None` stays distinct from an allocated-but-empty `Full` slot (matches prior `Option<Box>`).
    let empty_full = el().invalid(true).invalid(false);
    assert!(empty_full.cold.a11y.more.is_some());
    assert_ne!(A11y::EMPTY, empty_full.cold.a11y);
    assert_ne!(A11y::EMPTY, compact);

    // `NaN` in `Range` preserves `PartialEq` non-reflexivity even when `Rc::ptr_eq` holds.
    let nan = el().range_value(f64::NAN, 0.0, 1.0).cold.a11y.clone();
    let nan_clone = nan.clone();
    assert_eq!(
        nan.more.as_ref().unwrap().rc_addr(),
        nan_clone.more.as_ref().unwrap().rc_addr(),
    );
    assert_ne!(nan, nan_clone);

    // Promoting an overflow `Index` preserves all seven fields.
    let mut full = el()
        .position_in_set(1, 9)
        .row_count(10)
        .column_count(4)
        .row_index(2)
        .column_index(3)
        .row_span(2)
        .column_span(3);
    full.set_settle_announce(1, "done".into(), LiveRegion::Polite);
    let a = &full.cold.a11y;
    assert_eq!(a.set(), Some((1, 9)));
    assert_eq!(a.row_count(), Some(10));
    assert_eq!(a.column_count(), Some(4));
    assert_eq!(a.row_index(), Some(2));
    assert_eq!(a.column_index(), Some(3));
    assert_eq!(a.row_span(), NonZeroU32::new(2));
    assert_eq!(a.column_span(), NonZeroU32::new(3));
    assert!(a.more.as_ref().unwrap().is_full());

    // `heap_bytes` counts owned strings/boxes on `Full` and skips borrowed `Cow` slices.
    let borrowed = el().description_static("static-note");
    assert_eq!(
        borrowed.cold.a11y.heap_bytes(),
        rc_payload_bytes() + size_of::<A11yMore>(),
    );
    let owned_text = String::from("owned-description-payload");
    let owned_cap = owned_text.capacity();
    let owned = el().description(owned_text);
    assert_eq!(
        owned.cold.a11y.heap_bytes(),
        rc_payload_bytes() + size_of::<A11yMore>() + owned_cap,
    );
}

#[test]
fn a11y_more_pool_recycles_pointer_skips_shared_and_discard_and_drains_on_hooks() {
    use super::payload::{
        MAX_A11Y_MORE_POOL_LEN, a11y_more_pool_stats, clear_a11y_more_pool,
    };
    use crate::el::visuals::slot::COLD_POOL_TRIM_KEEP;

    clear_a11y_more_pool();

    // Compact index-only payloads never touch `A11Y_MORE_POOL`.
    drop(A11yMoreBox::from_set(1, 5));
    assert_eq!(a11y_more_pool_stats(), (0, 0, 0));

    let more_addr = {
        let mut b = A11yMoreBox::new_full();
        b.description = Some(Cow::Owned(String::from("desc")));
        b.value = Some(String::from("val"));
        b.set_invalid(true);
        b.row_index = Some(4);
        b.controls = Some(Box::from("ctrl"));
        b.test_id = Some(Box::from("tid"));
        std::ptr::from_ref(b.full().unwrap()).addr()
    };
    assert_eq!(a11y_more_pool_stats().0, 1);

    // `new_full` reuses the exact `Box<A11yMore>` allocation and resets every field.
    let reused = A11yMoreBox::new_full();
    assert_eq!(std::ptr::from_ref(reused.full().unwrap()).addr(), more_addr);
    assert_eq!(*reused.full().unwrap(), A11yMore::EMPTY);
    drop(reused);
    assert_eq!(a11y_more_pool_stats().0, 1);

    // `promote_to_full` reuses the pooled box while preserving compact index fields.
    let mut promoted = A11yMoreBox::from_set(2, 9);
    promoted.set_invalid(true);
    assert_eq!(std::ptr::from_ref(promoted.full().unwrap()).addr(), more_addr);
    assert_eq!(promoted.set(), Some((2, 9)));
    assert!(promoted.invalid());
    drop(promoted);
    clear_a11y_more_pool();

    // `discard` drops uniquely-owned `Box<A11yMore>` without parking it.
    let mut discarded = A11yMoreBox::new_full();
    discarded.value = Some(String::from("secret"));
    discarded.discard();
    assert_eq!(a11y_more_pool_stats(), (0, 0, 0));

    // Shared `A11yMoreBox` skips parking until the final owner drops.
    let mut shared = A11yMoreBox::new_full();
    shared.description = Some(Cow::Borrowed("keep"));
    let clone = shared.clone();
    drop(shared);
    assert_eq!(a11y_more_pool_stats().0, 0);
    assert_eq!(clone.description.as_deref(), Some("keep"));
    drop(clone);
    assert_eq!(a11y_more_pool_stats().0, 1);
    clear_a11y_more_pool();

    let mut burst = Vec::with_capacity(MAX_A11Y_MORE_POOL_LEN + 8);
    for _ in 0..(MAX_A11Y_MORE_POOL_LEN + 8) {
        burst.push(A11yMoreBox::new_full());
    }
    drop(burst);
    let (len, retained, lease) = a11y_more_pool_stats();
    assert_eq!(len, MAX_A11Y_MORE_POOL_LEN);
    #[cfg(target_pointer_width = "64")]
    assert!(retained <= 1024 * 1024);
    if procwatch::gauges_enabled() {
        assert_eq!(lease, retained);
    }

    rune_core::rest_hooks::run_thread_trim_hooks();
    let (len, retained, lease) = a11y_more_pool_stats();
    assert_eq!(len, COLD_POOL_TRIM_KEEP);
    if procwatch::gauges_enabled() {
        assert_eq!(lease, retained);
    }

    rune_core::rest_hooks::run_thread_rest_hooks();
    assert_eq!(a11y_more_pool_stats(), (0, 0, 0));
}
