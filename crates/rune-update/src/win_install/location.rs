//! Path safety validation and install destination selection for per-user Windows installs.

#![forbid(unsafe_code)]

use std::io;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use super::product::ProductSpec;
use super::scheme::same_path;
use super::{default_root, folders, process, registry};

/// Validated per-user installation root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallLocation {
    root: PathBuf,
}

impl InstallLocation {
    /// Resolves and validates the target install directory for `spec`.
    pub fn resolve(spec: &ProductSpec, dir: Option<&Path>) -> Result<Self, String> {
        Self::resolve_under(registry::UNINSTALL_KEY, spec, dir)
    }

    /// Resolves and validates the target install directory for `spec` using an explicit `HKCU`
    /// uninstall base key (used by isolated tests).
    pub(crate) fn resolve_under(
        uninstall_base: &str,
        spec: &ProductSpec,
        dir: Option<&Path>,
    ) -> Result<Self, String> {
        let default = default_root(spec);
        let registered = registry::entry_root_under(uninstall_base, &spec.app_id)
            .filter(|root| root.is_absolute() && root.join(&spec.exe).is_file());
        let target = dir
            .or(registered.as_deref())
            .or(default.as_deref())
            .ok_or_else(|| "no folder to install in".to_owned())?;
        let root = checked_path_for(spec, target)?;
        if let Some(owner) = owned_by_other_install_under(uninstall_base, spec, &root) {
            return Err(format!(
                "{} belongs to another registered install ({owner}).",
                root.display()
            ));
        }
        check_install_contents(spec, &root)?;
        Ok(Self { root })
    }

    /// Re-validates path safety and channel ownership immediately before closing/swapping.
    pub fn revalidate(&self, spec: &ProductSpec) -> Result<(), String> {
        self.revalidate_under(registry::UNINSTALL_KEY, spec)
    }

    /// Re-validates path safety and channel ownership under an explicit `HKCU` uninstall base key.
    pub(crate) fn revalidate_under(
        &self,
        uninstall_base: &str,
        spec: &ProductSpec,
    ) -> Result<(), String> {
        let root = checked_path_for(spec, &self.root)?;
        if let Some(owner) = owned_by_other_install_under(uninstall_base, spec, &root) {
            return Err(format!(
                "{} belongs to another registered install ({owner}).",
                root.display()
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

pub(crate) fn check_install_contents(spec: &ProductSpec, root: &Path) -> Result<(), String> {
    let has_known_exe = root.join(&spec.exe).is_file()
        || spec
            .allowed_existing_exes
            .iter()
            .any(|exe| !exe.is_empty() && root.join(exe).is_file());
    if root
        .try_exists()
        .map_err(|e| format!("{}: {e}", root.display()))?
        && !has_known_exe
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

/// Returns the owning uninstall key name when any *other* live registered app install (including
/// unaffiliated `.test`/`.beta` channels or unrelated IDs, independent of [`ProductSpec`] family
/// discovery) overlaps `root`.
fn owned_by_other_install_under(
    uninstall_base: &str,
    spec: &ProductSpec,
    root: &Path,
) -> Option<String> {
    owned_by_other_install_excluding_under(uninstall_base, spec, root, None)
}

/// Like `owned_by_other_install_under`, optionally ignoring one exact foreign uninstall key (used
/// while adopting that foreign install in place).
pub(crate) fn owned_by_other_install_excluding_under(
    uninstall_base: &str,
    spec: &ProductSpec,
    root: &Path,
    exclude_key: Option<&str>,
) -> Option<String> {
    registry::all_other_entries_under(uninstall_base, &spec.app_id)
        .into_iter()
        .filter(|(id, _, _)| !exclude_key.is_some_and(|ex| id.eq_ignore_ascii_case(ex)))
        .find_map(|(id, loc, entry_exe)| {
            let actual = physical(&loc).ok();
            if !overlaps_path(&loc, actual.as_deref(), root) {
                return None;
            }
            let has_live_marker = |dir: &Path| {
                (!spec.exe.is_empty() && dir.join(&spec.exe).is_file())
                    || spec
                        .allowed_existing_exes
                        .iter()
                        .any(|exe| !exe.is_empty() && dir.join(exe).is_file())
                    || entry_exe
                        .as_deref()
                        .is_some_and(|exe| !exe.is_empty() && dir.join(exe).is_file())
                    || dir.join(super::receipt::RECEIPT).is_file()
            };
            let live = has_live_marker(&loc) || actual.as_deref().is_some_and(has_live_marker);
            live.then_some(id)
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
        m.file_attributes() & rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
    }) {
        return Err(bad());
    }
    let resolved = physical(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !resolved.is_absolute() || resolved.file_name().is_none() {
        return Err(bad());
    }
    let mut protected_list = folders::protected_folders();
    for env_key in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
        if let Some(val) = std::env::var_os(env_key) {
            let dir = PathBuf::from(val);
            if dir.is_absolute() {
                protected_list.push(dir);
            }
        }
    }
    for protected in protected_list {
        // Reject `path` / `resolved` whenever it equals or is an ancestor of a protected folder
        // (for example `C:\Users`, `%USERPROFILE%\AppData`, `%LOCALAPPDATA%`, or `%LOCALAPPDATA%\Programs`).
        if inside(&protected, &path) || inside(&protected, &resolved) {
            return Err(bad());
        }
        if let Ok(phys) = physical(&protected)
            && (inside(&phys, &path) || inside(&phys, &resolved))
        {
            return Err(bad());
        }
    }
    Ok(resolved)
}

/// Validates `raw` with [`checked_path`] and additionally refuses any path that equals, contains,
/// or resides inside `%APPDATA%\<spec.app_id>` or any directory in `spec.protected_data_dirs`.
pub fn checked_path_for(spec: &ProductSpec, raw: &Path) -> Result<PathBuf, String> {
    let resolved = checked_path(raw)?;
    let path = std::path::absolute(raw)
        .map_err(|_| format!("Unsafe install folder: {}", raw.display()))?;
    let mut data_dirs = spec.protected_data_dirs.clone();
    if !spec.app_id.is_empty() {
        if let Some(roaming) = folders::roaming_app_data() {
            data_dirs.push(roaming.join(&spec.app_id));
        }
        if let Some(val) = std::env::var_os("APPDATA") {
            let dir = PathBuf::from(val);
            if dir.is_absolute() {
                data_dirs.push(dir.join(&spec.app_id));
            }
        }
    }
    for data_dir in data_dirs {
        let phys = physical(&data_dir).ok();
        if overlaps_path(&data_dir, phys.as_deref(), &path)
            || overlaps_path(&data_dir, phys.as_deref(), &resolved)
        {
            return Err(format!("Unsafe install folder: {}", raw.display()));
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{InstallLocation, checked_path, checked_path_for};
    use crate::win_install::{ProductSpec, RECEIPT, has_receipt};

    #[test]
    fn win_install_checked_path_protected_dirs_and_product_spec_policies() {
        assert!(checked_path(Path::new(r"C:\Users")).is_err());
        for key in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
            if let Some(val) = std::env::var_os(key) {
                assert!(checked_path(Path::new(&val)).is_err(), "{key} must fail");
            }
        }
        let sb = std::env::temp_dir().join(format!("rune-update-win-loc-{}", std::process::id()));
        std::fs::remove_dir_all(&sb).ok();
        let data = sb.join("UserData").join("my-app-data");
        std::fs::create_dir_all(&data).unwrap();
        let spec = ProductSpec::new("MyApp", "com.example.myapp", "my-app.exe", "2.0.0")
            .with_app_artifact("myapp", "desktop-rune")
            .with_accepted_artifacts(vec!["desktop".into()])
            .with_allowed_existing_exes(vec!["legacy-myapp.exe".into()])
            .with_protected_data_dirs(vec![data.clone()]);
        assert!(
            checked_path_for(&spec, &data).is_err()
                && checked_path_for(&spec, data.parent().unwrap()).is_err()
                && checked_path_for(&spec, &data.join("sub")).is_err()
        );
        if let Some(appdata) = std::env::var_os("APPDATA") {
            assert!(checked_path_for(&spec, &PathBuf::from(appdata).join(&spec.app_id)).is_err());
        }
        let dir = sb.join("InstallDir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("legacy-myapp.exe"), b"MZ").unwrap();
        let expected_dir = super::physical(&dir).expect("physical InstallDir");
        assert_eq!(
            InstallLocation::resolve(&spec, Some(&dir)).unwrap().root(),
            expected_dir.as_path()
        );
        let json = rune_json::json!({
            "app": "myapp",
            "artifact": "desktop",
            "channel": "stable",
            "method": "direct",
            "root": dir.to_string_lossy().into_owned(),
        });
        std::fs::write(dir.join(RECEIPT), rune_json::to_vec(&json).unwrap()).unwrap();
        assert!(has_receipt(&spec, &dir));
        std::fs::remove_dir_all(&sb).ok();
    }

    #[test]
    fn install_location_rejects_overlap_with_unaffiliated_channels_and_apps() {
        use rune_core::win_reg::CURRENT_USER;

        use crate::win_install::registry;

        struct RegGuard(String);
        impl Drop for RegGuard {
            fn drop(&mut self) {
                CURRENT_USER.remove_tree(&self.0).ok();
            }
        }
        struct DirGuard(PathBuf);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        let pid = std::process::id();
        let sb = std::env::temp_dir().join(format!("rune-update-win-overlap-{pid}"));
        std::fs::remove_dir_all(&sb).ok();
        let _dir_guard = DirGuard(sb.clone());
        let reg_base = format!(r"Software\RuneUpdateTest\WinLocOverlap-{pid}");
        CURRENT_USER.remove_tree(&reg_base).ok();
        let _reg_guard = RegGuard(reg_base.clone());

        let stable_root = sb.join("Demo");
        let test_root = sb.join("Demo Test");
        let beta_root = sb.join("Demo Beta");
        let other_root = sb.join("OtherVendor");
        let stale_root = sb.join("Demo Stale");
        for dir in [
            &stable_root,
            &test_root,
            &beta_root,
            &other_root,
            &stale_root,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let stable = ProductSpec::new("Demo", "com.example.demo", "demo.exe", "1.0.0");
        let test_ch = ProductSpec::new("Demo Test", "com.example.demo.test", "demo.exe", "1.0.0");
        let beta_ch = ProductSpec::new(
            "Demo Beta",
            "com.example.demo.beta",
            "demo-beta.exe",
            "1.0.0",
        );
        let other = ProductSpec::new("Other", "com.other.vendor", "vendor.exe", "2.0.0");
        let stale = ProductSpec::new("Demo Stale", "com.example.demo.stale", "demo.exe", "1.0.0");

        std::fs::write(stable_root.join("demo.exe"), b"MZ").unwrap();
        std::fs::write(test_root.join("demo.exe"), b"MZ").unwrap();
        std::fs::write(beta_root.join("demo-beta.exe"), b"MZ").unwrap();
        std::fs::write(other_root.join("vendor.exe"), b"MZ").unwrap();

        registry::write_entry_under(&reg_base, &stable, &stable_root, 100).unwrap();
        registry::write_entry_under(&reg_base, &test_ch, &test_root, 100).unwrap();
        registry::write_entry_under(&reg_base, &beta_ch, &beta_root, 100).unwrap();
        registry::write_entry_under(&reg_base, &other, &other_root, 100).unwrap();
        registry::write_entry_under(&reg_base, &stale, &stale_root, 100).unwrap();

        // Family discovery stays empty for the default spec, while overlap protection still fires.
        assert!(registry::other_entries_under(&reg_base, &stable).is_empty());
        assert!(InstallLocation::resolve_under(&reg_base, &stable, Some(&stable_root)).is_ok());

        for (target, expected_owner) in [
            (test_root.as_path(), "com.example.demo.test"),
            (beta_root.as_path(), "com.example.demo.beta"),
            (other_root.as_path(), "com.other.vendor"),
        ] {
            let err = InstallLocation::resolve_under(&reg_base, &stable, Some(target)).unwrap_err();
            assert!(err.contains(expected_owner), "target={target:?} err={err}");
        }
        let sub_err =
            InstallLocation::resolve_under(&reg_base, &stable, Some(&other_root.join("sub")))
                .unwrap_err();
        assert!(sub_err.contains("com.other.vendor"), "err={sub_err}");

        // Stale entry pointing to an empty directory without an executable/receipt does not block.
        assert!(InstallLocation::resolve_under(&reg_base, &stable, Some(&stale_root)).is_ok());
    }
}
