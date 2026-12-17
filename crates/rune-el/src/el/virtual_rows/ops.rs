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

#[inline(always)]
fn cow_eq_row_key(key: Cow<'_, str>, expected: &RowKey) -> bool {
    match key {
        Cow::Borrowed(s) => expected.eq_str(s),
        Cow::Owned(s) => expected.eq_str(s.as_str()),
    }
}

#[inline]
fn cow_common_prefix_slice<'a, T: Copy>(
    st: T,
    key: &impl Fn(T, usize) -> Cow<'a, str>,
    slice: &[RowKey],
    base_idx: usize,
) -> usize {
    let len = slice.len();
    let mut i = 0usize;
    while i + 4 <= len {
        let b0 = cow_eq_row_key(key(st, base_idx + i), &slice[i]);
        let b1 = cow_eq_row_key(key(st, base_idx + i + 1), &slice[i + 1]);
        let b2 = cow_eq_row_key(key(st, base_idx + i + 2), &slice[i + 2]);
        let b3 = cow_eq_row_key(key(st, base_idx + i + 3), &slice[i + 3]);
        if !(b0 & b1 & b2 & b3) {
            if !b0 { return i; }
            if !b1 { return i + 1; }
            if !b2 { return i + 2; }
            return i + 3;
        }
        i += 4;
    }
    while i < len {
        if !cow_eq_row_key(key(st, base_idx + i), &slice[i]) {
            return i;
        }
        i += 1;
    }
    len
}

#[inline]
#[doc(hidden)] pub fn cow_common_prefix_deque<'a, T: Copy>(
    st: T,
    key: &impl Fn(T, usize) -> Cow<'a, str>,
    existing: &VecDeque<RowKey>,
    limit: usize,
) -> usize {
    let (front, back) = existing.as_slices();
    let f_lim = limit.min(front.len());
    let matched_front = cow_common_prefix_slice(st, key, &front[..f_lim], 0);
    if matched_front < f_lim || f_lim == limit {
        return matched_front;
    }
    let b_lim = limit - f_lim;
    f_lim + cow_common_prefix_slice(st, key, &back[..b_lim], f_lim)
}

#[inline]
fn cow_common_suffix_slice<'a, T: Copy>(
    st: T,
    key: &impl Fn(T, usize) -> Cow<'a, str>,
    slice: &[RowKey],
    new_end_idx: usize,
) -> usize {
    let len = slice.len();
    let mut k = 0usize;
    while k + 4 <= len {
        let o0 = len - 1 - k;
        let n0 = new_end_idx - 1 - k;
        let b0 = cow_eq_row_key(key(st, n0), &slice[o0]);
        let b1 = cow_eq_row_key(key(st, n0 - 1), &slice[o0 - 1]);
        let b2 = cow_eq_row_key(key(st, n0 - 2), &slice[o0 - 2]);
        let b3 = cow_eq_row_key(key(st, n0 - 3), &slice[o0 - 3]);
        if !(b0 & b1 & b2 & b3) {
            if !b0 { return k; }
            if !b1 { return k + 1; }
            if !b2 { return k + 2; }
            return k + 3;
        }
        k += 4;
    }
    while k < len {
        let o = len - 1 - k;
        let n = new_end_idx - 1 - k;
        if !cow_eq_row_key(key(st, n), &slice[o]) {
            return k;
        }
        k += 1;
    }
    len
}

#[inline]
#[doc(hidden)] pub fn cow_common_suffix_deque<'a, T: Copy>(
    st: T,
    key: &impl Fn(T, usize) -> Cow<'a, str>,
    existing: &VecDeque<RowKey>,
    prefix: usize,
    count: usize,
) -> usize {
    let old_len = existing.len();
    let max_suf = (old_len - prefix).min(count - prefix);
    if max_suf == 0 {
        return 0;
    }
    let (front, back) = existing.as_slices();
    let b_take = max_suf.min(back.len());
    if b_take > 0 {
        let b_slice = &back[back.len() - b_take..];
        let matched_back = cow_common_suffix_slice(st, key, b_slice, count);
        if matched_back < b_take || b_take == max_suf {
            return matched_back;
        }
    }
    let f_take = max_suf - b_take;
    let f_slice = &front[front.len() - f_take..];
    b_take + cow_common_suffix_slice(st, key, f_slice, count - b_take)
}

#[inline]
fn with_key_common_prefix_slice<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    slice: &[RowKey],
    base_idx: usize,
) -> usize {
    for (i, exp) in slice.iter().enumerate() {
        let mut matched = exp.as_bytes().is_empty();
        key(st, base_idx + i, &mut |k| matched = exp.eq_str(k));
        if !matched {
            return i;
        }
    }
    slice.len()
}

#[inline]
pub(super) fn with_key_common_prefix_deque<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    existing: &VecDeque<RowKey>,
    limit: usize,
) -> usize {
    let (front, back) = existing.as_slices();
    let f_lim = limit.min(front.len());
    let matched_front = with_key_common_prefix_slice(st, key, &front[..f_lim], 0);
    if matched_front < f_lim || f_lim == limit {
        return matched_front;
    }
    let b_lim = limit - f_lim;
    f_lim + with_key_common_prefix_slice(st, key, &back[..b_lim], f_lim)
}

#[inline]
fn with_key_common_suffix_slice<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    slice: &[RowKey],
    new_end_idx: usize,
) -> usize {
    let len = slice.len();
    let mut k = 0usize;
    while k < len {
        let old_i = len - 1 - k;
        let new_i = new_end_idx - 1 - k;
        let exp = &slice[old_i];
        let mut matched = exp.as_bytes().is_empty();
        key(st, new_i, &mut |got| matched = exp.eq_str(got));
        if !matched {
            break;
        }
        k += 1;
    }
    k
}

#[inline]
pub(super) fn with_key_common_suffix_deque<T: Copy>(
    st: T,
    key: &impl Fn(T, usize, &mut dyn FnMut(&str)),
    existing: &VecDeque<RowKey>,
    prefix: usize,
    count: usize,
) -> usize {
    let old_len = existing.len();
    let max_suf = (old_len - prefix).min(count - prefix);
    if max_suf == 0 {
        return 0;
    }
    let (front, back) = existing.as_slices();
    let b_take = max_suf.min(back.len());
    if b_take > 0 {
        let b_slice = &back[back.len() - b_take..];
        let matched_back = with_key_common_suffix_slice(st, key, b_slice, count);
        if matched_back < b_take || b_take == max_suf {
            return matched_back;
        }
    }
    let f_take = max_suf - b_take;
    let f_slice = &front[front.len() - f_take..];
    b_take + with_key_common_suffix_slice(st, key, f_slice, count - b_take)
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