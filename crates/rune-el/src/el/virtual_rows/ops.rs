//! Monomorphized row key and builder operations fused into one type-erased object for
//! [`super::RowSource`].

use std::borrow::Cow;
use std::collections::VecDeque;

use super::state;
use crate::El;
use crate::el::virtual_list::RowKey;

/// Monomorphized row key and builder operations fused into one type-erased object for
/// [`super::RowSource`].
///
/// Hoists the `StatesRef` downcast and virtual dispatch once per commit/splice instead of once
/// per row, letting LLVM inline the key closure and compare UTF-8 bytes directly via
/// `RowKey::as_bytes()` without per-row UTF-8 validation. Non-capturing `key` + `build` closures
/// form a zero-sized `TypedRowSource`, so `Box::new` performs zero heap allocation and
/// `Rc<RowSource>` takes a single allocation per frame.
#[doc(hidden)] pub trait ErasedRowSource {
    fn build_row(&self, state: crate::states::StatesRef<'_>, index: usize) -> El;

    fn common_prefix(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        limit: usize,
    ) -> usize;

    fn common_suffix(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        prefix: usize,
        count: usize,
    ) -> usize;

    fn key_mismatch(
        &self,
        state: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String>;

    fn collect_range(
        &self,
        state: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<RowKey>,
    );

    #[cfg(any(test, feature = "test-helpers"))]
    fn cow_key<'a>(&self, state: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str>;
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn common_prefix_slice(
    slice: &[RowKey],
    base_idx: usize,
    matches: &impl Fn(usize, &RowKey) -> bool,
) -> usize {
    for (i, exp) in slice.iter().enumerate() {
        if !matches(base_idx + i, exp) {
            return i;
        }
    }
    slice.len()
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn common_suffix_slice(
    slice: &[RowKey],
    new_end_idx: usize,
    matches: &impl Fn(usize, &RowKey) -> bool,
) -> usize {
    for (k, exp) in slice.iter().rev().enumerate() {
        if !matches(new_end_idx - 1 - k, exp) {
            return k;
        }
    }
    slice.len()
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn common_prefix_deque(
    existing: &VecDeque<RowKey>,
    limit: usize,
    matches: impl Fn(usize, &RowKey) -> bool,
) -> usize {
    let limit = limit.min(existing.len());
    let (front, back) = existing.as_slices();
    let f_lim = limit.min(front.len());
    let matched_front = common_prefix_slice(&front[..f_lim], 0, &matches);
    if matched_front < f_lim || f_lim == limit {
        return matched_front;
    }
    let b_lim = limit - f_lim;
    f_lim + common_prefix_slice(&back[..b_lim], f_lim, &matches)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn common_suffix_deque(
    existing: &VecDeque<RowKey>,
    prefix: usize,
    count: usize,
    matches: impl Fn(usize, &RowKey) -> bool,
) -> usize {
    let max_suf = existing
        .len()
        .saturating_sub(prefix)
        .min(count.saturating_sub(prefix));
    if max_suf == 0 {
        return 0;
    }
    let (front, back) = existing.as_slices();
    let b_take = max_suf.min(back.len());
    if b_take > 0 {
        let b_slice = &back[back.len() - b_take..];
        let matched_back = common_suffix_slice(b_slice, count, &matches);
        if matched_back < b_take || b_take == max_suf {
            return matched_back;
        }
    }
    let f_take = max_suf - b_take;
    let f_slice = &front[front.len() - f_take..];
    b_take + common_suffix_slice(f_slice, count - b_take, &matches)
}

enum CommonScan {
    Prefix { limit: usize },
    Suffix { prefix: usize, count: usize },
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)]
pub fn cow_common_prefix_deque<'a, T: Copy>(
    st: T,
    key: &impl Fn(T, usize) -> Cow<'a, str>,
    existing: &VecDeque<RowKey>,
    limit: usize,
) -> usize {
    let limit = limit.min(existing.len());
    let (front, back) = existing.as_slices();
    let f_lim = limit.min(front.len());
    let mut matched = 0usize;
    for slice in [&front[..f_lim], &back[..limit - f_lim]] {
        for exp in slice {
            if !exp.eq_str(key(st, matched).as_ref()) {
                return matched;
            }
            matched += 1;
        }
    }
    matched
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)]
pub fn cow_common_suffix_deque<'a, T: Copy>(
    st: T,
    key: &impl Fn(T, usize) -> Cow<'a, str>,
    existing: &VecDeque<RowKey>,
    prefix: usize,
    count: usize,
) -> usize {
    let max_suf = existing
        .len()
        .saturating_sub(prefix)
        .min(count.saturating_sub(prefix));
    if max_suf == 0 {
        return 0;
    }
    let (front, back) = existing.as_slices();
    let b_take = max_suf.min(back.len());
    let f_take = max_suf - b_take;
    let mut matched = 0usize;
    for slice in [&back[back.len() - b_take..], &front[front.len() - f_take..]] {
        for exp in slice.iter().rev() {
            if !exp.eq_str(key(st, count - 1 - matched).as_ref()) {
                return matched;
            }
            matched += 1;
        }
    }
    matched
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn scan_with_key_deque<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    existing: &VecDeque<RowKey>,
    scan: CommonScan,
) -> usize {
    let matches = |i: usize, exp: &RowKey| {
        let mut matched = exp.as_bytes().is_empty();
        key(st, i, &mut |k| matched = exp.eq_str(k));
        matched
    };
    match scan {
        CommonScan::Prefix { limit } => common_prefix_deque(existing, limit, matches),
        CommonScan::Suffix { prefix, count } => {
            common_suffix_deque(existing, prefix, count, matches)
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn with_key_common_prefix_deque<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    existing: &VecDeque<RowKey>,
    limit: usize,
) -> usize {
    scan_with_key_deque(st, key, existing, CommonScan::Prefix { limit })
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn with_key_common_suffix_deque<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    existing: &VecDeque<RowKey>,
    prefix: usize,
    count: usize,
) -> usize {
    scan_with_key_deque(st, key, existing, CommonScan::Suffix { prefix, count })
}

#[inline]
pub(super) fn with_key_mismatch<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    index: usize,
    expected: &str,
) -> Option<String> {
    let mut mismatch: Option<String> = None;
    let mut called = false;
    key(st, index, &mut |k| {
        called = true;
        mismatch = (k.as_bytes() != expected.as_bytes()).then(|| k.to_owned());
    });
    if called {
        mismatch
    } else {
        (!expected.is_empty()).then(String::new)
    }
}

#[inline]
pub(super) fn with_key_collect_range<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    range: std::ops::Range<usize>,
    out: &mut Vec<RowKey>,
) {
    for i in range {
        let mut found: Option<RowKey> = None;
        key(st, i, &mut |k| found = Some(RowKey::new(k)));
        out.push(found.unwrap_or_default());
    }
}

#[doc(hidden)] pub struct TypedRowSource<S, K, B> {
    pub key: K,
    #[doc(hidden)] pub build: B,
    pub _state: std::marker::PhantomData<fn(&S)>,
}

impl<S: 'static, K, B> ErasedRowSource for TypedRowSource<S, K, B>
where
    K: for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    B: Fn(&S, usize) -> El + 'static,
{
    fn build_row(&self, s: crate::states::StatesRef<'_>, index: usize) -> El {
        (self.build)(state::<S>(s), index)
    }

    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        limit: usize,
    ) -> usize {
        cow_common_prefix_deque(state::<S>(s), &self.key, existing, limit)
    }

    fn common_suffix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        prefix: usize,
        count: usize,
    ) -> usize {
        cow_common_suffix_deque(state::<S>(s), &self.key, existing, prefix, count)
    }

    fn key_mismatch(
        &self,
        s: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        let got = (self.key)(state::<S>(s), index);
        (got.as_bytes() != expected.as_bytes()).then(|| got.into_owned())
    }

    fn collect_range(
        &self,
        s: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<RowKey>,
    ) {
        let st = state::<S>(s);
        for i in range {
            out.push(RowKey::from((self.key)(st, i)));
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn cow_key<'a>(&self, s: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        (self.key)(state::<S>(s), index)
    }
}

#[doc(hidden)] pub struct WithKeyRowSource<S, K, B> {
    pub key: K,
    #[doc(hidden)] pub build: B,
    pub _state: std::marker::PhantomData<fn(&S)>,
}

impl<S: 'static, K, B> ErasedRowSource for WithKeyRowSource<S, K, B>
where
    K: Fn(&S, usize, &mut dyn FnMut(&str)) + 'static,
    B: Fn(&S, usize) -> El + 'static,
{
    fn build_row(&self, s: crate::states::StatesRef<'_>, index: usize) -> El {
        (self.build)(state::<S>(s), index)
    }

    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        limit: usize,
    ) -> usize {
        with_key_common_prefix_deque(state::<S>(s), &self.key, existing, limit)
    }

    fn common_suffix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        prefix: usize,
        count: usize,
    ) -> usize {
        with_key_common_suffix_deque(state::<S>(s), &self.key, existing, prefix, count)
    }

    fn key_mismatch(
        &self,
        s: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        with_key_mismatch(state::<S>(s), &self.key, index, expected)
    }

    fn collect_range(
        &self,
        s: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<RowKey>,
    ) {
        with_key_collect_range(state::<S>(s), &self.key, range, out);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn cow_key<'a>(&self, _s: crate::states::StatesRef<'a>, _index: usize) -> Cow<'a, str> {
        panic!("expected Cow key source")
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn wrapped_deque(keys: &[String]) -> VecDeque<RowKey> {
        let mut deque = VecDeque::with_capacity(keys.len().max(8));
        let split = keys.len() / 2;
        for key in &keys[split..] {
            deque.push_back(RowKey::new(key));
        }
        for key in keys[..split].iter().rev() {
            deque.push_front(RowKey::new(key));
        }
        deque
    }

    fn borrowed_key<'a>(st: (&'a [String], &'a Cell<usize>), i: usize) -> Cow<'a, str> {
        st.1.set(st.1.get() + 1);
        Cow::Borrowed(st.0[i].as_str())
    }

    fn owned_key<'a>(st: (&'a [String], &'a Cell<usize>), i: usize) -> Cow<'a, str> {
        st.1.set(st.1.get() + 1);
        Cow::Owned(st.0[i].clone())
    }

    #[test]
    fn cow_prefix_and_suffix_short_circuit_on_first_mismatch() {
        let old: Vec<String> = (0..12).map(|i| format!("old-{i}")).collect();
        let new: Vec<String> = (0..12).map(|i| format!("new-{i}")).collect();
        let existing = wrapped_deque(&old);
        assert!(!existing.as_slices().1.is_empty());

        let calls = Cell::new(0usize);
        let prefix = cow_common_prefix_deque(
            (new.as_slice(), &calls),
            &borrowed_key,
            &existing,
            new.len(),
        );
        assert_eq!(prefix, 0);
        assert_eq!(calls.get(), 1);

        calls.set(0);
        let suffix = cow_common_suffix_deque(
            (new.as_slice(), &calls),
            &borrowed_key,
            &existing,
            prefix,
            new.len(),
        );
        assert_eq!(suffix, 0);
        assert_eq!(calls.get(), 1);

        for pos in [1usize, 2, 3, 5] {
            let mut mutated = old.clone();
            mutated[pos] = format!("diff-{pos}");
            calls.set(0);
            let pre = cow_common_prefix_deque(
                (mutated.as_slice(), &calls),
                &owned_key,
                &existing,
                mutated.len(),
            );
            assert_eq!(pre, pos);
            assert_eq!(calls.get(), pos + 1);

            calls.set(0);
            let suf = cow_common_suffix_deque(
                (mutated.as_slice(), &calls),
                &owned_key,
                &existing,
                pre,
                mutated.len(),
            );
            assert_eq!(suf, mutated.len() - 1 - pos);
            assert_eq!(calls.get(), suf + 1);
        }
    }

    #[test]
    fn cow_prefix_and_suffix_handle_empty_exact_match_and_wrap_around() {
        let calls = Cell::new(0usize);
        let empty_keys: &[String] = &[];
        let empty_deque: VecDeque<RowKey> = VecDeque::new();
        let some_keys: Vec<String> = (0..4).map(|i| format!("r{i}")).collect();
        let some_deque = wrapped_deque(&some_keys);

        assert_eq!(
            cow_common_prefix_deque((empty_keys, &calls), &borrowed_key, &empty_deque, 0),
            0
        );
        assert_eq!(
            cow_common_suffix_deque((empty_keys, &calls), &borrowed_key, &empty_deque, 0, 0),
            0
        );
        assert_eq!(
            cow_common_prefix_deque(
                (some_keys.as_slice(), &calls),
                &borrowed_key,
                &empty_deque,
                4
            ),
            0
        );
        assert_eq!(
            cow_common_suffix_deque(
                (some_keys.as_slice(), &calls),
                &borrowed_key,
                &empty_deque,
                0,
                4
            ),
            0
        );
        assert_eq!(
            cow_common_prefix_deque((empty_keys, &calls), &borrowed_key, &some_deque, 0),
            0
        );
        assert_eq!(
            cow_common_suffix_deque((empty_keys, &calls), &borrowed_key, &some_deque, 0, 0),
            0
        );
        assert_eq!(calls.get(), 0);

        for len in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 16] {
            let keys: Vec<String> = (0..len).map(|i| format!("row-{i}")).collect();
            let existing = wrapped_deque(&keys);
            if len >= 2 {
                assert!(!existing.as_slices().0.is_empty());
                assert!(!existing.as_slices().1.is_empty());
            }
            calls.set(0);
            let pre =
                cow_common_prefix_deque((keys.as_slice(), &calls), &borrowed_key, &existing, len);
            let suf = cow_common_suffix_deque(
                (keys.as_slice(), &calls),
                &borrowed_key,
                &existing,
                pre,
                len,
            );
            assert_eq!((pre, suf), (len, 0));
            assert_eq!(calls.get(), len);
            assert_eq!(
                cow_common_suffix_deque(
                    (keys.as_slice(), &calls),
                    &borrowed_key,
                    &existing,
                    len + 2,
                    len
                ),
                0
            );
        }

        let base: Vec<String> = (0..10).map(|i| format!("k{i}")).collect();
        let existing = wrapped_deque(&base);
        let (front, back) = existing.as_slices();
        assert_eq!((front.len(), back.len()), (5, 5));

        for pos in 0..base.len() {
            let mut edited = base.clone();
            edited[pos] = format!("x{pos}");
            let pre = cow_common_prefix_deque(
                (edited.as_slice(), &calls),
                &borrowed_key,
                &existing,
                edited.len(),
            );
            let suf = cow_common_suffix_deque(
                (edited.as_slice(), &calls),
                &borrowed_key,
                &existing,
                pre,
                edited.len(),
            );
            assert_eq!(pre, pos);
            assert_eq!(suf, base.len() - 1 - pos);
            assert!(pre + suf <= base.len());
        }

        let mut inserted = base[..5].to_vec();
        inserted.push("ins-a".to_owned());
        inserted.push("ins-b".to_owned());
        inserted.extend_from_slice(&base[5..]);
        let pre = cow_common_prefix_deque(
            (inserted.as_slice(), &calls),
            &borrowed_key,
            &existing,
            base.len().min(inserted.len()),
        );
        let suf = cow_common_suffix_deque(
            (inserted.as_slice(), &calls),
            &borrowed_key,
            &existing,
            pre,
            inserted.len(),
        );
        assert_eq!((pre, suf), (5, 5));

        let pre = 3usize;
        let suf = cow_common_suffix_deque(
            (base.as_slice(), &calls),
            &borrowed_key,
            &existing,
            pre,
            base.len(),
        );
        assert_eq!(pre + suf, base.len());

        let one_old = ["a".to_owned()];
        let one_new = ["b".to_owned()];
        let one_deque = wrapped_deque(&one_old);
        calls.set(0);
        assert_eq!(
            cow_common_prefix_deque((one_new.as_slice(), &calls), &borrowed_key, &one_deque, 1),
            0
        );
        assert_eq!(calls.get(), 1);
        calls.set(0);
        assert_eq!(
            cow_common_suffix_deque(
                (one_new.as_slice(), &calls),
                &borrowed_key,
                &one_deque,
                0,
                1
            ),
            0
        );
        assert_eq!(calls.get(), 1);

        let mut shrunk = base[..3].to_vec();
        shrunk.extend_from_slice(&base[7..]);
        let pre = cow_common_prefix_deque(
            (shrunk.as_slice(), &calls),
            &borrowed_key,
            &existing,
            shrunk.len(),
        );
        let suf = cow_common_suffix_deque(
            (shrunk.as_slice(), &calls),
            &borrowed_key,
            &existing,
            pre,
            shrunk.len(),
        );
        assert_eq!((pre, suf), (3, 3));
    }

    #[test]
    fn with_key_prefix_and_suffix_share_short_circuit_and_empty_key_semantics() {
        let old: Vec<String> = vec![
            "".to_owned(),
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
            "d".to_owned(),
            "".to_owned(),
        ];
        let existing = wrapped_deque(&old);
        assert!(!existing.as_slices().0.is_empty());
        assert!(!existing.as_slices().1.is_empty());

        fn emit_key(st: (&[Option<&str>], &Cell<usize>), i: usize, out: &mut dyn FnMut(&str)) {
            st.1.set(st.1.get() + 1);
            if let Some(k) = st.0[i] {
                if k == "b" {
                    out("ignored-first");
                }
                out(k);
            }
        }

        let calls = Cell::new(0usize);
        let same: [Option<&str>; 6] = [None, Some("a"), Some("b"), Some("c"), Some("d"), None];
        assert_eq!(
            with_key_common_prefix_deque((same.as_slice(), &calls), &emit_key, &existing, 12),
            6
        );
        assert_eq!(calls.get(), 6);

        let edited: [Option<&str>; 6] = [None, Some("a"), Some("x"), Some("c"), Some("d"), None];
        calls.set(0);
        let pre = with_key_common_prefix_deque(
            (edited.as_slice(), &calls),
            &emit_key,
            &existing,
            edited.len(),
        );
        assert_eq!((pre, calls.get()), (2, 3));

        calls.set(0);
        let suf = with_key_common_suffix_deque(
            (edited.as_slice(), &calls),
            &emit_key,
            &existing,
            pre,
            edited.len(),
        );
        assert_eq!((suf, calls.get()), (3, 4));

        assert_eq!(
            with_key_common_suffix_deque(
                (edited.as_slice(), &calls),
                &emit_key,
                &existing,
                99,
                edited.len(),
            ),
            0
        );
    }

    #[test]
    fn cow_wrapped_and_contiguous_limits_and_cold_key_boundaries() {
        let keys: Vec<String> = vec![
            "".to_owned(),
            "a".to_owned(),
            "0123456".to_owned(),
            "01234567".to_owned(),
            "0123456789abcdef".to_owned(),
            "0123456789abcdefg".to_owned(),
            "k".repeat(22),
            "s".repeat(23),
            "x".repeat(64),
            "tail".to_owned(),
        ];
        let wrapped = wrapped_deque(&keys);
        let (front, back) = wrapped.as_slices();
        assert_eq!((front.len(), back.len()), (5, 5));

        let calls = Cell::new(0usize);
        for (limit, expected) in [(0, 0), (3, 3), (5, 5), (7, 7), (99, 10)] {
            calls.set(0);
            assert_eq!(
                cow_common_prefix_deque((keys.as_slice(), &calls), &borrowed_key, &wrapped, limit),
                expected
            );
            assert_eq!(calls.get(), expected);
        }

        // Mismatch in the middle of `front` returns immediately without reading `back`.
        for pos in [2usize, 4, 5, 8] {
            let mut mutated = keys.clone();
            mutated[pos] = format!("diff-{pos}");
            calls.set(0);
            assert_eq!(
                cow_common_prefix_deque(
                    (mutated.as_slice(), &calls),
                    &borrowed_key,
                    &wrapped,
                    mutated.len(),
                ),
                pos
            );
            assert_eq!(calls.get(), pos + 1);

            calls.set(0);
            let want_suf = keys.len() - 1 - pos;
            assert_eq!(
                cow_common_suffix_deque(
                    (mutated.as_slice(), &calls),
                    &borrowed_key,
                    &wrapped,
                    0,
                    mutated.len(),
                ),
                want_suf
            );
            assert_eq!(calls.get(), want_suf + 1);
        }

        // Contiguous deque (`back.is_empty()`).
        let contiguous: VecDeque<RowKey> = keys.iter().map(|k| RowKey::new(k)).collect();
        assert!(contiguous.as_slices().1.is_empty());
        let mut mutated = keys.clone();
        mutated[6] = "k".repeat(21) + "z";
        calls.set(0);
        assert_eq!(
            cow_common_prefix_deque(
                (mutated.as_slice(), &calls),
                &borrowed_key,
                &contiguous,
                mutated.len(),
            ),
            6
        );
        assert_eq!(calls.get(), 7);
        calls.set(0);
        assert_eq!(
            cow_common_suffix_deque(
                (mutated.as_slice(), &calls),
                &borrowed_key,
                &contiguous,
                6,
                mutated.len(),
            ),
            3
        );
        assert_eq!(calls.get(), 4);
    }
}
