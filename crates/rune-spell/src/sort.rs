//! Stable in-place sorting helpers backed by `rune_core::sort::small_sort_unstable_by`.
//!
//! Routing through index sorts on `usize` keeps `rune-spell` off `core::slice`'s `driftsort`
//! while preserving exact tie-breaking order and reusing the shared `usize` sorter.

/// Sorts `items` stably by a `String` key computed once per element.
pub(crate) fn by_cached_str_key<T>(items: &mut [T], key: impl FnMut(&T) -> String) {
    if items.len() < 2 {
        return;
    }
    let keys: Vec<String> = items.iter().map(key).collect();
    if keys.is_sorted() {
        return;
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| {
        (keys[a].as_str(), a) < (keys[b].as_str(), b)
    });
    apply_permutation(items, &mut order);
}

/// Permutes `slice` in place so each slot `i` receives the element originally at `order[i]`.
///
/// `order` must be a permutation of `0..slice.len()` and is overwritten with `usize::MAX`
/// sentinels as cycles are followed.
pub(crate) fn apply_permutation<T>(slice: &mut [T], order: &mut [usize]) {
    debug_assert_eq!(slice.len(), order.len());
    for start in 0..order.len() {
        if order[start] == usize::MAX {
            continue;
        }
        let mut cur = start;
        loop {
            let src = order[cur];
            order[cur] = usize::MAX;
            if src == start {
                break;
            }
            slice.swap(cur, src);
            cur = src;
        }
    }
}
