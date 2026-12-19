//! Sibling key checks and repair. They run on the view before virtualization, so offscreen
//! siblings are checked too; a `virtualize` list's own rows are checked as it windows them.
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::hash::{Hash, Hasher};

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
#[track_caller]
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
#[derive(Default)]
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
    #[track_caller]
    #[doc(hidden)] pub fn record_duplicates(&mut self, duplicates: Vec<DuplicateKey>) {
        if !duplicates.is_empty() {
            self.record_duplicates_cold(duplicates);
        }
    }

    #[inline]
    #[track_caller]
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
    #[track_caller]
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
/// Clearing between sibling lists costs O(1) (incrementing `stamp`), and allocations stop once
/// `slots` has grown past `2 * widest_parent`.
#[derive(Default)]
#[doc(hidden)] pub struct SeenHashes {
    #[doc(hidden)] pub slots: Vec<(u32, u64)>,
    #[doc(hidden)] pub stamp: u32,
}

impl SeenHashes {
    #[inline]
    fn hash_key(key: &str) -> u64 {
        let mut h = rune_core::fx::FxHasher::default();
        key.hash(&mut h);
        h.finish()
    }

    #[inline]
    fn slot_index(h: u64, mask: usize) -> usize {
        ((h ^ (h >> 32)) as usize) & mask
    }

    #[inline]
    #[doc(hidden)] pub fn begin(&mut self) -> u32 {
        let next = self.stamp.wrapping_add(1);
        if next == 0 {
            self.slots.fill((0, 0));
            self.stamp = 1;
            1
        } else {
            self.stamp = next;
            next
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, stamp: u32) {
        let new_len = (self.slots.len() * 2).max(32);
        let mask = new_len - 1;
        let mut next = vec![(0u32, 0u64); new_len];
        for &(s, h) in &self.slots {
            if s != stamp {
                continue;
            }
            let mut idx = Self::slot_index(h, mask);
            while next[idx].0 == stamp {
                idx = (idx + 1) & mask;
            }
            next[idx] = (stamp, h);
        }
        self.slots = next;
    }

    #[inline]
    #[doc(hidden)] pub fn insert(&mut self, stamp: u32, h: u64, count: &mut usize) -> bool {
        if self.slots.is_empty() || (*count + 1) * 2 > self.slots.len() {
            self.grow(stamp);
        }
        let mask = self.slots.len() - 1;
        let mut idx = Self::slot_index(h, mask);
        loop {
            let slot = &mut self.slots[idx];
            if slot.0 != stamp {
                *slot = (stamp, h);
                *count += 1;
                return true;
            }
            if slot.1 == h {
                return false;
            }
            idx = (idx + 1) & mask;
        }
    }

    fn unique_spilled<'a>(
        &mut self,
        prefix: &[&str; 8],
        ninth: &str,
        rest: impl Iterator<Item = &'a str>,
    ) -> bool {
        let stamp = self.begin();
        let mut count = 0usize;
        for &k in prefix {
            if !self.insert(stamp, Self::hash_key(k), &mut count) {
                return false;
            }
        }
        if !self.insert(stamp, Self::hash_key(ninth), &mut count) {
            return false;
        }
        for k in rest {
            if !self.insert(stamp, Self::hash_key(k), &mut count) {
                return false;
            }
        }
        true
    }
}

rune_core::tls::thread_local! {
    static SEEN_HASHES: RefCell<SeenHashes> = const {
        RefCell::new(SeenHashes {
            slots: Vec::new(),
            stamp: 0,
        })
    };
}

fn unique_with(shared: &[El], own: &[El], seen: Option<&mut SeenHashes>) -> bool {
    let mut small: [&str; 8] = [""; 8];
    let mut iter = shared.iter().chain(own).filter_map(|c| c.key.as_deref());
    let mut spilled = None;
    for (n, k) in iter.by_ref().enumerate() {
        if small[..n].contains(&k) {
            return false;
        }
        if n == 8 {
            spilled = Some(k);
            break;
        }
        small[n] = k;
    }
    let Some(ninth) = spilled else {
        return true;
    };
    match seen {
        Some(table) => table.unique_spilled(&small, ninth, iter),
        None => SEEN_HASHES.with(|cell| {
            if let Ok(mut table) = cell.try_borrow_mut() {
                table.unique_spilled(&small, ninth, iter)
            } else {
                SeenHashes::default().unique_spilled(&small, ninth, iter)
            }
        }),
    }
}

/// Whether no two of these siblings share a key. A hash collision can say false for unique
/// keys, which only sends the caller to the exact check. Runs in a single pass and allocates
/// nothing once the thread-local table has grown to the widest parent.
#[doc(hidden)] pub fn unique(shared: &[El], own: &[El], _hashes: &mut Vec<u64>) -> bool {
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

fn clean_with(el: &El, seen: &mut SeenHashes) -> bool {
    if el.memo_children().is_some_and(|m| m.duplicate_keys) {
        return false;
    }
    if checks_siblings(el) {
        let shared = shared_children(el);
        if shared.len() + el.children.len() >= 2 && !unique_with(shared, &el.children, Some(seen)) {
            return false;
        }
    }
    el.children.iter().all(|c| {
        if c.children.is_empty() {
            !c.memo_children().is_some_and(|m| m.duplicate_keys)
        } else {
            clean_with(c, seen)
        }
    })
}

/// Whether no parent in `root` has two children with one key: the per-commit check, which
/// allocates nothing and skips the subtrees of memos (checked once, when they build).
#[doc(hidden)] pub fn clean(root: &El) -> bool {
    if root.memo_children().is_some_and(|m| m.duplicate_keys) {
        return false;
    }
    if root.children.is_empty() {
        return true;
    }
    if root.children.len() == 1 && root.memo_children().is_none() {
        let only = &root.children[0];
        if only.children.is_empty() {
            return !only.memo_children().is_some_and(|m| m.duplicate_keys);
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
    fn walk(el: &El, path: &str, seen_table: &mut SeenHashes, out: &mut Vec<DuplicateKey>) {
        let shared = el.memo_children().is_some_and(|m| m.duplicate_keys);
        if checks_siblings(el) || (shared && el.cold.virtual_estimate.is_none()) {
            let mut seen: HashMap<&str, &El> = HashMap::default();
            let mut sibling_count = 0usize;
            let start = out.len();
            for child in el.all_children() {
                sibling_count += 1;
                let Some(key) = child.key.as_deref() else {
                    continue;
                };
                // Single probe per keyed sibling (`entry` instead of `get` + `insert`).
                let first = match seen.entry(key) {
                    Entry::Occupied(e) => *e.get(),
                    Entry::Vacant(e) => {
                        e.insert(child);
                        continue;
                    }
                };
                out.push(DuplicateKey {
                    key: key.to_owned(),
                    parent_path: path.to_owned(),
                    sibling_count: 0,
                    message: format!(
                        "duplicate sibling key {key:?} under {path:?}: first at {}, again at {}; give siblings unique keys",
                        first.key_location(), child.key_location(),
                    ),
                });
            }
            for dup in &mut out[start..] {
                dup.sibling_count = sibling_count;
            }
        }
        for (index, child) in el.all_children().enumerate() {
            if clean_with(child, seen_table) {
                continue;
            }
            let segment = child
                .key
                .as_deref()
                .map_or_else(|| format!("#{index}"), str::to_owned);
            walk(child, &format!("{path}/{segment}"), seen_table, out);
        }
    }
    let mut out = Vec::new();
    walk(root, path, &mut SeenHashes::default(), &mut out);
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
    fn walk(el: &mut El, seen: &mut SeenHashes) {
        let shared = el.memo_children().is_some_and(|m| m.duplicate_keys);
        let siblings =
            checks_siblings(el) && !unique_with(shared_children(el), &el.children, Some(seen));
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
        for child in &mut el.children {
            if !clean_with(child, seen) {
                walk(child, seen);
            }
        }
    }
    walk(root, &mut SeenHashes::default());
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
