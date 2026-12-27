//! Linux login-item backend: XDG autostart (`$XDG_CONFIG_HOME/autostart/<app-id>.desktop`) for
//! standard desktop sessions, and `org.freedesktop.portal.Background` inside Flatpak sandboxes.

use std::borrow::Cow;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{LoginItemError, LoginItemStatus};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Formats a bare application ID (`rune::set_app_id`, `LoginItemOptions::app_id`, or the
/// executable stem) as its XDG autostart `<app-id>.desktop` filename.
///
/// Bare Wayland `app_id` / X11 `WM_CLASS` values never carry a `.desktop` filename extension, so
/// reverse-DNS IDs ending in `.desktop` (such as `ai.opencode.desktop` or `org.telegram.desktop`)
/// preserve that segment and map to `<app-id>.desktop` (`ai.opencode.desktop.desktop`).
#[doc(hidden)] pub fn desktop_filename(app_id: &str) -> String {
    [app_id, ".desktop"].concat()
}

/// Legacy XDG autostart filename written by earlier Rune versions that stripped a trailing
/// `.desktop` segment before appending `.desktop`. Only applies when `app_id` itself ends in
/// `.desktop`.
#[doc(hidden)] pub fn legacy_desktop_filename(app_id: &str) -> Option<&str> {
    (app_id.ends_with(".desktop") && app_id.len() > ".desktop".len()).then_some(app_id)
}

/// Resolves the XDG autostart directory from environment variables per the XDG Base Directory
/// specification (`$XDG_CONFIG_HOME/autostart` when absolute, else `$HOME/.config/autostart`).
#[doc(hidden)] pub fn autostart_dir_from_env(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(xdg) = var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        let path = PathBuf::from(&xdg);
        if path.is_absolute() {
            return Some(path.join("autostart"));
        }
    }
    let home = var("HOME")?;
    if home.is_empty() {
        return None;
    }
    let home_path = PathBuf::from(home);
    home_path.is_absolute().then(|| home_path.join(".config").join("autostart"))
}

/// Resolves the executable path written to Linux Desktop Entry `Exec=` lines.
///
/// Inside an AppImage, `std::env::current_exe()` points into a temporary FUSE mount (such as
/// `/tmp/.mount_AppXXXXXX/usr/bin/app`) that vanishes after exit or reboot. When the AppImage
/// runtime exports a non-empty `$APPIMAGE`, prefer that path over `current_exe`.
#[doc(hidden)] pub fn preferred_exe_from_env(
    var: impl Fn(&str) -> Option<OsString>,
    current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
) -> std::io::Result<PathBuf> {
    if let Some(appimage) = var("APPIMAGE")
        && !appimage.is_empty()
    {
        return Ok(PathBuf::from(appimage));
    }
    current_exe()
}

/// Resolves the executable path written to the XDG autostart `Exec=` line.
#[doc(hidden)] pub fn autostart_exe_from_env(
    var: impl Fn(&str) -> Option<OsString>,
    current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<PathBuf, LoginItemError> {
    preferred_exe_from_env(var, current_exe).map_err(|e| failed("current exe", &e))
}

/// `LoginItemError::Failed` for an I/O step: `"{step}: {error}"`.
#[cold]
#[inline(never)]
fn failed(step: &str, error: &dyn std::fmt::Display) -> LoginItemError {
    LoginItemError::Failed(format!("{step}: {error}"))
}

/// Escapes a Desktop Entry `string` / `localestring` value per the Freedesktop Desktop Entry
/// specification (`\`, `\n`, `\r`, `\t`, and a leading space as `\s`).
#[doc(hidden)] pub fn escape_desktop_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (idx, ch) in value.chars().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' ' if idx == 0 => out.push_str("\\s"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_exec_reserved(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\n'
            | '"'
            | '\''
            | '\\'
            | '>'
            | '<'
            | '~'
            | '|'
            | '&'
            | ';'
            | '$'
            | '*'
            | '?'
            | '#'
            | '('
            | ')'
            | '`'
    )
}

/// Formats one `Exec=` argument per the Freedesktop Desktop Entry specification:
/// 1. Escapes `%` as `%%` so field codes are not expanded.
/// 2. Quotes arguments that are empty or contain reserved characters, escaping `"`, `` ` ``, `$`,
///    and `\` inside double quotes.
/// 3. Applies general Desktop Entry string-value escaping (`\` -> `\\`, etc.).
#[doc(hidden)] pub fn format_exec_arg(arg: &str) -> String {
    let pct_escaped: Cow<'_, str> = if arg.as_bytes().contains(&b'%') {
        Cow::Owned(arg.replace('%', "%%"))
    } else {
        Cow::Borrowed(arg)
    };
    let exec_token: Cow<'_, str> =
        if pct_escaped.is_empty() || pct_escaped.chars().any(is_exec_reserved) {
            let mut quoted = String::with_capacity(pct_escaped.len() + 2);
            quoted.push('"');
            for ch in pct_escaped.chars() {
                if matches!(ch, '"' | '`' | '$' | '\\') {
                    quoted.push('\\');
                }
                quoted.push(ch);
            }
            quoted.push('"');
            Cow::Owned(quoted)
        } else {
            pct_escaped
        };
    escape_desktop_string(&exec_token)
}

/// Formats the full `Exec=` value for an executable and optional arguments.
#[doc(hidden)] pub fn format_exec_line(exe: &str, args: &[String]) -> String {
    let mut out = format_exec_arg(exe);
    for arg in args {
        out.push(' ');
        out.push_str(&format_exec_arg(arg));
    }
    out
}

/// Unescapes a Desktop Entry `string` / `localestring` value (`\s`, `\n`, `\t`, `\r`, `\\`).
#[doc(hidden)] pub fn unescape_desktop_string(value: &str) -> Cow<'_, str> {
    if !value.as_bytes().contains(&b'\\') {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Builds the full `.desktop` file contents for an XDG autostart entry.
#[doc(hidden)] pub fn format_desktop_entry(display_name: &str, exe: &str, args: &[String]) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nExec={}\nX-GNOME-Autostart-enabled=true\n",
        escape_desktop_string(display_name),
        format_exec_line(exe, args),
    )
}

fn format_desktop_entry_for_app(
    app_id: &str,
    display_name: &str,
    exe: &str,
    args: &[String],
) -> String {
    let mut out = format_desktop_entry(display_name, exe, args);
    out.push_str("X-Rune-AppId=");
    out.push_str(&escape_desktop_string(app_id));
    out.push('\n');
    out
}

struct DesktopEntryInfo<'a> {
    exec: Option<&'a str>,
    rune_app_id: Option<&'a str>,
    hidden: bool,
    gnome_enabled: Option<bool>,
}

impl DesktopEntryInfo<'_> {
    fn status(&self) -> LoginItemStatus {
        if self.hidden || self.gnome_enabled == Some(false) {
            LoginItemStatus::Disabled
        } else if self.exec.is_some_and(|v| !v.is_empty()) {
            LoginItemStatus::Enabled
        } else {
            LoginItemStatus::Disabled
        }
    }
}

fn parse_desktop_entry(contents: &str) -> DesktopEntryInfo<'_> {
    let mut info = DesktopEntryInfo {
        exec: None,
        rune_app_id: None,
        hidden: false,
        gnome_enabled: None,
    };
    let mut in_desktop_entry = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Exec" => info.exec = Some(value),
            "X-Rune-AppId" => info.rune_app_id = Some(value),
            "Hidden" => info.hidden = value.eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" => {
                if value.eq_ignore_ascii_case("true") {
                    info.gnome_enabled = Some(true);
                } else if value.eq_ignore_ascii_case("false") {
                    info.gnome_enabled = Some(false);
                }
            }
            _ => {}
        }
    }

    info
}

/// Parses an XDG autostart `.desktop` file's `[Desktop Entry]` section into [`LoginItemStatus`].
#[doc(hidden)] pub fn parse_desktop_entry_status(contents: &str) -> LoginItemStatus {
    parse_desktop_entry(contents).status()
}

/// Maximum byte size read from an XDG autostart `.desktop` file (64 KiB).
const MAX_DESKTOP_FILE_BYTES: u64 = 64 * 1024;
const MAX_TMP_ATTEMPTS: u32 = 16;

/// Reads a regular, non-symlink UTF-8 `.desktop` file up to [`MAX_DESKTOP_FILE_BYTES`].
fn read_desktop_file_safe(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let f = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            if !f.metadata()?.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a regular file",
                ));
            }
            f
        }
        #[cfg(not(unix))]
        {
            let meta = std::fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a regular file",
                ));
            }
            std::fs::File::open(path)?
        }
    };
    let mut buf = Vec::new();
    file.by_ref().take(MAX_DESKTOP_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_DESKTOP_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Acquires an exclusive advisory lock on a dotfile beside `file_name` inside `dir`
/// (`<dir>/.<file_name>.lock`, ignored by XDG autostart scanners which only read `*.desktop`).
/// Keeping the lock in `dir` guarantees all processes targeting the same autostart directory share
/// the exact same lock regardless of `$TMPDIR`.
fn open_autostart_lock(dir: &Path, file_name: &str) -> std::io::Result<std::fs::File> {
    let lock_path = dir.join(format!(".{file_name}.lock"));
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing symlink lock file",
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(&lock_path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "lock path is not a regular file",
        ));
    }
    file.lock()?;
    Ok(file)
}

fn write_autostart_atomic(
    dir: &Path,
    file_name: &str,
    target: &Path,
    contents: &str,
) -> Result<(), LoginItemError> {
    use std::hash::{BuildHasher as _, RandomState};
    use std::io::Write as _;
    if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(failed("install autostart file", &"refusing to overwrite symlink"));
    }
    let pid = std::process::id();
    for _ in 0..MAX_TMP_ATTEMPTS {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nonce = RandomState::new().hash_one((pid, seq));
        let tmp = dir.join(format!(".{file_name}.{pid}.{seq}.{nonce:016x}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = match opts.open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(failed("write autostart file", &e)),
        };
        if let Err(e) = file.write_all(contents.as_bytes()).and_then(|()| file.flush()) {
            drop(file);
            std::fs::remove_file(&tmp).ok();
            return Err(failed("write autostart file", &e));
        }
        file.sync_all().ok();
        drop(file);
        if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
            std::fs::remove_file(&tmp).ok();
            return Err(failed("install autostart file", &"refusing to overwrite symlink"));
        }
        if let Err(e) = std::fs::rename(&tmp, target) {
            std::fs::remove_file(&tmp).ok();
            return Err(failed("install autostart file", &e));
        }
        return Ok(());
    }
    Err(failed("write autostart file", &"could not create unique temporary file"))
}

fn legacy_entry_matches(
    info: &DesktopEntryInfo<'_>,
    app_id: &str,
    current_exe: Option<&str>,
    expected_args: &[String],
) -> bool {
    if let Some(recorded_id) = info.rune_app_id {
        return unescape_desktop_string(recorded_id) == app_id;
    }
    let Some(exe) = current_exe.filter(|e| !e.is_empty()) else {
        return false;
    };
    info.exec.is_some_and(|exec| exec == format_exec_line(exe, expected_args))
}

fn matches_legacy_file(
    legacy_path: &Path,
    app_id: &str,
    current_exe: Option<&str>,
    expected_args: &[String],
) -> Option<LoginItemStatus> {
    let contents = read_desktop_file_safe(legacy_path).ok()?;
    let info = parse_desktop_entry(&contents);
    legacy_entry_matches(&info, app_id, current_exe, expected_args).then(|| info.status())
}

#[doc(hidden)] pub fn status_in_dir(
    dir: &Path,
    app_id: &str,
    current_exe: Option<&str>,
    expected_args: &[String],
) -> LoginItemStatus {
    let path = dir.join(desktop_filename(app_id));
    if let Ok(contents) = read_desktop_file_safe(&path)
        && parse_desktop_entry_status(&contents) == LoginItemStatus::Enabled
    {
        return LoginItemStatus::Enabled;
    }
    if let Some(legacy_name) = legacy_desktop_filename(app_id)
        && let Some(status) =
            matches_legacy_file(&dir.join(legacy_name), app_id, current_exe, expected_args)
    {
        return status;
    }
    LoginItemStatus::Disabled
}

#[doc(hidden)] pub fn enable_in_dir(
    dir: &Path,
    app_id: &str,
    display_name: &str,
    exe: &str,
    args: &[String],
) -> Result<LoginItemStatus, LoginItemError> {
    std::fs::create_dir_all(dir)
        .map_err(|e| failed("create autostart directory", &e))?;
    let file = desktop_filename(app_id);
    let target = dir.join(&file);
    {
        let _target_lock =
            open_autostart_lock(dir, &file).map_err(|e| failed("lock autostart file", &e))?;
        let contents = format_desktop_entry_for_app(app_id, display_name, exe, args);
        write_autostart_atomic(dir, &file, &target, &contents)?;
    }
    // Best-effort cleanup of the pre-fix legacy file now that `<app-id>.desktop` is installed;
    // never check or remove it without holding its lock.
    if let Some(legacy_name) = legacy_desktop_filename(app_id)
        && let Ok(_legacy_lock) = open_autostart_lock(dir, legacy_name)
    {
        let legacy_path = dir.join(legacy_name);
        if matches_legacy_file(&legacy_path, app_id, Some(exe), args).is_some() {
            std::fs::remove_file(&legacy_path).ok();
        }
    }
    Ok(LoginItemStatus::Enabled)
}

#[doc(hidden)] pub fn disable_in_dir(
    dir: &Path,
    app_id: &str,
    current_exe: Option<&str>,
    expected_args: &[String],
) -> Result<LoginItemStatus, LoginItemError> {
    let file = desktop_filename(app_id);
    {
        let _target_lock = match open_autostart_lock(dir, &file) {
            Ok(lock) => lock,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LoginItemStatus::Disabled);
            }
            Err(e) => return Err(failed("lock autostart file", &e)),
        };
        let target = dir.join(&file);
        match std::fs::remove_file(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed("remove autostart file", &e)),
        }
    }
    if let Some(legacy_name) = legacy_desktop_filename(app_id) {
        let _legacy_lock = match open_autostart_lock(dir, legacy_name) {
            Ok(lock) => lock,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LoginItemStatus::Disabled);
            }
            Err(e) => return Err(failed("lock autostart file", &e)),
        };
        let legacy_path = dir.join(legacy_name);
        if matches_legacy_file(&legacy_path, app_id, current_exe, expected_args).is_some() {
            match std::fs::remove_file(&legacy_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(failed("remove autostart file", &e)),
            }
        }
    }
    Ok(LoginItemStatus::Disabled)
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod live {
    use std::path::{Path, PathBuf};

    use super::{
        autostart_dir_from_env, autostart_exe_from_env, disable_in_dir, enable_in_dir,
        legacy_desktop_filename, status_in_dir,
    };
    use crate::login_item::{
        LoginItemError, LoginItemOptions, LoginItemStatus, resolve_app_id, resolve_display_name,
    };

    fn in_flatpak() -> bool {
        Path::new("/.flatpak-info").exists()
    }

    fn current_exe_for_legacy(app_id: &str) -> Option<PathBuf> {
        legacy_desktop_filename(app_id)?;
        autostart_exe_from_env(|k| std::env::var_os(k), std::env::current_exe).ok()
    }

    #[doc(hidden)] pub fn status(options: &LoginItemOptions) -> LoginItemStatus {
        if in_flatpak() {
            // `org.freedesktop.portal.Background` has no read-only query method.
            return LoginItemStatus::Unsupported;
        }
        let Ok(id) = resolve_app_id(options) else {
            return LoginItemStatus::NotFound;
        };
        let Some(dir) = autostart_dir_from_env(|k| std::env::var_os(k)) else {
            return LoginItemStatus::Unsupported;
        };
        let exe = current_exe_for_legacy(&id);
        status_in_dir(&dir, &id, exe.as_deref().and_then(Path::to_str), options.launch_args())
    }

    #[doc(hidden)] pub fn enable(
        options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        if in_flatpak() {
            return flatpak_request(true, options.launch_args());
        }
        let id = resolve_app_id(options)?;
        let display_name = resolve_display_name(options, &id)?;
        let dir = autostart_dir_from_env(|k| std::env::var_os(k)).ok_or_else(|| {
            LoginItemError::Unsupported("no XDG_CONFIG_HOME or HOME directory found".into())
        })?;
        let exe = autostart_exe_from_env(|k| std::env::var_os(k), std::env::current_exe)?;
        let exe_str = exe.to_str().ok_or_else(|| {
            LoginItemError::Invalid("executable path is not valid UTF-8".into())
        })?;
        enable_in_dir(&dir, &id, &display_name, exe_str, options.launch_args())
    }

    #[doc(hidden)] pub fn disable(
        options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        if in_flatpak() {
            return flatpak_request(false, &[]);
        }
        let id = resolve_app_id(options)?;
        let dir = autostart_dir_from_env(|k| std::env::var_os(k)).ok_or_else(|| {
            LoginItemError::Unsupported("no XDG_CONFIG_HOME or HOME directory found".into())
        })?;
        let exe = current_exe_for_legacy(&id);
        disable_in_dir(&dir, &id, exe.as_deref().and_then(Path::to_str), options.launch_args())
    }

    #[doc(hidden)] pub fn open_settings() -> Result<(), LoginItemError> {
        Err(LoginItemError::Unsupported(
            "opening login item settings is not supported on Linux".into(),
        ))
    }

    #[cfg(feature = "dbus")]
    fn flatpak_request(
        enabled: bool,
        args: &[String],
    ) -> Result<LoginItemStatus, LoginItemError> {
        use std::collections::HashMap;
        use std::time::Duration;

        use rune_dbus::{Connection, Error, Value};

        use crate::platform::portal::{self, RequestError, RequestTimeouts};

        const INTERFACE: &str = "org.freedesktop.portal.Background";
        const RPC_TIMEOUT: Duration = Duration::from_secs(15);

        let conn = match Connection::session_timeout(RPC_TIMEOUT) {
            Ok(conn) => conn,
            Err(Error::TimedOut) => {
                return Err(LoginItemError::Failed("session bus timed out".into()));
            }
            Err(e) => {
                return Err(LoginItemError::Unsupported(format!(
                    "session bus unavailable: {e}"
                )));
            }
        };
        portal::register_app_id(&conn);

        let token = portal::next_token("login_item");
        let mut opts: HashMap<&str, Value> = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("autostart", Value::from(enabled)),
            ("background", Value::from(enabled)),
            ("dbus-activatable", Value::from(false)),
        ]);
        if enabled && !args.is_empty() {
            let mut cmd = Vec::with_capacity(args.len() + 1);
            if let Ok(exe) = std::env::current_exe()
                && let Some(name) = exe.file_name().and_then(|n| n.to_str())
            {
                cmd.push(name.to_owned());
                cmd.extend_from_slice(args);
                opts.insert("commandline", Value::from(cmd));
            }
        }

        let resp = portal::request(
            &conn,
            INTERFACE,
            &token,
            "RequestBackground",
            &("", opts),
            RequestTimeouts { rpc: RPC_TIMEOUT, response: None },
            None,
        );
        conn.close();

        match resp {
            Ok((0, results)) => {
                let autostart = results
                    .get("autostart")
                    .and_then(Value::as_bool)
                    .unwrap_or(enabled);
                Ok(if autostart {
                    LoginItemStatus::Enabled
                } else {
                    LoginItemStatus::Disabled
                })
            }
            Ok((1, _)) => Err(LoginItemError::Denied(
                "background portal request was cancelled".into(),
            )),
            Ok((code, _)) => Err(LoginItemError::Failed(format!(
                "background portal returned response {code}"
            ))),
            Err(RequestError::Unavailable) => Err(LoginItemError::Unsupported(
                "XDG Background portal is unavailable".into(),
            )),
            Err(RequestError::Dbus(e)) if portal::is_unavailable(&e) => Err(
                LoginItemError::Unsupported("XDG Background portal is unavailable".into()),
            ),
            Err(RequestError::Dbus(e)) => {
                Err(LoginItemError::Failed(format!("background portal: {e}")))
            }
            Err(RequestError::TimedOut) => {
                Err(LoginItemError::Failed("background portal timed out".into()))
            }
            Err(RequestError::Disconnected) => Err(LoginItemError::Failed(
                "background portal disconnected before replying".into(),
            )),
            Err(RequestError::Cancelled) => Err(LoginItemError::Denied(
                "background portal request was cancelled".into(),
            )),
        }
    }

    #[cfg(not(feature = "dbus"))]
    fn flatpak_request(
        _enabled: bool,
        _args: &[String],
    ) -> Result<LoginItemStatus, LoginItemError> {
        Err(LoginItemError::Unsupported(
            "Flatpak login items require Rune's `dbus` feature".into(),
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use super::*;

    #[test]
    fn autostart_refuses_symlinks_and_oversized_reads() {
        let base = std::env::temp_dir().join(format!("rune-login-item-sec-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        let dir = base.join("autostart");
        std::fs::create_dir_all(&dir).unwrap();
        let victim = base.join("victim");
        std::fs::write(&victim, b"[Desktop Entry]\nExec=/bin/true\n").unwrap();

        // Symlinked lock file is rejected without touching the victim.
        let lock_link = dir.join(".app.locktest.desktop.lock");
        symlink(&victim, &lock_link).unwrap();
        assert!(enable_in_dir(&dir, "app.locktest", "App", "/bin/app", &[]).is_err());

        // Symlinked target is rejected and ignored by status_in_dir.
        let target_link = dir.join("app.sym.desktop");
        symlink(&victim, &target_link).unwrap();
        assert_eq!(status_in_dir(&dir, "app.sym", None, &[]), LoginItemStatus::Disabled);
        assert!(enable_in_dir(&dir, "app.sym", "App", "/bin/app", &[]).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "[Desktop Entry]\nExec=/bin/true\n");

        // Oversized .desktop file is ignored by bounded read.
        let big = format!("[Desktop Entry]\nExec=/bin/true\n#{}\n", "x".repeat(70_000));
        std::fs::write(dir.join("app.big.desktop"), big).unwrap();
        assert_eq!(status_in_dir(&dir, "app.big", None, &[]), LoginItemStatus::Disabled);

        // Normal enable creates 0600 entry and lock, leaving predictable .tmp symlink untouched.
        let pred_tmp = dir.join(format!(".app.ok.desktop.{}.1.tmp", std::process::id()));
        symlink(&victim, &pred_tmp).unwrap();
        assert_eq!(
            enable_in_dir(&dir, "app.ok", "App", "/bin/app", &[]).unwrap(),
            LoginItemStatus::Enabled
        );
        let entry_mode = std::fs::symlink_metadata(dir.join("app.ok.desktop")).unwrap().permissions().mode() & 0o777;
        let lock_mode = std::fs::symlink_metadata(dir.join(".app.ok.desktop.lock")).unwrap().permissions().mode() & 0o777;
        assert_eq!(entry_mode, 0o600);
        assert_eq!(lock_mode, 0o600);
        assert_eq!(status_in_dir(&dir, "app.ok", None, &[]), LoginItemStatus::Enabled);
        assert_eq!(disable_in_dir(&dir, "app.ok", None, &[]).unwrap(), LoginItemStatus::Disabled);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "[Desktop Entry]\nExec=/bin/true\n");

        std::fs::remove_dir_all(&base).ok();
    }
}
