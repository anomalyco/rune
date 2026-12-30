//! Watch-descriptor registry for [`super::LinuxWatcher`], tracking multiple path aliases per
//! `inotify` watch descriptor (for same-inode symlinks/hardlinks), recursive root repair,
//! intra-tree subtree renames, and moved-out subtree retirement.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::io;
use std::ops::Bound;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::walk::{IntoIter, WalkDir};

/// Base `inotify` mask shared by root and descendant watches.
const BASE_MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MODIFY
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_MOVE_SELF
    | libc::IN_EXCL_UNLINK;

/// Mask for automatically discovered recursive subdirectories (never follows symlinks).
const SUBDIR_MASK: u32 = BASE_MASK | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW;

/// Mask for automatically discovered recursive subdirectories when following symlinks.
const FOLLOW_SUBDIR_MASK: u32 = BASE_MASK | libc::IN_ONLYDIR;

struct WatchAlias {
    path: PathBuf,
    recursive: bool,
    generation: u64,
}

#[derive(Default)]
struct WatchInfo {
    aliases: Vec<WatchAlias>,
}

pub(super) struct WatchTable {
    roots: HashMap<PathBuf, RecursiveMode>,
    wds: HashMap<libc::c_int, WatchInfo>,
    path_to_wd: BTreeMap<PathBuf, libc::c_int>,
    next_generation: u64,
    follow_symlinks: bool,
}

impl WatchTable {
    pub(super) fn new(follow_symlinks: bool) -> Self {
        Self {
            roots: HashMap::new(),
            wds: HashMap::new(),
            path_to_wd: BTreeMap::new(),
            next_generation: 0,
            follow_symlinks,
        }
    }

    #[inline]
    pub(super) fn follow_symlinks(&self) -> bool {
        self.follow_symlinks
    }

    #[inline]
    pub(super) fn has_watch_path(&self, path: &Path) -> bool {
        self.path_to_wd.contains_key(path)
    }

    #[inline]
    pub(super) fn generation(&self) -> u64 {
        self.next_generation
    }

    pub(super) fn resolve_targets(&self, wd: libc::c_int, name: &OsStr) -> Vec<(PathBuf, bool)> {
        let Some(info) = self.wds.get(&wd) else {
            return Vec::new();
        };
        let is_empty = name.is_empty();
        info.aliases
            .iter()
            .map(|alias| {
                let full = if is_empty {
                    alias.path.clone()
                } else {
                    alias.path.join(name)
                };
                (full, alias.recursive)
            })
            .collect()
    }

    pub(super) fn add_root(
        &mut self,
        inotify_fd: RawFd,
        path: PathBuf,
        mode: RecursiveMode,
    ) -> Result<()> {
        let prev_mode = self.roots.remove(&path);
        let is_recursive = mode == RecursiveMode::Recursive;

        if let Err(err) = self.add_watch_single(inotify_fd, &path, is_recursive, true) {
            if let Some(prev) = prev_mode {
                self.roots.insert(path, prev);
            }
            return Err(err);
        }

        if is_recursive {
            if let Err(err) = self.add_recursive_children(inotify_fd, &path) {
                if let Some(prev) = prev_mode {
                    self.roots.insert(path.clone(), prev);
                }
                self.reconcile_coverage(inotify_fd, &path, true);
                return Err(err);
            }
        }

        let include_descendants = is_recursive || prev_mode == Some(RecursiveMode::Recursive);
        self.roots.insert(path.clone(), mode);
        self.reconcile_coverage(inotify_fd, &path, include_descendants);
        Ok(())
    }

    fn add_recursive_children(&mut self, inotify_fd: RawFd, root: &Path) -> Result<()> {
        self.walk_recursive_children(inotify_fd, root, true)
    }

    fn walk_recursive_children(
        &mut self,
        inotify_fd: RawFd,
        root: &Path,
        stop_on_error: bool,
    ) -> Result<()> {
        let Ok(children) = std::fs::read_dir(root) else {
            return Ok(());
        };
        let mut visited: Option<HashMap<PathBuf, Vec<VisitedEntry>>> =
            self.follow_symlinks.then(|| {
                let mut map = HashMap::new();
                if let Ok(canon) = std::fs::canonicalize(root) {
                    record_visited_entry(&mut map, canon, root.to_path_buf(), true);
                }
                map
            });
        for child in children.flatten() {
            let Ok(ft) = child.file_type() else { continue };
            let child_path = child.path();
            let is_dir = if self.follow_symlinks && ft.is_symlink() {
                std::fs::metadata(&child_path).is_ok_and(|m| m.is_dir())
            } else {
                ft.is_dir() && !ft.is_symlink()
            };
            if !is_dir {
                continue;
            }
            let mut iter = WalkDir::new(child_path)
                .follow_links(self.follow_symlinks)
                .into_iter();
            while let Some(item) = iter.next() {
                let Ok(entry) = item else { continue };
                if !entry.file_type().is_dir()
                    || (!self.follow_symlinks && entry.path_is_symlink())
                {
                    continue;
                }
                if let Err(err) =
                    self.watch_walk_dir(inotify_fd, &mut iter, visited.as_mut(), entry.path())
                    && stop_on_error
                {
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn watch_walk_dir(
        &mut self,
        inotify_fd: RawFd,
        iter: &mut IntoIter,
        visited: Option<&mut HashMap<PathBuf, Vec<VisitedEntry>>>,
        path: &Path,
    ) -> Result<bool> {
        let (action, canon) = classify_follow_dir(visited.as_deref(), path);
        let (skipped, clone_source) = match action {
            VisitAction::Descend => (false, None),
            VisitAction::AliasOnly(source) => {
                iter.skip_current_dir();
                (true, Some(source))
            }
            VisitAction::Skip => {
                iter.skip_current_dir();
                return Ok(false);
            }
        };
        match self.add_watch_single(inotify_fd, path, true, false) {
            Ok(()) => {
                if let Some(source) = clone_source {
                    self.clone_descendant_aliases(&source, path);
                } else if let (Some(seen), Some(canon)) = (visited, canon) {
                    record_visited_entry(seen, canon, path.to_path_buf(), true);
                }
                Ok(true)
            }
            Err(err) => {
                if is_ignorable_watch_error(&err, self.follow_symlinks) {
                    if !skipped {
                        iter.skip_current_dir();
                    }
                    Ok(true)
                } else {
                    if let (Some(seen), Some(canon)) = (visited, canon) {
                        record_visited_entry(seen, canon, path.to_path_buf(), true);
                    }
                    Err(err)
                }
            }
        }
    }

    pub(super) fn remove_root(&mut self, inotify_fd: RawFd, path: &Path) -> Result<()> {
        let Some(prev_mode) = self.roots.remove(path) else {
            return Err(Error::watch_not_found(path));
        };
        self.reconcile_coverage(inotify_fd, path, prev_mode == RecursiveMode::Recursive);
        Ok(())
    }

    fn add_watch_single(
        &mut self,
        inotify_fd: RawFd,
        path: &Path,
        is_recursive: bool,
        is_root: bool,
    ) -> Result<()> {
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            Error::io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains interior NUL byte",
            ))
        })?;
        let mask = if is_root {
            BASE_MASK
        } else if self.follow_symlinks {
            FOLLOW_SUBDIR_MASK
        } else {
            SUBDIR_MASK
        };
        // SAFETY: `inotify_fd` is a live inotify descriptor and `c_path` is a NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(inotify_fd, c_path.as_ptr(), mask) };
        if wd < 0 {
            return Err(Error::io(io::Error::last_os_error()));
        }

        if let Some(&old_wd) = self.path_to_wd.get(path) {
            if old_wd != wd {
                self.detach_alias(inotify_fd, old_wd, path);
            }
        }

        self.next_generation = self.next_generation.wrapping_add(1);
        let cur_gen = self.next_generation;
        let owned = path.to_path_buf();
        let info = self.wds.entry(wd).or_default();
        if let Some(existing) = info.aliases.iter_mut().find(|a| a.path == owned) {
            existing.recursive |= is_recursive;
            existing.generation = cur_gen;
        } else {
            info.aliases.push(WatchAlias {
                path: owned.clone(),
                recursive: is_recursive,
                generation: cur_gen,
            });
        }
        self.path_to_wd.insert(owned, wd);
        Ok(())
    }

    fn detach_alias(&mut self, inotify_fd: RawFd, wd: libc::c_int, path: &Path) {
        let should_remove = match self.wds.get_mut(&wd) {
            Some(info) => {
                info.aliases.retain(|a| a.path != path);
                info.aliases.is_empty()
            }
            None => false,
        };
        if self.path_to_wd.get(path) == Some(&wd) {
            self.path_to_wd.remove(path);
        }
        if should_remove {
            self.wds.remove(&wd);
            rm_watch(inotify_fd, wd);
        }
    }

    /// Registers `dir` and all non-symlink descendant directories, emitting `Create` events for
    /// entries discovered inside `dir`. Returns `true` if a non-transient error prevented full
    /// registration.
    pub(super) fn register_recursive_tree(
        &mut self,
        inotify_fd: RawFd,
        dir: &Path,
        events: &mut Vec<WatchEvent>,
    ) -> bool {
        let mut failed = false;
        let mut visited: Option<HashMap<PathBuf, Vec<VisitedEntry>>> =
            self.follow_symlinks.then(|| {
                let mut map = HashMap::new();
                for root in self.roots.keys() {
                    if self.has_watch_path(root)
                        && let Ok(canon) = std::fs::canonicalize(root)
                    {
                        let recursive = coverage(root, &self.roots) == Some(true);
                        record_visited_entry(&mut map, canon, root.clone(), recursive);
                    }
                }
                let mut ancestor = dir.parent();
                while let Some(parent) = ancestor {
                    if let Some(&wd) = self.path_to_wd.get(parent)
                        && let Ok(canon) = std::fs::canonicalize(parent)
                    {
                        let recursive = self.wds.get(&wd).is_some_and(|info| {
                            info.aliases.iter().any(|a| a.path.as_path() == parent && a.recursive)
                        });
                        record_visited_entry(&mut map, canon, parent.to_path_buf(), recursive);
                    }
                    ancestor = parent.parent();
                }
                map
            });
        let mut iter = WalkDir::new(dir)
            .follow_links(self.follow_symlinks)
            .into_iter();
        while let Some(item) = iter.next() {
            match item {
                Ok(entry) => {
                    if entry.file_type().is_dir()
                        && (self.follow_symlinks || !entry.path_is_symlink())
                    {
                        match self.watch_walk_dir(
                            inotify_fd,
                            &mut iter,
                            visited.as_mut(),
                            entry.path(),
                        ) {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(_) => failed = true,
                        }
                    }
                    if entry.depth() > 0 {
                        events.push(WatchEvent::new(EventKind::Create, vec![entry.into_path()]));
                    }
                }
                Err(err) => {
                    let is_cycle = self.follow_symlinks
                        && err.kind() == io::ErrorKind::Other
                        && err.raw_os_error().is_none();
                    if err.kind() != io::ErrorKind::NotFound && !is_cycle {
                        failed = true;
                    }
                }
            }
        }
        failed
    }

    /// Re-walks all registered recursive roots to restore missing or rebound watches after
    /// `IN_Q_OVERFLOW` or a dynamic registration failure.
    pub(super) fn repair_recursive_roots(&mut self, inotify_fd: RawFd) {
        let recursive_roots: Vec<PathBuf> = self
            .roots
            .iter()
            .filter(|&(_, &mode)| mode == RecursiveMode::Recursive)
            .map(|(path, _)| path.clone())
            .collect();
        for root in recursive_roots {
            if self.add_watch_single(inotify_fd, &root, true, true).is_err() {
                continue;
            }
            self.walk_recursive_children(inotify_fd, &root, false).ok();
        }
    }

    /// Relocates watch aliases matching `from_paths` (registered at or before `move_generation`)
    /// onto recursive `targets` after a paired directory rename, detaching non-root aliases
    /// displaced at or under `targets` and retiring the old source aliases (including aliases
    /// matching explicit entries in `self.roots`, without removing those root records) at
    /// `move_generation`.
    ///
    /// Returns recursive destination paths to register via [`Self::register_recursive_tree`] when
    /// no recursive source alias matched any `from_paths` root directly.
    pub(super) fn relocate_moved_subtree(
        &mut self,
        inotify_fd: RawFd,
        from_paths: &[PathBuf],
        targets: &[(PathBuf, bool)],
        move_generation: u64,
    ) -> Vec<PathBuf> {
        let mut seen_sources: HashSet<(libc::c_int, PathBuf)> = HashSet::new();
        let mut source_wds: Vec<(libc::c_int, PathBuf)> = Vec::new();
        let mut had_recursive_source = false;
        for (&wd, info) in &self.wds {
            for alias in &info.aliases {
                if alias.generation > move_generation {
                    continue;
                }
                for from_path in from_paths {
                    if let Ok(rel) = alias.path.strip_prefix(from_path) {
                        if alias.recursive && rel.as_os_str().is_empty() {
                            had_recursive_source = true;
                        }
                        let key = (wd, rel.to_path_buf());
                        if seen_sources.insert(key.clone()) {
                            source_wds.push(key);
                        }
                    }
                }
            }
        }

        let mut attachments: Vec<(libc::c_int, PathBuf)> = Vec::new();
        let mut preserved: HashSet<(libc::c_int, PathBuf)> = HashSet::new();
        for (to_path, is_recursive) in targets {
            if !*is_recursive {
                continue;
            }
            for (wd, rel) in &source_wds {
                let dest = if rel.as_os_str().is_empty() {
                    to_path.clone()
                } else {
                    to_path.join(rel)
                };
                if preserved.insert((*wd, dest.clone())) {
                    attachments.push((*wd, dest));
                }
            }
        }

        let mut displaced: Vec<(libc::c_int, PathBuf)> = Vec::new();
        for (&wd, info) in &self.wds {
            for alias in &info.aliases {
                if targets.iter().any(|(to_path, _)| alias.path.starts_with(to_path))
                    && !self.roots.contains_key(&alias.path)
                    && !preserved.contains(&(wd, alias.path.clone()))
                {
                    displaced.push((wd, alias.path.clone()));
                }
            }
        }
        self.detach_alias_batch(inotify_fd, displaced);

        if !attachments.is_empty() {
            self.next_generation = self.next_generation.max(move_generation).wrapping_add(1);
            let cur_gen = self.next_generation;
            for (wd, dest) in attachments {
                if let Some(&old_wd) = self.path_to_wd.get(&dest)
                    && old_wd != wd
                {
                    self.detach_alias(inotify_fd, old_wd, &dest);
                }
                let info = self.wds.entry(wd).or_default();
                if let Some(existing) = info.aliases.iter_mut().find(|a| a.path == dest) {
                    existing.recursive = true;
                    existing.generation = cur_gen;
                } else {
                    info.aliases.push(WatchAlias {
                        path: dest.clone(),
                        recursive: true,
                        generation: cur_gen,
                    });
                }
                self.path_to_wd.insert(dest, wd);
            }
        }

        for from_path in from_paths {
            self.retire_subtree_inner(inotify_fd, from_path, move_generation, true);
        }

        if had_recursive_source {
            Vec::new()
        } else {
            targets
                .iter()
                .filter_map(|(to_path, is_recursive)| is_recursive.then(|| to_path.clone()))
                .collect()
        }
    }

    /// Removes non-root watch aliases for a directory moved outside watched roots (and its
    /// descendants registered at or before `move_generation`), calling `inotify_rm_watch` when a
    /// descriptor has no remaining aliases.
    pub(super) fn retire_subtree(
        &mut self,
        inotify_fd: RawFd,
        moved_dir: &Path,
        move_generation: u64,
    ) {
        self.retire_subtree_inner(inotify_fd, moved_dir, move_generation, false);
    }

    fn retire_subtree_inner(
        &mut self,
        inotify_fd: RawFd,
        moved_dir: &Path,
        move_generation: u64,
        include_roots: bool,
    ) {
        let mut to_detach: Vec<(libc::c_int, PathBuf)> = Vec::new();
        for (&wd, info) in &self.wds {
            for alias in &info.aliases {
                if alias.path.starts_with(moved_dir)
                    && alias.generation <= move_generation
                    && (include_roots || !self.roots.contains_key(&alias.path))
                {
                    to_detach.push((wd, alias.path.clone()));
                }
            }
        }
        self.detach_alias_batch(inotify_fd, to_detach);
    }

    pub(super) fn remove_ignored(&mut self, wd: libc::c_int) {
        if let Some(info) = self.wds.remove(&wd) {
            for alias in info.aliases {
                if self.path_to_wd.get(&alias.path) == Some(&wd) {
                    self.path_to_wd.remove(&alias.path);
                }
            }
        }
    }

    fn detach_alias_batch(&mut self, inotify_fd: RawFd, to_detach: Vec<(libc::c_int, PathBuf)>) {
        if to_detach.is_empty() {
            return;
        }
        if self.follow_symlinks {
            self.reparent_surviving_descendants(&to_detach);
        }
        for (wd, path) in to_detach {
            self.detach_alias(inotify_fd, wd, &path);
        }
    }

    fn reparent_surviving_descendants(&mut self, to_detach: &[(libc::c_int, PathBuf)]) {
        let detaching: HashSet<(libc::c_int, &Path)> = to_detach
            .iter()
            .map(|(wd, path)| (*wd, path.as_path()))
            .collect();
        let mut replacements: Vec<(&Path, PathBuf)> = Vec::new();
        for (wd, from_path) in to_detach {
            let wd = *wd;
            let Some(info) = self.wds.get(&wd) else {
                continue;
            };
            let survivor = info
                .aliases
                .iter()
                .filter(|alias| {
                    alias.recursive
                        && !detaching.contains(&(wd, alias.path.as_path()))
                        && !alias.path.starts_with(from_path)
                        && !from_path.starts_with(&alias.path)
                })
                .min_by(|a, b| a.path.cmp(&b.path));
            if let Some(survivor) = survivor {
                replacements.push((from_path.as_path(), survivor.path.clone()));
            }
        }
        if replacements.is_empty() {
            return;
        }

        let mut reattach: Vec<(libc::c_int, PathBuf)> = Vec::new();
        for (wd, path) in to_detach {
            let wd = *wd;
            let Some(info) = self.wds.get(&wd) else {
                continue;
            };
            let was_recursive = info.aliases.iter().any(|a| a.path == *path && a.recursive);
            if !was_recursive
                || info
                    .aliases
                    .iter()
                    .any(|a| a.recursive && !detaching.contains(&(wd, a.path.as_path())))
            {
                continue;
            }
            let best = replacements
                .iter()
                .filter_map(|(from, survivor)| {
                    let rel = path.strip_prefix(from).ok()?;
                    (!rel.as_os_str().is_empty())
                        .then_some((from.as_os_str().len(), survivor, rel))
                })
                .max_by_key(|(len, _, _)| *len);
            if let Some((_, survivor, rel)) = best {
                let dest = survivor.join(rel);
                if self.path_to_wd.get(&dest).is_none_or(|&existing| existing == wd)
                    && !detaching.contains(&(wd, dest.as_path()))
                {
                    reattach.push((wd, dest));
                }
            }
        }
        self.attach_recursive_aliases(reattach);
    }

    fn clone_descendant_aliases(&mut self, source: &Path, dest_root: &Path) {
        let mut to_attach: Vec<(libc::c_int, PathBuf)> = Vec::new();
        for (&wd, info) in &self.wds {
            for alias in &info.aliases {
                if !alias.recursive {
                    continue;
                }
                let Ok(rel) = alias.path.strip_prefix(source) else {
                    continue;
                };
                if rel.as_os_str().is_empty() {
                    continue;
                }
                let dest = dest_root.join(rel);
                if self.path_to_wd.get(&dest).is_some_and(|&existing| existing != wd)
                    || info
                        .aliases
                        .iter()
                        .any(|a| dest.starts_with(&a.path) && (a.path != dest || a.recursive))
                {
                    continue;
                }
                to_attach.push((wd, dest));
            }
        }
        self.attach_recursive_aliases(to_attach);
    }

    fn attach_recursive_aliases(&mut self, to_attach: Vec<(libc::c_int, PathBuf)>) {
        if to_attach.is_empty() {
            return;
        }
        self.next_generation = self.next_generation.wrapping_add(1);
        let cur_gen = self.next_generation;
        for (wd, dest) in to_attach {
            if self.path_to_wd.get(&dest).is_some_and(|&existing| existing != wd) {
                continue;
            }
            let info = self.wds.entry(wd).or_default();
            if let Some(existing) = info.aliases.iter_mut().find(|a| a.path == dest) {
                existing.recursive = true;
                existing.generation = cur_gen;
            } else {
                info.aliases.push(WatchAlias {
                    path: dest.clone(),
                    recursive: true,
                    generation: cur_gen,
                });
            }
            self.path_to_wd.insert(dest, wd);
        }
    }

    fn reconcile_coverage(&mut self, inotify_fd: RawFd, root: &Path, include_descendants: bool) {
        let mut to_detach = Vec::new();
        if include_descendants {
            // `Path::cmp` orders by `components()`, so `root`'s subtree is one contiguous range.
            for (path, &wd) in self
                .path_to_wd
                .range::<Path, _>((Bound::Included(root), Bound::Unbounded))
                .take_while(|(path, _)| path.starts_with(root))
            {
                apply_coverage(path, wd, &self.roots, &mut self.wds, &mut to_detach);
            }
        } else if let Some(&wd) = self.path_to_wd.get(root) {
            apply_coverage(root, wd, &self.roots, &mut self.wds, &mut to_detach);
        }
        self.detach_alias_batch(inotify_fd, to_detach);
    }
}

enum VisitAction {
    Descend,
    AliasOnly(PathBuf),
    Skip,
}

struct VisitedEntry {
    path: PathBuf,
    recursive: bool,
}

fn classify_follow_dir(
    visited: Option<&HashMap<PathBuf, Vec<VisitedEntry>>>,
    path: &Path,
) -> (VisitAction, Option<PathBuf>) {
    let Some(seen) = visited else {
        return (VisitAction::Descend, None);
    };
    let Ok(canon) = std::fs::canonicalize(path) else {
        return (VisitAction::Skip, None);
    };
    let Some(existing) = seen.get(&canon) else {
        return (VisitAction::Descend, Some(canon));
    };
    if existing
        .iter()
        .any(|e| path.starts_with(&e.path) && (path != e.path.as_path() || e.recursive))
    {
        return (VisitAction::Skip, None);
    }
    if let Some(source) = existing
        .iter()
        .filter(|e| e.recursive)
        .min_by(|a, b| a.path.cmp(&b.path))
    {
        return (VisitAction::AliasOnly(source.path.clone()), None);
    }
    (VisitAction::Descend, Some(canon))
}

fn record_visited_entry(
    map: &mut HashMap<PathBuf, Vec<VisitedEntry>>,
    canon: PathBuf,
    path: PathBuf,
    recursive: bool,
) {
    let entries = map.entry(canon).or_default();
    if let Some(existing) = entries.iter_mut().find(|e| e.path == path) {
        existing.recursive |= recursive;
    } else {
        entries.push(VisitedEntry { path, recursive });
    }
}

fn rm_watch(inotify_fd: RawFd, wd: libc::c_int) {
    // SAFETY: `inotify_fd` is a valid inotify descriptor; `EINVAL` when the kernel already removed
    // `wd` is benign.
    let rc = unsafe { libc::inotify_rm_watch(inotify_fd, wd) };
    _ = rc;
}

fn apply_coverage(
    path: &Path,
    wd: libc::c_int,
    roots: &HashMap<PathBuf, RecursiveMode>,
    wds: &mut HashMap<libc::c_int, WatchInfo>,
    to_detach: &mut Vec<(libc::c_int, PathBuf)>,
) {
    let Some(info) = wds.get_mut(&wd) else { return };
    match coverage(path, roots) {
        Some(recursive) => {
            if let Some(alias) = info.aliases.iter_mut().find(|a| a.path == path) {
                alias.recursive = recursive;
            }
        }
        None if info.aliases.iter().any(|a| a.path == path) => {
            to_detach.push((wd, path.to_path_buf()));
        }
        None => {}
    }
}

fn coverage(path: &Path, roots: &HashMap<PathBuf, RecursiveMode>) -> Option<bool> {
    let mut covered = false;
    let mut ancestors = path.ancestors();
    if let Some(exact) = ancestors.next()
        && let Some(&mode) = roots.get(exact)
    {
        if mode == RecursiveMode::Recursive {
            return Some(true);
        }
        covered = true;
    }
    if ancestors.any(|ancestor| roots.get(ancestor) == Some(&RecursiveMode::Recursive))
        || (path.has_root() && roots.get(Path::new("")) == Some(&RecursiveMode::Recursive))
    {
        return Some(true);
    }
    covered.then_some(false)
}

fn is_ignorable_watch_error(err: &Error, follow_symlinks: bool) -> bool {
    let Some(io_err) = err.io_error() else {
        return false;
    };
    matches!(
        io_err.raw_os_error(),
        Some(code)
            if code == libc::ENOENT
                || code == libc::ENOTDIR
                || (follow_symlinks && code == libc::ELOOP)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_alias(
        table: &mut WatchTable,
        wd: libc::c_int,
        path: &str,
        recursive: bool,
        generation: u64,
    ) {
        let owned = PathBuf::from(path);
        table.wds.entry(wd).or_default().aliases.push(WatchAlias {
            path: owned.clone(),
            recursive,
            generation,
        });
        table.path_to_wd.insert(owned, wd);
    }

    #[test]
    fn relocate_moved_subtree_detaches_displaced_preserves_newer_and_handles_aliases() {
        let mut table = WatchTable::new(false);
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r/pinned"), RecursiveMode::NonRecursive);
        insert_alias(&mut table, 1, "/r/src", true, 1);
        insert_alias(&mut table, 2, "/r/src/child", true, 2);
        insert_alias(&mut table, 3, "/r/dst", true, 3);
        insert_alias(&mut table, 4, "/r/dst/stale", true, 4);
        insert_alias(&mut table, 5, "/r/src/recreated", true, 10);
        table.next_generation = 10;

        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/r/src")],
            &[(PathBuf::from("/r/dst"), true)],
            4,
        );
        assert!(to_register.is_empty());
        assert!(!table.has_watch_path(Path::new("/r/src")));
        assert!(!table.has_watch_path(Path::new("/r/src/child")));
        assert!(!table.has_watch_path(Path::new("/r/dst/stale")));
        assert!(!table.wds.contains_key(&3));
        assert!(!table.wds.contains_key(&4));
        assert_eq!(table.resolve_targets(1, OsStr::new("f")), vec![(PathBuf::from("/r/dst/f"), true)]);
        assert_eq!(
            table.resolve_targets(2, OsStr::new("g")),
            vec![(PathBuf::from("/r/dst/child/g"), true)]
        );
        assert!(table.wds[&1].aliases.iter().all(|a| a.generation > 4));
        assert!(table.wds[&2].aliases.iter().all(|a| a.generation > 4));
        // A newer-generation watch at the old path is neither moved nor retired.
        assert_eq!(table.path_to_wd.get(Path::new("/r/src/recreated")), Some(&5));
        assert!(!table.has_watch_path(Path::new("/r/dst/recreated")));

        // Self-rename preserves the existing descriptor instead of detaching its only alias.
        let move_gen = table.generation();
        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/r/dst")],
            &[(PathBuf::from("/r/dst"), true)],
            move_gen,
        );
        assert!(to_register.is_empty());
        assert_eq!(table.path_to_wd.get(Path::new("/r/dst")), Some(&1));
        assert!(table.wds[&1].aliases.iter().all(|a| a.generation > move_gen));

        // Moving into a non-recursive target retires the source and leaves an explicit root intact.
        insert_alias(&mut table, 6, "/r/pinned", false, 20);
        insert_alias(&mut table, 7, "/r/moving", true, 21);
        table.next_generation = 21;
        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/r/moving")],
            &[(PathBuf::from("/r/pinned"), false)],
            21,
        );
        assert!(to_register.is_empty());
        assert!(!table.wds.contains_key(&7));
        assert_eq!(table.path_to_wd.get(Path::new("/r/pinned")), Some(&6));

        // Multi-alias move updates one watch descriptor across all recursive destination aliases.
        insert_alias(&mut table, 8, "/a/s", true, 22);
        insert_alias(&mut table, 8, "/b/s", true, 22);
        table.next_generation = 22;
        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/a/s"), PathBuf::from("/b/s")],
            &[(PathBuf::from("/a/t"), true), (PathBuf::from("/b/t"), true)],
            22,
        );
        assert!(to_register.is_empty());
        assert!(!table.has_watch_path(Path::new("/a/s")));
        assert!(!table.has_watch_path(Path::new("/b/s")));
        assert_eq!(table.path_to_wd.get(Path::new("/a/t")), Some(&8));
        assert_eq!(table.path_to_wd.get(Path::new("/b/t")), Some(&8));

        // An unwatched source returns only recursive destination paths for tree registration.
        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/unwatched/dir")],
            &[
                (PathBuf::from("/r/new_rec"), true),
                (PathBuf::from("/r/new_flat"), false),
            ],
            23,
        );
        assert_eq!(to_register, vec![PathBuf::from("/r/new_rec")]);
    }

    #[test]
    fn relocate_moved_subtree_requests_registration_without_recursive_source_root() {
        let mut table = WatchTable::new(false);
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/flat/src"), RecursiveMode::NonRecursive);
        insert_alias(&mut table, 1, "/flat/src", false, 1);
        table.next_generation = 1;

        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/flat/src")],
            &[(PathBuf::from("/r/dst"), true), (PathBuf::from("/flat/dst"), false)],
            1,
        );
        assert_eq!(to_register, vec![PathBuf::from("/r/dst")]);
        assert!(!table.has_watch_path(Path::new("/flat/src")));
        assert_eq!(
            table.resolve_targets(1, OsStr::new("f")),
            vec![(PathBuf::from("/r/dst/f"), true)]
        );
        assert_eq!(table.roots.get(Path::new("/flat/src")), Some(&RecursiveMode::NonRecursive));

        // Watching only a recursive descendant (not the moved root itself) still needs a walk.
        insert_alias(&mut table, 2, "/flat/partial/child", true, 5);
        table.next_generation = 5;
        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/flat/partial")],
            &[(PathBuf::from("/r/partial_dst"), true)],
            5,
        );
        assert_eq!(to_register, vec![PathBuf::from("/r/partial_dst")]);
        assert!(!table.has_watch_path(Path::new("/flat/partial/child")));
        assert_eq!(
            table.resolve_targets(2, OsStr::new("g")),
            vec![(PathBuf::from("/r/partial_dst/child/g"), true)]
        );
    }

    #[test]
    fn relocate_moved_subtree_detaches_explicit_root_source_aliases() {
        let mut table = WatchTable::new(false);
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r/src"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r/src/sub"), RecursiveMode::NonRecursive);
        insert_alias(&mut table, 1, "/r/src", true, 1);
        insert_alias(&mut table, 2, "/r/src/sub", true, 1);
        table.next_generation = 1;

        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/r/src")],
            &[(PathBuf::from("/r/dst"), true)],
            1,
        );
        assert!(to_register.is_empty());
        assert!(!table.has_watch_path(Path::new("/r/src")));
        assert!(!table.has_watch_path(Path::new("/r/src/sub")));
        assert_eq!(
            table.resolve_targets(1, OsStr::new("f")),
            vec![(PathBuf::from("/r/dst/f"), true)]
        );
        assert_eq!(
            table.resolve_targets(2, OsStr::new("g")),
            vec![(PathBuf::from("/r/dst/sub/g"), true)]
        );
        assert_eq!(table.roots.get(Path::new("/r/src")), Some(&RecursiveMode::Recursive));
        assert_eq!(table.roots.get(Path::new("/r/src/sub")), Some(&RecursiveMode::NonRecursive));

        // Self-rename of an explicit root bumps its generation and keeps its alias attached.
        table.roots.insert(PathBuf::from("/r/dst"), RecursiveMode::Recursive);
        let move_gen = table.generation();
        let to_register = table.relocate_moved_subtree(
            -1,
            &[PathBuf::from("/r/dst")],
            &[(PathBuf::from("/r/dst"), true)],
            move_gen,
        );
        assert!(to_register.is_empty());
        assert_eq!(table.path_to_wd.get(Path::new("/r/dst")), Some(&1));

        // Unmatched retire_subtree continues to leave explicit roots attached.
        let retire_gen = table.generation();
        table.retire_subtree(-1, Path::new("/r/dst"), retire_gen);
        assert_eq!(table.path_to_wd.get(Path::new("/r/dst")), Some(&1));
    }

    #[test]
    fn dual_symlink_aliases_keep_wd_and_descendants_until_last_alias_removed() {
        let mut table = WatchTable::new(true);
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::Recursive);
        insert_alias(&mut table, 1, "/r", true, 1);
        insert_alias(&mut table, 2, "/r/link_a", true, 2);
        insert_alias(&mut table, 2, "/r/link_b", true, 3);
        insert_alias(&mut table, 3, "/r/link_a/nested", true, 4);
        table.next_generation = 4;

        // Removing the first alias keeps the shared wd alive and reparents its descendant watch.
        let gen1 = table.generation();
        table.retire_subtree(-1, Path::new("/r/link_a"), gen1);
        assert!(!table.has_watch_path(Path::new("/r/link_a")));
        assert!(!table.has_watch_path(Path::new("/r/link_a/nested")));
        assert_eq!(table.path_to_wd.get(Path::new("/r/link_b")), Some(&2));
        assert_eq!(table.path_to_wd.get(Path::new("/r/link_b/nested")), Some(&3));
        assert_eq!(
            table.resolve_targets(2, OsStr::new("a.txt")),
            vec![(PathBuf::from("/r/link_b/a.txt"), true)]
        );
        assert_eq!(
            table.resolve_targets(3, OsStr::new("b.txt")),
            vec![(PathBuf::from("/r/link_b/nested/b.txt"), true)]
        );

        // Removing the second (last) alias drops both watch descriptors.
        let gen2 = table.generation();
        table.retire_subtree(-1, Path::new("/r/link_b"), gen2);
        assert!(!table.wds.contains_key(&2));
        assert!(!table.wds.contains_key(&3));
        assert!(!table.has_watch_path(Path::new("/r/link_b")));
        assert!(!table.has_watch_path(Path::new("/r/link_b/nested")));
        assert!(table.wds.contains_key(&1));

        // A surviving non-recursive alias keeps its own wd without reparenting descendants.
        insert_alias(&mut table, 4, "/r/link_rec", true, 10);
        insert_alias(&mut table, 4, "/flat", false, 11);
        insert_alias(&mut table, 5, "/r/link_rec/nested", true, 12);
        table.next_generation = 12;
        table.retire_subtree(-1, Path::new("/r/link_rec"), 12);
        assert_eq!(table.path_to_wd.get(Path::new("/flat")), Some(&4));
        assert!(!table.wds.contains_key(&5));
        assert!(!table.has_watch_path(Path::new("/flat/nested")));

        // A surviving non-recursive alias on a descendant wd must not block reparenting onto a
        // surviving recursive sibling alias.
        table.roots.insert(PathBuf::from("/flat_nested"), RecursiveMode::NonRecursive);
        insert_alias(&mut table, 8, "/r/s1", true, 15);
        insert_alias(&mut table, 8, "/r/s2", true, 16);
        insert_alias(&mut table, 9, "/r/s1/nested", true, 17);
        insert_alias(&mut table, 9, "/flat_nested", false, 18);
        table.next_generation = 18;
        table.retire_subtree(-1, Path::new("/r/s1"), 18);
        assert_eq!(table.path_to_wd.get(Path::new("/r/s2/nested")), Some(&9));
        assert_eq!(table.path_to_wd.get(Path::new("/flat_nested")), Some(&9));
        assert!(table.resolve_targets(9, OsStr::new("f")).contains(&(PathBuf::from("/r/s2/nested/f"), true)));

        // Cross-root unwatch reparents descendants onto a surviving recursive root's alias.
        table.roots.insert(PathBuf::from("/r1"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r2"), RecursiveMode::Recursive);
        insert_alias(&mut table, 6, "/r1/link_a", true, 20);
        insert_alias(&mut table, 6, "/r2/link_b", true, 21);
        insert_alias(&mut table, 7, "/r1/link_a/deep", true, 22);
        table.next_generation = 22;
        table.remove_root(-1, Path::new("/r1")).expect("remove /r1");
        assert_eq!(table.path_to_wd.get(Path::new("/r2/link_b")), Some(&6));
        assert_eq!(table.path_to_wd.get(Path::new("/r2/link_b/deep")), Some(&7));

        // Cloning descendant aliases attaches nested paths while skipping ancestor cycles.
        insert_alias(&mut table, 10, "/r1", true, 30);
        insert_alias(&mut table, 10, "/r2/to_r1", true, 31);
        insert_alias(&mut table, 11, "/r1/sub", true, 32);
        insert_alias(&mut table, 12, "/r2", true, 33);
        insert_alias(&mut table, 12, "/r1/to_r2", true, 34);
        table.clone_descendant_aliases(Path::new("/r1"), Path::new("/r2/to_r1"));
        assert_eq!(table.path_to_wd.get(Path::new("/r2/to_r1/sub")), Some(&11));
        assert!(!table.has_watch_path(Path::new("/r2/to_r1/to_r2")));
    }

    #[test]
    fn classify_follow_dir_tracks_sibling_aliases_and_skips_ancestor_cycles() {
        use std::os::unix::fs::symlink;

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        let base = std::env::temp_dir().join(format!(
            "rune-fs-watch-table-aliases-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&base).ok();
        let _cleanup = Cleanup(base.clone());

        let root = base.join("root");
        let shared = base.join("shared");
        let nested = shared.join("nested");
        let link_a = root.join("link_a");
        let link_b = root.join("link_b");
        let flat = base.join("flat");
        std::fs::create_dir_all(&root).expect("mkdir root");
        std::fs::create_dir_all(&nested).expect("mkdir nested");
        symlink(&shared, &link_a).expect("symlink link_a");
        symlink(&shared, &link_b).expect("symlink link_b");
        symlink(&shared, &flat).expect("symlink flat");
        symlink(&root, shared.join("cycle")).expect("symlink cycle");
        symlink(&shared, shared.join("self")).expect("symlink self");

        let mut visited: HashMap<PathBuf, Vec<VisitedEntry>> = HashMap::new();
        record_visited_entry(&mut visited, std::fs::canonicalize(&root).expect("canon root"), root.clone(), true);
        record_visited_entry(&mut visited, std::fs::canonicalize(&flat).expect("canon flat"), flat.clone(), false);

        // A non-recursive entry for the same target must not suppress descending into a recursive alias.
        let (action, canon) = classify_follow_dir(Some(&visited), &link_a);
        assert!(matches!(action, VisitAction::Descend));
        record_visited_entry(&mut visited, canon.expect("canon shared"), link_a.clone(), true);

        // Once a recursive alias is recorded, a second sibling alias clones from the recursive one.
        let (action, canon) = classify_follow_dir(Some(&visited), &link_b);
        assert!(matches!(action, VisitAction::AliasOnly(ref src) if src == &link_a));
        assert!(canon.is_none());

        // Upgrading a non-recursive path itself still descends.
        let mut flat_only: HashMap<PathBuf, Vec<VisitedEntry>> = HashMap::new();
        record_visited_entry(&mut flat_only, std::fs::canonicalize(&flat).expect("canon flat"), flat.clone(), false);
        assert!(matches!(classify_follow_dir(Some(&flat_only), &flat).0, VisitAction::Descend));

        let (action, _) = classify_follow_dir(Some(&visited), &link_a.join("cycle"));
        assert!(matches!(action, VisitAction::Skip));

        let (action, _) = classify_follow_dir(Some(&visited), &link_a.join("self"));
        assert!(matches!(action, VisitAction::Skip));

        let (action, canon) = classify_follow_dir(Some(&visited), &link_a.join("nested"));
        assert!(matches!(action, VisitAction::Descend));
        assert!(canon.is_some());
    }

    fn alias_recursive(table: &WatchTable, path: &str) -> Option<bool> {
        let p = Path::new(path);
        let &wd = table.path_to_wd.get(p)?;
        table
            .wds
            .get(&wd)?
            .aliases
            .iter()
            .find(|a| a.path == p)
            .map(|a| a.recursive)
    }

    fn reference_coverage(path: &Path, roots: &HashMap<PathBuf, RecursiveMode>) -> Option<bool> {
        let mut covered = false;
        let mut recursive = false;
        for (root, &mode) in roots {
            if path == root {
                covered = true;
                if mode == RecursiveMode::Recursive {
                    recursive = true;
                }
            } else if mode == RecursiveMode::Recursive && path.starts_with(root) {
                covered = true;
                recursive = true;
            }
        }
        covered.then_some(recursive)
    }

    #[test]
    fn coverage_matches_reference_for_nested_and_edge_paths() {
        let queries = [
            "",
            "/",
            "/a",
            "/a/",
            "/a/b",
            "/a/b/",
            "/a//b",
            "/a/./b",
            "/a/b/c",
            "/a/b-2",
            "/a/b.2",
            "/a/b0",
            "/a/../b",
            "/a/../b/c",
            "/flat",
            "/flat/sub",
            "/flat/sub/deep",
            ".",
            "./a",
            "./a/b",
            "a",
            "a/b",
            "..",
            "../a",
        ];

        let mut cases: Vec<HashMap<PathBuf, RecursiveMode>> = vec![HashMap::new()];

        let mut mixed = HashMap::new();
        mixed.insert(PathBuf::from("/a"), RecursiveMode::Recursive);
        mixed.insert(PathBuf::from("/a/b"), RecursiveMode::NonRecursive);
        mixed.insert(PathBuf::from("/flat"), RecursiveMode::NonRecursive);
        mixed.insert(PathBuf::from("/flat/sub"), RecursiveMode::Recursive);
        mixed.insert(PathBuf::from("."), RecursiveMode::Recursive);
        mixed.insert(PathBuf::from("a"), RecursiveMode::NonRecursive);
        mixed.insert(PathBuf::from("/a/.."), RecursiveMode::NonRecursive);
        cases.push(mixed);

        let mut root_rec = HashMap::new();
        root_rec.insert(PathBuf::from("/"), RecursiveMode::Recursive);
        root_rec.insert(PathBuf::from("/a"), RecursiveMode::NonRecursive);
        cases.push(root_rec);

        let mut empty_rec = HashMap::new();
        empty_rec.insert(PathBuf::from(""), RecursiveMode::Recursive);
        cases.push(empty_rec);

        let mut empty_flat = HashMap::new();
        empty_flat.insert(PathBuf::from(""), RecursiveMode::NonRecursive);
        cases.push(empty_flat);

        for (idx, roots) in cases.iter().enumerate() {
            for query in queries {
                let p = Path::new(query);
                assert_eq!(
                    coverage(p, roots),
                    reference_coverage(p, roots),
                    "case {idx}, query {query:?}"
                );
            }
        }
    }

    #[test]
    fn reconcile_coverage_handles_overlapping_nested_and_prefix_siblings() {
        let mut table = WatchTable::new(false);
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r/keep_rec"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r/keep_flat"), RecursiveMode::NonRecursive);
        // Siblings whose raw bytes sort before or after "/r/" must not be swept into "/r"'s range.
        table.roots.insert(PathBuf::from("/r-sib"), RecursiveMode::Recursive);
        table.roots.insert(PathBuf::from("/r.sib"), RecursiveMode::NonRecursive);
        table.roots.insert(PathBuf::from("/r0"), RecursiveMode::NonRecursive);

        insert_alias(&mut table, 1, "/r", true, 1);
        insert_alias(&mut table, 2, "/r/drop", true, 2);
        insert_alias(&mut table, 3, "/r/keep_rec", true, 3);
        insert_alias(&mut table, 4, "/r/keep_rec/deep", true, 4);
        insert_alias(&mut table, 5, "/r/keep_flat", false, 5);
        insert_alias(&mut table, 6, "/r/keep_flat/drop", true, 6);
        insert_alias(&mut table, 7, "/r-sib", true, 7);
        insert_alias(&mut table, 8, "/r-sib/child", true, 8);
        insert_alias(&mut table, 9, "/r.sib", false, 9);
        insert_alias(&mut table, 10, "/r0", false, 10);

        // A non-recursive root registered under a recursive ancestor stays recursive.
        table.reconcile_coverage(-1, Path::new("/r/keep_flat"), false);
        assert_eq!(alias_recursive(&table, "/r/keep_flat"), Some(true));

        // Downgrading /r to non-recursive prunes uncovered descendants and demotes /r and
        // /r/keep_flat while keeping /r/keep_rec's subtree and all prefix siblings intact.
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::NonRecursive);
        table.reconcile_coverage(-1, Path::new("/r"), true);
        assert_eq!(alias_recursive(&table, "/r"), Some(false));
        assert_eq!(alias_recursive(&table, "/r/drop"), None);
        assert_eq!(alias_recursive(&table, "/r/keep_flat"), Some(false));
        assert_eq!(alias_recursive(&table, "/r/keep_flat/drop"), None);
        assert_eq!(alias_recursive(&table, "/r/keep_rec"), Some(true));
        assert_eq!(alias_recursive(&table, "/r/keep_rec/deep"), Some(true));
        assert_eq!(alias_recursive(&table, "/r-sib"), Some(true));
        assert_eq!(alias_recursive(&table, "/r-sib/child"), Some(true));
        assert_eq!(alias_recursive(&table, "/r.sib"), Some(false));
        assert_eq!(alias_recursive(&table, "/r0"), Some(false));

        // Upgrading /r back to recursive promotes existing nested non-recursive aliases.
        table.roots.insert(PathBuf::from("/r"), RecursiveMode::Recursive);
        table.reconcile_coverage(-1, Path::new("/r"), true);
        assert_eq!(alias_recursive(&table, "/r"), Some(true));
        assert_eq!(alias_recursive(&table, "/r/keep_flat"), Some(true));

        // Removing a non-recursive child root under a recursive ancestor keeps its alias active.
        table.remove_root(-1, Path::new("/r/keep_flat")).expect("remove /r/keep_flat");
        assert_eq!(alias_recursive(&table, "/r/keep_flat"), Some(true));

        // Removing recursive /r drops /r and /r/keep_flat while preserving /r/keep_rec and siblings.
        table.remove_root(-1, Path::new("/r")).expect("remove /r");
        assert_eq!(alias_recursive(&table, "/r"), None);
        assert_eq!(alias_recursive(&table, "/r/keep_flat"), None);
        assert_eq!(alias_recursive(&table, "/r/keep_rec"), Some(true));
        assert_eq!(alias_recursive(&table, "/r/keep_rec/deep"), Some(true));
        assert_eq!(alias_recursive(&table, "/r-sib"), Some(true));
        assert_eq!(alias_recursive(&table, "/r-sib/child"), Some(true));
        assert_eq!(alias_recursive(&table, "/r.sib"), Some(false));
        assert_eq!(alias_recursive(&table, "/r0"), Some(false));

        // Removing a non-recursive parent leaves a nested recursive root untouched.
        table.roots.insert(PathBuf::from("/flat"), RecursiveMode::NonRecursive);
        table.roots.insert(PathBuf::from("/flat/sub"), RecursiveMode::Recursive);
        insert_alias(&mut table, 11, "/flat", false, 11);
        insert_alias(&mut table, 12, "/flat/sub", true, 12);
        insert_alias(&mut table, 13, "/flat/sub/deep", true, 13);
        table.remove_root(-1, Path::new("/flat")).expect("remove /flat");
        assert_eq!(alias_recursive(&table, "/flat"), None);
        assert_eq!(alias_recursive(&table, "/flat/sub"), Some(true));
        assert_eq!(alias_recursive(&table, "/flat/sub/deep"), Some(true));

        assert!(matches!(
            table.remove_root(-1, Path::new("/missing")),
            Err(Error::WatchNotFound(_))
        ));
    }

    #[test]
    fn reconcile_coverage_handles_many_separate_roots() {
        const COUNT: usize = 2_000;
        let mut table = WatchTable::new(false);
        let paths: Vec<PathBuf> = (0..COUNT)
            .map(|i| PathBuf::from(format!("/roots/dir_{i:04}")))
            .collect();

        for (i, path) in paths.iter().enumerate() {
            let is_rec = i % 2 == 0;
            let mode = if is_rec {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            table.roots.insert(path.clone(), mode);
            insert_alias(&mut table, (i + 1) as libc::c_int, path.to_str().unwrap(), is_rec, i as u64);
            table.reconcile_coverage(-1, path, is_rec);
        }
        assert_eq!(table.path_to_wd.len(), COUNT);
        for (i, path) in paths.iter().enumerate() {
            assert_eq!(alias_recursive(&table, path.to_str().unwrap()), Some(i % 2 == 0));
        }

        for path in &paths {
            table.remove_root(-1, path).expect("remove root");
        }
        assert!(table.roots.is_empty());
        assert!(table.wds.is_empty());
        assert!(table.path_to_wd.is_empty());
    }

    #[test]
    fn add_root_and_remove_root_mode_transitions_and_error_rollback() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        // SAFETY: `inotify_init1` takes only flags and returns a new descriptor or `-1`.
        let raw_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(raw_fd >= 0, "inotify_init1 failed: {}", io::Error::last_os_error());
        // SAFETY: `raw_fd` is a newly created, exclusively owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let base = std::env::temp_dir().join(format!(
            "rune-fs-watch-table-roots-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&base).ok();
        let _cleanup = Cleanup(base.clone());

        let r = base.join("r");
        let child = r.join("child");
        let sib = base.join("r-2");
        let gone = base.join("gone");
        std::fs::create_dir_all(&child).expect("mkdir r/child");
        std::fs::create_dir_all(&sib).expect("mkdir r-2");
        std::fs::create_dir_all(&gone).expect("mkdir gone");

        let mut table = WatchTable::new(false);
        table.add_root(fd.as_raw_fd(), r.clone(), RecursiveMode::Recursive).expect("add r rec");
        table.add_root(fd.as_raw_fd(), sib.clone(), RecursiveMode::NonRecursive).expect("add r-2");
        assert!(table.has_watch_path(&r));
        assert!(table.has_watch_path(&child));
        assert!(table.has_watch_path(&sib));

        // Downgrade r -> NonRecursive drops child while keeping r and r-2.
        table
            .add_root(fd.as_raw_fd(), r.clone(), RecursiveMode::NonRecursive)
            .expect("downgrade r");
        assert_eq!(alias_recursive(&table, r.to_str().unwrap()), Some(false));
        assert!(!table.has_watch_path(&child));
        assert_eq!(alias_recursive(&table, sib.to_str().unwrap()), Some(false));

        // Upgrade r -> Recursive re-attaches child.
        table
            .add_root(fd.as_raw_fd(), r.clone(), RecursiveMode::Recursive)
            .expect("upgrade r");
        assert_eq!(alias_recursive(&table, r.to_str().unwrap()), Some(true));
        assert_eq!(alias_recursive(&table, child.to_str().unwrap()), Some(true));

        // Failed add_root on a deleted existing root restores its previous mode.
        table
            .add_root(fd.as_raw_fd(), gone.clone(), RecursiveMode::Recursive)
            .expect("add gone");
        std::fs::remove_dir(&gone).expect("rmdir gone");
        assert!(
            table
                .add_root(fd.as_raw_fd(), gone.clone(), RecursiveMode::NonRecursive)
                .is_err()
        );
        assert_eq!(table.roots.get(&gone), Some(&RecursiveMode::Recursive));

        table.remove_root(fd.as_raw_fd(), &r).expect("remove r");
        assert!(!table.has_watch_path(&r));
        assert!(!table.has_watch_path(&child));
        assert!(table.has_watch_path(&sib));
    }
}
