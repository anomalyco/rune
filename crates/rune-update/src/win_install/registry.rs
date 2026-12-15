//! Per-user Windows registry keys (`HKCU` Uninstall entry, URL protocol scheme, notification
//! identity, and Group Policy `DisableUpdates` check).

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

use super::product::ProductSpec;
use super::scheme::same_path;

/// Standard `HKCU` Uninstall registry subkey.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

fn entry_key_under(base: &str, id: &str) -> String {
    format!(r"{base}\{id}")
}

/// Checks `HKLM\<policy_subkey>` and `HKCU\<policy_subkey>` for a non-zero `DisableUpdates` DWORD.
pub fn updates_disabled_by_policy(policy_subkey: &str) -> bool {
    if policy_subkey.is_empty() {
        return false;
    }
    [LOCAL_MACHINE, CURRENT_USER].into_iter().any(|hive| {
        hive.open(policy_subkey)
            .and_then(|key| key.get_u32("DisableUpdates"))
            .is_ok_and(|v| v != 0)
    })
}

/// Writes the Apps & features uninstall entry under `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\<app_id>`.
pub fn write_entry(spec: &ProductSpec, root: &Path, size_kb: u32) -> Result<(), String> {
    write_entry_under(UNINSTALL_KEY, spec, root, size_kb)
}

/// Writes an Apps & features uninstall entry under an explicit `HKCU\<base_key>\<app_id>` path
/// (useful for isolated tests that must not touch the user's real Uninstall registry hive).
pub fn write_entry_under(
    base_key: &str,
    spec: &ProductSpec,
    root: &Path,
    size_kb: u32,
) -> Result<(), String> {
    let key = CURRENT_USER
        .create(entry_key_under(base_key, &spec.app_id))
        .map_err(|e| format!("uninstall entry: {e}"))?;
    let exe = root.join(&spec.exe);
    let exe = exe.to_string_lossy();
    let mut strings = vec![
        ("DisplayName", spec.name.clone()),
        ("DisplayVersion", spec.version.clone()),
        ("DisplayIcon", format!("{exe},0")),
        ("Publisher", spec.publisher.clone()),
        ("InstallLocation", root.to_string_lossy().into_owned()),
        ("UninstallString", format!("\"{exe}\" --uninstall")),
        (
            "QuietUninstallString",
            format!("\"{exe}\" --uninstall --quiet"),
        ),
    ];
    if !spec.homepage.is_empty() {
        strings.push(("URLInfoAbout", spec.homepage.clone()));
    }
    for (name, value) in strings {
        key.set_string(name, value)
            .map_err(|e| format!("uninstall entry {name}: {e}"))?;
    }
    for (name, value) in [
        ("NoModify", 1u32),
        ("NoRepair", 1),
        ("EstimatedSize", size_kb),
    ] {
        key.set_u32(name, value)
            .map_err(|e| format!("uninstall entry {name}: {e}"))?;
    }
    Ok(())
}

/// Reads `DisplayVersion` from `HKCU\<base_key>\<app_id>`.
pub fn read_display_version_under(base_key: &str, id: &str) -> Option<String> {
    CURRENT_USER
        .open(entry_key_under(base_key, id))
        .ok()?
        .get_string("DisplayVersion")
        .ok()
}

/// Returns sibling uninstall key names in `spec`'s family installed for the current user.
pub fn other_entries(spec: &ProductSpec) -> Vec<String> {
    other_entries_under(UNINSTALL_KEY, spec)
}

/// Returns sibling uninstall key names in `spec`'s family under `HKCU\<base_key>`.
pub fn other_entries_under(base_key: &str, spec: &ProductSpec) -> Vec<String> {
    let Ok(key) = CURRENT_USER.open(base_key) else {
        return Vec::new();
    };
    let Ok(names) = key.keys() else {
        return Vec::new();
    };
    names
        .filter(|name| name != &spec.app_id && spec.in_family(name))
        .collect()
}

/// Returns `true` when any uninstall entry in `spec`'s family points its `InstallLocation` at `root`.
pub fn entry_at(spec: &ProductSpec, root: &Path) -> bool {
    entry_at_under(UNINSTALL_KEY, spec, root)
}

/// Returns `true` when any uninstall entry in `spec`'s family under `HKCU\<base_key>` points its
/// `InstallLocation` at `root`.
pub fn entry_at_under(base_key: &str, spec: &ProductSpec, root: &Path) -> bool {
    let Ok(key) = CURRENT_USER.open(base_key) else {
        return false;
    };
    let Ok(names) = key.keys() else {
        return false;
    };
    names.filter(|name| spec.in_family(name)).any(|name| {
        key.open(&name)
            .and_then(|entry| entry.get_string("InstallLocation"))
            .is_ok_and(|location| same_path(Path::new(&location), root))
    })
}

/// Finds the registered uninstall entry under `HKCU\<base_key>` whose `InstallLocation` matches
/// `root` and reconstructs a [`ProductSpec`] enriched with `<root>\install.json` when present.
pub fn find_product_by_root_under(
    base_key: &str,
    root: &Path,
    exe: &str,
    companion_dll: Option<&str>,
    version: &str,
) -> Option<ProductSpec> {
    let uninstall = CURRENT_USER.open(base_key).ok()?;
    let names = uninstall.keys().ok()?;
    for app_id in names {
        let Ok(entry) = uninstall.open(&app_id) else {
            continue;
        };
        let Ok(location) = entry.get_string("InstallLocation") else {
            continue;
        };
        if !same_path(Path::new(&location), root) {
            continue;
        }
        let name = entry
            .get_string("DisplayName")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| app_id.clone());
        let resolved_exe = if !exe.is_empty() {
            exe.to_owned()
        } else {
            extract_exe_name_from_uninstall_entry(&entry).unwrap_or_default()
        };
        let mut spec = ProductSpec::new(name, app_id, resolved_exe, version);
        if let Ok(pub_name) = entry.get_string("Publisher")
            && !pub_name.is_empty()
        {
            spec.publisher = pub_name;
        }
        if let Ok(url) = entry.get_string("URLInfoAbout")
            && !url.is_empty()
        {
            spec.homepage = url;
        }
        if let Some(dll) = companion_dll {
            spec.companion_dll = Some(dll.to_owned());
        }
        if let Some((app, artifact, channel)) = super::receipt::read_receipt_fields(root) {
            spec.app = app;
            spec.artifact = artifact;
            spec.feed_channel = channel.clone();
            spec.build_channel = channel;
        }
        if let Some(assoc) = super::receipt::read_receipt_associations(root) {
            if assoc.shortcut_basename.is_some() {
                spec.shortcut_basename = assoc.shortcut_basename;
            }
            if let Some(scheme) = assoc.scheme {
                spec.scheme = scheme;
            }
            spec.extra_schemes = assoc.extra_schemes;
            spec.file_types = assoc.file_types;
        }
        return Some(spec);
    }
    None
}

fn extract_exe_name_from_uninstall_entry(entry: &windows_registry::Key) -> Option<String> {
    if let Ok(cmd) = entry.get_string("UninstallString") {
        let trimmed = cmd.trim();
        let prog = if let Some(rest) = trimmed.strip_prefix('"') {
            rest.split_once('"').map(|(p, _)| p)
        } else {
            trimmed.split_whitespace().next()
        };
        if let Some(name) = prog
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
        {
            return Some(name.to_owned());
        }
    }
    if let Ok(icon) = entry.get_string("DisplayIcon") {
        let path_part = icon.rsplit_once(',').map_or(icon.as_str(), |(p, _)| p);
        if let Some(name) = Path::new(path_part.trim().trim_matches('"'))
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
        {
            return Some(name.to_owned());
        }
    }
    None
}
/// Reads `InstallLocation` for `id` under `HKCU\...\Uninstall`.
pub fn entry_root(id: &str) -> Option<PathBuf> {
    entry_root_under(UNINSTALL_KEY, id)
}

/// Reads `InstallLocation` for `id` under `HKCU\<base_key>`.
pub fn entry_root_under(base_key: &str, id: &str) -> Option<PathBuf> {
    let location = CURRENT_USER
        .open(entry_key_under(base_key, id))
        .ok()?
        .get_string("InstallLocation")
        .ok()?;
    (!location.is_empty()).then(|| PathBuf::from(location))
}

/// Removes the uninstall entry for `spec` under `HKCU\...\Uninstall`.
pub fn remove_entry(spec: &ProductSpec) -> Option<String> {
    remove_entry_under(UNINSTALL_KEY, &spec.app_id)
}

/// Removes an uninstall entry under an explicit `HKCU\<base_key>\<id>`.
pub fn remove_entry_under(base_key: &str, id: &str) -> Option<String> {
    let key = entry_key_under(base_key, id);
    CURRENT_USER.open(&key).ok()?;
    CURRENT_USER
        .remove_tree(&key)
        .ok()
        .map(|()| format!(r"removed HKCU\{key}"))
}

/// Removes `HKCU\<base_key>\<id>` ONLY when its `InstallLocation` points at `root`.
pub fn remove_entry_if_ours_under(base_key: &str, id: &str, root: &Path) -> Option<String> {
    let registered = entry_root_under(base_key, id)?;
    if !same_path(&registered, root) {
        return None;
    }
    remove_entry_under(base_key, id)
}

/// Registers `scheme://` under `HKCU\Software\Classes\<scheme>` pointing at `exe`.
pub fn write_scheme(scheme: &str, name: &str, exe: &Path) -> Result<(), String> {
    super::assoc::write_scheme_under(super::assoc::CLASSES_KEY, scheme, name, exe)
}

/// Reads `shell\open\command` when `scheme` is registered as a `URL Protocol`.
pub fn scheme_command(scheme: &str) -> Option<String> {
    super::assoc::scheme_command_under(super::assoc::CLASSES_KEY, scheme)
}

/// Removes `HKCU\Software\Classes\<scheme>` only if its command points into `root`.
pub fn remove_scheme_if_ours(scheme: &str, root: &Path) -> Option<String> {
    super::assoc::remove_scheme_if_ours_under(super::assoc::CLASSES_KEY, scheme, root)
}

/// Registers `AppUserModelId\<app_id>` and `CLSID\<toast_activator>\LocalServer32`.
pub fn write_identity(spec: &ProductSpec, root: &Path) -> Result<(), String> {
    write_identity_under(super::assoc::CLASSES_KEY, spec, root)
}

/// Registers `AppUserModelId\<app_id>` and `CLSID\<toast_activator>\LocalServer32` under
/// `HKCU\<classes_base>`.
pub fn write_identity_under(
    classes_base: &str,
    spec: &ProductSpec,
    root: &Path,
) -> Result<(), String> {
    let clsid = spec.toast_activator();
    let key = CURRENT_USER
        .create(identity_key_under(classes_base, spec))
        .map_err(|e| format!("notification identity: {e}"))?;
    key.set_string("DisplayName", &spec.name)
        .map_err(|e| format!("notification identity name: {e}"))?;
    key.set_string("CustomActivator", clsid.as_str())
        .map_err(|e| format!("notification identity activator: {e}"))?;
    let icon = root.join(&spec.notification_icon);
    if !spec.notification_icon.is_empty() && icon.is_file() {
        key.set_string("IconUri", icon.to_string_lossy())
            .map_err(|e| format!("notification identity icon: {e}"))?;
    } else {
        key.remove_value("IconUri").ok();
    }
    let exe = root.join(&spec.exe);
    let exe = exe.to_string_lossy();
    CURRENT_USER
        .create(format!(r"{classes_base}\CLSID\{clsid}\LocalServer32"))
        .and_then(|k| k.set_string("", format!("\"{exe}\" --toast-activated")))
        .map_err(|e| format!("notification activator server: {e}"))?;
    Ok(())
}

fn identity_key_under(classes_base: &str, spec: &ProductSpec) -> String {
    format!(r"{classes_base}\AppUserModelId\{}", spec.app_id)
}

fn clsid_key_under(classes_base: &str, spec: &ProductSpec) -> String {
    format!(r"{classes_base}\CLSID\{}", spec.toast_activator())
}

/// Removes the toast notification identity, COM activator CLSID, and Windows notification settings.
pub fn remove_identity(spec: &ProductSpec) -> Vec<String> {
    remove_identity_under(super::assoc::CLASSES_KEY, spec, true)
}

/// Removes toast notification identity and COM activator CLSID under `HKCU\<classes_base>` (and
/// Windows notification settings when `clear_notifications_key` is `true`).
pub fn remove_identity_under(
    classes_base: &str,
    spec: &ProductSpec,
    clear_notifications_key: bool,
) -> Vec<String> {
    let mut keys = vec![
        identity_key_under(classes_base, spec),
        clsid_key_under(classes_base, spec),
    ];
    if clear_notifications_key {
        keys.push(format!(
            r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\{}",
            spec.app_id
        ));
    }
    keys.into_iter()
        .filter(|key| CURRENT_USER.open(key).is_ok() && CURRENT_USER.remove_tree(key).is_ok())
        .map(|key| format!(r"removed HKCU\{key}"))
        .collect()
}

/// Returns `true` when `HKCU\<classes_base>\CLSID\<toast_activator>\LocalServer32` points
/// inside `root`.
pub fn identity_owned_by_root_under(classes_base: &str, spec: &ProductSpec, root: &Path) -> bool {
    let local_server = format!(r"{}\LocalServer32", clsid_key_under(classes_base, spec));
    CURRENT_USER
        .open(&local_server)
        .and_then(|k| k.get_string(""))
        .is_ok_and(|cmd| super::assoc::command_points_inside(&cmd, root))
}

/// Removes toast notification identity and COM activator CLSID under `HKCU\<classes_base>` (and
/// Windows notification settings when `clear_notifications_key` is `true`) ONLY when the
/// activator's `LocalServer32` command points inside `root`.
pub fn remove_identity_if_ours_under(
    classes_base: &str,
    spec: &ProductSpec,
    root: &Path,
    clear_notifications_key: bool,
) -> Vec<String> {
    if !identity_owned_by_root_under(classes_base, spec, root) {
        return Vec::new();
    }
    remove_identity_under(classes_base, spec, clear_notifications_key)
}
