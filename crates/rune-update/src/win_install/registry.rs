//! Per-user Windows registry keys (`HKCU` Uninstall entry, URL protocol scheme, notification
//! identity, and Group Policy `DisableUpdates` check).

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use rune_core::win_reg::{CURRENT_USER, LOCAL_MACHINE, RegKey};
use rune_win32::Win32::System::Registry::{REG_DWORD, REG_EXPAND_SZ, REG_QWORD, REG_SZ};

use super::product::ProductSpec;
use super::scheme::same_path;

/// Standard `HKCU` Uninstall registry subkey.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

fn entry_key_under(base: &str, id: &str) -> String {
    format!(r"{base}\{id}")
}

fn read_u32_lossless(key: &RegKey, name: &str) -> Option<u32> {
    if let Ok(v) = key.get_u32(name) {
        return Some(v);
    }
    let val = key.get_value(name).ok()?;
    match (val.ty(), val.as_bytes()) {
        (REG_DWORD, bytes) => Some(u32::from_le_bytes(bytes.try_into().ok()?)),
        (REG_QWORD, bytes) => u32::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok(),
        _ => None,
    }
}

/// Reads a `REG_SZ` or `REG_EXPAND_SZ` value strictly: trims only trailing UTF-16 NULs and rejects
/// odd byte lengths, interior NULs, and unpaired UTF-16 surrogates.
fn read_strict_string(key: &RegKey, name: &str) -> Option<String> {
    let val = key.get_value(name).ok()?;
    if val.ty() != REG_SZ && val.ty() != REG_EXPAND_SZ {
        return None;
    }
    let bytes = val.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let wide: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let trimmed_len = wide.iter().rposition(|&u| u != 0).map_or(0, |i| i + 1);
    let trimmed = &wide[..trimmed_len];
    if trimmed.contains(&0) {
        return None;
    }
    String::from_utf16(trimmed).ok()
}

/// Checks `HKLM\<policy_subkey>` and `HKCU\<policy_subkey>` for a non-zero `DisableUpdates` value
/// (`REG_DWORD`, or `REG_QWORD` fitting in `u32`).
pub fn updates_disabled_by_policy(policy_subkey: &str) -> bool {
    if policy_subkey.is_empty() {
        return false;
    }
    [LOCAL_MACHINE, CURRENT_USER].into_iter().any(|hive| {
        hive.open(policy_subkey)
            .ok()
            .and_then(|key| read_u32_lossless(&key, "DisableUpdates"))
            .is_some_and(|v| v != 0)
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
        .create(&entry_key_under(base_key, &spec.app_id))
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
        key.set_string(name, &value)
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
        .open(&entry_key_under(base_key, id))
        .ok()?
        .get_string("DisplayVersion")
        .ok()
}

/// Returns `(key_name, InstallLocation, exe_name)` for every uninstall entry under
/// `HKCU\<base_key>` whose key is not `app_id` (ASCII case-insensitive), independent of
/// [`ProductSpec`] family discovery.
pub(crate) fn all_other_entries_under(
    base_key: &str,
    app_id: &str,
) -> Vec<(String, PathBuf, Option<String>)> {
    let Ok(key) = CURRENT_USER.open(base_key) else {
        return Vec::new();
    };
    let Ok(names) = key.subkey_names() else {
        return Vec::new();
    };
    names
        .into_iter()
        .filter(|name| !name.eq_ignore_ascii_case(app_id))
        .filter_map(|name| {
            let entry = key.open(&name).ok()?;
            let loc = read_strict_string(&entry, "InstallLocation")?;
            if loc.is_empty() {
                return None;
            }
            let exe = extract_exe_name_from_uninstall_entry(&entry);
            Some((name, PathBuf::from(loc), exe))
        })
        .collect()
}

/// Returns `true` when any uninstall entry under `HKCU\<base_key>` other than `spec.app_id` or
/// an explicit entry in `spec.family_ids` points its `InstallLocation` at `root`.
#[cfg(any(test, feature = "in-app"))]
pub(crate) fn foreign_entry_at_under(base_key: &str, spec: &ProductSpec, root: &Path) -> bool {
    all_other_entries_under(base_key, &spec.app_id)
        .into_iter()
        .any(|(name, loc, _)| {
            !spec
                .family_ids
                .iter()
                .any(|id| !id.is_empty() && name.eq_ignore_ascii_case(id))
                && same_path(&loc, root)
        })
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
    let Ok(names) = key.subkey_names() else {
        return Vec::new();
    };
    names
        .into_iter()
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
    let Ok(names) = key.subkey_names() else {
        return false;
    };
    names.into_iter().filter(|name| spec.in_family(name)).any(|name| {
        key.open(&name)
            .ok()
            .and_then(|entry| read_strict_string(&entry, "InstallLocation"))
            .is_some_and(|location| same_path(Path::new(&location), root))
    })
}

/// Returns `true` when an uninstall entry under `HKCU\<base_key>` whose key is `spec.app_id` or
/// an explicit entry in `spec.family_ids` (never matching via `family_prefix`) points its
/// `InstallLocation` at `root`.
#[cfg(any(test, feature = "in-app"))]
pub(crate) fn owned_entry_at_under(base_key: &str, spec: &ProductSpec, root: &Path) -> bool {
    std::iter::once(spec.app_id.as_str())
        .chain(spec.family_ids.iter().map(String::as_str))
        .filter(|id| !id.is_empty() && !id.contains(['\\', '/', '\0']))
        .any(|id| entry_root_under(base_key, id).is_some_and(|loc| same_path(&loc, root)))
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
    let names = uninstall.subkey_names().ok()?;
    for app_id in names {
        let Ok(entry) = uninstall.open(&app_id) else {
            continue;
        };
        let Some(location) = read_strict_string(&entry, "InstallLocation") else {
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

fn extract_exe_name_from_uninstall_entry(entry: &RegKey) -> Option<String> {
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
    let key = CURRENT_USER.open(&entry_key_under(base_key, id)).ok()?;
    let location = read_strict_string(&key, "InstallLocation")?;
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
        .create(&identity_key_under(classes_base, spec))
        .map_err(|e| format!("notification identity: {e}"))?;
    key.set_string("DisplayName", &spec.name)
        .map_err(|e| format!("notification identity name: {e}"))?;
    key.set_string("CustomActivator", clsid.as_str())
        .map_err(|e| format!("notification identity activator: {e}"))?;
    let icon = root.join(&spec.notification_icon);
    if !spec.notification_icon.is_empty() && icon.is_file() {
        key.set_string("IconUri", &icon.to_string_lossy())
            .map_err(|e| format!("notification identity icon: {e}"))?;
    } else {
        key.remove_value("IconUri").ok();
    }
    let exe = root.join(&spec.exe);
    let exe = exe.to_string_lossy();
    CURRENT_USER
        .create(&format!(r"{classes_base}\CLSID\{clsid}\LocalServer32"))
        .and_then(|k| k.set_string("", &format!("\"{exe}\" --toast-activated")))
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use rune_core::win_reg::CURRENT_USER;
    use rune_win32::Win32::System::Registry::{REG_DWORD, REG_EXPAND_SZ, REG_QWORD, REG_SZ};

    use super::super::product::ProductSpec;
    use super::{
        entry_at_under, entry_root_under, other_entries_under, owned_entry_at_under,
        remove_entry_if_ours_under, updates_disabled_by_policy, write_entry_under,
    };

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempKey(String);

    impl TempKey {
        fn new(tag: &str) -> Self {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = format!(
                r"Software\RuneUpdateTest\WinReg-{tag}-{}-{seq}",
                std::process::id()
            );
            CURRENT_USER.remove_tree(&path).ok();
            Self(path)
        }
    }

    impl Drop for TempKey {
        fn drop(&mut self) {
            CURRENT_USER.remove_tree(&self.0).ok();
        }
    }

    fn utf16_bytes(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn disable_updates_policy_accepts_dword_and_u32_range_qword() {
        let base = TempKey::new("policy");
        assert!(!updates_disabled_by_policy(&base.0));
        let key = CURRENT_USER.create(&base.0).expect("create policy key");

        key.set_bytes("DisableUpdates", REG_DWORD, &0u32.to_le_bytes())
            .unwrap();
        assert!(!updates_disabled_by_policy(&base.0));

        key.set_bytes("DisableUpdates", REG_DWORD, &1u32.to_le_bytes())
            .unwrap();
        assert!(updates_disabled_by_policy(&base.0));

        key.set_bytes("DisableUpdates", REG_QWORD, &0u64.to_le_bytes())
            .unwrap();
        assert!(!updates_disabled_by_policy(&base.0));

        key.set_bytes("DisableUpdates", REG_QWORD, &1u64.to_le_bytes())
            .unwrap();
        assert!(updates_disabled_by_policy(&base.0));

        key.set_bytes(
            "DisableUpdates",
            REG_QWORD,
            &u64::from(u32::MAX).to_le_bytes(),
        )
        .unwrap();
        assert!(updates_disabled_by_policy(&base.0));

        key.set_bytes(
            "DisableUpdates",
            REG_QWORD,
            &(u64::from(u32::MAX) + 1).to_le_bytes(),
        )
        .unwrap();
        assert!(!updates_disabled_by_policy(&base.0));

        key.set_string("DisableUpdates", "1").unwrap();
        assert!(!updates_disabled_by_policy(&base.0));
    }

    #[test]
    fn install_location_ownership_rejects_interior_nul_odd_len_and_unpaired_surrogate() {
        let base = TempKey::new("install-loc");
        let id = "com.example.demo";
        let entry_path = format!(r"{}\{id}", base.0);
        let root = Path::new(r"C:\Apps\Demo");
        let entry = CURRENT_USER.create(&entry_path).expect("create entry key");

        let mut valid: Vec<u16> = r"C:\Apps\Demo".encode_utf16().collect();
        valid.push(0);
        entry
            .set_bytes("InstallLocation", REG_SZ, &utf16_bytes(&valid))
            .unwrap();
        assert_eq!(entry_root_under(&base.0, id), Some(PathBuf::from(root)));

        valid.push(0);
        entry
            .set_bytes("InstallLocation", REG_EXPAND_SZ, &utf16_bytes(&valid))
            .unwrap();
        assert_eq!(entry_root_under(&base.0, id), Some(PathBuf::from(root)));

        let mut interior_nul: Vec<u16> = r"C:\Apps\Demo".encode_utf16().collect();
        interior_nul.push(0);
        interior_nul.extend(r"\Other".encode_utf16());
        interior_nul.push(0);
        entry
            .set_bytes("InstallLocation", REG_SZ, &utf16_bytes(&interior_nul))
            .unwrap();
        assert_eq!(entry_root_under(&base.0, id), None);
        assert_eq!(remove_entry_if_ours_under(&base.0, id, root), None);
        assert!(CURRENT_USER.open(&entry_path).is_ok());

        entry
            .set_bytes("InstallLocation", REG_SZ, &[b'C', 0, b':'])
            .unwrap();
        assert_eq!(entry_root_under(&base.0, id), None);
        assert_eq!(remove_entry_if_ours_under(&base.0, id, root), None);
        assert!(CURRENT_USER.open(&entry_path).is_ok());

        let mut surrogate: Vec<u16> = r"C:\Apps\".encode_utf16().collect();
        surrogate.push(0xD800);
        surrogate.push(0);
        entry
            .set_bytes("InstallLocation", REG_SZ, &utf16_bytes(&surrogate))
            .unwrap();
        assert_eq!(entry_root_under(&base.0, id), None);
        assert_eq!(remove_entry_if_ours_under(&base.0, id, root), None);
        assert!(CURRENT_USER.open(&entry_path).is_ok());
    }

    #[test]
    fn family_and_owned_entries_isolate_suffix_channels() {
        let base = TempKey::new("family-isolate");
        let stable_root = Path::new(r"C:\Apps\Demo");
        let test_root = Path::new(r"C:\Apps\Demo Test");
        let legacy_root = Path::new(r"C:\Apps\Demo Legacy");

        let stable = ProductSpec::new("Demo", "com.example.demo", "demo.exe", "1.0.0");
        let test_ch = ProductSpec::new("Demo Test", "com.example.demo.test", "demo.exe", "1.0.0");
        let legacy = ProductSpec::new("Demo Legacy", "com.example.legacy", "demo.exe", "0.9.0");
        write_entry_under(&base.0, &stable, stable_root, 100).unwrap();
        write_entry_under(&base.0, &test_ch, test_root, 100).unwrap();
        write_entry_under(&base.0, &legacy, legacy_root, 100).unwrap();

        assert!(other_entries_under(&base.0, &stable).is_empty());
        assert!(entry_at_under(&base.0, &stable, stable_root));
        assert!(!entry_at_under(&base.0, &stable, test_root));
        assert!(!entry_at_under(&base.0, &stable, legacy_root));
        assert!(owned_entry_at_under(&base.0, &stable, stable_root));
        assert!(!owned_entry_at_under(&base.0, &stable, test_root));
        assert!(!owned_entry_at_under(&base.0, &stable, legacy_root));

        let prefixed = stable
            .clone()
            .with_family("com.example.demo", vec!["com.example.legacy".to_owned()]);
        let mut others = other_entries_under(&base.0, &prefixed);
        others.sort();
        assert_eq!(others, vec!["com.example.demo.test", "com.example.legacy"]);
        assert!(entry_at_under(&base.0, &prefixed, test_root));
        assert!(owned_entry_at_under(&base.0, &prefixed, stable_root));
        assert!(owned_entry_at_under(&base.0, &prefixed, legacy_root));
        assert!(!owned_entry_at_under(&base.0, &prefixed, test_root));

        let bogus = ProductSpec::new("Demo", "", "demo.exe", "1.0.0").with_family(
            "",
            vec![
                String::new(),
                r"..\other".to_owned(),
                "a/b".to_owned(),
                "a\0b".to_owned(),
            ],
        );
        assert!(!owned_entry_at_under(&base.0, &bogus, stable_root));
    }
}
