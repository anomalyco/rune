//! Generic per-user Windows installation, registration, shortcut, URL scheme, PE version, and
//! build-script resource embedding primitives.
//!
//! Contains zero application-specific constants or Electron migration logic: host applications
//! supply a [`ProductSpec`] describing their executable, optional companion library, AppUserModelID,
//! URL scheme, and channel pair.

// Workspace lints deny unsafe_code here; narrow Win32/COM FFI leaf functions opt in locally.

pub mod product;
#[cfg(all(
    feature = "win-resources",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod resources;

#[cfg(all(windows, feature = "win-install"))]
pub mod folders;
#[cfg(all(windows, feature = "win-install"))]
pub mod location;
#[cfg(all(windows, feature = "win-install"))]
pub mod process;
#[cfg(all(windows, feature = "win-install"))]
pub mod ready;
#[cfg(all(windows, feature = "win-install"))]
pub mod receipt;
#[cfg(all(windows, feature = "win-install"))]
pub mod registry;
#[cfg(all(windows, feature = "win-install"))]
pub mod scheme;
#[cfg(all(windows, feature = "win-install"))]
pub mod shortcut;

pub use product::{DEFAULT_NOTIFICATION_ICON, ProductIdentity, ProductSpec, folder_of};

#[cfg(all(windows, feature = "win-install"))]
pub use self::ops::{
    Identity, default_root, installed_root, other_installs, refresh, refresh_under, register,
    remove_dir, repair_scheme, settle_identity, unregister,
};
#[cfg(all(windows, feature = "win-install"))]
pub use location::{InstallLocation, checked_path, checked_path_for};
#[cfg(all(windows, feature = "win-install"))]
pub use process::{
    close_for_install, close_running, file_sha256, raw_command_line, running_exe,
    running_for_install, running_under,
};
#[cfg(all(windows, feature = "win-install"))]
pub use ready::{
    LEGACY_READY_GRACE, ReadyOwner, ReadySweepContext, StageReceipt, bundle_version,
    clear_stage_receipt, is_superseded_version, parse_ready_owner, process_gone, read_pe_version,
    read_stage_receipt, should_retire_legacy_staged, should_retire_ready, stage_receipt_path,
    strip_prefix_ci, write_stage_receipt, write_stage_receipt_with_channel,
};
#[cfg(all(windows, feature = "win-install"))]
pub use receipt::{RECEIPT, has_receipt, installed_by_setup, write_receipt};
#[cfg(all(windows, feature = "win-install"))]
pub use registry::{UNINSTALL_KEY, updates_disabled_by_policy};
#[cfg(all(windows, feature = "win-install"))]
pub use scheme::{SchemeWrite, command_is_current, may_write_scheme, same_path};

#[cfg(all(windows, feature = "win-install"))]
mod ops {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::product::ProductSpec;
    use super::scheme::{SchemeWrite, may_write_scheme, same_path};
    use super::{folders, registry, shortcut};

    /// Whether the running copy matches the registered per-user install or is an independent copy.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Identity {
        Installed,
        Copy,
    }

    /// Default per-user install root: `%LOCALAPPDATA%\Programs\<spec.folder>`.
    pub fn default_root(spec: &ProductSpec) -> Option<PathBuf> {
        Some(folders::user_programs()?.join(&spec.folder))
    }

    /// Sibling uninstall keys in `spec`'s family installed for the current user.
    pub fn other_installs(spec: &ProductSpec) -> Vec<String> {
        registry::other_entries(spec)
    }

    /// Registered `InstallLocation` for `spec.app_id`, if present.
    pub fn installed_root(spec: &ProductSpec) -> Option<PathBuf> {
        registry::entry_root(&spec.app_id)
    }

    /// Registers a per-user install at `root`: Start menu shortcut (and optional Desktop shortcut),
    /// Apps & features uninstall entry, URL scheme, and notification identity.
    pub fn register(spec: &ProductSpec, root: &Path, desktop_shortcut: bool) -> Result<(), String> {
        let exe = root.join(&spec.exe);
        if !exe.is_file() {
            return Err(format!("{} has no {}", root.display(), spec.exe));
        }
        let clsid = spec.toast_activator();
        let workdir = folders::profile().unwrap_or_else(|| root.to_path_buf());
        let link_file = spec.shortcut_file_name()?;
        let start = folders::programs()
            .ok_or("no Start menu folder")?
            .join(&link_file);
        shortcut::create(
            &start,
            &exe,
            &spec.app_id,
            Some(clsid.as_str()),
            &spec.name,
            &workdir,
        )?;
        if desktop_shortcut {
            let desktop = folders::desktop()
                .ok_or("no Desktop folder")?
                .join(&link_file);
            shortcut::create(
                &desktop,
                &exe,
                &spec.app_id,
                Some(clsid.as_str()),
                &spec.name,
                &workdir,
            )?;
        }
        registry::write_entry(spec, root, size_kb(root))?;
        if !spec.scheme.is_empty() {
            registry::write_scheme(&spec.scheme, &spec.name, &exe)?;
        }
        registry::write_identity(spec, root)?;
        folders::associations_changed();
        Ok(())
    }

    /// Refreshes Apps & features version/size, notification identity, and existing shortcut toast
    /// activator CLSIDs after an update swaps `root`. No-op if `root` is not registered for `spec`.
    pub fn refresh(spec: &ProductSpec, root: &Path) -> Result<bool, String> {
        if !installed_root(spec).is_some_and(|r| same_path(&r, root)) {
            return Ok(false);
        }
        registry::write_entry(spec, root, size_kb(root))?;
        registry::write_identity(spec, root)?;
        let exe = root.join(&spec.exe);
        let mut refreshed_links = false;
        if exe.is_file() {
            let clsid = spec.toast_activator();
            let link_file = spec.shortcut_file_name()?;
            for link in [folders::programs(), folders::desktop()]
                .into_iter()
                .flatten()
                .map(|dir| dir.join(&link_file))
            {
                if shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe)) {
                    shortcut::stamp_toast_clsid(&link, clsid.as_str())?;
                    refreshed_links = true;
                }
            }
        }
        if refreshed_links {
            folders::associations_changed();
        }
        Ok(true)
    }

    /// Refreshes an uninstall entry under an explicit `HKCU\<base_key>` without touching shortcuts
    /// or real shell associations (used by isolated tests).
    pub fn refresh_under(base_key: &str, spec: &ProductSpec, root: &Path) -> Result<bool, String> {
        if !registry::entry_root_under(base_key, &spec.app_id).is_some_and(|r| same_path(&r, root))
        {
            return Ok(false);
        }
        registry::write_entry_under(base_key, spec, root, size_kb(root))?;
        Ok(true)
    }

    /// Reports whether `root` is `spec`'s registered install or an independent copy.
    pub fn settle_identity(spec: &ProductSpec, root: &Path) -> Identity {
        if installed_root(spec).is_some_and(|r| same_path(&r, root)) {
            Identity::Installed
        } else {
            Identity::Copy
        }
    }

    /// Re-registers `spec.scheme` when running as the registered install outside `RUNE_DIRS_ROOT`
    /// and the scheme went missing or points elsewhere.
    pub fn repair_scheme(spec: &ProductSpec, root: &Path) -> Option<String> {
        if spec.scheme.is_empty() {
            return None;
        }
        let exe = root.join(&spec.exe);
        let running = std::env::current_exe().ok();
        let dirs_root = std::env::var_os("RUNE_DIRS_ROOT");
        let entry_root = installed_root(spec);
        let command = registry::scheme_command(&spec.scheme);
        let write = SchemeWrite {
            expected_exe: &spec.exe,
            exe_name: running.as_deref().and_then(Path::file_name),
            dirs_root: dirs_root.as_deref(),
            entry_root: entry_root.as_deref(),
            root,
            exe_present: exe.is_file(),
            command: command.as_deref(),
        };
        if !may_write_scheme(&write) {
            return None;
        }
        registry::write_scheme(&spec.scheme, &spec.name, &exe).ok()?;
        folders::associations_changed();
        Some(format!("pointed {}:// at {}", spec.scheme, exe.display()))
    }

    /// Removes shortcuts, uninstall entry, owned URL scheme, and notification identity for `spec`.
    pub fn unregister(spec: &ProductSpec, root: &Path) -> Vec<String> {
        let mut done = Vec::new();
        let exe = root.join(&spec.exe);
        let links = [
            folders::programs(),
            folders::desktop(),
            folders::taskbar_pins(),
        ];
        if let Ok(link_file) = spec.shortcut_file_name() {
            for link in links.into_iter().flatten().map(|dir| dir.join(&link_file)) {
                let ours = shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe));
                if ours && std::fs::remove_file(&link).is_ok() {
                    done.push(format!("removed {}", link.display()));
                }
            }
        }
        done.extend(registry::remove_entry(spec));
        if !spec.scheme.is_empty() {
            done.extend(registry::remove_scheme_if_ours(&spec.scheme, root));
        }
        done.extend(registry::remove_identity(spec));
        if clear_notifications(spec) {
            done.push(format!(
                "cleared {}'s notifications from the notification center",
                spec.app_id
            ));
        }
        folders::associations_changed();
        done
    }

    fn clear_notifications(spec: &ProductSpec) -> bool {
        use windows::UI::Notifications::ToastNotificationManager;
        let id = windows::core::HSTRING::from(spec.app_id.as_str());
        ToastNotificationManager::History()
            .and_then(|h| h.ClearWithId(&id))
            .is_ok()
    }

    // Windows-only: `set_readonly(false)` clears `FILE_ATTRIBUTE_READONLY`, not Unix permissions.
    #[allow(clippy::permissions_set_readonly_false)]
    fn clear_readonly_tree(root: &Path) {
        use std::os::windows::fs::MetadataExt as _;
        let mut stack = vec![(root.to_path_buf(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(meta) = std::fs::symlink_metadata(&dir) else {
                continue;
            };
            if depth > 32 || meta.file_type().is_symlink() || meta.file_attributes() & 0x0400 != 0 {
                continue;
            }
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                std::fs::set_permissions(&dir, perms).ok();
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(m) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if m.file_type().is_symlink() || m.file_attributes() & 0x0400 != 0 {
                    continue;
                }
                let mut p = m.permissions();
                if p.readonly() {
                    p.set_readonly(false);
                    std::fs::set_permissions(&path, p).ok();
                }
                if m.is_dir() {
                    stack.push((path, depth + 1));
                }
            }
        }
    }

    /// Removes `dir` recursively, clearing Windows read-only attributes and retrying briefly
    /// across transient scanner/exit holds.
    pub fn remove_dir(dir: &Path) -> bool {
        let mut cleared = false;
        for _ in 0..40 {
            match std::fs::remove_dir_all(dir) {
                Ok(()) => return true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => {
                    if !cleared {
                        clear_readonly_tree(dir);
                        cleared = true;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
        false
    }

    fn size_kb(root: &Path) -> u32 {
        fn walk(dir: &Path) -> u64 {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| match e.file_type() {
                    Ok(ft) if ft.is_symlink() => 0,
                    Ok(ft) if ft.is_dir() => walk(&e.path()),
                    Ok(_) => e.metadata().map_or(0, |m| m.len()),
                    Err(_) => 0,
                })
                .sum()
        }
        u32::try_from(walk(root) / 1024).unwrap_or(u32::MAX)
    }
}
