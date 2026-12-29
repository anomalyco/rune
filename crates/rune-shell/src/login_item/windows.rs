//! Windows login-item backend via per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! and `Explorer\StartupApproved\Run` (for detecting entries disabled in Task Manager / Settings).

use std::borrow::Cow;

use super::LoginItemStatus;

/// Per-user Run key executed at interactive Windows logon.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Per-user Task Manager / Startup Apps approval overrides for `Run` values.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub const STARTUP_APPROVED_RUN_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)` (2).
#[doc(hidden)] pub const HRESULT_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND)` (3).
#[doc(hidden)] pub const HRESULT_PATH_NOT_FOUND: i32 = 0x8007_0003_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED)` (5).
#[doc(hidden)] pub const HRESULT_ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;

/// Quotes one command-line argument according to Win32 `CommandLineToArgvW` rules.
#[doc(hidden)] pub fn quote_win32_arg(arg: &str) -> Cow<'_, str> {
    if !arg.is_empty() && !arg.as_bytes().iter().any(|b| matches!(b, b' ' | b'\t' | b'"')) {
        return Cow::Borrowed(arg);
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    Cow::Owned(out)
}

/// Formats a Windows `Run` registry value: quoted executable path followed by quoted arguments.
#[doc(hidden)] pub fn format_command(exe: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(exe.len() + 2);
    out.push('"');
    out.push_str(exe);
    out.push('"');
    for arg in args {
        out.push(' ');
        out.push_str(&quote_win32_arg(arg));
    }
    out
}

/// Extracts the executable path from a Windows `Run` registry string (quoted or unquoted).
#[doc(hidden)] pub fn parse_command_exe(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = &rest[..end];
        (!exe.is_empty()).then(|| exe.to_owned())
    } else {
        let exe = trimmed.split_whitespace().next()?;
        (!exe.is_empty()).then(|| exe.to_owned())
    }
}

/// Returns `true` when a `StartupApproved\Run` `REG_BINARY` value marks the item disabled by
/// the person in Task Manager or Windows Settings (first byte has bit 0 set: `0x03`, `0x01`, etc.;
/// enabled entries use `0x02` or `0x06`).
#[doc(hidden)] pub fn startup_approved_disabled(bytes: &[u8]) -> bool {
    !bytes.is_empty() && (bytes[0] & 0x01) != 0
}

/// Combines the `Run` value and optional `StartupApproved\Run` bytes into a [`LoginItemStatus`].
#[doc(hidden)] pub fn classify_registry_state(
    run_value: Option<&str>,
    approved_bytes: Option<&[u8]>,
) -> LoginItemStatus {
    if run_value.and_then(parse_command_exe).is_none() {
        return LoginItemStatus::Disabled;
    }
    if approved_bytes.is_some_and(startup_approved_disabled) {
        return LoginItemStatus::RequiresApproval;
    }
    LoginItemStatus::Enabled
}

#[doc(hidden)] pub fn is_hresult_not_found(hresult: i32) -> bool {
    matches!(hresult, HRESULT_FILE_NOT_FOUND | HRESULT_PATH_NOT_FOUND)
}

#[doc(hidden)] pub fn is_hresult_access_denied(hresult: i32) -> bool {
    hresult == HRESULT_ACCESS_DENIED
}

/// Resolves the stable root launcher `<root>\<exe>` when `exe` lives inside an opt-in versioned
/// Windows install (`<root>\versions\<ver>\<exe>` with both `<root>\current` and `<root>\<exe>`
/// present as regular files). Returns `exe` unchanged for flat installs.
#[doc(hidden)] pub fn stable_launcher_exe(exe: &std::path::Path) -> std::path::PathBuf {
    if let Some(exe_name) = exe.file_name()
        && let Some(ver_dir) = exe.parent()
        && let Some(versions_dir) = ver_dir.parent()
        && versions_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("versions"))
        && let Some(root) = versions_dir.parent()
    {
        let launcher = root.join(exe_name);
        let current = root.join("current");
        if launcher.is_file() && current.is_file() {
            return launcher;
        }
    }
    exe.to_path_buf()
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod live {
    use super::{
        RUN_KEY, STARTUP_APPROVED_RUN_KEY, classify_registry_state, format_command,
        is_hresult_access_denied, is_hresult_not_found,
    };
    use crate::login_item::{LoginItemError, LoginItemOptions, LoginItemStatus, resolve_app_id};

    #[cold]
    #[inline(never)]
    fn map_reg_err(what: &str, code: i32, err: &dyn std::fmt::Display) -> LoginItemError {
        if is_hresult_access_denied(code) {
            LoginItemError::Denied(format!("{what}: {err}"))
        } else {
            LoginItemError::Failed(format!("{what}: {err}"))
        }
    }

    fn read_status_for_id(id: &str) -> LoginItemStatus {
        use rune_core::win_reg::CURRENT_USER;
        use rune_win32::Win32::System::Registry::REG_BINARY;
        let run_value = CURRENT_USER
            .open(RUN_KEY)
            .and_then(|key| key.get_string(id))
            .ok();
        let approved_value = CURRENT_USER
            .open(STARTUP_APPROVED_RUN_KEY)
            .and_then(|key| key.get_value(id))
            .ok()
            .filter(|v| v.ty() == REG_BINARY);
        classify_registry_state(
            run_value.as_deref(),
            approved_value.as_ref().map(|v| v.as_bytes()),
        )
    }

    #[doc(hidden)] pub fn status(options: &LoginItemOptions) -> LoginItemStatus {
        let Ok(id) = resolve_app_id(options) else {
            return LoginItemStatus::NotFound;
        };
        read_status_for_id(&id)
    }

    #[doc(hidden)] pub fn enable(
        options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        let id = resolve_app_id(options)?;
        let exe = super::stable_launcher_exe(
            &std::env::current_exe()
                .map_err(|e| LoginItemError::Failed(format!("current exe: {e}")))?,
        );
        let exe_str = exe.to_string_lossy();
        if exe_str.is_empty()
            || exe_str.chars().any(|c| matches!(c, '"' | '\0' | '\r' | '\n'))
        {
            return Err(LoginItemError::Invalid(
                "executable path cannot be represented in the Windows Run key".into(),
            ));
        }
        let cmd = format_command(&exe_str, options.launch_args());
        let key = rune_core::win_reg::CURRENT_USER
            .create(RUN_KEY)
            .map_err(|e| map_reg_err("open Run key", e.code(), &e))?;
        key.set_string(&id, &cmd).map_err(|e| map_reg_err("set Run value", e.code(), &e))?;
        Ok(read_status_for_id(&id))
    }

    #[doc(hidden)] pub fn disable(
        options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        let id = resolve_app_id(options)?;
        let key = match rune_core::win_reg::CURRENT_USER.open_write(RUN_KEY) {
            Ok(key) => key,
            Err(e) if is_hresult_not_found(e.code()) => return Ok(LoginItemStatus::Disabled),
            Err(e) => return Err(map_reg_err("open Run key", e.code(), &e)),
        };
        match key.remove_value(&id) {
            Ok(()) => Ok(LoginItemStatus::Disabled),
            Err(e) if is_hresult_not_found(e.code()) => Ok(LoginItemStatus::Disabled),
            Err(e) => Err(map_reg_err("remove Run value", e.code(), &e)),
        }
    }

    #[doc(hidden)] pub fn open_settings() -> Result<(), LoginItemError> {
        Err(LoginItemError::Unsupported(
            "opening login item settings is not supported on Windows".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::stable_launcher_exe;

    #[test]
    fn stable_launcher_exe_prefers_root_launcher_only_for_versioned_layout() {
        let base = std::env::temp_dir().join(format!(
            "rune-login-item-versioned-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&base).ok();
        let ver_dir = base.join("versions").join("1.4.0");
        std::fs::create_dir_all(&ver_dir).unwrap();
        let ver_exe = ver_dir.join("App.exe");
        std::fs::write(&ver_exe, b"v1").unwrap();

        // Missing `current` and root launcher -> unchanged.
        assert_eq!(stable_launcher_exe(&ver_exe), ver_exe);

        let launcher = base.join("App.exe");
        std::fs::write(&launcher, b"stub").unwrap();
        // Missing `current` -> unchanged.
        assert_eq!(stable_launcher_exe(&ver_exe), ver_exe);

        std::fs::write(base.join("current"), b"1.4.0\n").unwrap();
        assert_eq!(stable_launcher_exe(&ver_exe), launcher);
        // Flat exe -> unchanged.
        assert_eq!(stable_launcher_exe(&launcher), launcher);
        std::fs::remove_dir_all(&base).ok();
    }
}
