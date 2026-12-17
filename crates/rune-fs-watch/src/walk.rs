//! Iterative, stack-based directory walker with optional deterministic sorting, depth bounds,
//! entry pruning, and symlink cycle detection.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::iter::FusedIterator;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Default maximum directory descent depth when `follow_links(true)` is enabled on non-Unix
/// platforms (checked alongside active canonical ancestor path cycle detection).
pub const DEFAULT_MAX_FOLLOW_DEPTH: usize = 64;

#[cfg(unix)]
type AncestorId = (u64, u64);
#[cfg(not(unix))]
type AncestorId = PathBuf;

/// Fallback depth cap on non-Unix when `follow_links(true)` cannot resolve a canonical path.
#[cfg(not(unix))]
const UNCANONICALIZED_DEPTH_CAP: usize = DEFAULT_MAX_FOLLOW_DEPTH;

/// Builder configuring a recursive, iterative directory traversal.
#[derive(Debug, Clone)]
pub struct WalkDir {
    root: PathBuf,
    min_depth: usize,
    max_depth: Option<usize>,
    follow_links: bool,
    sort: bool,
    max_follow_depth: usize,
}

impl WalkDir {
    /// Creates a walker starting at `root` (depth `0`).
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self::new_inner(root.as_ref().to_path_buf())
    }

    fn new_inner(root: PathBuf) -> Self {
        Self {
            root,
            min_depth: 0,
            max_depth: None,
            follow_links: false,
            sort: false,
            max_follow_depth: DEFAULT_MAX_FOLLOW_DEPTH,
        }
    }

    /// Sets the minimum depth (inclusive) of yielded entries. Depth `0` is `root`.
    pub fn min_depth(mut self, depth: usize) -> Self {
        self.min_depth = depth;
        self
    }

    /// Sets the maximum depth (inclusive) of yielded entries and directory descent.
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = Some(depth);
        self
    }

    /// Controls whether symbolic links are followed during traversal (default `false`).
    ///
    /// On Unix, cycles are detected by tracking active ancestor `(dev, ino)` pairs. On other
    /// platforms (including Windows), cycles are detected by tracking active canonical ancestor
    /// paths, and descent is additionally bounded by [`Self::max_follow_depth`].
    pub fn follow_links(mut self, yes: bool) -> Self {
        self.follow_links = yes;
        self
    }

    /// Controls whether each directory's entries are sorted deterministically by file name
    /// (default `false`).
    pub fn sorted(mut self, yes: bool) -> Self {
        self.sort = yes;
        self
    }

    /// Enables deterministic file-name sorting (equivalent to `self.sorted(true)`).
    pub fn sort_by_file_name(self) -> Self {
        self.sorted(true)
    }

    /// Sets the depth cap used when [`Self::follow_links`] is `true` on non-Unix targets (checked
    /// alongside active canonical ancestor cycle detection; directories whose canonical path cannot
    /// be resolved remain capped at [`DEFAULT_MAX_FOLLOW_DEPTH`]).
    pub fn max_follow_depth(mut self, depth: usize) -> Self {
        self.max_follow_depth = depth;
        self
    }

    /// Returns a filtering iterator that skips descending into directories rejected by `predicate`.
    pub fn filter_entry<P>(self, predicate: P) -> FilterEntry<P>
    where
        P: FnMut(&DirEntry) -> bool,
    {
        self.into_iter().filter_entry(predicate)
    }
}

impl IntoIterator for WalkDir {
    type Item = io::Result<DirEntry>;
    type IntoIter = IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter {
            root: Some(self.root),
            deferred_dir: None,
            stack: Vec::new(),
            last_error_path: None,
            ancestors: Vec::new(),
            min_depth: self.min_depth,
            max_depth: self.max_depth,
            follow_links: self.follow_links,
            sort: self.sort,
            #[cfg_attr(unix, allow(dead_code))]
            max_follow_depth: self.max_follow_depth,
        }
    }
}

/// A single entry yielded by [`WalkDir`].
#[derive(Debug, Clone)]
pub struct DirEntry {
    path: PathBuf,
    file_type: fs::FileType,
    depth: usize,
    is_symlink: bool,
    follow_links: bool,
}

impl DirEntry {
    /// Returns the full path of this entry.
    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Consumes this entry and returns its owned [`PathBuf`].
    #[inline]
    pub fn into_path(self) -> PathBuf {
        self.path
    }

    /// Returns the final component of this entry's path, or the full path for filesystem roots.
    #[inline]
    pub fn file_name(&self) -> &OsStr {
        self.path
            .file_name()
            .unwrap_or_else(|| self.path.as_os_str())
    }

    /// Returns the cached [`fs::FileType`] for this entry.
    ///
    /// When `follow_links(true)` is enabled and this entry is a symlink, this reflects the target.
    #[inline]
    pub fn file_type(&self) -> fs::FileType {
        self.file_type
    }

    /// Returns the depth of this entry relative to the traversal root (`0` for the root itself).
    #[inline]
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Returns `true` when the directory entry itself is a symbolic link, even if followed.
    #[inline]
    pub fn path_is_symlink(&self) -> bool {
        self.is_symlink
    }

    /// Queries metadata for this entry (following symlinks only if `follow_links(true)` was set).
    pub fn metadata(&self) -> io::Result<fs::Metadata> {
        if self.follow_links {
            fs::metadata(&self.path)
        } else {
            fs::symlink_metadata(&self.path)
        }
    }
}

#[derive(Debug)]
struct PendingDir {
    path: PathBuf,
    depth: Option<usize>,
    #[cfg(unix)]
    dev_ino: Option<(u64, u64)>,
}

enum FrameEntries {
    Stream(fs::ReadDir),
    Sorted(std::vec::IntoIter<(usize, io::Result<fs::DirEntry>)>),
}

impl fmt::Debug for FrameEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stream(_) => f.write_str("Stream(..)"),
            Self::Sorted(iter) => f
                .debug_tuple("Sorted")
                .field(&iter.as_slice().len())
                .finish(),
        }
    }
}

#[derive(Debug)]
struct Frame {
    dir_path: PathBuf,
    depth: usize,
    entries: FrameEntries,
    has_ancestor: bool,
}

/// Iterative depth-first iterator produced by [`WalkDir::into_iter`].
#[derive(Debug)]
pub struct IntoIter {
    root: Option<PathBuf>,
    deferred_dir: Option<PendingDir>,
    stack: Vec<Frame>,
    last_error_path: Option<PathBuf>,
    ancestors: Vec<AncestorId>,
    min_depth: usize,
    max_depth: Option<usize>,
    follow_links: bool,
    sort: bool,
    #[cfg_attr(unix, allow(dead_code))]
    max_follow_depth: usize,
}

impl IntoIter {
    /// Skips descending into the directory that was most recently yielded, or skips remaining
    /// siblings in the current directory if the most recently yielded entry was not a directory
    /// scheduled for descent.
    pub fn skip_current_dir(&mut self) {
        if self.deferred_dir.take().is_some() {
            return;
        }
        if let Some(frame) = self.stack.pop() {
            self.pop_ancestor(frame);
        }
    }

    /// Returns the path associated with the most recent `Err` yielded by `next()`.
    #[inline]
    pub(crate) fn last_error_path(&self) -> Option<&Path> {
        self.last_error_path.as_deref()
    }

    /// Wraps this iterator so directories rejected by `predicate` are neither yielded nor opened.
    pub fn filter_entry<P>(self, predicate: P) -> FilterEntry<P>
    where
        P: FnMut(&DirEntry) -> bool,
    {
        FilterEntry {
            iter: self,
            predicate,
        }
    }

    #[inline]
    fn should_descend(&self, depth: usize, file_type: fs::FileType, is_symlink: bool) -> bool {
        let is_traversable = file_type.is_dir() && (self.follow_links || !is_symlink);
        is_traversable && self.max_depth.is_none_or(|limit| depth < limit)
    }

    fn pop_ancestor(&mut self, frame: Frame) {
        if frame.has_ancestor {
            self.ancestors.pop();
        }
    }

    #[cfg(not(unix))]
    fn check_non_unix_ancestor(
        &self,
        path: &Path,
        depth: usize,
        canonical: io::Result<PathBuf>,
    ) -> io::Result<Option<PathBuf>> {
        match canonical {
            Ok(canon) => {
                if self.ancestors.contains(&canon) {
                    return Err(io::Error::other(format!(
                        "symlink loop detected at {}",
                        path.display()
                    )));
                }
                Ok(Some(canon))
            }
            Err(_) => {
                let cap = self.max_follow_depth.min(UNCANONICALIZED_DEPTH_CAP);
                if depth > cap {
                    return Err(io::Error::other(format!(
                        "symlink depth limit ({cap}) exceeded at {}",
                        path.display()
                    )));
                }
                Ok(None)
            }
        }
    }

    fn open_pending(&mut self, pending: PendingDir) -> io::Result<Frame> {
        #[cfg(not(unix))]
        let ancestor_id = if self.follow_links {
            let Some(depth) = pending.depth.filter(|&d| d <= self.max_follow_depth) else {
                return Err(io::Error::other(format!(
                    "symlink depth limit ({}) exceeded at {}",
                    self.max_follow_depth,
                    pending.path.display()
                )));
            };
            self.check_non_unix_ancestor(&pending.path, depth, fs::canonicalize(&pending.path))?
        } else {
            None
        };

        let Some(child_depth) = pending.depth else {
            return Err(io::Error::other(format!(
                "directory depth limit ({}) exceeded at {}",
                usize::MAX,
                pending.path.display()
            )));
        };

        #[cfg(unix)]
        let ancestor_id = if self.follow_links {
            let id = match pending.dev_ino {
                Some(id) => id,
                None => {
                    let meta = fs::metadata(&pending.path)?;
                    (meta.dev(), meta.ino())
                }
            };
            if self.ancestors.contains(&id) {
                return Err(io::Error::other(format!(
                    "symlink loop detected at {}",
                    pending.path.display()
                )));
            }
            Some(id)
        } else {
            None
        };

        let rd = fs::read_dir(&pending.path)?;
        let entries = if self.sort {
            let mut items: Vec<(usize, io::Result<fs::DirEntry>)> = rd.enumerate().collect();
            items.sort_unstable_by(|a, b| {
                cmp_read_dir_result(&a.1, &b.1).then_with(|| a.0.cmp(&b.0))
            });
            FrameEntries::Sorted(items.into_iter())
        } else {
            FrameEntries::Stream(rd)
        };

        let has_ancestor = if let Some(id) = ancestor_id {
            self.ancestors.push(id);
            true
        } else {
            false
        };

        Ok(Frame {
            dir_path: pending.path,
            depth: child_depth,
            entries,
            has_ancestor,
        })
    }

    fn resolve_root(&mut self, root_path: PathBuf) -> io::Result<Option<DirEntry>> {
        let sym_meta = fs::symlink_metadata(&root_path)?;
        let is_symlink = sym_meta.file_type().is_symlink();
        let (file_type, meta) = if self.follow_links && is_symlink {
            let target = fs::metadata(&root_path)?;
            (target.file_type(), target)
        } else {
            (sym_meta.file_type(), sym_meta)
        };

        #[cfg(unix)]
        let dev_ino = Some((meta.dev(), meta.ino()));
        #[cfg(not(unix))]
        let _ = meta;

        if self.should_descend(0, file_type, is_symlink) {
            self.deferred_dir = Some(PendingDir {
                path: root_path.clone(),
                depth: Some(1),
                #[cfg(unix)]
                dev_ino,
            });
        }

        if self.min_depth == 0 {
            Ok(Some(DirEntry {
                path: root_path,
                file_type,
                depth: 0,
                is_symlink,
                follow_links: self.follow_links,
            }))
        } else {
            Ok(None)
        }
    }

    fn resolve_child(
        &mut self,
        raw: &fs::DirEntry,
        path: PathBuf,
        depth: usize,
    ) -> io::Result<Option<DirEntry>> {
        let raw_type = raw.file_type()?;
        let is_symlink = raw_type.is_symlink();

        #[cfg(unix)]
        let (file_type, dev_ino) = if self.follow_links && is_symlink {
            let target = fs::metadata(&path)?;
            (target.file_type(), Some((target.dev(), target.ino())))
        } else {
            (raw_type, None)
        };

        #[cfg(not(unix))]
        let file_type = if self.follow_links && is_symlink {
            fs::metadata(&path)?.file_type()
        } else {
            raw_type
        };

        if self.should_descend(depth, file_type, is_symlink) {
            self.deferred_dir = Some(PendingDir {
                path: path.clone(),
                depth: depth.checked_add(1),
                #[cfg(unix)]
                dev_ino,
            });
        }

        if depth >= self.min_depth {
            Ok(Some(DirEntry {
                path,
                file_type,
                depth,
                is_symlink,
                follow_links: self.follow_links,
            }))
        } else {
            Ok(None)
        }
    }
}

impl Iterator for IntoIter {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        self.last_error_path = None;
        loop {
            if let Some(pending) = self.deferred_dir.take() {
                let err_path = pending.path.clone();
                match self.open_pending(pending) {
                    Ok(frame) => self.stack.push(frame),
                    Err(err) => {
                        self.last_error_path = Some(err_path);
                        return Some(Err(err));
                    }
                }
            }

            if let Some(root_path) = self.root.take() {
                let err_path = root_path.clone();
                match self.resolve_root(root_path) {
                    Ok(Some(entry)) => return Some(Ok(entry)),
                    Ok(None) => continue,
                    Err(err) => {
                        self.last_error_path = Some(err_path);
                        return Some(Err(err));
                    }
                }
            }

            let (depth, next_item) = {
                let frame = self.stack.last_mut()?;
                let item = match &mut frame.entries {
                    FrameEntries::Stream(rd) => rd.next(),
                    FrameEntries::Sorted(iter) => iter.next().map(|(_, item)| item),
                };
                (frame.depth, item)
            };

            let Some(raw_result) = next_item else {
                if let Some(popped) = self.stack.pop() {
                    self.pop_ancestor(popped);
                }
                continue;
            };

            let raw = match raw_result {
                Ok(raw) => raw,
                Err(err) => {
                    self.last_error_path = self.stack.last().map(|f| f.dir_path.clone());
                    return Some(Err(err));
                }
            };
            let path = raw.path();
            let err_path = path.clone();
            match self.resolve_child(&raw, path, depth) {
                Ok(Some(entry)) => return Some(Ok(entry)),
                Ok(None) => continue,
                Err(err) => {
                    self.last_error_path = Some(err_path);
                    return Some(Err(err));
                }
            }
        }
    }
}

impl FusedIterator for IntoIter {}

/// Iterator adapter created by [`WalkDir::filter_entry`] or [`IntoIter::filter_entry`].
///
/// Directories for which the predicate returns `false` are never opened or traversed.
pub struct FilterEntry<P> {
    iter: IntoIter,
    predicate: P,
}

impl<P> fmt::Debug for FilterEntry<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilterEntry")
            .field("iter", &self.iter)
            .finish_non_exhaustive()
    }
}

impl<P> Iterator for FilterEntry<P>
where
    P: FnMut(&DirEntry) -> bool,
{
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.iter.next()? {
                Ok(entry) => {
                    if (self.predicate)(&entry) {
                        return Some(Ok(entry));
                    }
                    // Drop only the deferred descent for this rejected entry; never pop its
                    // parent frame (e.g. when a rejected directory sits at `max_depth`).
                    self.iter.deferred_dir = None;
                }
                Err(err) => return Some(Err(err)),
            }
        }
    }
}

impl<P> FusedIterator for FilterEntry<P> where P: FnMut(&DirEntry) -> bool {}

fn cmp_read_dir_result(a: &io::Result<fs::DirEntry>, b: &io::Result<fs::DirEntry>) -> Ordering {
    match (a, b) {
        (Ok(left), Ok(right)) => left.file_name().cmp(&right.file_name()),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    use super::*;

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn temp_dir(label: &str) -> Cleanup {
        let id = NEXT_TEST_ID.fetch_add(1, AtomicOrdering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-fs-watch-walk-{label}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).expect("create temp directory");
        Cleanup(path)
    }

    #[test]
    fn follow_links_depth_overflow_terminates_without_saturating() {
        let tmp = temp_dir("depth-overflow");
        let sub = tmp.0.join("sub");
        fs::create_dir(&sub).expect("create sub");

        let raw = fs::read_dir(&tmp.0)
            .expect("read temp dir")
            .next()
            .expect("sub entry")
            .expect("ok sub entry");
        let mut iter = WalkDir::new(&tmp.0)
            .follow_links(true)
            .max_follow_depth(usize::MAX)
            .into_iter();
        iter.root = None;

        let entry = iter
            .resolve_child(&raw, raw.path(), usize::MAX)
            .expect("resolve child at usize::MAX")
            .expect("yield child at usize::MAX");
        assert_eq!(entry.depth(), usize::MAX);
        assert!(iter.deferred_dir.as_ref().is_some_and(|p| p.depth.is_none()));

        let err = iter
            .next()
            .expect("depth overflow yields error")
            .expect_err("depth overflow must not descend");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(err.raw_os_error().is_none());
        assert!(iter.next().is_none());
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_max_follow_depth_rejects_overflow_and_exceeded_depth() {
        let tmp = temp_dir("non-unix-depth");
        fs::create_dir_all(tmp.0.join("a/b")).expect("create a/b");

        let mut iter = WalkDir::new(&tmp.0)
            .follow_links(true)
            .max_follow_depth(usize::MAX)
            .into_iter();
        let err = iter
            .open_pending(PendingDir {
                path: tmp.0.clone(),
                depth: None,
            })
            .expect_err("None depth must exceed max_follow_depth(usize::MAX)");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(err.raw_os_error().is_none());
        assert!(err.to_string().contains("symlink depth limit"));

        let mut saw_limit_err = false;
        for item in WalkDir::new(&tmp.0)
            .follow_links(true)
            .max_follow_depth(1)
        {
            if let Err(err) = item {
                if err.to_string().contains("symlink depth limit (1)") {
                    saw_limit_err = true;
                }
            }
        }
        assert!(saw_limit_err, "expected depth limit error at max_follow_depth(1)");
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_uncanonicalized_fallback_caps_depth() {
        let iter = WalkDir::new(Path::new("."))
            .follow_links(true)
            .max_follow_depth(usize::MAX)
            .into_iter();
        let unsupported = || Err(io::Error::new(io::ErrorKind::Unsupported, "no canonicalize"));
        assert!(
            iter.check_non_unix_ancestor(Path::new("ok"), UNCANONICALIZED_DEPTH_CAP, unsupported())
                .expect("depth equal to cap allowed")
                .is_none()
        );
        let err = iter
            .check_non_unix_ancestor(
                Path::new("loop"),
                UNCANONICALIZED_DEPTH_CAP + 1,
                unsupported(),
            )
            .expect_err("depth above cap must error when canonicalize fails");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(err.raw_os_error().is_none());
        assert!(err.to_string().contains("symlink depth limit (64)"));

        // Canonicalized non-cyclic paths remain allowed above the fallback cap.
        assert_eq!(
            iter.check_non_unix_ancestor(
                Path::new("deep"),
                UNCANONICALIZED_DEPTH_CAP + 1,
                Ok(PathBuf::from("deep-canon")),
            )
            .expect("canonicalized non-cyclic dir allowed above fallback cap"),
            Some(PathBuf::from("deep-canon"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_junction_cycle_terminates_with_usize_max_follow_depth() {
        use std::process::{Command, Stdio};

        let tmp = temp_dir("win-junction-cycle");
        let sub = tmp.0.join("sub");
        let loop_link = sub.join("loop");
        fs::create_dir(&sub).expect("create sub");
        fs::write(sub.join("file.txt"), "ok").expect("write file");

        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&loop_link)
            .arg(&tmp.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn cmd mklink /J");
        assert!(status.success(), "mklink /J failed");

        let mut saw_loop_err = false;
        let mut count = 0usize;
        for item in WalkDir::new(&tmp.0)
            .follow_links(true)
            .max_follow_depth(usize::MAX)
            .sorted(true)
        {
            count += 1;
            assert!(count < 32, "junction loop was not halted");
            if let Err(err) = item {
                assert_eq!(err.kind(), io::ErrorKind::Other);
                assert!(err.raw_os_error().is_none());
                if err.to_string().contains("symlink loop detected") {
                    saw_loop_err = true;
                }
            }
        }
        fs::remove_dir(&loop_link).ok();
        assert!(saw_loop_err, "expected symlink loop error on junction cycle");
    }
}
