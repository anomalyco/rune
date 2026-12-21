//! Unit and integration tests for pooled [`super::IncrementalEditCache`] byte-budgeting (`#9433`).

use rune_core::tok::TextStyle;

use super::budget::{
    BudgetPlan, INCR_SLOT_FAIR_BYTES, INCR_SLOTS, InsertDecision, MAX_INCR_TEXT_BYTES,
    MAX_INCR_TEXT_CAPACITY, MIN_INCR_TEXT_BYTES, SlotUsage, TEXT_GROWTH_HEADROOM, plan_insert,
    plan_update, update_slot_text,
};
use super::take_incremental_hits;
use super::tests::{isolated_inter, next_test_model_id, note_test_hint};

const KIB: usize = 1024;

fn u(len: usize) -> Option<SlotUsage> {
    Some(SlotUsage {
        len,
        cap: len + TEXT_GROWTH_HEADROOM,
    })
}

#[test]
fn pooled_budget_plan_enforces_fair_share_borrowing_and_yielding() {
    // 1. Single field borrows past 256 KiB up to the full 512 KiB pool; 512 KiB + 1 rejects.
    assert_eq!(
        plan_insert([None, None], None, 0, INCR_SLOT_FAIR_BYTES + 1),
        InsertDecision::Allow(BudgetPlan {
            target: 0,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );
    assert_eq!(
        plan_insert([None, None], None, 0, MAX_INCR_TEXT_BYTES),
        InsertDecision::Allow(BudgetPlan {
            target: 0,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );
    assert_eq!(
        plan_insert([u(300 * KIB), None], Some(0), 0, MAX_INCR_TEXT_BYTES + 1),
        InsertDecision::Reject {
            drop_owned: Some(0)
        },
    );
    assert_eq!(
        plan_insert([None, None], None, 0, MIN_INCR_TEXT_BYTES - 1),
        InsertDecision::Reject { drop_owned: None },
    );

    // 2. Two 256 KiB fields always fit together; 295 KiB + 191 KiB also fit together.
    assert_eq!(
        plan_insert([u(256 * KIB), None], None, 0, 256 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 1,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );
    assert_eq!(
        plan_insert([u(295 * KIB), None], None, 0, 191 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 1,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );

    // 3. Growing the 191 KiB fair-share slot to 227 KiB evicts the 295 KiB borrower (522 > 512).
    assert_eq!(
        plan_insert([u(295 * KIB), u(191 * KIB)], Some(1), 0, 227 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 1,
            drop_other: true,
            shrink_other: None,
            advance_evict: false,
        }),
    );

    // 4. An oversized newcomer yields to an existing 227 KiB slot (no eviction or thrashing).
    assert_eq!(
        plan_insert([None, u(227 * KIB)], None, 0, 295 * KIB),
        InsertDecision::Reject { drop_owned: None },
    );

    // 5. An oversized owner growing past remaining space yields to its fair-share sibling.
    assert_eq!(
        plan_update([u(295 * KIB), u(217 * KIB)], 0, 295 * KIB + 1),
        None,
    );
    assert_eq!(
        plan_insert([u(295 * KIB), u(217 * KIB)], Some(0), 0, 300 * KIB),
        InsertDecision::Reject {
            drop_owned: Some(0)
        },
    );

    // 6. Third fair-share field evicts any borrower (> fair share) before a fair-share sibling,
    //    and evicts the smaller slot only when both residents are within fair share.
    assert_eq!(
        plan_insert([u(295 * KIB), u(100 * KIB)], None, 0, 200 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 0,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );
    assert_eq!(
        plan_insert([u(100 * KIB), u(295 * KIB)], None, 0, 200 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 1,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );
    assert_eq!(
        plan_insert([u(200 * KIB), u(100 * KIB)], None, 0, 150 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 1,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );
    assert_eq!(
        plan_insert([u(295 * KIB), u(100 * KIB)], None, 0, 250 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 0,
            drop_other: false,
            shrink_other: None,
            advance_evict: false,
        }),
    );

    // 7. Sibling with excess stale capacity shrinks to `len + TEXT_GROWTH_HEADROOM` when tight.
    let bloated = Some(SlotUsage {
        len: 160 * KIB,
        cap: 300 * KIB,
    });
    assert_eq!(
        plan_insert([bloated, None], None, 0, 350 * KIB),
        InsertDecision::Allow(BudgetPlan {
            target: 1,
            drop_other: false,
            shrink_other: Some(160 * KIB + TEXT_GROWTH_HEADROOM),
            advance_evict: false,
        }),
    );
}

#[test]
fn update_slot_text_uses_exact_growth_and_reclaims_borrow_slack() {
    let mut s = String::with_capacity(INCR_SLOT_FAIR_BYTES + TEXT_GROWTH_HEADROOM);
    s.push_str(&"a".repeat(INCR_SLOT_FAIR_BYTES));
    assert!(update_slot_text(
        &mut s,
        INCR_SLOT_FAIR_BYTES,
        INCR_SLOT_FAIR_BYTES,
        &"b".repeat(TEXT_GROWTH_HEADROOM + 1),
        INCR_SLOT_FAIR_BYTES + TEXT_GROWTH_HEADROOM + 1,
        MAX_INCR_TEXT_CAPACITY,
    ));
    assert_eq!(
        s.capacity(),
        INCR_SLOT_FAIR_BYTES + 2 * TEXT_GROWTH_HEADROOM + 1
    );

    // Shrinking a borrowing buffer by >= 16 KiB reclaims excess capacity promptly.
    let drop_n = 20 * KIB;
    let old_len = s.len();
    let new_len = old_len - drop_n;
    assert!(update_slot_text(
        &mut s,
        new_len,
        old_len,
        "",
        new_len,
        MAX_INCR_TEXT_CAPACITY,
    ));
    assert_eq!(s.capacity(), new_len + TEXT_GROWTH_HEADROOM);
}

#[test]
fn pooled_budget_invariants_hold_under_randomized_operations() {
    let mut slots: [Option<(u64, String)>; INCR_SLOTS] = [None, None];
    let mut next_evict = 0usize;
    let mut rng = 0x9433_cafe_babe_u64;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let check = |slots: &[Option<(u64, String)>; INCR_SLOTS]| {
        let sum_len: usize = slots.iter().flatten().map(|(_, s)| s.len()).sum();
        let sum_cap: usize = slots.iter().flatten().map(|(_, s)| s.capacity()).sum();
        let borrowers = slots
            .iter()
            .flatten()
            .filter(|(_, s)| s.len() > INCR_SLOT_FAIR_BYTES)
            .count();
        assert!(sum_len <= MAX_INCR_TEXT_BYTES, "sum_len={sum_len}");
        assert!(sum_cap <= MAX_INCR_TEXT_CAPACITY, "sum_cap={sum_cap}");
        assert!(borrowers <= 1, "borrowers={borrowers}");
    };
    for _ in 0..4_000 {
        let model = next_u64() % 5;
        let len = (next_u64() as usize) % (MAX_INCR_TEXT_BYTES + 32 * KIB);
        let owned = slots
            .iter()
            .position(|s| s.as_ref().is_some_and(|(m, _)| *m == model));
        let usages = [
            slots[0].as_ref().map(|(_, s)| SlotUsage {
                len: s.len(),
                cap: s.capacity(),
            }),
            slots[1].as_ref().map(|(_, s)| SlotUsage {
                len: s.len(),
                cap: s.capacity(),
            }),
        ];
        if let Some(idx) = owned
            && next_u64() & 1 == 0
        {
            match plan_update(usages, idx, len) {
                Some(plan) => {
                    let other = 1 - plan.target;
                    if plan.drop_other {
                        slots[other] = None;
                    } else if let Some(cap) = plan.shrink_other
                        && let Some((_, os)) = slots[other].as_mut()
                    {
                        os.shrink_to(cap);
                    }
                    let other_cap = slots[other].as_ref().map_or(0, |(_, s)| s.capacity());
                    let max_cap = MAX_INCR_TEXT_CAPACITY - other_cap;
                    let (_, buf) = slots[idx].as_mut().unwrap();
                    let cur = buf.len();
                    if len > cur {
                        let add = "x".repeat(len - cur);
                        if !update_slot_text(buf, cur, cur, &add, len, max_cap) {
                            slots[idx] = None;
                        }
                    } else if !update_slot_text(buf, len, cur, "", len, max_cap) {
                        slots[idx] = None;
                    }
                }
                None => slots[idx] = None,
            }
        } else {
            match plan_insert(usages, owned, next_evict, len) {
                InsertDecision::Allow(plan) => {
                    let other = 1 - plan.target;
                    if plan.drop_other {
                        slots[other] = None;
                    } else if let Some(cap) = plan.shrink_other
                        && let Some((_, os)) = slots[other].as_mut()
                    {
                        os.shrink_to(cap);
                    }
                    if plan.advance_evict {
                        next_evict = (plan.target + 1) % INCR_SLOTS;
                    }
                    let other_cap = slots[other].as_ref().map_or(0, |(_, s)| s.capacity());
                    let max_cap = MAX_INCR_TEXT_CAPACITY - other_cap;
                    let mut buf = String::with_capacity((len + TEXT_GROWTH_HEADROOM).min(max_cap));
                    buf.push_str(&"x".repeat(len));
                    slots[plan.target] = (buf.capacity() <= max_cap).then_some((model, buf));
                }
                InsertDecision::Reject { drop_owned } => {
                    if let Some(idx) = drop_owned {
                        slots[idx] = None;
                    }
                }
            }
        }
        check(&slots);
    }
}

#[test]
fn typing_past_256kib_stays_incremental_and_yields_to_fair_share_sibling() {
    let style = TextStyle::new(14.0, 400.0);

    // 1. Single paragraph crossing 256 KiB continues hitting incremental layout without a cliff.
    let mut ts = isolated_inter();
    let m_single = next_test_model_id();
    let mut body = "amber lantern orchard quiet harbor ".repeat(INCR_SLOT_FAIR_BYTES / 35 + 1);
    body.truncate(INCR_SLOT_FAIR_BYTES - 4);
    note_test_hint(&body, m_single, 1);
    let mut prev = ts.layout_rich(&body, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_count(), 1);
    ts.end_commit();

    for (i, ch) in "abcd1234".chars().enumerate() {
        let _ = take_incremental_hits();
        body.push(ch);
        note_test_hint(&body, m_single, i as u64 + 2);
        let next = ts.layout_rich(&body, &[], style, 1.0, Some(360.0));
        assert_eq!(
            take_incremental_hits().0,
            1,
            "edit at {} bytes must hit",
            body.len()
        );
        assert!(ts.incremental_edit.text_capacity_bytes() <= MAX_INCR_TEXT_CAPACITY);
        drop(prev);
        prev = next;
        ts.end_commit();
    }
    assert!(body.len() > INCR_SLOT_FAIR_BYTES);
    drop(prev);
    ts.end_commit();

    // 2. 295 KiB + 191 KiB both fit and hit; growing 191 KiB by 36 KiB evicts the borrower.
    let mut ts = isolated_inter();
    let m_big = next_test_model_id();
    let m_small = next_test_model_id();
    let mut big = "amber lantern orchard quiet harbor ".repeat(300 * KIB / 35 + 1);
    big.truncate(295 * KIB);
    let mut small = "pebble willow ember tide breakwater ".repeat(200 * KIB / 36 + 1);
    small.truncate(191 * KIB);

    note_test_hint(&big, m_big, 1);
    let mut prev_big = ts.layout_rich(&big, &[], style, 1.0, Some(360.0));
    note_test_hint(&small, m_small, 1);
    let mut prev_small = ts.layout_rich(&small, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_count(), 2);
    ts.end_commit();

    let _ = take_incremental_hits();
    big.push('x');
    note_test_hint(&big, m_big, 2);
    let next_big = ts.layout_rich(&big, &[], style, 1.0, Some(360.0));
    assert_eq!(take_incremental_hits().0, 1);

    let _ = take_incremental_hits();
    small.push('y');
    note_test_hint(&small, m_small, 2);
    let next_small = ts.layout_rich(&small, &[], style, 1.0, Some(360.0));
    assert_eq!(take_incremental_hits().0, 1);
    drop(prev_big);
    drop(prev_small);
    prev_big = next_big;
    prev_small = next_small;
    ts.end_commit();

    small.push_str(&"z ".repeat(18 * KIB));
    note_test_hint(&small, m_small, 3);
    let next_small = ts.layout_rich(&small, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_lens(), vec![small.len()]);
    assert!(ts.incremental_edit.text_capacity_bytes() <= MAX_INCR_TEXT_CAPACITY);
    drop(prev_small);
    prev_small = next_small;
    ts.end_commit();

    let _ = take_incremental_hits();
    big.push('w');
    note_test_hint(&big, m_big, 3);
    let _next_big = ts.layout_rich(&big, &[], style, 1.0, Some(360.0));
    assert_eq!(take_incremental_hits().0, 0);
    assert_eq!(ts.incremental_edit.slot_lens(), vec![small.len()]);
    drop(prev_big);
    drop(prev_small);
}
#[test]
fn alternating_fair_share_fields_evict_idle_borrower_and_stay_resident() {
    let mut slots: [Option<(u64, SlotUsage)>; INCR_SLOTS] = [
        Some((1, u(295 * KIB).unwrap())),
        Some((2, u(100 * KIB).unwrap())),
    ];
    let mut next_evict = 0usize;
    let mut touch = |slots: &mut [Option<(u64, SlotUsage)>; INCR_SLOTS], model: u64, len: usize| {
        let owned = slots
            .iter()
            .position(|s| s.is_some_and(|(m, _)| m == model));
        let usages = [slots[0].map(|(_, s)| s), slots[1].map(|(_, s)| s)];
        match plan_insert(usages, owned, next_evict, len) {
            InsertDecision::Allow(plan) => {
                if plan.drop_other {
                    slots[1 - plan.target] = None;
                }
                if plan.advance_evict {
                    next_evict = (plan.target + 1) % INCR_SLOTS;
                }
                slots[plan.target] = Some((model, u(len).unwrap()));
                true
            }
            InsertDecision::Reject { drop_owned } => {
                if let Some(idx) = drop_owned {
                    slots[idx] = None;
                }
                false
            }
        }
    };

    // First arrival of the 200 KiB fair-share field evicts the 295 KiB borrower (model 1).
    assert!(touch(&mut slots, 3, 200 * KIB));
    let active = |s: &[Option<(u64, SlotUsage)>; INCR_SLOTS]| -> Vec<u64> {
        let mut ids: Vec<u64> = s.iter().flatten().map(|(m, _)| *m).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(active(&slots), vec![2, 3]);

    // Alternating 100 KiB and 200 KiB fair-share fields keeps both resident indefinitely.
    for _ in 0..6 {
        assert!(touch(&mut slots, 2, 100 * KIB));
        assert_eq!(active(&slots), vec![2, 3]);
        assert!(touch(&mut slots, 3, 200 * KIB));
        assert_eq!(active(&slots), vec![2, 3]);
    }

    // The displaced 295 KiB borrower yields while both fair-share slots are occupied.
    assert!(!touch(&mut slots, 1, 295 * KIB));
    assert_eq!(active(&slots), vec![2, 3]);
}

#[test]
fn oversized_edit_past_cap_releases_owned_slot_and_gauge_for_other_borrower() {
    let style = TextStyle::new(14.0, 400.0);
    let mut ts = isolated_inter();
    let m_a = next_test_model_id();
    let m_b = next_test_model_id();
    let m_c = next_test_model_id();

    let mut a = "amber lantern orchard quiet harbor ".repeat((MAX_INCR_TEXT_BYTES + 64) / 35 + 1);
    a.truncate(400 * KIB);
    note_test_hint(&a, m_a, 1);
    let mut prev_a = ts.layout_rich(&a, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_lens(), vec![400 * KIB]);
    let gauge_a = ts.incremental_edit.gauge_bytes();
    assert!(gauge_a >= 400 * KIB);
    ts.end_commit();

    // Another 300 KiB borrower is blocked while `a` (400 KiB) owns the pool.
    let mut b = "pebble willow ember tide breakwater ".repeat((320 * KIB) / 36 + 1);
    b.truncate(300 * KIB);
    note_test_hint(&b, m_b, 1);
    let mut prev_b = ts.layout_rich(&b, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_lens(), vec![400 * KIB]);
    ts.end_commit();

    // Growing `a` past MAX_INCR_TEXT_BYTES releases its slot and drops the gauge to 0.
    let _ = take_incremental_hits();
    a.push_str(&"x".repeat(MAX_INCR_TEXT_BYTES + 1 - a.len()));
    note_test_hint(&a, m_a, 2);
    let next_a = ts.layout_rich(&a, &[], style, 1.0, Some(360.0));
    assert_eq!(take_incremental_hits().0, 0);
    assert_eq!(ts.incremental_edit.slot_count(), 0);
    assert_eq!(ts.incremental_edit.gauge_bytes(), 0);
    drop(prev_a);
    prev_a = next_a;
    ts.end_commit();

    // With `a`'s stale slot freed, `b` (300 KiB) can now borrow the pool alongside a 100 KiB sibling.
    b.push('q');
    note_test_hint(&b, m_b, 2);
    let next_b = ts.layout_rich(&b, &[], style, 1.0, Some(360.0));
    let mut c = "cedar summit meadow brook compass ".repeat((100 * KIB) / 34 + 1);
    c.truncate(100 * KIB);
    note_test_hint(&c, m_c, 1);
    let prev_c = ts.layout_rich(&c, &[], style, 1.0, Some(360.0));
    let mut lens = ts.incremental_edit.slot_lens();
    lens.sort_unstable();
    assert_eq!(lens, vec![100 * KIB, b.len()]);
    let gauge_bc = ts.incremental_edit.gauge_bytes();
    drop(prev_b);
    prev_b = next_b;
    ts.end_commit();

    // Growing `b` past MAX_INCR_TEXT_BYTES releases only `b` and keeps `c` + updates gauge.
    b.push_str(&"y".repeat(MAX_INCR_TEXT_BYTES + 1 - b.len()));
    note_test_hint(&b, m_b, 3);
    let _next_b2 = ts.layout_rich(&b, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_lens(), vec![100 * KIB]);
    let gauge_c = ts.incremental_edit.gauge_bytes();
    assert!(gauge_c >= 100 * KIB && gauge_c < gauge_bc);
    drop((prev_a, prev_b, prev_c));
}

#[test]
fn unstamped_oversized_probe_preserves_matching_editor_slot() {
    let mut ts = isolated_inter();
    let style = TextStyle::new(14.0, 400.0);
    let model = next_test_model_id();

    let mut base = "amber lantern orchard quiet harbor ".repeat((32 * KIB) / 35 + 1);
    base.truncate(32 * KIB);
    note_test_hint(&base, model, 1);
    let prev = ts.layout_rich(&base, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_lens(), vec![32 * KIB]);
    let gauge_before = ts.incremental_edit.gauge_bytes();
    assert!(gauge_before >= 32 * KIB);
    ts.end_commit();

    // An unstamped probe (`stamp_id = false`) exceeding `MAX_INCR_TEXT_BYTES` (512 KiB) with a
    // matching edit hint must not release the active editor slot.
    let mut oversized = base.clone();
    oversized.push_str(&"x".repeat(MAX_INCR_TEXT_BYTES + 1 - oversized.len()));
    assert!(oversized.len() > MAX_INCR_TEXT_BYTES);
    note_test_hint(&oversized, model, 2);
    let spec = crate::TextInput::plain(&oversized, &[], style);
    let probe = ts.layout_cut_probe_rich(
        &spec, &oversized, &[], &[], &[], &[], &[], &[], 1.0, Some(360.0), crate::Alignment::Start,
    );
    assert!(ts.layout_id(&probe).is_none());
    assert_eq!(ts.incremental_edit.slot_lens(), vec![32 * KIB]);
    assert_eq!(ts.incremental_edit.gauge_bytes(), gauge_before);

    // Direct unstamped `try_layout_incremental` with a matching `prev_hint` also leaves it intact.
    assert!(ts.try_layout_incremental(
        &spec, 1.0, Some(360.0), crate::Alignment::Start, crate::Keep::Owned, false, false, true,
        false, crate::engine::BaseDirection::Ltr, false, false, false, false, true, true,
        0, 0, ts.generation, Some(&prev),
    ).is_none());
    assert_eq!(ts.incremental_edit.slot_lens(), vec![32 * KIB]);
    assert_eq!(ts.incremental_edit.gauge_bytes(), gauge_before);

    // A stamped `layout_rich` call (`stamp_id = true`) with the same oversized hint still releases it.
    note_test_hint(&oversized, model, 3);
    let next = ts.layout_rich(&oversized, &[], style, 1.0, Some(360.0));
    assert_eq!(ts.incremental_edit.slot_count(), 0);
    assert_eq!(ts.incremental_edit.gauge_bytes(), 0);
    drop((prev, probe, next));
}
