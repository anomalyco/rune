//! Sibling key checks and repair. They run on the view before virtualization, so offscreen
//! siblings are checked too; a `virtualize` list's own rows are checked as it windows them.
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::hash::{Hash, Hasher};

use crate::El;
use crate::runtime::{HashMap, HashSet};

/// Environment variable that turns duplicate sibling keys into a panic when set to `"1"`,
/// `"true"`, `"yes"`, or `"on"`.
pub(crate) const STRICT_KEYS_ENV: &str = "RUNE_STRICT_KEYS";

/// Compatibility alias for [`STRICT_KEYS_ENV`], checked only when `RUNE_STRICT_KEYS` is unset.
pub(crate) const STRICT_KEYS_ALIAS_ENV: &str = "RUNE_KEYS_STRICT";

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
pub(crate) fn resolve_strict(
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

#[cfg(test)]
thread_local! {
    static FAKE_STRICT_ENV: RefCell<Option<(Option<String>, Option<String>)>> = const { RefCell::new(None) };
}

/// Overrides `RUNE_STRICT_KEYS` and `RUNE_KEYS_STRICT` on this thread until dropped so tests can
/// exercise env-var strict mode end-to-end without mutating process-global state.
#[cfg(test)]
pub(crate) struct FakeStrictEnv {
    previous: Option<(Option<String>, Option<String>)>,
}

#[cfg(test)]
impl FakeStrictEnv {
    pub(crate) fn new(strict_env: Option<&str>, alias_env: Option<&str>) -> Self {
        let next = Some((strict_env.map(str::to_owned), alias_env.map(str::to_owned)));
        let previous = FAKE_STRICT_ENV.with(|slot| slot.replace(next));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for FakeStrictEnv {
    fn drop(&mut self) {
        FAKE_STRICT_ENV.with(|slot| {
            slot.replace(self.previous.take());
        });
    }
}

fn env_strict_keys() -> bool {
    #[cfg(test)]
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
pub(crate) struct KeyDiagnostics {
    /// Opt-in tooling checks (`--tree` / `Runtime::enable_key_warnings`). `None` keeps commits
    /// free of unkeyed-shift warning collection outside debug builds.
    pub(crate) warnings: Option<Vec<String>>,
    /// Duplicate sibling keys repaired during the most recent committing pass. Remains empty
    /// (zero allocation) on clean trees.
    pub(crate) duplicate_keys: Vec<DuplicateKey>,
    /// Explicit strict-key override (`None` defers to `RUNE_STRICT_KEYS` / `RUNE_KEYS_STRICT`).
    strict: Option<bool>,
}

impl KeyDiagnostics {
    /// Throwaway non-strict state for speculative non-committing passes (such as text warmup).
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn non_strict() -> Self {
        Self {
            warnings: None,
            duplicate_keys: Vec::new(),
            strict: Some(false),
        }
    }

    #[inline]
    pub(crate) fn begin_commit(&mut self) {
        self.duplicate_keys.clear();
        if let Some(warnings) = self.warnings.as_mut() {
            warnings.clear();
        }
    }

    #[inline]
    pub(crate) fn enable_warnings(&mut self) {
        self.warnings.get_or_insert_with(Vec::new);
    }

    #[inline]
    pub(crate) fn warnings(&self) -> Option<&[String]> {
        self.warnings.as_deref()
    }

    #[inline]
    pub(crate) fn push_warning(&mut self, msg: impl FnOnce() -> String) {
        if let Some(warnings) = self.warnings.as_mut() {
            warnings.push(msg());
        }
    }

    #[inline]
    pub(crate) fn duplicate_keys(&self) -> &[DuplicateKey] {
        &self.duplicate_keys
    }

    #[inline]
    pub(crate) fn take_duplicate_keys(&mut self) -> Vec<DuplicateKey> {
        std::mem::take(&mut self.duplicate_keys)
    }

    #[inline]
    pub(crate) fn set_strict(&mut self, strict: Option<bool>) {
        self.strict = strict;
    }

    #[inline]
    pub(crate) fn is_strict(&self) -> bool {
        match self.strict {
            Some(on) => on,
            None => env_strict_keys(),
        }
    }

    #[inline]
    #[track_caller]
    pub(crate) fn record_duplicates(&mut self, duplicates: Vec<DuplicateKey>) {
        if !duplicates.is_empty() {
            self.record_duplicates_cold(duplicates);
        }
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

    pub(crate) fn rest(&mut self) {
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
struct SeenHashes {
    slots: Vec<(u32, u64)>,
    stamp: u32,
}

impl SeenHashes {
    #[inline]
    fn hash_key(key: &str) -> u64 {
        let mut h = rustc_hash::FxHasher::default();
        key.hash(&mut h);
        h.finish()
    }

    #[inline]
    fn slot_index(h: u64, mask: usize) -> usize {
        ((h ^ (h >> 32)) as usize) & mask
    }

    #[inline]
    fn begin(&mut self) -> u32 {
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
    fn insert(&mut self, stamp: u32, h: u64, count: &mut usize) -> bool {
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

thread_local! {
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
pub(crate) fn unique(shared: &[El], own: &[El], _hashes: &mut Vec<u64>) -> bool {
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
pub(crate) fn clean(root: &El) -> bool {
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
#[cfg(test)]
pub(crate) fn memo_children_have_duplicates(root: &El, children: &[El]) -> bool {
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

#[cfg(test)]
pub(crate) fn warnings(root: &El) -> Vec<String> {
    find(root, root_path(root))
        .into_iter()
        .map(|d| d.message)
        .collect()
}

/// Renames each later copy of a key `key#dup1`, `key#dup2`, ... in order, skipping names
/// already taken, so the first keeps its key. Returns each renamed index with its old key.
pub(crate) fn rename_duplicates<'a>(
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
pub(crate) fn repair(root: &mut El) -> Vec<DuplicateKey> {
    if clean(root) {
        return Vec::new();
    }
    let path = root_path(root).to_owned();
    repair_at(root, &path)
}

/// [`repair`] for a subtree whose root sits at `path`.
pub(crate) fn repair_at(root: &mut El, path: &str) -> Vec<DuplicateKey> {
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
pub(crate) fn warn_once(found: &[DuplicateKey]) {
    thread_local! { static WARNED: RefCell<HashSet<String>> = Default::default(); }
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
#[path = "key_diagnostics_tests.rs"]
mod runtime_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{col, el};

    #[test]
    fn duplicate_keys_report_both_sources_and_allow_other_parents() {
        let first = el().key("card");
        let second = el().key("card");
        let first_source = first.key_location();
        let second_source = second.key_location();
        let tree = col().key("cards").children([first, second]);
        let found = warnings(&tree);
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("\"card\""));
        assert!(found[0].contains(&first_source));
        assert!(found[0].contains(&second_source));
        #[cfg(debug_assertions)]
        assert_ne!(first_source, second_source);
        assert!(
            warnings(&col().children([
                col().key("a").child(el().key("card")),
                col().key("b").child(el().key("card")),
                el(),
                el(),
            ]))
            .is_empty()
        );
    }

    /// A memo's children are checked once, when it builds: a clean memo is skipped and left
    /// shared, and repair copies out only the memo holding the duplicate.
    #[test]
    fn memos_are_checked_when_built_and_only_a_dirty_one_is_expanded() {
        fn memo(key: &str, children: Vec<El>) -> El {
            let mut root = el().key(key);
            let duplicate_keys = memo_children_have_duplicates(&root, &children);
            let children = std::rc::Rc::new(crate::memo::Shared {
                children: children.into_boxed_slice(),
                focused_input: false,
                duplicate_keys,
                has_virtual: false,
                has_portal: false,
                has_overlay_target: false,
                reusable: false,
                has_path_bind: false,
                has_pixels: false,
                has_surface: false,
                has_retained: false,
            });
            root.cold.set_memo(crate::memo::BuiltRc::new(crate::memo::Built {
                id: 0,
                identity: None,
                reusable: false,
                has_path_bind: false,
                has_pixels: false,
                has_surface: false,
                has_portal: false,
                has_overlay_target: false,
                has_retained: false,
                retained_siblings: None,
                region: false,
                own_bytes: 0,
                closure_extra_bytes: 0,
                max_subtree_bytes: 0,
                root: el(),
                children,
            }));
            root
        }
        let clean_memo = || memo("a", vec![el().key("x"), el().key("y").child(el().key("z"))]);
        let tree = col().children([clean_memo(), memo("b", vec![el().key("x")])]);
        assert!(clean(&tree));
        let dirty = memo(
            "c",
            vec![el().key("p").children([el().key("x"), el().key("x")])],
        );
        assert!(dirty.memo_children().unwrap().duplicate_keys);
        let mut tree = col().children([clean_memo(), dirty]);
        assert!(!clean(&tree));
        let found = repair(&mut tree);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].parent_path, "#0/c/p");
        assert_eq!(found[0].sibling_count, 2);
        assert!(
            found[0].message.contains("under \"#0/c/p\""),
            "{}",
            found[0].message
        );
        assert!(
            tree.children[0].memo_children().is_some(),
            "the clean memo stays shared"
        );
        assert!(tree.children[1].memo_children().is_none());
        let keys: Vec<_> = tree.children[1].children[0]
            .children
            .iter()
            .map(|c| c.key.to_string_opt().unwrap())
            .collect();
        assert_eq!(keys, ["x", "x#dup1"]);
        assert!(clean(&tree));
        // Sibling keys past the short-list compare go through the hashes.
        let wide = |dup: bool| {
            col().children((0..40).map(|i| {
                el().key(if dup && i == 39 {
                    "k3".to_string()
                } else {
                    format!("k{i}")
                })
            }))
        };
        assert!(clean(&wide(false)));
        assert!(!clean(&wide(true)));
    }

    /// The per-commit repair of a 3,700-row tree without duplicates allocates nothing.
    #[test]
    fn repairing_a_tree_without_duplicates_allocates_nothing() {
        let row = |i: usize| {
            el().key(format!("row:{i}"))
                .children([el().key("title"), el().key("meta").child(el().key("time"))])
        };
        let mut tree = col().key("root").children([
            col().key("rows").children((0..3700).map(row)),
            el().key("footer"),
        ]);
        assert!(repair(&mut tree).is_empty());
        let before = crate::tooling::test_alloc::allocs();
        let t = crate::time::now();
        assert!(repair(&mut tree).is_empty());
        let elapsed = t.elapsed();
        assert_eq!(crate::tooling::test_alloc::allocs() - before, 0);
        eprintln!("clean 3,700-row repair: {elapsed:?}");
    }

    #[test]
    fn repair_keeps_the_first_and_renames_later_duplicates_deterministically() {
        let keys = |el: &El| {
            el.children
                .iter()
                .map(|c| c.key.to_string_opt().unwrap_or_default())
                .collect::<Vec<_>>()
        };
        let build = || {
            col().children([
                el().key("row:R-94"),
                el().key("row:R-94#dup1"),
                el(),
                el().key("row:R-94"),
                el().key("row:R-94"),
                col().key("inner").children([el().key("x"), el().key("x")]),
            ])
        };
        let mut tree = build();
        let found = repair(&mut tree);
        assert_eq!(
            found.iter().map(|d| d.key.as_str()).collect::<Vec<_>>(),
            ["row:R-94", "row:R-94", "x"]
        );
        assert_eq!(found[0].parent_path, "#0");
        assert_eq!(found[0].sibling_count, 6);
        assert_eq!(found[2].parent_path, "#0/inner");
        assert_eq!(found[2].sibling_count, 2);
        assert_eq!(
            keys(&tree),
            [
                "row:R-94",
                "row:R-94#dup1",
                "",
                "row:R-94#dup2",
                "row:R-94#dup3",
                "inner"
            ]
        );
        assert_eq!(keys(&tree.children[5]), ["x", "x#dup1"]);
        assert!(warnings(&tree).is_empty());
        let mut again = build();
        repair(&mut again);
        assert_eq!(
            keys(&again),
            keys(&tree),
            "the same tree repairs the same way every build"
        );
        let mut clean = col().children([el().key("a"), el().key("b")]);
        assert!(repair(&mut clean).is_empty());
    }
}
