//! Path safety validation and install destination selection for per-user Windows installs.

#![forbid(unsafe_code)]

use std::io;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use super::product::ProductSpec;
use super::scheme::same_path;
use super::{default_root, folders, installed_root, process, registry};

/// Validated per-user installation root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallLocation {
    root: PathBuf,
}

impl InstallLocation {
    /// Resolves and validates the target install directory for `spec`.
    pub fn resolve(spec: &ProductSpec, dir: Option<&Path>) -> Result<Self, String> {
        let default = default_root(spec);
        let registered = installed_root(spec)
            .filter(|root| root.is_absolute() && root.join(&spec.exe).is_file());
        let target = dir
            .or(registered.as_deref())
            .or(default.as_deref())
            .ok_or_else(|| "no folder to install in".to_owned())?;
        let root = checked_path(target)?;
        if owned_by_other_channel(spec, &root) {
            return Err(format!(
                "{} belongs to another {} install.",
                root.display(),
                spec.name
            ));
        }
        check_install_contents(spec, &root)?;
        Ok(Self { root })
    }

    /// Re-validates path safety and channel ownership immediately before closing/swapping.
    pub fn revalidate(&self, spec: &ProductSpec) -> Result<(), String> {
        let root = checked_path(&self.root)?;
        if owned_by_other_channel(spec, &root) {
            return Err(format!(
                "{} belongs to another {} install.",
                root.display(),
                spec.name
            ));
        }
        check_install_contents(spec, &root)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn running(&self) -> bool {
        !process::running_under(&self.root).is_empty()
    }

    pub fn close_running(&self, grace: Duration, send_wm_close: bool) -> bool {
        process::close_for_install(&self.root, None, grace, send_wm_close)
    }
}

fn inside(path: &Path, base: &Path) -> bool {
    path.ancestors().any(|parent| same_path(parent, base))
}

fn overlaps_path(loc: &Path, actual: Option<&Path>, root: &Path) -> bool {
    inside(loc, root)
        || inside(root, loc)
        || actual.is_some_and(|dir| inside(dir, root) || inside(root, dir))
}

fn check_install_contents(spec: &ProductSpec, root: &Path) -> Result<(), String> {
    if root
        .try_exists()
        .map_err(|e| format!("{}: {e}", root.display()))?
        && !root.join(&spec.exe).is_file()
        && std::fs::read_dir(root)
            .map_err(|e| format!("{}: {e}", root.display()))?
            .next()
            .is_some()
    {
        return Err(format!(
            "{} is not an empty folder or a {} install.",
            root.display(),
            spec.name
        ));
    }
    Ok(())
}

fn owned_by_other_channel(spec: &ProductSpec, root: &Path) -> bool {
    registry::other_entries(spec).into_iter().any(|id| {
        let Some(loc) = registry::entry_root(&id) else {
            return false;
        };
        let actual = physical(&loc).ok();
        let live = loc.join(&spec.exe).is_file()
            || actual
                .as_deref()
                .is_some_and(|dir| dir.join(&spec.exe).is_file());
        live && overlaps_path(&loc, actual.as_deref(), root)
    })
}

fn has_unsafe_components(path: &Path) -> bool {
    path.file_name().is_none()
        || path.components().any(|c| match c {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                name.ends_with(['.', ' ']) || name.contains(':')
            }
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => false,
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    [server, share].into_iter().any(|part| {
                        let part = part.to_string_lossy();
                        part.ends_with(['.', ' ']) || part.contains(':')
                    })
                }
                _ => true,
            },
            Component::ParentDir => true,
            _ => false,
        })
}

fn physical(path: &Path) -> io::Result<PathBuf> {
    for base in path.ancestors() {
        match std::fs::symlink_metadata(base) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let full = base.canonicalize()?;
        let text = full
            .to_str()
            .ok_or_else(|| io::Error::other("invalid Unicode in install path"))?;
        let mut plain = match text.strip_prefix(r"\\?\UNC\") {
            Some(unc) => PathBuf::from(format!(r"\\{unc}")),
            None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
        };
        if path != base {
            plain.push(path.strip_prefix(base).map_err(io::Error::other)?);
        }
        return Ok(plain);
    }
    Err(io::Error::other("no existing volume for install folder"))
}

/// Rejects relative paths, `..` traversal, trailing dots/spaces, ADS colons, reparse points, and
/// any protected Windows or user profile root folder.
pub fn checked_path(raw: &Path) -> Result<PathBuf, String> {
    let bad = || format!("Unsafe install folder: {}", raw.display());
    if raw.as_os_str().is_empty()
        || !raw.is_absolute()
        || has_unsafe_components(raw)
        || raw
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .ends_with(['.', ' '])
    {
        return Err(bad());
    }
    let path = std::path::absolute(raw).map_err(|_| bad())?;
    if !path.is_absolute() || has_unsafe_components(&path) {
        return Err(bad());
    }
    if std::fs::symlink_metadata(&path).is_ok_and(|m| {
        m.file_attributes() & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
            != 0
    }) {
        return Err(bad());
    }
    let resolved = physical(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !resolved.is_absolute() || resolved.file_name().is_none() {
        return Err(bad());
    }
    for protected in folders::protected_folders() {
        if same_path(&path, &protected) || same_path(&resolved, &protected) {
            return Err(bad());
        }
        if let Ok(phys) = physical(&protected)
            && (same_path(&path, &phys) || same_path(&resolved, &phys))
        {
            return Err(bad());
        }
    }
    Ok(resolved)
}
