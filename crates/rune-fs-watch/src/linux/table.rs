//! Watch-descriptor registry for [`super::LinuxWatcher`], tracking multiple path aliases per
//! `inotify` watch descriptor (for same-inode symlinks/hardlinks), recursive root repair,
//! intra-tree subtree renames, and moved-out subtree retirement.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::walk::WalkDir;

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
    path_to_wd: HashMap<PathBuf, libc::c_int>,
    next_generation: u64,
    follow_symlinks: bool,
}

impl WatchTable {
    pub(super) fn new(follow_symlinks: bool) -> Self {
        Self {
            roots: HashMap::new(),
            wds: HashMap::new(),
            path_to_wd: HashMap::new(),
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
            self.prune_uncovered(inotify_fd);
            return Err(err);
        }

        if is_recursive {
            if let Err(err) = self.add_recursive_children(inotify_fd, &path) {
                if let Some(prev) = prev_mode {
                    self.roots.insert(path, prev);
                }
                self.prune_uncovered(inotify_fd);
                return Err(err);
            }
        }

        self.roots.insert(path, mode);
        self.prune_uncovered(inotify_fd);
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
        let mut visited = self.follow_symlinks.then(|| {
            let mut set = HashSet::new();
            if let Ok(canon) = std::fs::canonicalize(root) {
                set.insert(canon);
            }
            set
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
                if let Some(seen) = visited.as_mut() {
                    let Ok(canon) = std::fs::canonicalize(entry.path()) else {
                        iter.skip_current_dir();
                        continue;
                    };
                    if !seen.insert(canon) {
                        iter.skip_current_dir();
                        continue;
                    }
                }
                if let Err(err) = self.add_watch_single(inotify_fd, entry.path(), true, false)
                    && stop_on_error
                    && !is_ignorable_watch_error(&err, self.follow_symlinks)
                {
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    pub(super) fn remove_root(&mut self, inotify_fd: RawFd, path: &Path) -> Result<()> {
        if self.roots.remove(path).is_none() {
            return Err(Error::watch_not_found(path));
        }
        self.prune_uncovered(inotify_fd);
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
        let mut visited: Option<HashSet<PathBuf>> = self.follow_symlinks.then(|| {
            self.roots
                .keys()
                .filter_map(|root| std::fs::canonicalize(root).ok())
                .collect()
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
                        if let Some(seen) = visited.as_mut() {
                            let Ok(canon) = std::fs::canonicalize(entry.path()) else {
                                iter.skip_current_dir();
                                continue;
                            };
                            if !seen.insert(canon) {
                                iter.skip_current_dir();
                                continue;
                            }
                        }
                        if let Err(err) =
                            self.add_watch_single(inotify_fd, entry.path(), true, false)
                            && !is_ignorable_watch_error(&err, self.follow_symlinks)
                        {
                            failed = true;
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

    /// Updates cached alias paths for `from` and all descendant watches after an intra-tree
    /// directory rename to `to`. Returns `true` if at least one watch alias was updated.
    pub(super) fn rename_subtree(&mut self, from: &Path, to: &Path) -> bool {
        if from == to {
            return self.path_to_wd.contains_key(to);
        }
        let mut updates: Vec<(libc::c_int, PathBuf, PathBuf)> = Vec::new();
        for (&wd, info) in &self.wds {
            for alias in &info.aliases {
                if let Ok(rel) = alias.path.strip_prefix(from) {
                    let next = if rel.as_os_str().is_empty() {
                        to.to_path_buf()
                    } else {
                        to.join(rel)
                    };
                    updates.push((wd, alias.path.clone(), next));
                }
            }
        }
        let moved_any = !updates.is_empty();
        for (wd, old_path, new_path) in updates {
            if self.path_to_wd.get(&old_path) == Some(&wd) {
                self.path_to_wd.remove(&old_path);
            }
            if let Some(info) = self.wds.get_mut(&wd) {
                let mut seen = false;
                for alias in &mut info.aliases {
                    if alias.path == old_path {
                        alias.path = new_path.clone();
                    }
                }
                info.aliases.retain(|alias| {
                    if alias.path == new_path {
                        let keep = !seen;
                        seen = true;
                        keep
                    } else {
                        true
                    }
                });
            }
            self.path_to_wd.insert(new_path, wd);
        }
        moved_any
    }

    /// Removes non-root watch aliases for a directory moved outside watched roots (and its
    /// descendants registered at or before `move_generation`), calling `inotify_rm_watch` when a
    /// descriptor has no remaining aliases.
    pub(super) fn retire_subtree(&mut self, inotify_fd: RawFd, moved_dir: &Path, move_generation: u64) {
        let mut to_detach: Vec<(libc::c_int, PathBuf)> = Vec::new();
        for (&wd, info) in &self.wds {
            for alias in &info.aliases {
                if alias.path.starts_with(moved_dir)
                    && alias.generation <= move_generation
                    && !self.roots.contains_key(&alias.path)
                {
                    to_detach.push((wd, alias.path.clone()));
                }
            }
        }
        for (wd, path) in to_detach {
            self.detach_alias(inotify_fd, wd, &path);
        }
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

    fn prune_uncovered(&mut self, inotify_fd: RawFd) {
        let mut empty_wds = Vec::new();
        for (&wd, info) in &mut self.wds {
            info.aliases.retain_mut(|alias| match coverage(&alias.path, &self.roots) {
                Some(recursive) => {
                    alias.recursive = recursive;
                    true
                }
                None => {
                    if self.path_to_wd.get(&alias.path) == Some(&wd) {
                        self.path_to_wd.remove(&alias.path);
                    }
                    false
                }
            });
            if info.aliases.is_empty() {
                empty_wds.push(wd);
            }
        }
        for wd in empty_wds {
            self.wds.remove(&wd);
            rm_watch(inotify_fd, wd);
        }
    }
}

fn rm_watch(inotify_fd: RawFd, wd: libc::c_int) {
    // SAFETY: `inotify_fd` is a valid inotify descriptor; `EINVAL` when the kernel already removed
    // `wd` is benign.
    let rc = unsafe { libc::inotify_rm_watch(inotify_fd, wd) };
    _ = rc;
}

fn coverage(path: &Path, roots: &HashMap<PathBuf, RecursiveMode>) -> Option<bool> {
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
