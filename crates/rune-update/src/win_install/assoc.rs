//! Windows per-user URL protocol scheme and file-type (`OpenWithProgids` / ProgID) registry
//! registration, refresh, and ownership-checked removal under `HKCU\Software\Classes` (or an
//! isolated test `HKCU` subtree).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use rune_core::com::HResult;
use rune_core::win_reg::CURRENT_USER;

use super::product::{ProductSpec, WinFileAssoc};

/// Standard per-user `HKCU` classes subkey (`Software\Classes`).
pub const CLASSES_KEY: &str = r"Software\Classes";

fn is_valid_registry_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('.')
        && !token.ends_with('.')
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+')
        })
}

fn is_valid_scheme(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

fn is_valid_ext(ext: &str) -> bool {
    !ext.is_empty()
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+'))
}

/// Lexically normalizes an absolute Windows drive or UNC path into a lowercased `(prefix, parts)`
/// pair, stripping verbatim `\\?\` / `\\?\UNC\` prefixes, folding `/` to `\`, and resolving `.` and
/// `..` segments. Returns `None` for empty, relative, drive-relative, device-namespace, or
/// root-escaping paths.
fn normalize_win_path(raw: &str) -> Option<(String, Vec<String>)> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let folded = raw.replace('/', "\\").to_lowercase();
    let (prefix, rest) = if let Some(unc) = folded.strip_prefix(r"\\?\unc\") {
        split_unc_prefix(unc)?
    } else {
        let stripped = folded.strip_prefix(r"\\?\").unwrap_or(&folded);
        if let Some(unc) = stripped.strip_prefix(r"\\") {
            split_unc_prefix(unc)?
        } else {
            let bytes = stripped.as_bytes();
            if bytes.len() < 2
                || !bytes[0].is_ascii_alphabetic()
                || bytes[1] != b':'
                || (bytes.len() > 2 && bytes[2] != b'\\')
            {
                return None;
            }
            (stripped[..2].to_owned(), &stripped[2..])
        }
    };
    let mut parts = Vec::new();
    for seg in rest.split('\\') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(seg.to_owned()),
        }
    }
    Some((prefix, parts))
}

fn split_unc_prefix(after_slashes: &str) -> Option<(String, &str)> {
    let (server, after_server) = after_slashes.split_once('\\')?;
    let (share, rest) = after_server
        .split_once('\\')
        .unwrap_or((after_server, ""));
    if server.is_empty()
        || matches!(server, "." | ".." | "?")
        || share.is_empty()
        || matches!(share, "." | "..")
    {
        return None;
    }
    Some((format!(r"\\{server}\{share}"), rest))
}

/// Returns `true` when a registered `shell\open\command` string invokes an executable located
/// strictly inside `root` after stripping verbatim `\\?\` prefixes, normalizing `/` to `\`, and
/// lexically resolving `.` and `..` components case-insensitively.
pub fn command_points_inside(command: &str, root: &Path) -> bool {
    let Some((root_prefix, root_parts)) = normalize_win_path(&root.to_string_lossy()) else {
        return false;
    };
    let trimmed = command.trim();
    let program = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.split_once('"') {
            Some((prog, _)) => prog,
            None => return false,
        }
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    let Some((prog_prefix, prog_parts)) = normalize_win_path(program) else {
        return false;
    };
    prog_prefix == root_prefix
        && prog_parts.len() > root_parts.len()
        && prog_parts[..root_parts.len()] == root_parts[..]
}

/// Registers a single `scheme://` URL protocol under `HKCU\<classes_base>\<scheme>`.
pub fn write_scheme_under(
    classes_base: &str,
    scheme: &str,
    name: &str,
    exe: &Path,
) -> Result<(), String> {
    if !is_valid_scheme(scheme) {
        return Err(format!("invalid URL scheme {scheme:?}"));
    }
    let exe_str = exe.to_string_lossy();
    let key = CURRENT_USER
        .create(&format!(r"{classes_base}\{scheme}"))
        .map_err(|e| format!("{scheme}: {e}"))?;
    let err = |e: HResult| format!("{scheme}: {e}");
    key.set_string("", &format!("URL:{name}")).map_err(err)?;
    key.set_string("URL Protocol", "").map_err(err)?;
    key.create("DefaultIcon")
        .and_then(|k| k.set_string("", &format!("\"{exe_str}\",0")))
        .map_err(err)?;
    key.create(r"shell\open\command")
        .and_then(|k| k.set_string("", &format!("\"{exe_str}\" \"%1\"")))
        .map_err(err)?;
    Ok(())
}

/// Registers every URL scheme in `spec.effective_schemes()` under `HKCU\<classes_base>`.
pub fn write_schemes_under(
    classes_base: &str,
    spec: &ProductSpec,
    exe: &Path,
) -> Result<(), String> {
    for scheme in spec.effective_schemes() {
        write_scheme_under(classes_base, &scheme, &spec.name, exe)?;
    }
    Ok(())
}

/// Reads `shell\open\command` under `HKCU\<classes_base>\<scheme>` when registered as a URL
/// protocol.
pub fn scheme_command_under(classes_base: &str, scheme: &str) -> Option<String> {
    if !is_valid_scheme(scheme) {
        return None;
    }
    let key = CURRENT_USER
        .open(&format!(r"{classes_base}\{scheme}"))
        .ok()?;
    key.get_string("URL Protocol").ok()?;
    key.open(r"shell\open\command")
        .and_then(|k| k.get_string(""))
        .ok()
}

/// Removes `HKCU\<classes_base>\<scheme>` only when its command points inside `root`.
pub fn remove_scheme_if_ours_under(
    classes_base: &str,
    scheme: &str,
    root: &Path,
) -> Option<String> {
    if !is_valid_scheme(scheme) {
        return None;
    }
    let path = format!(r"{classes_base}\{scheme}");
    let command = CURRENT_USER
        .open(&format!(r"{path}\shell\open\command"))
        .ok()?
        .get_string("")
        .ok()?;
    if !command_points_inside(&command, root) {
        return None;
    }
    CURRENT_USER
        .remove_tree(&path)
        .ok()
        .map(|()| format!(r"removed HKCU\{path}"))
}

/// Removes every owned URL scheme in `spec.effective_schemes()` under `HKCU\<classes_base>`.
pub fn remove_schemes_if_ours_under(
    classes_base: &str,
    spec: &ProductSpec,
    root: &Path,
) -> Vec<String> {
    spec.effective_schemes()
        .into_iter()
        .filter_map(|scheme| remove_scheme_if_ours_under(classes_base, &scheme, root))
        .collect()
}

/// Registers one file-type association under `HKCU\<classes_base>`:
/// - `HKCU\<classes_base>\<prog_id>` (description, optional MIME `Content Type`, `DefaultIcon`,
///   and `shell\open\command` = `"<exe>" "%1"`).
/// - `HKCU\<classes_base>\.<ext>\OpenWithProgids` value `<prog_id> = ""`.
pub fn write_file_assoc_under(
    classes_base: &str,
    app_id: &str,
    app_name: &str,
    assoc: &WinFileAssoc,
    exe: &Path,
) -> Result<(), String> {
    let ext = assoc.normalized_ext();
    if !is_valid_ext(&ext) {
        return Err(format!("invalid file association extension {:?}", assoc.ext));
    }
    let prog_id = assoc.effective_prog_id(app_id);
    if !is_valid_registry_token(&prog_id) {
        return Err(format!("invalid file association ProgID {prog_id:?}"));
    }
    let exe_str = exe.to_string_lossy();
    let prog_path = format!(r"{classes_base}\{prog_id}");
    let prog_key = CURRENT_USER
        .create(&prog_path)
        .map_err(|e| format!("file assoc {prog_id}: {e}"))?;
    let err = |e: HResult| format!("file assoc {prog_id}: {e}");
    prog_key
        .set_string("", &assoc.effective_description(app_name))
        .map_err(err)?;
    if !assoc.mime.trim().is_empty() {
        prog_key
            .set_string("Content Type", assoc.mime.trim())
            .map_err(err)?;
    }
    prog_key
        .create("DefaultIcon")
        .and_then(|k| k.set_string("", &format!("\"{exe_str}\",0")))
        .map_err(err)?;
    prog_key
        .create(r"shell\open\command")
        .and_then(|k| k.set_string("", &format!("\"{exe_str}\" \"%1\"")))
        .map_err(err)?;

    let ext_path = format!(r"{classes_base}\.{ext}");
    let ext_key = CURRENT_USER
        .create(&ext_path)
        .map_err(|e| format!("file assoc .{ext}: {e}"))?;
    if !assoc.mime.trim().is_empty() && ext_key.get_string("Content Type").is_err() {
        ext_key
            .set_string("Content Type", assoc.mime.trim())
            .map_err(|e| format!("file assoc .{ext} Content Type: {e}"))?;
    }
    ext_key
        .create("OpenWithProgids")
        .and_then(|k| k.set_string(&prog_id, ""))
        .map_err(|e| format!("file assoc .{ext} OpenWithProgids: {e}"))?;
    Ok(())
}

/// Registers every file association in `spec.file_types` under `HKCU\<classes_base>`.
pub fn write_file_assocs_under(
    classes_base: &str,
    spec: &ProductSpec,
    exe: &Path,
) -> Result<(), String> {
    for assoc in &spec.file_types {
        write_file_assoc_under(classes_base, &spec.app_id, &spec.name, assoc, exe)?;
    }
    Ok(())
}

/// Reads `HKCU\<classes_base>\<prog_id>\shell\open\command`.
pub fn prog_id_command_under(classes_base: &str, prog_id: &str) -> Option<String> {
    if !is_valid_registry_token(prog_id) {
        return None;
    }
    CURRENT_USER
        .open(&format!(r"{classes_base}\{prog_id}\shell\open\command"))
        .ok()?
        .get_string("")
        .ok()
}

/// Returns `true` when `HKCU\<classes_base>\.<ext>\OpenWithProgids` contains `prog_id`.
pub fn has_open_with_progid_under(classes_base: &str, ext: &str, prog_id: &str) -> bool {
    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if !is_valid_ext(&ext) || !is_valid_registry_token(prog_id) {
        return false;
    }
    CURRENT_USER
        .open(&format!(r"{classes_base}\.{ext}\OpenWithProgids"))
        .and_then(|k| k.get_value(prog_id))
        .is_ok()
}

/// Removes `HKCU\<classes_base>\<prog_id>` and its `<prog_id>` value inside
/// `HKCU\<classes_base>\.<ext>\OpenWithProgids` ONLY when `<prog_id>\shell\open\command` points
/// inside `root`. Other applications' `OpenWithProgids` entries and the `.ext` key itself are
/// preserved untouched.
pub fn remove_file_assoc_if_ours_under(
    classes_base: &str,
    app_id: &str,
    assoc: &WinFileAssoc,
    root: &Path,
) -> Vec<String> {
    let ext = assoc.normalized_ext();
    let prog_id = assoc.effective_prog_id(app_id);
    if !is_valid_ext(&ext) || !is_valid_registry_token(&prog_id) {
        return Vec::new();
    }
    let Some(command) = prog_id_command_under(classes_base, &prog_id) else {
        return Vec::new();
    };
    if !command_points_inside(&command, root) {
        return Vec::new();
    }
    let mut done = Vec::new();
    let open_with_path = format!(r"{classes_base}\.{ext}\OpenWithProgids");
    if let Ok(key) = CURRENT_USER.open_rw(&open_with_path)
        && key.remove_value(&prog_id).is_ok()
    {
        done.push(format!(r"removed HKCU\{open_with_path}\{prog_id}"));
    }
    let prog_path = format!(r"{classes_base}\{prog_id}");
    if CURRENT_USER.remove_tree(&prog_path).is_ok() {
        done.push(format!(r"removed HKCU\{prog_path}"));
    }
    done
}

/// Removes every owned file association in `spec.file_types` under `HKCU\<classes_base>`.
///
/// Uses a two-pass strategy so multiple extensions sharing one ProgID (e.g. `.md` and `.markdown`)
/// all have their `.<ext>\OpenWithProgids\<prog_id>` value removed before the shared `<prog_id>`
/// key itself is deleted.
pub fn remove_file_assocs_if_ours_under(
    classes_base: &str,
    spec: &ProductSpec,
    root: &Path,
) -> Vec<String> {
    let mut done = Vec::new();
    // Pass 1: determine the unique set of ProgIDs owned by `root` (keyed case-insensitively).
    let mut owned_prog_ids: BTreeMap<String, String> = BTreeMap::new();
    for assoc in &spec.file_types {
        let prog_id = assoc.effective_prog_id(&spec.app_id);
        if !is_valid_registry_token(&prog_id) {
            continue;
        }
        let lower = prog_id.to_ascii_lowercase();
        if owned_prog_ids.contains_key(&lower) {
            continue;
        }
        if let Some(command) = prog_id_command_under(classes_base, &prog_id)
            && command_points_inside(&command, root)
        {
            owned_prog_ids.insert(lower, prog_id);
        }
    }
    if owned_prog_ids.is_empty() {
        return done;
    }

    // Pass 2: remove every `.<ext>\OpenWithProgids\<prog_id>` entry referencing an owned ProgID.
    for assoc in &spec.file_types {
        let ext = assoc.normalized_ext();
        let prog_id = assoc.effective_prog_id(&spec.app_id);
        if !is_valid_ext(&ext) || !is_valid_registry_token(&prog_id) {
            continue;
        }
        if !owned_prog_ids.contains_key(&prog_id.to_ascii_lowercase()) {
            continue;
        }
        let open_with_path = format!(r"{classes_base}\.{ext}\OpenWithProgids");
        if let Ok(key) = CURRENT_USER.open_rw(&open_with_path)
            && key.remove_value(&prog_id).is_ok()
        {
            done.push(format!(r"removed HKCU\{open_with_path}\{prog_id}"));
        }
    }

    // Pass 3: delete each unique owned `<prog_id>` key tree once.
    for prog_id in owned_prog_ids.values() {
        let prog_path = format!(r"{classes_base}\{prog_id}");
        if CURRENT_USER.remove_tree(&prog_path).is_ok() {
            done.push(format!(r"removed HKCU\{prog_path}"));
        }
    }
    done
}

/// Registers all URL schemes and file associations for `spec` under `HKCU\Software\Classes`.
pub fn write_all(spec: &ProductSpec, exe: &Path) -> Result<(), String> {
    write_all_under(CLASSES_KEY, spec, exe)
}

/// Registers all URL schemes and file associations for `spec` under `HKCU\<classes_base>`.
pub fn write_all_under(classes_base: &str, spec: &ProductSpec, exe: &Path) -> Result<(), String> {
    write_schemes_under(classes_base, spec, exe)?;
    write_file_assocs_under(classes_base, spec, exe)?;
    Ok(())
}

/// Removes all owned URL schemes and file associations for `spec` under `HKCU\Software\Classes`.
pub fn remove_all_if_ours(spec: &ProductSpec, root: &Path) -> Vec<String> {
    remove_all_if_ours_under(CLASSES_KEY, spec, root)
}

/// Removes all owned URL schemes and file associations for `spec` under `HKCU\<classes_base>`.
pub fn remove_all_if_ours_under(
    classes_base: &str,
    spec: &ProductSpec,
    root: &Path,
) -> Vec<String> {
    let mut done = remove_schemes_if_ours_under(classes_base, spec, root);
    done.extend(remove_file_assocs_if_ours_under(classes_base, spec, root));
    done
}

#[cfg(test)]
#[path = "assoc_tests.rs"]
mod tests;