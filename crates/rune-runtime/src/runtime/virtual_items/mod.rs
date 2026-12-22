//! Runtime state for [`El::virtual_items`](crate::El::virtual_items): owned in a single
//! `virtual_items` field on [`crate::runtime::commit::CommitState`].

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use crate::El;
use crate::el::ElFlags;
use crate::runtime::commit::path::{decode_key_segment, node_path};
use crate::runtime::{HashMap, HashSet, Node};

#[doc(hidden)] pub mod fill;
use fill::{Fill, FillEffect, FillEvent};

/// Cheaply cloneable shared item key backed by `Arc<str>` with `.as_str()` compatibility.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct ItemKey(Arc<str>);

impl ItemKey {
    #[inline]
    #[doc(hidden)] pub fn new(s: &str) -> Self {
        Self(Arc::from(s))
    }

    #[inline]
    #[doc(hidden)] pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for ItemKey {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for ItemKey {
    #[inline]
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ItemKey {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Pending mounted-set update carried by [`StagedWindow`].
#[derive(Clone)]
enum StagedMounted {
    /// Full mounted snapshot paired with a refreshed key list, refreshing `Arc<str>` handles.
    Replace(Vec<ItemKey>),
    /// Incremental delta against committed `mounted_set` when `desired` is unchanged.
    Delta {
        entering: Vec<ItemKey>,
        culled: Vec<ItemKey>,
    },
}

/// Pending window commit computed during `measure` or `remount`, finalized into the
/// container's committed state only when `RuntimeCore::apply` commits the pass.
#[derive(Clone)]
#[doc(hidden)] pub struct StagedWindow {
    seen_version: u64,
    desired: Option<(Vec<ItemKey>, HashSet<ItemKey>)>,
    mounted: StagedMounted,
    next_pending: Vec<ItemKey>,
    pinned_unlisted: Option<ItemKey>,
}

/// Per-container state for an `El::virtual_items` node at a tree path.
#[derive(Clone)]
#[doc(hidden)] pub struct ItemContainer {
    #[doc(hidden)] pub source: Rc<dyn crate::VirtualItems>,
    seen_version: Option<u64>,
    desired_keys: Vec<ItemKey>,
    desired_set: HashSet<ItemKey>,
    mounted_set: HashSet<ItemKey>,
    /// Entering keys still awaiting a frame budget slot, ordered lowest priority first.
    pending: Vec<ItemKey>,
    /// Reusable scratch set for entering keys during `stage_window`.
    entering_scratch: HashSet<ItemKey>,
    /// Item key currently holding keyboard focus (or containing the focused descendant).
    #[doc(hidden)] pub focused_item: Option<ItemKey>,
    /// Focused item key currently mounted solely because focus pinned it (omitted from `keys()`).
    pinned_unlisted: Option<ItemKey>,
    staged: Option<StagedWindow>,
}

/// Remount plan for one `El::virtual_items` container.
#[doc(hidden)] pub struct ItemsPlan {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub old_idx: usize,
    #[doc(hidden)] pub subtree_end: usize,
    #[doc(hidden)] pub mounted_items: HashMap<ItemKey, (usize, usize)>,
    #[doc(hidden)] pub next_mounted: Vec<ItemKey>,
    #[doc(hidden)] pub source: Rc<dyn crate::VirtualItems>,
    #[doc(hidden)] pub built_items: Vec<(usize, El)>,
}

/// All live `El::virtual_items` containers and their shared fill state machine.
#[derive(Default)]
#[doc(hidden)] pub struct VirtualItemsState {
    containers: HashMap<String, ItemContainer>,
    #[doc(hidden)] pub fill: Fill,
}

#[inline]
fn priority_key(v: f32) -> u64 {
    if v.is_finite() {
        u64::from(rune_core::sort::f32_sort_key(v))
    } else {
        u64::MAX
    }
}

fn path_is_inside_item(focused_path: &str, item_path: &str) -> bool {
    focused_path == item_path
        || focused_path
            .strip_prefix(item_path)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn dedupe_keys(
    raw: Vec<String>,
    path: &str,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) -> (Vec<ItemKey>, HashSet<ItemKey>) {
    let sibling_count = raw.len();
    let mut keys = Vec::with_capacity(sibling_count);
    let mut set = HashSet::with_capacity_and_hasher(sibling_count, Default::default());
    let mut duplicates = Vec::new();
    for key in raw {
        let shared = ItemKey::new(&key);
        if set.insert(shared.clone()) {
            keys.push(shared);
        } else {
            let message = format!(
                "duplicate virtual item key {key:?} under {path:?}; give items unique keys"
            );
            duplicates.push(crate::input::key_diagnostics::DuplicateKey {
                key,
                parent_path: path.to_owned(),
                sibling_count,
                message,
            });
        }
    }
    key_diagnostics.record_duplicates(duplicates);
    (keys, set)
}

#[doc(hidden)] pub fn build_item_el(
    source: &dyn crate::VirtualItems,
    path: &str,
    key: &str,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) -> El {
    let tag = crate::memo::virtual_row_tag(path, key);
    let mut item = crate::memo::in_virtual_row(tag, || source.build(key)).key(key.to_owned());
    item.flags.set(ElFlags::VIRTUAL_MOUNT, true);
    if crate::input::key_diagnostics::clean(&item) {
        return item;
    }
    let duplicates = crate::input::key_diagnostics::repair_at(&mut item, &[path, "/", key].concat());
    key_diagnostics.record_duplicates(duplicates);
    item
}

impl ItemContainer {
    #[doc(hidden)] pub fn new(source: Rc<dyn crate::VirtualItems>) -> Self {
        Self {
            source,
            seen_version: None,
            desired_keys: Vec::new(),
            desired_set: HashSet::default(),
            mounted_set: HashSet::default(),
            pending: Vec::new(),
            entering_scratch: HashSet::default(),
            focused_item: None,
            pinned_unlisted: None,
            staged: None,
        }
    }

    /// Resolves which currently mounted item key holds focus (or a focused descendant), if any.
    fn focused_mounted_key(
        &self,
        container_path: &str,
        focused_path: Option<&str>,
    ) -> Option<ItemKey> {
        let f = focused_path?;
        let rest = f.strip_prefix(container_path)?.strip_prefix('/')?;
        if let Some(fk) = self.focused_item.as_ref() {
            let item_path = node_path(container_path, Some(fk.as_str()), 0);
            if path_is_inside_item(f, &item_path) && self.mounted_set.contains(fk.as_str()) {
                return Some(fk.clone());
            }
        }
        let seg = rest.split('/').next().unwrap_or(rest);
        let decoded = decode_key_segment(seg)?;
        self.mounted_set.get(decoded.as_ref()).cloned()
    }

    /// True if an item was kept mounted solely because it held focus, and focus has now left it.
    fn stale_pinned(&self, container_path: &str, focused_path: Option<&str>) -> bool {
        let Some(fk) = self.pinned_unlisted.as_deref() else {
            return false;
        };
        let Some(f) = focused_path else {
            return true;
        };
        let item_path = node_path(container_path, Some(fk), 0);
        !path_is_inside_item(f, &item_path)
    }

    #[inline]
    #[doc(hidden)] pub fn version_changed(&self) -> bool {
        self.seen_version != Some(self.source.version())
    }

    #[inline]
    #[doc(hidden)] pub fn wants_window(&self, path: &str, focused_path: Option<&str>) -> bool {
        self.version_changed() || !self.pending.is_empty() || self.stale_pinned(path, focused_path)
    }

    #[inline]
    #[doc(hidden)] pub fn unfilled(&self) -> usize {
        self.pending.len()
    }

    /// Computes the next mounted window into `self.staged` without mutating committed fields,
    /// recording leaving item paths in `virtual_culled`.
    fn stage_window(
        &mut self,
        path: &str,
        force_refresh: bool,
        force_all: bool,
        focused_path: Option<&str>,
        key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
        virtual_culled: &mut HashSet<String>,
    ) -> Cow<'_, [ItemKey]> {
        let ver = self.source.version();
        let need_keys = force_refresh || self.seen_version != Some(ver);
        let (staged_desired, mut pending) = if need_keys {
            let (keys, set) = dedupe_keys(self.source.keys(), path, key_diagnostics);
            let mut entering: Vec<ItemKey> = keys
                .iter()
                .filter(|k| !self.mounted_set.contains(k.as_str()))
                .cloned()
                .collect();
            if self.source.mount_budget().is_some() && entering.len() > 1 {
                let mut scored: Vec<(u64, ItemKey)> = entering
                    .into_iter()
                    .map(|k| (priority_key(self.source.mount_priority(k.as_str())), k))
                    .collect();
                rune_core::sort::sort_by_u64_key_stable(&mut scored, |s| s.0);
                entering = scored.into_iter().map(|(_, k)| k).collect();
            }
            (Some((keys, set)), entering)
        } else {
            let pending = self
                .pending
                .iter()
                .filter(|k| {
                    self.desired_set.contains(k.as_str()) && !self.mounted_set.contains(k.as_str())
                })
                .cloned()
                .collect();
            (None, pending)
        };

        let pinned_focus = self.focused_mounted_key(path, focused_path);
        let (desired_keys, desired_set) = match &staged_desired {
            Some((keys, set)) => (keys.as_slice(), set),
            None => (self.desired_keys.as_slice(), &self.desired_set),
        };
        let pinned_unlisted = pinned_focus.filter(|fk| !desired_set.contains(fk.as_str()));

        let mut culled = Vec::new();
        for mounted_key in &self.mounted_set {
            if !desired_set.contains(mounted_key.as_str())
                && pinned_unlisted.as_deref() != Some(mounted_key.as_str())
            {
                virtual_culled.insert(node_path(path, Some(mounted_key.as_str()), 0));
                if !need_keys {
                    culled.push(mounted_key.clone());
                }
            }
        }

        let budget = if force_all {
            usize::MAX
        } else {
            self.source.mount_budget().map_or(usize::MAX, |n| n.max(1))
        };
        let take_n = pending.len().min(budget);
        let next_pending = pending.split_off(take_n);
        self.entering_scratch.clear();
        self.entering_scratch.extend(pending);

        let mut next_mounted = Vec::with_capacity(
            self.mounted_set.len()
                + self.entering_scratch.len()
                + usize::from(pinned_unlisted.is_some()),
        );
        for key in desired_keys {
            if self.mounted_set.contains(key.as_str())
                || self.entering_scratch.contains(key.as_str())
            {
                next_mounted.push(key.clone());
            }
        }
        if let Some(fk) = &pinned_unlisted {
            next_mounted.push(fk.clone());
        }

        if let Some(desired) = staged_desired {
            self.entering_scratch.clear();
            let staged = self.staged.insert(StagedWindow {
                seen_version: ver,
                desired: Some(desired),
                mounted: StagedMounted::Replace(next_mounted),
                next_pending,
                pinned_unlisted,
            });
            match &staged.mounted {
                StagedMounted::Replace(keys) => Cow::Borrowed(keys.as_slice()),
                StagedMounted::Delta { .. } => unreachable!(),
            }
        } else {
            let entering: Vec<ItemKey> = self.entering_scratch.drain().collect();
            self.staged = Some(StagedWindow {
                seen_version: ver,
                desired: None,
                mounted: StagedMounted::Delta { entering, culled },
                next_pending,
                pinned_unlisted,
            });
            Cow::Owned(next_mounted)
        }
    }

    fn commit_staged(&mut self) -> bool {
        let Some(s) = self.staged.take() else {
            return false;
        };
        self.seen_version = Some(s.seen_version);
        if let Some((keys, set)) = s.desired {
            self.desired_keys = keys;
            self.desired_set = set;
        }
        match s.mounted {
            StagedMounted::Replace(next_mounted) => {
                self.mounted_set.clear();
                self.mounted_set.extend(next_mounted);
            }
            StagedMounted::Delta { entering, culled } => {
                for key in culled {
                    self.mounted_set.remove(key.as_str());
                }
                self.mounted_set.extend(entering);
            }
        }
        self.pending = s.next_pending;
        self.pinned_unlisted = s.pinned_unlisted;
        true
    }
}

impl VirtualItemsState {
    #[inline]
    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::{shrink_map, shrink_set, shrink_vec};
        for c in self.containers.values_mut() {
            shrink_vec(&mut c.desired_keys, 16);
            shrink_set(&mut c.desired_set, 16);
            shrink_set(&mut c.mounted_set, 16);
            shrink_set(&mut c.entering_scratch, 16);
            shrink_vec(&mut c.pending, 8);
        }
        shrink_map(&mut self.containers, 16);
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.containers.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn iter(&self) -> impl Iterator<Item = (&String, &ItemContainer)> {
        self.containers.iter()
    }

    #[inline]
    #[doc(hidden)] pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.containers.keys()
    }

    /// Builds the mounted children during a full view rebuild (`Measurement::window_tree`).
    #[doc(hidden)] pub fn populate_rebuild(
        &mut self,
        path: &str,
        source: Rc<dyn crate::VirtualItems>,
        force_all: bool,
        focused_path: Option<&str>,
        key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
        virtual_culled: &mut HashSet<String>,
    ) -> Vec<El> {
        let mut force_refresh = false;
        let entry = match self.containers.get_mut(path) {
            Some(c) => {
                if !Rc::ptr_eq(&c.source, &source) {
                    c.source = source;
                    force_refresh = true;
                }
                c
            }
            None => {
                force_refresh = true;
                self.containers.entry(path.to_owned()).or_insert_with(|| ItemContainer::new(source))
            }
        };
        let source = entry.source.clone();
        let next_mounted = entry.stage_window(path, force_refresh, force_all, focused_path, key_diagnostics, virtual_culled);
        next_mounted
            .iter()
            .map(|key| build_item_el(&*source, path, key, key_diagnostics))
            .collect()
    }

    /// Mounted item keys currently live in the container at `path`.
    #[doc(hidden)] pub fn mounted_keys(&self, path: &str) -> impl Iterator<Item = &str> {
        self.containers
            .get(path)
            .into_iter()
            .flat_map(|c| c.mounted_set.iter().map(ItemKey::as_str))
    }

    /// Builds remount plans for eligible live `virtual_items` containers (used by `remount_virtuals`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn plan_remounts(
        &mut self,
        nodes: &[Node],
        path_ids: &HashMap<crate::runtime::types::NodePath, rune_motion::NodeId>,
        node_index: &crate::runtime::NodeIndex,
        focused_path: Option<&str>,
        key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
        virtual_culled: &mut HashSet<String>,
        mut include: impl FnMut(&str) -> bool,
    ) -> Vec<ItemsPlan> {
        let mut plans = Vec::with_capacity(self.containers.len());
        for (path, entry) in self.containers.iter_mut() {
            if !include(path) {
                continue;
            }
            let container_id = path_ids[path.as_str()];
            let old_idx = node_index[&container_id];
            let mut subtree_end = old_idx + 1;
            while subtree_end < nodes.len()
                && nodes[subtree_end].parent().is_some_and(|p| p >= old_idx)
            {
                subtree_end += 1;
            }
            let mut mounted_items = HashMap::default();
            let mut cur = old_idx + 1;
            while cur < subtree_end {
                debug_assert_eq!(nodes[cur].parent(), Some(old_idx));
                let mut item_end = cur + 1;
                while item_end < subtree_end
                    && nodes[item_end].parent().is_some_and(|p| p >= cur)
                {
                    item_end += 1;
                }
                if let Some(k) = nodes[cur].key.as_deref() {
                    let shared = entry
                        .mounted_set
                        .get(k)
                        .cloned()
                        .unwrap_or_else(|| ItemKey::new(k));
                    mounted_items.insert(shared, (cur, item_end));
                }
                cur = item_end;
            }

            let source = entry.source.clone();
            let next_mounted = entry
                .stage_window(path, false, false, focused_path, key_diagnostics, virtual_culled)
                .into_owned();
            plans.push(ItemsPlan {
                path: path.clone(),
                old_idx,
                subtree_end,
                mounted_items,
                next_mounted,
                source,
                built_items: Vec::new(),
            });
        }
        plans
    }

    /// Commits staged window state for all containers after `apply` succeeds, returning whether
    /// at least one container committed a staged window.
    #[doc(hidden)] pub fn commit_staged(&mut self) -> bool {
        let mut committed = false;
        for entry in self.containers.values_mut() {
            committed |= entry.commit_staged();
        }
        committed
    }

    /// Snapshots containers matching `matches` so an isolated `RetainedRegion` splice can roll
    /// back newly mounted or source-replaced `virtual_items` containers atomically on fallback.
    #[doc(hidden)] pub fn snapshot_under(
        &self,
        mut matches: impl FnMut(&str) -> bool,
    ) -> Vec<(String, ItemContainer)> {
        self.containers
            .iter()
            .filter(|(p, _)| matches(p.as_str()))
            .map(|(p, c)| (p.clone(), c.clone()))
            .collect()
    }

    /// Restores containers matching `matches` from a prior [`Self::snapshot_under`].
    #[doc(hidden)] pub fn restore_under(
        &mut self,
        mut matches: impl FnMut(&str) -> bool,
        saved: Vec<(String, ItemContainer)>,
    ) {
        self.containers.retain(|p, _| !matches(p.as_str()));
        for (p, c) in saved {
            self.containers.insert(p, c);
        }
        self.clear_staged();
    }

    /// Drops any unapplied staged window state (e.g., on retry or fallback).
    #[doc(hidden)] pub fn clear_staged(&mut self) {
        for entry in self.containers.values_mut() {
            entry.staged = None;
        }
    }

    /// Retains only containers whose path satisfies `keep`.
    #[doc(hidden)] pub fn retain_matching(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.containers.retain(|path, _| keep(path));
    }

    /// Updates each container's `focused_item` from the committed node tree and focus path.
    /// `focused_idx` is the index in `nodes` of the node at `focused_path`, if it's mounted.
    #[doc(hidden)] pub fn track_focused(&mut self, nodes: &[Node], focused_path: Option<&str>, focused_idx: Option<usize>) {
        self.track_focused_with(focused_path, focused_idx, |i| &nodes[i]);
    }

    /// [`Self::track_focused`] backed by `TreeState` slot helpers.
    #[doc(hidden)] pub fn track_focused_tree(
        &mut self,
        tree: &crate::runtime::types::TreeState,
        focused_path: Option<&str>,
        focused_idx: Option<usize>,
    ) {
        self.track_focused_with(focused_path, focused_idx, |i| tree.node(i));
    }

    fn track_focused_with<'a>(
        &mut self,
        focused_path: Option<&str>,
        focused_idx: Option<usize>,
        node_at: impl Fn(usize) -> &'a Node,
    ) {
        if self.containers.is_empty() {
            return;
        }
        for (path, entry) in self.containers.iter_mut() {
            let Some(rest) = focused_path
                .and_then(|f| f.strip_prefix(path.as_str()))
                .and_then(|r| r.strip_prefix('/'))
            else {
                entry.focused_item = None;
                continue;
            };
            if let Some(mut i) = focused_idx {
                let mut found = None;
                while let Some(p) = node_at(i).parent() {
                    if node_at(p).path == *path {
                        found = node_at(i).key.as_deref().map(|k| {
                            entry
                                .mounted_set
                                .get(k)
                                .cloned()
                                .unwrap_or_else(|| ItemKey::new(k))
                        });
                        break;
                    }
                    i = p;
                }
                entry.focused_item = found;
            } else {
                let seg = rest.split('/').next().unwrap_or(rest);
                let decoded = decode_key_segment(seg);
                entry.focused_item = decoded
                    .and_then(|k| entry.mounted_set.get(k.as_ref()).cloned());
            }
        }
    }

    /// Steps the fill state machine at the end of a frame; returns `(draw, wake_due)`.
    #[doc(hidden)] pub fn step_fill(
        &mut self,
        now: f64,
        wanted: bool,
        missing: usize,
        version_changed: bool,
    ) -> (bool, Option<f64>) {
        if !wanted {
            self.fill.step(FillEvent::Frame { now, wanted: false, missing: 0, version_changed: false });
            return (false, None);
        }
        if let Some(attempt) = self.fill.wake(now) {
            let draw = !self.fill.step(FillEvent::Due { attempt, now }).is_empty();
            return (draw, None);
        }
        let mut draw = false;
        let mut wake_due = None;
        for effect in self.fill.step(FillEvent::Frame { now, wanted, missing, version_changed }) {
            match effect {
                FillEffect::Draw => draw = true,
                FillEffect::WakeAt(due) => wake_due = Some(due),
            }
        }
        (draw, wake_due)
    }

    #[doc(hidden)] pub fn reset_fill(&mut self) {
        self.fill.step(FillEvent::Reset);
    }

    #[inline]
    #[doc(hidden)] pub fn fill_resuming(&self, now: f64) -> bool {
        self.fill.resuming(now)
    }
}
