//! Symlink extraction, mid-stream prefix locking, and multi-hop / case-folded chain validation.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::Error;
use super::unpack::Policy;

#[cfg(unix)]
mod imp {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::{Path, PathBuf};

    use super::super::Error;
    use super::super::unpack::{Policy, create_error, make_dir, normalize_rel_path};
    use crate::path_confinement::{
        MAX_CHAIN_STEPS, MAX_SYMLINK_HOPS, OnDiskChainError, fold_segments,
        validate_on_disk_symlink_chain,
    };

    const MAX_LINK_BYTES: usize = 1024;

    fn path_segments(path: &Path) -> Vec<String> {
        path.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    }

    pub(crate) fn folded_key(segments: &[String]) -> String {
        fold_segments(segments)
    }

    fn map_on_disk_chain_error(
        start_rel: &Path,
        res: Result<(), OnDiskChainError>,
    ) -> Result<(), Error> {
        match res {
            Ok(()) => Ok(()),
            Err(OnDiskChainError::EscapesRoot) => Err(Error::format(format!(
                "archive symlink escapes root on disk: {}",
                start_rel.display()
            ))),
            Err(OnDiskChainError::TooManyHops) => Err(Error::format(format!(
                "archive symlink chain exceeds hop limit: {}",
                start_rel.display()
            ))),
            Err(OnDiskChainError::TooManySteps) => Err(Error::format(format!(
                "archive symlink chain exceeds step limit: {}",
                start_rel.display()
            ))),
            Err(OnDiskChainError::Io(e)) => Err(Error::write(
                format!("could not inspect symlink chain {}", start_rel.display()),
                e,
            )),
        }
    }

    pub(crate) struct SymlinkTracker {
        links: HashMap<String, (PathBuf, String)>,
    }

    impl SymlinkTracker {
        pub(crate) fn new() -> Self {
            Self {
                links: HashMap::new(),
            }
        }

        /// Rejects any entry whose path matches or traverses an earlier symlink (case-folded so
        /// case-insensitive filesystems like APFS are equally protected).
        pub(crate) fn check_not_under_symlink(&self, rel: &Path) -> Result<(), Error> {
            if self.links.is_empty() {
                return Ok(());
            }
            let segments = path_segments(rel);
            for end in 1..=segments.len() {
                let key = folded_key(&segments[..end]);
                if self.links.contains_key(&key) {
                    return Err(Error::format(format!(
                        "archive entry {} traverses or collides with earlier symlink",
                        rel.display()
                    )));
                }
            }
            Ok(())
        }

        pub(crate) fn extract(
            &mut self,
            dest: &Path,
            raw_path: &str,
            raw_link: &str,
            policy: Policy<'_>,
            made_dirs: &mut HashSet<PathBuf>,
        ) -> Result<(), Error> {
            if !policy.symlinks {
                return Err(Error::format(format!(
                    "archive contains disallowed symlink entry: {raw_path}"
                )));
            }
            let rel = normalize_rel_path(raw_path, false, policy)?
                .ok_or_else(|| Error::format("archive contains empty symlink path"))?;
            self.check_not_under_symlink(&rel)?;
            validate_single_symlink(&rel, raw_link, isize::from(policy.required_root.is_some()))?;
            let segments = path_segments(&rel);
            let key = folded_key(&segments);
            if self.links.contains_key(&key) {
                return Err(Error::format(format!(
                    "archive contains duplicate symlink entry {}",
                    rel.display()
                )));
            }
            let path = dest.join(&rel);
            let parent = path
                .parent()
                .ok_or_else(|| Error::format("archive symlink has no parent directory"))?;
            make_dir(parent, made_dirs)?;
            if std::fs::symlink_metadata(&path).is_ok() {
                return Err(Error::format(format!(
                    "archive contains duplicate entry {}",
                    rel.display()
                )));
            }
            std::os::unix::fs::symlink(raw_link, &path)
                .map_err(|e| create_error(&rel, "symlink", e))?;
            self.links.insert(key, (rel, raw_link.to_owned()));
            Ok(())
        }

        /// Records and validates a symlink during archive packing before it is written.
        #[cfg(feature = "packaging")]
        pub(crate) fn record_for_pack(
            &mut self,
            rel: &Path,
            raw_link: &str,
            required_root: Option<&str>,
        ) -> Result<(), Error> {
            self.check_not_under_symlink(rel)?;
            validate_single_symlink(rel, raw_link, isize::from(required_root.is_some()))?;
            let segments = path_segments(rel);
            let key = folded_key(&segments);
            if self.links.contains_key(&key) {
                return Err(Error::format(format!(
                    "archive contains duplicate symlink entry {}",
                    rel.display()
                )));
            }
            self.links
                .insert(key, (rel.to_path_buf(), raw_link.to_owned()));
            Ok(())
        }

        /// Resolves every packed symlink through the case-folded + Unicode-normalized symlink
        /// table and on disk beneath `src_dir` (including dangling targets) so `pack_dir` never
        /// emits an archive `unpack` will reject.
        #[cfg(feature = "packaging")]
        pub(crate) fn validate_pack_chains(
            &self,
            src_dir: &Path,
            required_root: Option<&str>,
        ) -> Result<(), Error> {
            if self.links.is_empty() {
                return Ok(());
            }
            let canon_src = std::fs::canonicalize(src_dir)
                .map_err(|e| Error::write("could not canonicalize pack source root", e))?;
            for (start_rel, _) in self.links.values() {
                self.validate_logical_chain(start_rel, required_root)?;
                let on_disk_rel = if let Some(root) = required_root {
                    start_rel.strip_prefix(root).map_err(|_| {
                        Error::format(format!(
                            "archive symlink escapes root on disk: {}",
                            start_rel.display()
                        ))
                    })?
                } else {
                    start_rel.as_path()
                };
                map_on_disk_chain_error(
                    start_rel,
                    validate_on_disk_symlink_chain(&canon_src, on_disk_rel),
                )?;
            }
            Ok(())
        }

        fn validate_logical_chain(
            &self,
            start_rel: &Path,
            required_root: Option<&str>,
        ) -> Result<(), Error> {
            let fail = |what: &str| {
                Err(Error::format(format!(
                    "archive symlink {what}: {}",
                    start_rel.display()
                )))
            };
            let mut pending: VecDeque<String> = path_segments(start_rel).into();
            let mut resolved: Vec<String> = Vec::new();
            let (mut hops, mut steps) = (0usize, 0usize);
            while let Some(seg) = pending.pop_front() {
                steps += 1;
                if steps > MAX_CHAIN_STEPS {
                    return fail("chain exceeds step limit");
                }
                match seg.as_str() {
                    "" | "." => continue,
                    ".." => {
                        if resolved.pop().is_none()
                            || (required_root.is_some() && resolved.is_empty())
                        {
                            return fail("chain escapes root");
                        }
                        continue;
                    }
                    _ => resolved.push(seg),
                }
                if let Some((_, target)) = self.links.get(&folded_key(&resolved)) {
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return fail("chain exceeds hop limit");
                    }
                    resolved.pop();
                    target
                        .split('/')
                        .rev()
                        .for_each(|part| pending.push_front(part.to_owned()));
                }
            }
            if let Some(root) = required_root
                && resolved.first().map(String::as_str) != Some(root)
            {
                return fail("chain escapes root");
            }
            Ok(())
        }

        /// Resolves every extracted symlink through the case-folded + Unicode-normalized symlink
        /// table and component-by-component on disk (including dangling targets), rejecting cycles
        /// and multi-hop escapes on case-sensitive, case-insensitive, and normalization-insensitive
        /// (APFS) filesystems.
        pub(crate) fn validate_chains(
            &self,
            dest: &Path,
            required_root: Option<&str>,
        ) -> Result<(), Error> {
            if self.links.is_empty() {
                return Ok(());
            }
            let canon_dest = std::fs::canonicalize(dest)
                .map_err(|e| Error::write("could not canonicalize unpack root", e))?;
            let confine_root = if let Some(root) = required_root {
                let root_path = dest.join(root);
                let root_meta = std::fs::symlink_metadata(&root_path)
                    .map_err(|e| Error::write("could not inspect required archive root", e))?;
                if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
                    return Err(Error::format(format!(
                        "required archive root is not a real directory: {root:?}"
                    )));
                }
                let canon_root = std::fs::canonicalize(&root_path)
                    .map_err(|e| Error::write("could not canonicalize required archive root", e))?;
                if !canon_root.starts_with(&canon_dest) {
                    return Err(Error::format(format!(
                        "required archive root escapes unpack directory: {root:?}"
                    )));
                }
                canon_root
            } else {
                canon_dest
            };
            for (start_rel, _) in self.links.values() {
                self.validate_logical_chain(start_rel, required_root)?;
                let on_disk_rel = if let Some(root) = required_root {
                    start_rel.strip_prefix(root).map_err(|_| {
                        Error::format(format!(
                            "archive symlink escapes root on disk: {}",
                            start_rel.display()
                        ))
                    })?
                } else {
                    start_rel.as_path()
                };
                map_on_disk_chain_error(
                    start_rel,
                    validate_on_disk_symlink_chain(&confine_root, on_disk_rel),
                )?;
            }
            Ok(())
        }
    }

    fn validate_single_symlink(
        entry_rel: &Path,
        raw_link: &str,
        min_depth: isize,
    ) -> Result<(), Error> {
        if raw_link.is_empty()
            || raw_link.len() > MAX_LINK_BYTES
            || raw_link.starts_with('/')
            || raw_link.contains(['\0', '\\'])
            || raw_link.chars().any(char::is_control)
        {
            return Err(Error::format(format!(
                "archive contains unsafe symlink target: {raw_link:?}"
            )));
        }
        let mut depth: isize = entry_rel
            .parent()
            .map_or(0, |p| p.components().count() as isize);
        for seg in raw_link.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    depth -= 1;
                    if depth < min_depth {
                        return Err(Error::format(format!(
                            "archive symlink escapes root: {} -> {raw_link}",
                            entry_rel.display()
                        )));
                    }
                }
                _ => depth += 1,
            }
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod imp {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use super::super::Error;
    use super::super::unpack::Policy;

    pub(crate) struct SymlinkTracker;

    impl SymlinkTracker {
        pub(crate) fn new() -> Self {
            Self
        }

        pub(crate) fn check_not_under_symlink(&self, _rel: &Path) -> Result<(), Error> {
            Ok(())
        }

        pub(crate) fn extract(
            &mut self,
            _dest: &Path,
            raw_path: &str,
            _raw_link: &str,
            _policy: Policy<'_>,
            _made_dirs: &mut HashSet<PathBuf>,
        ) -> Result<(), Error> {
            Err(Error::format(format!(
                "archive contains unsupported symlink entry: {raw_path}"
            )))
        }

        #[cfg(feature = "packaging")]
        pub(crate) fn record_for_pack(
            &mut self,
            rel: &Path,
            _raw_link: &str,
            _required_root: Option<&str>,
        ) -> Result<(), Error> {
            Err(Error::format(format!(
                "archive contains unsupported symlink entry: {}",
                rel.display()
            )))
        }

        #[cfg(feature = "packaging")]
        pub(crate) fn validate_pack_chains(
            &self,
            _src_dir: &Path,
            _required_root: Option<&str>,
        ) -> Result<(), Error> {
            Ok(())
        }

        pub(crate) fn validate_chains(
            &self,
            _dest: &Path,
            _required_root: Option<&str>,
        ) -> Result<(), Error> {
            Ok(())
        }
    }
}

pub(crate) use imp::SymlinkTracker;

#[allow(dead_code)]
fn _type_check(_: &HashSet<PathBuf>, _: &Path, _: &Policy<'_>, _: &Error) {}
