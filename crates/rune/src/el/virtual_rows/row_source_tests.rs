use std::borrow::Cow;
use std::collections::VecDeque;

use super::RowSource;
use crate::el::virtual_list::RowKey;
use crate::states::{StateRef, StatesRef};
use crate::el;

fn wrapped_deque(items: &[String]) -> VecDeque<RowKey> {
    let mut d: VecDeque<RowKey> = VecDeque::with_capacity(items.len().max(8));
    // Push/pop at both ends so the ring buffer wraps across `as_slices()` when len >= 2.
    let split = items.len() / 2;
    for s in &items[split..] {
        d.push_back(RowKey::from(s.as_str()));
    }
    for s in items[..split].iter().rev() {
        d.push_front(RowKey::from(s.as_str()));
    }
    d
}

fn ref_prefix(a: &[String], b: &VecDeque<RowKey>) -> usize {
    a.iter()
        .zip(b.iter())
        .take_while(|(x, y)| x.as_bytes() == y.as_bytes())
        .count()
}

fn ref_suffix(a: &[String], b: &VecDeque<RowKey>, prefix: usize) -> usize {
    let max_suf = (a.len() - prefix).min(b.len() - prefix);
    let mut k = 0;
    while k < max_suf && a[a.len() - 1 - k].as_bytes() == b[b.len() - 1 - k].as_bytes() {
        k += 1;
    }
    k
}

#[test]
fn unrolled_prefix_and_suffix_match_reference_across_lengths_residues_and_wrapped_deques() {
    struct App {
        keys: Vec<String>,
    }

    for len in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33] {
        let base: Vec<String> = (0..len).map(|i| format!("row-{i}")).collect();
        let existing = wrapped_deque(&base);
        if len >= 2 {
            assert!(!existing.as_slices().1.is_empty(), "wrapped deque exercises both slices for len={len}");
        }

        // Exact match across all three RowSource kinds (Typed, WithKey, Erased).
        let app = App { keys: base.clone() };
        let st = StatesRef::one(&app);
        let typed = RowSource::new::<App>(
            len,
            |s, i| Cow::Borrowed(s.keys[i].as_str()),
            |_, _| el(),
        );
        let with_key = RowSource::new_with_key::<App>(
            len,
            |s, i, emit| emit(&s.keys[i]),
            |_, _| el(),
        );
        let erased = RowSource::new_erased(
            len,
            |s: StateRef<'_>, i| Cow::Borrowed(s.downcast::<App>().keys[i].as_str()),
            |_, _| el(),
        );
        for src in [&typed, &with_key, &erased] {
            assert_eq!(src.common_prefix_len(st, &existing), len);
            assert_eq!(src.common_suffix_len(st, &existing, len), 0);
            assert!(src.all_keys_match(st, &existing));
        }

        // Single-element mismatch at every index (covers every mod-4 residue and slice boundary).
        for pos in 0..len {
            let mut mutated = base.clone();
            mutated[pos] = format!("changed-{pos}");
            let app = App { keys: mutated.clone() };
            let st = StatesRef::one(&app);
            let exp_pre = ref_prefix(&mutated, &existing);
            let exp_suf = ref_suffix(&mutated, &existing, exp_pre);
            let typed = RowSource::new::<App>(
                mutated.len(),
                |s, i| Cow::Borrowed(s.keys[i].as_str()),
                |_, _| el(),
            );
            let with_key = RowSource::new_with_key::<App>(
                mutated.len(),
                |s, i, emit| emit(&s.keys[i]),
                |_, _| el(),
            );
            let erased = RowSource::new_erased(
                mutated.len(),
                |s: StateRef<'_>, i| Cow::Borrowed(s.downcast::<App>().keys[i].as_str()),
                |_, _| el(),
            );
            for src in [&typed, &with_key, &erased] {
                let got_pre = src.common_prefix_len(st, &existing);
                let got_suf = src.common_suffix_len(st, &existing, got_pre);
                assert_eq!(got_pre, exp_pre, "prefix len={len} pos={pos}");
                assert_eq!(got_suf, exp_suf, "suffix len={len} pos={pos}");
                assert!(!src.all_keys_match(st, &existing));
            }
        }
    }
}

#[test]
fn row_source_fuses_ops_into_compact_struct_and_reuses_collect_buffer() {
    struct App {
        keys: Vec<String>,
    }
    assert!(
        std::mem::size_of::<RowSource>() <= 56,
        "fused RowSource should stay <= 56 bytes, got {}",
        std::mem::size_of::<RowSource>()
    );
    let app = App {
        keys: (0..20).map(|i| format!("k-{i}")).collect(),
    };
    let st = StatesRef::one(&app);
    let src = RowSource::new::<App>(
        app.keys.len(),
        |s, i| Cow::Borrowed(s.keys[i].as_str()),
        |_, _| el(),
    );
    let mut buf = Vec::with_capacity(16);
    let ptr_before = buf.as_ptr();
    src.collect_keys_range_into(st, 3..11, &mut buf);
    assert_eq!(buf.len(), 8);
    assert_eq!(buf[0], "k-3");
    assert_eq!(buf[7], "k-10");
    assert_eq!(buf.as_ptr(), ptr_before, "collect_keys_range_into reuses caller capacity");
    src.collect_keys_range_into(st, 12..15, &mut buf);
    assert_eq!(buf, ["k-12", "k-13", "k-14"]);
    assert_eq!(buf.as_ptr(), ptr_before);
}