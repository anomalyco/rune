//! Windows URL scheme backend via per-user `HKCU\Software\Classes\<scheme>` (falling back to
//! `HKCR\<scheme>` for queries), executed off the UI thread via `rune_core::task::spawn`.

use std::path::{Path, PathBuf};

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)` (2).
#[allow(dead_code)]
pub(super) const HRESULT_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND)` (3).
#[allow(dead_code)]
pub(super) const HRESULT_PATH_NOT_FOUND: i32 = 0x8007_0003_u32 as i32;

#[allow(dead_code)]
pub(super) fn is_reg_not_found(hresult: i32) -> bool {
    matches!(hresult, HRESULT_FILE_NOT_FOUND | HRESULT_PATH_NOT_FOUND)
}

/// Extracts the executable path from a Windows `shell\open\command` registry string.
pub(super) fn parse_windows_command_exe(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = &rest[..end];
        return (!exe.is_empty()).then(|| PathBuf::from(exe));
    }
    // Unquoted command line: handle paths containing spaces ending with `.exe` (case-insensitive)
    // before falling back to the first whitespace-delimited token.
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let end = idx + 4;
        if end == trimmed.len() || trimmed.as_bytes()[end].is_ascii_whitespace() {
            return Some(PathBuf::from(&trimmed[..end]));
        }
    }
    let token = trimmed.split_whitespace().next()?;
    (!token.is_empty()).then(|| PathBuf::from(token))
}

/// Normalizes a Windows path for case-insensitive comparison (strips `\\?\` verbatim prefix and
/// normalizes forward slashes to backslashes).
pub(super) fn normalize_windows_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('/', "\\").to_ascii_lowercase()
}

/// Extracts the executable file stem from a Windows path, parsing both `\` and `/` separators
/// explicitly so behavior is identical on Windows, Linux, and macOS.
pub(super) fn windows_file_stem(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let file_name = stripped.rsplit(['\\', '/']).next()?.trim();
    if file_name.is_empty() {
        return None;
    }
    let stem = match file_name.rfind('.') {
        Some(dot) if dot > 0 => &file_name[..dot],
        _ => file_name,
    };
    (!stem.trim().is_empty()).then(|| stem.to_owned())
}

/// Returns `true` when two Windows executable paths refer to the same binary.
pub(super) fn windows_paths_match(a: &Path, b: &Path) -> bool {
    if normalize_windows_path(a) == normalize_windows_path(b) {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => normalize_windows_path(&ca) == normalize_windows_path(&cb),
        _ => false,
    }
}

/// Computes a human-readable handler name from a Windows scheme key's default value and executable.
pub(super) fn handler_name_from_registry(
    friendly: Option<&str>,
    scheme: &str,
    exe: Option<&Path>,
) -> Option<String> {
    if let Some(raw) = friendly {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix("URL:")
            .or_else(|| trimmed.strip_prefix("url:"))
            .unwrap_or(trimmed)
            .trim();
        if !stripped.is_empty() && !stripped.eq_ignore_ascii_case(scheme) {
            return Some(stripped.to_owned());
        }
    }
    exe.and_then(windows_file_stem)
}

#[cfg(target_os = "windows")]
mod live {
    use std::path::PathBuf;

    use super::{
        handler_name_from_registry, is_reg_not_found, parse_windows_command_exe,
        windows_paths_match,
    };
    use crate::open_url::scheme::token::{
        RegValueSnapshot, RestorePayload, UrlSchemeRestoreToken, WindowsHkcuSnapshot,
    };
    use crate::open_url::scheme::{
        Reply, UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeStatus,
    };

    #[cold]
    #[inline(never)]
    fn failed(what: &str, e: impl std::fmt::Display) -> UrlSchemeError {
        UrlSchemeError::Failed(format!("{what}: {e}"))
    }

    fn read_reg_snapshot(
        key: &windows_registry::Key,
        name: &str,
    ) -> Result<Option<RegValueSnapshot>, UrlSchemeError> {
        match key.get_value(name) {
            Ok(value) => Ok(Some(RegValueSnapshot {
                ty: u32::from(value.ty()),
                bytes: value.to_vec(),
            })),
            Err(e) if is_reg_not_found(e.code().0) => Ok(None),
            Err(e) => Err(failed(name, e)),
        }
    }

    fn read_subkey_default_snapshot(
        parent: &windows_registry::Key,
        subkey: &str,
    ) -> Result<Option<RegValueSnapshot>, UrlSchemeError> {
        let sub = match parent.open(subkey) {
            Ok(sub) => sub,
            Err(e) if is_reg_not_found(e.code().0) => return Ok(None),
            Err(e) => return Err(failed(subkey, e)),
        };
        read_reg_snapshot(&sub, "")
    }

    fn snapshot_hkcu(scheme: &str) -> Result<WindowsHkcuSnapshot, UrlSchemeError> {
        let path = format!("Software\\Classes\\{scheme}");
        let key = match windows_registry::CURRENT_USER.open(&path) {
            Ok(key) => key,
            Err(e) if is_reg_not_found(e.code().0) => return Ok(WindowsHkcuSnapshot::Absent),
            Err(e) => return Err(failed(&path, e)),
        };
        Ok(WindowsHkcuSnapshot::Present {
            def: read_reg_snapshot(&key, "")?,
            proto: read_reg_snapshot(&key, "URL Protocol")?,
            icon: read_subkey_default_snapshot(&key, "DefaultIcon")?,
            cmd: read_subkey_default_snapshot(&key, "shell\\open\\command")?,
        })
    }

    fn read_handler_from_key(
        root: &windows_registry::Key,
        subkey_path: &str,
        id_label: String,
        scheme: &str,
        current_exe: Option<&PathBuf>,
    ) -> Result<Option<UrlSchemeHandler>, UrlSchemeError> {
        let key = match root.open(subkey_path) {
            Ok(k) => k,
            Err(e) if is_reg_not_found(e.code().0) => return Ok(None),
            Err(e) => return Err(failed(subkey_path, e)),
        };
        // Windows requires a `URL Protocol` value on a URI scheme class key.
        match key.get_value("URL Protocol") {
            Ok(_) => {}
            Err(e) if is_reg_not_found(e.code().0) => return Ok(None),
            Err(e) => return Err(failed("URL Protocol", e)),
        }
        let cmd_key = match key.open("shell\\open\\command") {
            Ok(k) => k,
            Err(e) if is_reg_not_found(e.code().0) => return Ok(None),
            Err(e) => return Err(failed("shell\\open\\command", e)),
        };
        let cmd = match cmd_key.get_string("") {
            Ok(s) => s,
            Err(e) if is_reg_not_found(e.code().0) => return Ok(None),
            Err(e) => return Err(failed("shell\\open\\command", e)),
        };
        let Some(exe) = parse_windows_command_exe(&cmd) else { return Ok(None) };
        let friendly = key.get_string("").ok();
        let name = handler_name_from_registry(friendly.as_deref(), scheme, Some(&exe));
        let is_current_app = current_exe.is_some_and(|cur| windows_paths_match(&exe, cur));
        Ok(Some(UrlSchemeHandler { name, path: Some(exe), id: Some(id_label), is_current_app }))
    }

    fn query_status_sync(scheme: &str) -> Result<UrlSchemeStatus, UrlSchemeError> {
        let current_exe = std::env::current_exe().ok();
        let can_claim = current_exe.is_some();
        let hkcu_sub = format!("Software\\Classes\\{scheme}");
        let handler = match read_handler_from_key(
            windows_registry::CURRENT_USER,
            &hkcu_sub,
            format!("HKCU\\{hkcu_sub}"),
            scheme,
            current_exe.as_ref(),
        )? {
            Some(h) => Some(h),
            None => read_handler_from_key(
                windows_registry::CLASSES_ROOT,
                scheme,
                format!("HKCR\\{scheme}"),
                scheme,
                current_exe.as_ref(),
            )?,
        };
        Ok(UrlSchemeStatus { handler, can_claim })
    }

    /// Points `scheme` at this executable for the user, as an installer would.
    fn write_registry(scheme: &str) -> Result<(), UrlSchemeError> {
        let exe = std::env::current_exe().map_err(|e| failed("current exe", e))?;
        let exe = exe.to_string_lossy();
        if exe.is_empty() || exe.chars().any(|c| matches!(c, '"' | '\0' | '\r' | '\n')) {
            return Err(UrlSchemeError::Failed(
                "executable path cannot be represented in the Windows registry".into(),
            ));
        }
        let classes = windows_registry::CURRENT_USER
            .create(format!("Software\\Classes\\{scheme}"))
            .map_err(|e| failed(scheme, e))?;
        classes.set_string("", format!("URL:{scheme}")).map_err(|e| failed(scheme, e))?;
        classes.set_string("URL Protocol", "").map_err(|e| failed("URL Protocol", e))?;
        let set = |path: &str, value: String| {
            classes
                .create(path)
                .and_then(|k| k.set_string("", value))
                .map_err(|e| failed(path, e))
        };
        set("DefaultIcon", format!("\"{exe}\",0"))?;
        set("shell\\open\\command", format!("\"{exe}\" \"%1\""))?;
        Ok(())
    }

    fn key_is_empty(key: &windows_registry::Key) -> Result<bool, UrlSchemeError> {
        let has_keys = key.keys().map_err(|e| failed("enumerate keys", e))?.next().is_some();
        if has_keys {
            return Ok(false);
        }
        let has_vals = key.values().map_err(|e| failed("enumerate values", e))?.next().is_some();
        Ok(!has_vals)
    }

    /// Deletes a subkey only if it has neither child keys nor values, so unrelated keys/values
    /// written by other tools or users are never wiped.
    fn remove_key_if_empty(
        parent: &windows_registry::Key,
        subkey: &str,
    ) -> Result<(), UrlSchemeError> {
        let sub = match parent.open(subkey) {
            Ok(k) => k,
            Err(e) if is_reg_not_found(e.code().0) => return Ok(()),
            Err(e) => return Err(failed(subkey, e)),
        };
        let empty = key_is_empty(&sub)?;
        drop(sub);
        if empty {
            match parent.remove_tree(subkey) {
                Ok(()) => {}
                Err(e) if is_reg_not_found(e.code().0) => {}
                Err(e) => return Err(failed(subkey, e)),
            }
        }
        Ok(())
    }

    fn restore_value(
        key: &windows_registry::Key,
        name: &str,
        snap: Option<&RegValueSnapshot>,
    ) -> Result<(), UrlSchemeError> {
        match snap {
            Some(v) => key
                .set_bytes(name, windows_registry::Type::from(v.ty), &v.bytes)
                .map_err(|e| failed(name, e)),
            None => match key.remove_value(name) {
                Ok(()) => Ok(()),
                Err(e) if is_reg_not_found(e.code().0) => Ok(()),
                Err(e) => Err(failed(name, e)),
            },
        }
    }

    /// Restores a subkey's default value (`""`), or deletes ONLY the default value and prunes
    /// empty ancestor subkeys bottom-up without wiping unrelated values or sibling keys.
    fn restore_subkey_default(
        parent: &windows_registry::Key,
        subkey_chain: &[&str],
        snap: Option<&RegValueSnapshot>,
    ) -> Result<(), UrlSchemeError> {
        let full = subkey_chain.join("\\");
        match snap {
            Some(v) => {
                let sub = parent.create(&full).map_err(|e| failed(&full, e))?;
                sub.set_bytes("", windows_registry::Type::from(v.ty), &v.bytes)
                    .map_err(|e| failed(&full, e))
            }
            None => {
                match parent.options().read().write().open(&full) {
                    Ok(sub) => match sub.remove_value("") {
                        Ok(()) => {}
                        Err(e) if is_reg_not_found(e.code().0) => {}
                        Err(e) => return Err(failed(&full, e)),
                    },
                    Err(e) if is_reg_not_found(e.code().0) => return Ok(()),
                    Err(e) => return Err(failed(&full, e)),
                }
                for depth in (1..=subkey_chain.len()).rev() {
                    let prefix = subkey_chain[..depth].join("\\");
                    remove_key_if_empty(parent, &prefix)?;
                }
                Ok(())
            }
        }
    }

    fn restore_sync(
        scheme: &str,
        previous: Option<&UrlSchemeRestoreToken>,
    ) -> Result<UrlSchemeRestore, UrlSchemeError> {
        let snapshot = match previous {
            Some(tok) => match tok.decode_for_scheme(scheme)? {
                RestorePayload::Windows(snap) => snap,
                _ => {
                    return Err(UrlSchemeError::Failed(
                        "restore token is for a different platform".into(),
                    ));
                }
            },
            None => WindowsHkcuSnapshot::Absent,
        };

        let status = query_status_sync(scheme)?;
        if !status.handler.as_ref().is_some_and(|h| h.is_current_app) {
            return Ok(UrlSchemeRestore::NotCurrentDefault);
        }

        let hkcu_sub = format!("Software\\Classes\\{scheme}");
        match snapshot {
            WindowsHkcuSnapshot::Absent => {
                match windows_registry::CURRENT_USER.options().read().write().open(&hkcu_sub) {
                    Ok(classes) => {
                        restore_value(&classes, "", None)?;
                        restore_value(&classes, "URL Protocol", None)?;
                        restore_subkey_default(&classes, &["DefaultIcon"], None)?;
                        restore_subkey_default(&classes, &["shell", "open", "command"], None)?;
                    }
                    Err(e) if is_reg_not_found(e.code().0) => {
                        return Ok(UrlSchemeRestore::Restored);
                    }
                    Err(e) => return Err(failed(&hkcu_sub, e)),
                }
                remove_key_if_empty(windows_registry::CURRENT_USER, &hkcu_sub)?;
                Ok(UrlSchemeRestore::Restored)
            }
            WindowsHkcuSnapshot::Present { def, proto, icon, cmd } => {
                let classes = windows_registry::CURRENT_USER
                    .create(&hkcu_sub)
                    .map_err(|e| failed(&hkcu_sub, e))?;
                restore_value(&classes, "", def.as_ref())?;
                restore_value(&classes, "URL Protocol", proto.as_ref())?;
                restore_subkey_default(&classes, &["DefaultIcon"], icon.as_ref())?;
                restore_subkey_default(&classes, &["shell", "open", "command"], cmd.as_ref())?;
                Ok(UrlSchemeRestore::Restored)
            }
        }
    }

    pub(in super::super) fn register(scheme: String, reply: Reply<()>) {
        // Registry writes go through antivirus filters; keep them off the UI thread.
        let answer = reply.clone();
        let spawned =
            rune_core::task::spawn("rune url scheme", move || answer.send(write_registry(&scheme)));
        if let Err(e) = spawned {
            reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
        }
    }

    pub(in super::super) fn status(scheme: String, reply: Reply<UrlSchemeStatus>) {
        let answer = reply.clone();
        let spawned = rune_core::task::spawn("rune url scheme", move || {
            answer.send(query_status_sync(&scheme));
        });
        if let Err(e) = spawned {
            reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
        }
    }

    pub(in super::super) fn claim(scheme: String, reply: Reply<UrlSchemeRestoreToken>) {
        let answer = reply.clone();
        let spawned = rune_core::task::spawn("rune url scheme", move || {
            let result = (|| -> Result<UrlSchemeRestoreToken, UrlSchemeError> {
                let snapshot = snapshot_hkcu(&scheme)?;
                // Validate the serialized restore token BEFORE mutating the registry so claim
                // can never succeed with an undecodable token.
                let token =
                    UrlSchemeRestoreToken::encode(&scheme, &RestorePayload::Windows(snapshot))?;
                write_registry(&scheme)?;
                Ok(token)
            })();
            answer.send(result);
        });
        if let Err(e) = spawned {
            reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
        }
    }

    pub(in super::super) fn restore(
        scheme: String,
        previous: Option<UrlSchemeRestoreToken>,
        reply: Reply<UrlSchemeRestore>,
    ) {
        let answer = reply.clone();
        let spawned = rune_core::task::spawn("rune url scheme", move || {
            answer.send(restore_sync(&scheme, previous.as_ref()));
        });
        if let Err(e) = spawned {
            reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
        }
    }
}

#[cfg(target_os = "windows")]
pub(super) use live::{claim, register, restore, status};