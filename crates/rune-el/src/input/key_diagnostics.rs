//! Sibling key checks and repair. They run on the view before virtualization, so offscreen
//! siblings are checked too; a `virtualize` list's own rows are checked as it windows them.
use std::cell::RefCell;
use std::collections::hash_map::Entry;

use crate::El;
use crate::runtime::{HashMap, HashSet};

/// Environment variable that turns duplicate sibling keys into a panic when set to `"1"`,
/// `"true"`, `"yes"`, or `"on"`.
#[doc(hidden)] pub const STRICT_KEYS_ENV: &str = "RUNE_STRICT_KEYS";

/// Compatibility alias for [`STRICT_KEYS_ENV`], checked only when `RUNE_STRICT_KEYS` is unset.
#[doc(hidden)] pub const STRICT_KEYS_ALIAS_ENV: &str = "RUNE_KEYS_STRICT";

/// A duplicate sibling key repaired during a commit.
///
/// Recorded per runtime on every commit (never silenced by process-global `eprintln!`
/// deduplication) and inspectable via [`Runtime::duplicate_keys`](crate::Runtime::duplicate_keys)
/// or [`Runtime::take_duplicate_keys`](crate::Runtime::take_duplicate_keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateKey {
    /// The duplicated sibling key before repair (for example `"chip"`).
    pub key: String,
    /// Path of the parent element whose children shared [`Self::key`] (for example `"cards"` or
    /// `"#0/list"`).
    pub parent_path: String,
    /// Total number of siblings under [`Self::parent_path`] in that commit (for virtual stacks
    /// and `El::virtual_items`, total rows or items in the list).
    pub sibling_count: usize,
    /// Human-readable diagnostic message naming the duplicate key, parent path, and (in debug
    /// builds) both source call sites when available.
    pub message: String,
}

fn parse_strict_env(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Resolves whether duplicate sibling keys panic for a runtime given an explicit setting
/// (`Runtime::strict_keys` / `App::strict_keys`) and optional `RUNE_STRICT_KEYS` /
/// `RUNE_KEYS_STRICT` environment values.
#[doc(hidden)] pub fn resolve_strict(
    explicit: Option<bool>,
    strict_env: Option<&str>,
    alias_env: Option<&str>,
) -> bool {
    if let Some(on) = explicit {
        return on;
    }
    if let Some(raw) = strict_env {
        return parse_strict_env(raw);
    }
    alias_env.is_some_and(parse_strict_env)
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static FAKE_STRICT_ENV: RefCell<Option<(Option<String>, Option<String>)>> = const { RefCell::new(None) };
}

/// Overrides `RUNE_STRICT_KEYS` and `RUNE_KEYS_STRICT` on this thread until dropped so tests can
/// exercise env-var strict mode end-to-end without mutating process-global state.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub struct FakeStrictEnv {
    previous: Option<(Option<String>, Option<String>)>,
}

#[cfg(any(test, feature = "test-helpers"))]
impl FakeStrictEnv {
    #[doc(hidden)] pub fn new(strict_env: Option<&str>, alias_env: Option<&str>) -> Self {
        let next = Some((strict_env.map(str::to_owned), alias_env.map(str::to_owned)));
        let previous = FAKE_STRICT_ENV.with(|slot| slot.replace(next));
        Self { previous }
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl Drop for FakeStrictEnv {
    fn drop(&mut self) {
        FAKE_STRICT_ENV.with(|slot| {
            slot.replace(self.previous.take());
        });
    }
}

fn env_strict_keys() -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(res) = FAKE_STRICT_ENV.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|(primary, alias)| resolve_strict(None, primary.as_deref(), alias.as_deref()))
    }) {
        return res;
    }
    let primary = rune_core::env::var(STRICT_KEYS_ENV);
    let alias = primary
        .is_none()
        .then(|| rune_core::env::var(STRICT_KEYS_ALIAS_ENV))
        .flatten();
    resolve_strict(None, primary.as_deref(), alias.as_deref())
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn panic_on_duplicates(duplicates: &[DuplicateKey]) -> ! {
    let first = &duplicates[0];
    let extra = duplicates.len().saturating_sub(1);
    let siblings = if first.sibling_count == 1 {
        "sibling"
    } else {
        "siblings"
    };
    if extra == 0 {
        panic!(
            "rune: strict_keys: {} (parent {:?}, {} {siblings})",
            first.message, first.parent_path, first.sibling_count,
        );
    } else {
        panic!(
            "rune: strict_keys: {} (parent {:?}, {} {siblings}; +{extra} more duplicate(s) in this commit)",
            first.message, first.parent_path, first.sibling_count,
        );
    }
}

/// Per-runtime sibling key diagnostic state: records duplicate sibling keys for every commit,
/// collects opt-in `--tree` key warnings, and enforces opt-in strict panic mode
/// (`Runtime::strict_keys`, `App::strict_keys`, or `RUNE_STRICT_KEYS=1`).
#[derive(Clone, Default)]
#[doc(hidden)] pub struct KeyDiagnostics {
    /// Opt-in tooling checks (`--tree` / `Runtime::enable_key_warnings`). `None` keeps commits
    /// free of unkeyed-shift warning collection outside debug builds.
    #[doc(hidden)] pub warnings: Option<Vec<String>>,
    /// Duplicate sibling keys repaired during the most recent committing pass. Remains empty
    /// (zero allocation) on clean trees.
    #[doc(hidden)] pub duplicate_keys: Vec<DuplicateKey>,
    /// Explicit strict-key override (`None` defers to `RUNE_STRICT_KEYS` / `RUNE_KEYS_STRICT`).
    strict: Option<bool>,
}

impl KeyDiagnostics {
    /// Throwaway non-strict state for speculative non-committing passes (such as text warmup).
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn non_strict() -> Self {
        Self {
            warnings: None,
            duplicate_keys: Vec::new(),
            strict: Some(false),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn begin_commit(&mut self) {
        self.duplicate_keys.clear();
        if let Some(warnings) = self.warnings.as_mut() {
            warnings.clear();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn enable_warnings(&mut self) {
        self.warnings.get_or_insert_with(Vec::new);
    }

    #[inline]
    #[doc(hidden)] pub fn warnings(&self) -> Option<&[String]> {
        self.warnings.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn push_warning(&mut self, msg: impl FnOnce() -> String) {
        if let Some(warnings) = self.warnings.as_mut() {
            warnings.push(msg());
        }
    }

    #[inline]
    #[doc(hidden)] pub fn duplicate_keys(&self) -> &[DuplicateKey] {
        &self.duplicate_keys
    }

    #[inline]
    #[doc(hidden)] pub fn take_duplicate_keys(&mut self) -> Vec<DuplicateKey> {
        std::mem::take(&mut self.duplicate_keys)
    }

    #[inline]
    #[doc(hidden)] pub fn set_strict(&mut self, strict: Option<bool>) {
        self.strict = strict;
    }

    #[inline]
    #[doc(hidden)] pub fn is_strict(&self) -> bool {
        match self.strict {
            Some(on) => on,
            None => env_strict_keys(),
        }
    }

    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn record_duplicates(&mut self, duplicates: Vec<DuplicateKey>) {
        if !duplicates.is_empty() {
            self.record_duplicates_cold(duplicates);
        }
    }

    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn record_virtual_duplicates(
        &mut self,
        parent_path: &str,
        sibling_count: usize,
        renamed: &[(usize, String)],
    ) {
        if renamed.is_empty() {
            return;
        }
        let duplicates = renamed
            .iter()
            .map(|(_, key)| DuplicateKey {
                key: key.clone(),
                parent_path: parent_path.to_owned(),
                sibling_count,
                message: format!(
                    "duplicate virtual row key {key:?} under {parent_path:?}; give rows unique keys"
                ),
            })
            .collect();
        self.record_duplicates_cold(duplicates);
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn record_duplicates_cold(&mut self, duplicates: Vec<DuplicateKey>) {
        if let Some(warnings) = self.warnings.as_mut() {
            warnings.extend(duplicates.iter().map(|d| d.message.clone()));
        } else {
            warn_once(&duplicates);
        }
        self.duplicate_keys.extend(duplicates);
        if self.is_strict() {
            panic_on_duplicates(&self.duplicate_keys);
        }
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
        shrink_vec(&mut self.duplicate_keys, 8);
        if let Some(warnings) = self.warnings.as_mut() {
            shrink_vec(warnings, 8);
        }
    }
}

/// Generation-stamped open-addressed hash table for single-pass sibling key uniqueness checks.
/// Each 8-byte slot packs a 16-bit generation stamp (`48..64`) and a 48-bit key fingerprint
/// (`0..48`). Clearing between sibling lists costs O(1) (clearing slots only on `u16` wraparound),
/// and allocations stop once `slots` has grown past `2 * widest_parent`.
#[derive(Default)]
#[doc(hidden)] pub struct SeenHashes {
    #[doc(hidden)] pub slots: Vec<u64>,
    #[doc(hidden)] pub stamp: u16,
}

impl SeenHashes {
    #[doc(hidden)] pub const HASH_MASK: u64 = (1u64 << 48) - 1;
    const STAMP_SHIFT: u32 = 48;
    const STAMP_MASK: u64 = !Self::HASH_MASK;

    #[inline(always)]
    fn stamp_tag(stamp: u16) -> u64 { u64::from(stamp) << Self::STAMP_SHIFT }

    #[inline(always)]
    fn slot_index(fp: u64, mask: usize) -> usize { ((fp ^ (fp >> 32)) as usize) & mask }

    #[inline(always)]
    fn has_hoisted_cap(cap: usize, used: usize, add: usize) -> bool {
        cap >= used.saturating_add(add).saturating_mul(2) && cap.is_power_of_two()
    }

    #[inline]
    #[doc(hidden)] pub fn begin(&mut self) -> u16 {
        let next = self.stamp.wrapping_add(1);
        if next == 0 { self.slots.fill(0); self.stamp = 1; 1 } else { self.stamp = next; next }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, stamp: u16) {
        let new_len = (self.slots.len() * 2).max(32);
        let (mask, tag) = (new_len - 1, Self::stamp_tag(stamp));
        let mut next = vec![0u64; new_len];
        for &entry in &self.slots {
            if (entry & Self::STAMP_MASK) != tag { continue; }
            let mut idx = Self::slot_index(entry & Self::HASH_MASK, mask);
            while (next[idx] & Self::STAMP_MASK) == tag { idx = (idx + 1) & mask; }
            next[idx] = entry;
        }
        self.slots = next;
    }

    /// Inserts the lower-48-bit fingerprint of `h` into `slots` assuming `slots.len()` is a
    /// power of two exceeding the total entries inserted under `tag`. Returns `false` on a
    /// fingerprint match; callers must confirm exact key bytes to rule out a 48-bit collision.
    #[inline(always)]
    fn insert_no_grow(slots: &mut [u64], mask: usize, tag: u64, h: u64) -> bool {
        let fp = h & Self::HASH_MASK;
        let (entry, mut idx) = (tag | fp, Self::slot_index(fp, mask));
        loop {
            let cur = slots[idx];
            if (cur & Self::STAMP_MASK) != tag { slots[idx] = entry; return true; }
            if cur == entry { return false; }
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn insert(&mut self, stamp: u16, h: u64, count: &mut usize) -> bool {
        if self.slots.is_empty() || (*count + 1) * 2 > self.slots.len() { self.grow(stamp); }
        let mask = self.slots.len() - 1;
        let inserted = Self::insert_no_grow(&mut self.slots, mask, Self::stamp_tag(stamp), h);
        if inserted { *count += 1; }
        inserted
    }

    fn unique_slice_stamped(&mut self, stamp: u16, start: usize, kids: &[El], used: usize) -> bool {
        #[inline(always)]
        fn scan(kids: &[El], start: usize, mut ins: impl FnMut(u64) -> bool) -> bool {
            kids[start..].iter().enumerate().all(|(o, c)| {
                c.key.key_hash().is_none_or(|h| ins(h) || !key_seen_before(&kids[..start + o], c))
            })
        }
        let cap = self.slots.len();
        if Self::has_hoisted_cap(cap, used, kids.len() - start) {
            let (slots, mask, tag) = (self.slots.as_mut_slice(), cap - 1, Self::stamp_tag(stamp));
            scan(kids, start, |h| Self::insert_no_grow(slots, mask, tag, h))
        } else {
            let mut count = used;
            scan(kids, start, |h| self.insert(stamp, h, &mut count))
        }
    }

    fn unique_slice_spilled(&mut self, own: &[El], small_idx: &[usize; 8], ninth_idx: usize) -> bool {
        let (stamp, mut count) = (self.begin(), 0usize);
        // The first 9 keyed siblings were already confirmed pairwise byte-distinct in `small`;
        // subsequent siblings still verify against all of `own[..i]` on a fingerprint hit.
        for &idx in small_idx {
            if let Some(h) = own[idx].key.key_hash() { let _ = self.insert(stamp, h, &mut count); }
        }
        if let Some(h) = own[ninth_idx].key.key_hash() { let _ = self.insert(stamp, h, &mut count); }
        self.unique_slice_stamped(stamp, ninth_idx + 1, own, count)
    }

    fn check_slice_fused_stamped(&mut self, stamp: u16, used: usize, kids: &[El]) -> Option<usize> {
        #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
        fn scan(kids: &[El], mut ins: impl FnMut(u64) -> bool) -> Option<usize> {
            let mut first_deep = kids.len();
            for (i, c) in kids.iter().enumerate() {
                if let Some(h) = c.key.key_hash() && !ins(h) && key_seen_before(&kids[..i], c) {
                    return None;
                }
                match check_shallow(c) {
                    Shallow::Clean => {}
                    Shallow::Dup => return None,
                    Shallow::Deep => if first_deep == kids.len() { first_deep = i; },
                }
            }
            Some(first_deep)
        }
        let cap = self.slots.len();
        if Self::has_hoisted_cap(cap, used, kids.len()) {
            let (slots, mask, tag) = (self.slots.as_mut_slice(), cap - 1, Self::stamp_tag(stamp));
            scan(kids, |h| Self::insert_no_grow(slots, mask, tag, h))
        } else {
            let mut count = used;
            scan(kids, |h| self.insert(stamp, h, &mut count))
        }
    }
}

rune_core::tls::thread_local! {
    static SEEN_HASHES: RefCell<SeenHashes> = const { RefCell::new(SeenHashes { slots: Vec::new(), stamp: 0 }) };
}

#[inline(always)]
fn keys_equal(a: &El, b: &El) -> bool {
    matches!((a.key.as_bytes(), b.key.as_bytes()), (Some(ka), Some(kb)) if ka == kb)
}

/// Cold exact-byte confirmation run only on a 48-bit fingerprint hit (a real duplicate or a
/// `~2^-48` hash collision), keeping `SeenHashes` at 8 bytes/slot with zero false positives.
#[cold]
#[inline(never)]
fn key_seen_before(prev: &[El], needle: &El) -> bool {
    let Some(target) = needle.key.as_bytes() else { return false };
    prev.iter().any(|c| c.key.as_bytes() == Some(target))
}

enum Shallow { Clean, Dup, Deep }

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn check_shallow(c: &El) -> Shallow {
    if !c.cold.is_none() { return Shallow::Deep; }
    match c.children.as_slice() {
        [] => Shallow::Clean,
        [only] if only.cold.is_none() && only.children.is_empty() => Shallow::Clean,
        [a, b] if a.cold.is_none() && b.cold.is_none() && a.children.is_empty() && b.children.is_empty() => {
            if keys_equal(a, b) { Shallow::Dup } else { Shallow::Clean }
        }
        _ => Shallow::Deep,
    }
}

#[inline(always)]
fn with_seen_hashes(seen: Option<&mut SeenHashes>, f: impl FnOnce(&mut SeenHashes) -> bool) -> bool {
    match seen {
        Some(table) => f(table),
        None => SEEN_HASHES.with(|cell| {
            if let Ok(mut table) = cell.try_borrow_mut() { f(&mut table) } else { f(&mut SeenHashes::default()) }
        }),
    }
}

fn unique_slice(own: &[El], seen: Option<&mut SeenHashes>) -> bool {
    if own.len() <= 1 { return true; }
    if own.len() == 2 { return !keys_equal(&own[0], &own[1]); }
    if own.len() > 8 && own[0].key.is_some() && own[1].key.is_some() {
        return with_seen_hashes(seen, |table| {
            let stamp = table.begin();
            table.unique_slice_stamped(stamp, 0, own, 0)
        });
    }
    let mut small: [&[u8]; 8] = [&[]; 8];
    let mut small_idx: [usize; 8] = [0; 8];
    let mut n = 0usize;
    for (i, c) in own.iter().enumerate() {
        let Some(k) = c.key.as_bytes() else { continue };
        if small[..n].contains(&k) { return false; }
        if n == 8 { return with_seen_hashes(seen, |table| table.unique_slice_spilled(own, &small_idx, i)); }
        small[n] = k;
        small_idx[n] = i;
        n += 1;
    }
    true
}

#[inline(never)]
fn unique_pair(shared: &[El], own: &[El], seen: Option<&mut SeenHashes>) -> bool {
    if shared.len() == 1 && own.len() == 1 { return !keys_equal(&shared[0], &own[0]); }
    let mut small: [&[u8]; 8] = [&[]; 8];
    let mut small_pos: [usize; 8] = [0; 8];
    let (s_len, mut n, mut spill) = (shared.len(), 0usize, None);
    for (i, c) in shared.iter().enumerate() {
        let Some(k) = c.key.as_bytes() else { continue };
        if small[..n].contains(&k) { return false; }
        if n == 8 { spill = Some((c.key.key_hash(), i + 1, 0)); break; }
        small[n] = k; small_pos[n] = i; n += 1;
    }
    if spill.is_none() {
        for (i, c) in own.iter().enumerate() {
            let Some(k) = c.key.as_bytes() else { continue };
            if small[..n].contains(&k) { return false; }
            if n == 8 { spill = Some((c.key.key_hash(), s_len, i + 1)); break; }
            small[n] = k; small_pos[n] = s_len + i; n += 1;
        }
    }
    let Some((ninth_hash, shared_resume, own_resume)) = spill else { return true };
    with_seen_hashes(seen, |table| {
        let (stamp, mut count) = (table.begin(), 0usize);
        for &pos in &small_pos {
            let item = if pos < s_len { &shared[pos] } else { &own[pos - s_len] };
            if let Some(h) = item.key.key_hash() { let _ = table.insert(stamp, h, &mut count); }
        }
        if let Some(h) = ninth_hash { let _ = table.insert(stamp, h, &mut count); }
        let s_ok = shared[shared_resume..].iter().enumerate().all(|(o, c)| {
            c.key.key_hash().is_none_or(|h| table.insert(stamp, h, &mut count) || !key_seen_before(&shared[..shared_resume + o], c))
        });
        s_ok && own[own_resume..].iter().enumerate().all(|(o, c)| {
            c.key.key_hash().is_none_or(|h| table.insert(stamp, h, &mut count) || !(key_seen_before(shared, c) || key_seen_before(&own[..own_resume + o], c)))
        })
    })
}

#[inline]
fn unique_with(shared: &[El], own: &[El], seen: Option<&mut SeenHashes>) -> bool {
    if shared.is_empty() {
        unique_slice(own, seen)
    } else if own.is_empty() {
        unique_slice(shared, seen)
    } else {
        unique_pair(shared, own, seen)
    }
}

/// Whether no two of these siblings share a key. 48-bit fingerprint hits in [`SeenHashes`] are
/// re-checked against earlier siblings' raw UTF-8 bytes so hash collisions cannot produce false
/// positives. Runs in a single pass and allocates nothing once the thread-local table has grown
/// to the widest parent.
#[doc(hidden)] pub fn unique(shared: &[El], own: &[El], _hashes: &mut Vec<u64>) -> bool {
    if shared.len() + own.len() <= 1 { return true; }
    unique_with(shared, own, None)
}

/// The sibling sets under `el` that need checking: a memo's shared children were checked when
/// it built, and a virtual list's rows are checked as it windows them.
fn checks_siblings(el: &El) -> bool {
    el.cold.virtual_estimate.is_none() && !(el.memo_children().is_some() && el.children.is_empty())
}

fn shared_children(el: &El) -> &[El] {
    el.memo_children().map_or(&[], |m| &m.children)
}

fn clean_with_step<'a>(el: &'a El, seen: &mut SeenHashes) -> Option<&'a [El]> {
    if !el.cold.is_none() {
        let memo = el.memo_children();
        if memo.is_some_and(|m| m.duplicate_keys) { return None; }
        if el.cold.virtual_estimate.is_none() && (memo.is_none() || !el.children.is_empty()) {
            let shared: &[El] = memo.map_or(&[], |m| &m.children);
            if shared.len() + el.children.len() >= 2 && !unique_with(shared, &el.children, Some(seen)) {
                return None;
            }
        }
        return Some(&el.children);
    }
    match el.children.as_slice() {
        [] => Some(&[]),
        [only] => Some(std::slice::from_ref(only)),
        [a, b] => (!keys_equal(a, b)).then_some(el.children.as_slice()),
        kids if kids.len() > 8 && kids[0].key.is_some() && kids[1].key.is_some() => {
            let stamp = seen.begin();
            let first_deep = seen.check_slice_fused_stamped(stamp, 0, kids)?;
            Some(&kids[first_deep..])
        }
        kids => unique_slice(kids, Some(seen)).then_some(kids),
    }
}

fn clean_with(root: &El, seen: &mut SeenHashes) -> bool {
    let mut inline: [&[El]; 32] = [&[]; 32];
    let (mut n, mut spill) = (0usize, Vec::<&[El]>::new());
    let mut kids = std::slice::from_ref(root);
    loop {
        while let Some((c, rest)) = kids.split_first() {
            kids = rest;
            match check_shallow(c) {
                Shallow::Clean => continue,
                Shallow::Dup => return false,
                Shallow::Deep => {}
            }
            let Some(sub) = clean_with_step(c, seen) else { return false };
            if !kids.is_empty() {
                if spill.is_empty() && n < inline.len() { inline[n] = kids; n += 1; } else { spill.push(kids); }
            }
            kids = sub;
        }
        if let Some(s) = spill.pop() { kids = s; }
        else if n > 0 { n -= 1; kids = inline[n]; }
        else { return true; }
    }
}

/// Whether no parent in `root` has two children with one key: the per-commit check, which
/// allocates nothing and skips the subtrees of memos (checked once, when they build).
#[doc(hidden)] pub fn clean(root: &El) -> bool {
    match check_shallow(root) {
        Shallow::Clean => return true,
        Shallow::Dup => return false,
        Shallow::Deep => {}
    }
    if !root.cold.is_none() {
        let memo = root.memo_children();
        if memo.is_some_and(|m| m.duplicate_keys) { return false; }
        if root.children.is_empty() { return true; }
        if memo.is_none() && let [only] = root.children.as_slice() {
            match check_shallow(only) {
                Shallow::Clean => return true,
                Shallow::Dup => return false,
                Shallow::Deep => {}
            }
        }
    }
    SEEN_HASHES.with_borrow_mut(|seen| clean_with(root, seen))
}

/// Whether a memo's children, as built, hold duplicate keys anywhere below the memo's root.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn memo_children_have_duplicates(root: &El, children: &[El]) -> bool {
    let mut seen = SeenHashes::default();
    (root.cold.virtual_estimate.is_none() && !unique_with(children, &[], Some(&mut seen)))
        || !children.iter().all(|c| clean_with(c, &mut seen))
}

/// The duplicates under `root`, with messages naming both call sites. Only for trees [`clean`]
/// rejected: paths are built only down to the duplicates.
fn find(root: &El, path: &str) -> Vec<DuplicateKey> {
    enum Step<'a> { Enter(&'a El, Option<usize>), Pop(usize) }
    let mut out = Vec::new();
    let mut path_buf = path.to_owned();
    let mut stack = vec![Step::Enter(root, None)];
    while let Some(step) = stack.pop() {
        let (el, idx) = match step {
            Step::Enter(el, idx) => (el, idx),
            Step::Pop(len) => { path_buf.truncate(len); continue; }
        };
        if let Some(index) = idx {
            stack.push(Step::Pop(path_buf.len()));
            path_buf.push('/');
            if let Some(k) = el.key.as_deref() { path_buf.push_str(k); }
            else { path_buf.push('#'); path_buf.push_str(&index.to_string()); }
        }
        let shared = el.memo_children().is_some_and(|m| m.duplicate_keys);
        if checks_siblings(el) || (shared && el.cold.virtual_estimate.is_none()) {
            let mut seen: HashMap<&str, &El> = HashMap::default();
            let mut sibling_count = 0usize;
            let start = out.len();
            for child in el.all_children() {
                sibling_count += 1;
                let Some(key) = child.key.as_deref() else { continue };
                // Single probe per keyed sibling (`entry` instead of `get` + `insert`).
                let first = match seen.entry(key) {
                    Entry::Occupied(e) => *e.get(),
                    Entry::Vacant(e) => { e.insert(child); continue; }
                };
                out.push(DuplicateKey {
                    key: key.to_owned(),
                    parent_path: path_buf.clone(),
                    sibling_count: 0,
                    message: format!(
                        "duplicate sibling key {key:?} under {:?}: first at {}, again at {}; give siblings unique keys",
                        path_buf.as_str(), first.key_location(), child.key_location(),
                    ),
                });
            }
            for dup in &mut out[start..] {
                dup.sibling_count = sibling_count;
            }
        }
        let (shared_len, mark) = (shared_children(el).len(), stack.len());
        for (index, child) in el.all_children().enumerate() {
            if (index < shared_len && !shared) || matches!(check_shallow(child), Shallow::Clean) {
                continue;
            }
            stack.push(Step::Enter(child, Some(index)));
        }
        stack[mark..].reverse();
    }
    out
}

fn root_path(root: &El) -> &str {
    root.key.as_deref().unwrap_or("#0")
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn warnings(root: &El) -> Vec<String> {
    find(root, root_path(root))
        .into_iter()
        .map(|d| d.message)
        .collect()
}

/// Renames each later copy of a key `key#dup1`, `key#dup2`, ... in order, skipping names
/// already taken, so the first keeps its key. Returns each renamed index with its old key.
#[doc(hidden)] pub fn rename_duplicates<'a>(
    keys: impl Iterator<Item = &'a mut String>,
) -> Vec<(usize, String)> {
    let mut keys: Vec<&mut String> = keys.collect();
    // Unique keys, the usual case, are found so by borrowing them: no copy of each.
    let mut seen: HashSet<&str> = HashSet::with_capacity_and_hasher(keys.len(), Default::default());
    if keys.iter().all(|k| seen.insert(k.as_str())) {
        return Vec::new();
    }
    drop(seen);
    // Fx-hashed (app-authored sibling keys are trusted); `as_str().to_owned()` skips the
    // `Display`-formatting `to_string` path, and `kept` is pre-sized to the key count.
    let mut taken: HashSet<String> =
        HashSet::with_capacity_and_hasher(keys.len(), Default::default());
    taken.extend(keys.iter().map(|k| k.as_str().to_owned()));
    let mut kept: HashSet<String> =
        HashSet::with_capacity_and_hasher(keys.len(), Default::default());
    let mut renamed = Vec::new();
    for (i, key) in keys.iter_mut().enumerate() {
        if kept.insert(key.as_str().to_owned()) {
            continue;
        }
        let name = (1..)
            .map(|n| format!("{key}#dup{n}"))
            .find(|k| !taken.contains(k))
            .unwrap();
        taken.insert(name.clone());
        kept.insert(name.clone());
        renamed.push((i, std::mem::replace(*key, name)));
    }
    renamed
}

/// Makes sibling keys unique so the layout tree never sees two siblings share a node. The first
/// sibling keeps its key; each later one is renamed `key#dup1`, `key#dup2`, ... in tree order, so
/// it still draws and keeps a stable identity across builds. Returns what it renamed; a tree
/// without duplicates costs one allocation-free walk.
#[doc(hidden)] pub fn repair(root: &mut El) -> Vec<DuplicateKey> {
    if clean(root) {
        return Vec::new();
    }
    let path = root_path(root).to_owned();
    repair_at(root, &path)
}

/// [`repair`] for a subtree whose root sits at `path`.
#[doc(hidden)] pub fn repair_at(root: &mut El, path: &str) -> Vec<DuplicateKey> {
    if clean(root) {
        return Vec::new();
    }
    let found = find(root, path);
    if found.is_empty() {
        return found;
    }
    // Only memos on the way to a duplicate are copied out of the cache.
    let mut seen = SeenHashes::default();
    let mut stack = vec![root];
    while let Some(el) = stack.pop() {
        let shared = el.memo_children().is_some_and(|m| m.duplicate_keys);
        let siblings =
            checks_siblings(el) && !unique_with(shared_children(el), &el.children, Some(&mut seen));
        if shared || siblings {
            el.expand_memo();
        }
        if siblings || (shared && el.cold.virtual_estimate.is_none()) {
            let mut slots: Vec<(usize, String)> = el
                .children
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.key.to_string_opt().map(|k| (i, k)))
                .collect();
            for (slot, _) in rename_duplicates(slots.iter_mut().map(|(_, k)| k)) {
                let (child_i, new_key) = &mut slots[slot];
                el.children[*child_i].key.set_text(std::mem::take(new_key));
            }
        }
        for child in el.children.iter_mut().rev() {
            if !matches!(check_shallow(child), Shallow::Clean) {
                stack.push(child);
            }
        }
    }
    found
}

/// Prints each duplicate once per key for the life of the process.
#[doc(hidden)] pub fn warn_once(found: &[DuplicateKey]) {
    rune_core::tls::thread_local! { static WARNED: RefCell<HashSet<String>> = Default::default(); }
    if found.is_empty() {
        return;
    }
    WARNED.with_borrow_mut(|warned| {
        for d in found {
            // Already-warned keys (the common repeat) are found by borrowing: no `String` clone.
            if !warned.contains(d.key.as_str()) && warned.insert(d.key.clone()) {
                eprintln!(
                    "rune: {}; the later one is renamed {:?}",
                    d.message,
                    format!("{}#dupN", d.key)
                );
            }
        }
    });
}

#[cfg(test)]
mod collision_tests {
    use std::rc::Rc;

    use super::{SeenHashes, key_seen_before};
    use crate::el::{col, el};

    #[test]
    fn u48_fingerprint_collision_never_causes_false_positive_in_fast_or_lazy_paths() {
        let target = el().key("target-key");
        let target_shared = el().key(Rc::<str>::from("target-key"));
        assert!(key_seen_before(&[el().key("other"), target_shared], &target));
        assert!(!key_seen_before(&[el().key("other"), el()], &target));

        let colliding_hash = target.key.key_hash().unwrap() ^ 0xbeef_0000_0000_0000;

        // Hoisted steady-state (`insert_no_grow`) path: (1 + 10) * 2 <= 32.
        let mut fast_kids: Vec<_> = (0..9).map(|i| el().key(format!("k{i}"))).collect();
        fast_kids.push(el().key("target-key"));
        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert!(table.unique_slice_stamped(s, 0, &fast_kids, c));

        // After the pre-seeded collision, a real later duplicate of `target-key` is still caught.
        let mut fast_dup = fast_kids.clone();
        fast_dup.push(el().key("target-key"));
        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert!(!table.unique_slice_stamped(s, 0, &fast_dup, c));

        // Post-spill (`start = 9`) path catches duplicates of elements before `start` and skips collisions.
        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert!(table.unique_slice_stamped(s, 9, &fast_kids, c));

        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert!(!table.unique_slice_stamped(s, 9, &fast_dup, c));

        // Lazy-grow path across a 32 -> 64 resize: (1 + 20) * 2 > 32.
        let mut lazy_kids: Vec<_> = (0..19).map(|i| el().key(format!("row-{i}"))).collect();
        lazy_kids.push(el().key("target-key"));
        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert!(table.unique_slice_stamped(s, 0, &lazy_kids, c));
        assert!(table.slots.len() >= 64);

        let mut lazy_dup = lazy_kids.clone();
        lazy_dup.push(el().key(Rc::<str>::from("target-key")));
        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert!(!table.unique_slice_stamped(s, 0, &lazy_dup, c));

        // Fused pass (`check_slice_fused_stamped`) in both fast and lazy modes.
        let mut table = SeenHashes { slots: vec![0u64; 64], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert_eq!(table.check_slice_fused_stamped(s, c, &fast_kids), Some(fast_kids.len()));

        let mut table = SeenHashes { slots: vec![0u64; 64], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert_eq!(table.check_slice_fused_stamped(s, c, &fast_dup), None);

        let mut with_deep = lazy_kids;
        with_deep[12] = col().key("row-12").children([el(), el(), el()]);
        let mut table = SeenHashes { slots: vec![0u64; 32], stamp: 0 };
        let s = table.begin();
        let mut c = 0usize;
        assert!(table.insert(s, colliding_hash, &mut c));
        assert_eq!(table.check_slice_fused_stamped(s, c, &with_deep), Some(12));
    }
}
