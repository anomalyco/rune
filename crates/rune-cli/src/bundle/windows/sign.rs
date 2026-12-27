//! Cross-OS Windows Authenticode signing hooks (`signtool`, `osslsigncode`, `jsign`, and
//! `WINDOWS_SIGN_CMD` argv templates with `RUNE_SIGN_TARGET` env injection and zero shell eval).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::config::{DEFAULT_TIMESTAMP_URL, ResolvedBundleConfig};
use crate::bundle::pipeline::{run_command_spec, run_command_spec_with_env};
use crate::bundle::{BundleTargetOs, CommandSpec};
use crate::fs_safe::{non_symlink_metadata, walk_dir_regular_files};

/// Authenticode signing tool selected via `WINDOWS_SIGN_TOOL` (defaults to `signtool`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsSignTool {
    Signtool,
    Osslsigncode,
    Jsign,
}

impl WindowsSignTool {
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "signtool" => Ok(Self::Signtool),
            "osslsigncode" => Ok(Self::Osslsigncode),
            "jsign" => Ok(Self::Jsign),
            other => Err(usage_fmt(format_args!(
                "unknown WINDOWS_SIGN_TOOL '{other}'; expected signtool, osslsigncode, or jsign"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signtool => "signtool",
            Self::Osslsigncode => "osslsigncode",
            Self::Jsign => "jsign",
        }
    }

    pub const fn requires_windows_host(self) -> bool {
        matches!(self, Self::Signtool)
    }
}

/// Supported Windows Authenticode signing methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsSignMethod {
    Sha1Thumbprint {
        sha1: String,
        timestamp_url: String,
    },
    Pfx {
        pfx_path: PathBuf,
        has_password: bool,
        timestamp_url: String,
    },
    AzureTrustedSigning {
        dlib_path: PathBuf,
        dmdf_path: PathBuf,
        timestamp_url: String,
    },
    CustomCommand {
        template: String,
    },
}

/// Resolves the Authenticode signing tool (`WINDOWS_SIGN_TOOL`, defaulting to `signtool`).
pub fn resolve_windows_sign_tool(cfg: &ResolvedBundleConfig) -> Result<WindowsSignTool, CliError> {
    match cfg.env.windows_sign_tool.as_deref() {
        Some(raw) => WindowsSignTool::parse(raw),
        None => Ok(WindowsSignTool::Signtool),
    }
}

/// Resolves Windows Authenticode signing method from environment variables / CLI flags and
/// validates tool/method compatibility.
pub fn resolve_windows_sign_method(
    cfg: &ResolvedBundleConfig,
) -> Result<Option<WindowsSignMethod>, CliError> {
    let tool = resolve_windows_sign_tool(cfg)?;
    let ts = cfg
        .env
        .windows_sign_timestamp_url
        .clone()
        .unwrap_or_else(|| DEFAULT_TIMESTAMP_URL.to_string());

    if let Some(cmd) = &cfg.env.windows_sign_cmd {
        parse_command_template(cmd)?;
        return Ok(Some(WindowsSignMethod::CustomCommand {
            template: cmd.clone(),
        }));
    }

    let method = if let (Some(dlib), Some(dmdf)) =
        (&cfg.env.windows_sign_dlib, &cfg.env.windows_sign_dmdf)
    {
        Some(WindowsSignMethod::AzureTrustedSigning {
            dlib_path: dlib.clone(),
            dmdf_path: dmdf.clone(),
            timestamp_url: ts,
        })
    } else if cfg.env.windows_sign_dlib.is_some() || cfg.env.windows_sign_dmdf.is_some() {
        return Err(CliError::new(
            "Azure Trusted Signing requires both `WINDOWS_SIGN_DLIB` and `WINDOWS_SIGN_DMDF`",
        ));
    } else if let Some(sha1) = cfg.env.windows_sign_sha1.clone() {
        Some(WindowsSignMethod::Sha1Thumbprint {
            sha1,
            timestamp_url: ts,
        })
    } else if let Some(pfx_path) = &cfg.env.windows_sign_pfx {
        Some(WindowsSignMethod::Pfx {
            pfx_path: pfx_path.clone(),
            has_password: cfg.env.windows_sign_pfx_pass.is_some(),
            timestamp_url: ts,
        })
    } else if cfg.sign {
        return Err(CliError::new(
            "`--sign` on Windows requires `WINDOWS_SIGN_CMD`, `WINDOWS_SIGN_SHA1`, \
             `WINDOWS_SIGN_PFX`, or `WINDOWS_SIGN_DLIB` + `WINDOWS_SIGN_DMDF`",
        ));
    } else {
        None
    };

    if let Some(m) = &method
        && !matches!(tool, WindowsSignTool::Signtool)
        && !matches!(m, WindowsSignMethod::Pfx { .. })
    {
        return Err(error_fmt(format_args!(
            "`WINDOWS_SIGN_TOOL={}` requires `WINDOWS_SIGN_PFX` \
             (use `WINDOWS_SIGN_CMD` for custom signers or `signtool` on Windows)",
            tool.as_str()
        )));
    }

    Ok(method)
}

/// Tokenizes an argv string without invoking a shell (whitespace splitting, literal `'...'`, and
/// `"..."` with `\"` escaping while preserving Windows drive/path backslashes).
pub(crate) fn tokenize_command_args(raw: &str, label: &str) -> Result<Vec<String>, CliError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' && chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    current.push(ch);
                }
            }
            Some(_) => unreachable!(),
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                _ => {
                    current.push(ch);
                    in_token = true;
                }
            },
        }
    }

    if quote.is_some() {
        return Err(usage_fmt(format_args!(
            "unterminated quote in {label}: {raw}"
        )));
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Tokenizes a `WINDOWS_SIGN_CMD` template into `[program, args...]` without invoking a shell.
///
/// Supports whitespace splitting, single quotes `'...'` (literal), and double quotes `"..."`
/// (escaping `\"` while preserving Windows drive/path backslashes like `C:\tools\sign.exe`).
pub fn parse_command_template(template: &str) -> Result<Vec<String>, CliError> {
    let tokens = tokenize_command_args(template, "WINDOWS_SIGN_CMD")?;
    if tokens.is_empty() || tokens[0].is_empty() {
        return Err(CliError::usage(
            "WINDOWS_SIGN_CMD must specify a non-empty signer executable",
        ));
    }
    Ok(tokens)
}

/// Builds a [`CommandSpec`] from `WINDOWS_SIGN_CMD`, replacing `{file}` placeholders in argv
/// (or appending `target_path` when `{file}` is absent) with zero shell evaluation.
pub fn build_custom_sign_command(
    template: &str,
    target_path: &Path,
) -> Result<CommandSpec, CliError> {
    let mut tokens = parse_command_template(template)?;
    let program = tokens.remove(0);
    let target = target_path.to_string_lossy();
    let mut substituted = false;
    let mut args = Vec::with_capacity(tokens.len() + 1);
    for tok in tokens {
        if tok.contains("{file}") {
            args.push(tok.replace("{file}", &target));
            substituted = true;
        } else {
            args.push(tok);
        }
    }
    if !substituted {
        args.push(target.into_owned());
    }
    Ok(CommandSpec::new(program, args))
}

/// Builds the `signtool sign` command spec for SHA1 thumbprint, PFX, or Azure Trusted Signing.
pub fn build_signtool_command(
    target_path: &Path,
    method: &WindowsSignMethod,
    pfx_password: Option<&str>,
) -> CommandSpec {
    let mut args = vec!["sign".to_string(), "/fd".to_string(), "SHA256".to_string()];
    match method {
        WindowsSignMethod::Sha1Thumbprint {
            sha1,
            timestamp_url,
        } => {
            args.extend([
                "/sha1".to_string(),
                sha1.clone(),
                "/tr".to_string(),
                timestamp_url.clone(),
                "/td".to_string(),
                "SHA256".to_string(),
            ]);
        }
        WindowsSignMethod::Pfx {
            pfx_path,
            timestamp_url,
            ..
        } => {
            args.extend(["/f".to_string(), pfx_path.to_string_lossy().into_owned()]);
            if let Some(pass) = pfx_password.filter(|s| !s.is_empty()) {
                args.extend(["/p".to_string(), pass.to_string()]);
            }
            args.extend([
                "/tr".to_string(),
                timestamp_url.clone(),
                "/td".to_string(),
                "SHA256".to_string(),
            ]);
        }
        WindowsSignMethod::AzureTrustedSigning {
            dlib_path,
            dmdf_path,
            timestamp_url,
        } => {
            args.extend([
                "/v".to_string(),
                "/tr".to_string(),
                timestamp_url.clone(),
                "/td".to_string(),
                "SHA256".to_string(),
                "/dlib".to_string(),
                dlib_path.to_string_lossy().into_owned(),
                "/dmdf".to_string(),
                dmdf_path.to_string_lossy().into_owned(),
            ]);
        }
        WindowsSignMethod::CustomCommand { template } => {
            if let Ok(spec) = build_custom_sign_command(template, target_path) {
                return spec;
            }
        }
    }
    args.push(target_path.to_string_lossy().into_owned());
    CommandSpec::new("signtool", args)
}

/// Builds the cross-OS `osslsigncode sign` command spec reading `in_path` and writing `out_path`.
pub fn build_osslsigncode_command(
    in_path: &Path,
    out_path: &Path,
    method: &WindowsSignMethod,
    pfx_password: Option<&str>,
) -> Result<CommandSpec, CliError> {
    let WindowsSignMethod::Pfx {
        pfx_path,
        timestamp_url,
        ..
    } = method
    else {
        return Err(CliError::new(
            "`osslsigncode` requires `WINDOWS_SIGN_PFX` (or use `WINDOWS_SIGN_CMD`)",
        ));
    };
    let mut args = vec![
        "sign".to_string(),
        "-pkcs12".to_string(),
        pfx_path.to_string_lossy().into_owned(),
    ];
    if let Some(pass) = pfx_password.filter(|s| !s.is_empty()) {
        args.extend(["-pass".to_string(), pass.to_string()]);
    }
    args.extend([
        "-h".to_string(),
        "sha256".to_string(),
        "-ts".to_string(),
        timestamp_url.clone(),
        "-in".to_string(),
        in_path.to_string_lossy().into_owned(),
        "-out".to_string(),
        out_path.to_string_lossy().into_owned(),
    ]);
    Ok(CommandSpec::new("osslsigncode", args))
}

/// Builds the cross-OS `jsign` command spec signing `target_path` in-place via PKCS12 keystore.
pub fn build_jsign_command(
    target_path: &Path,
    method: &WindowsSignMethod,
    pfx_password: Option<&str>,
) -> Result<CommandSpec, CliError> {
    let WindowsSignMethod::Pfx {
        pfx_path,
        timestamp_url,
        ..
    } = method
    else {
        return Err(CliError::new(
            "`jsign` requires `WINDOWS_SIGN_PFX` (or use `WINDOWS_SIGN_CMD`)",
        ));
    };
    let mut args = vec![
        "--keystore".to_string(),
        pfx_path.to_string_lossy().into_owned(),
        "--storetype".to_string(),
        "PKCS12".to_string(),
    ];
    if let Some(pass) = pfx_password.filter(|s| !s.is_empty()) {
        args.extend(["--storepass".to_string(), pass.to_string()]);
    }
    args.extend([
        "--alg".to_string(),
        "SHA-256".to_string(),
        "--tsaurl".to_string(),
        timestamp_url.clone(),
        "--tsmode".to_string(),
        "RFC3161".to_string(),
        target_path.to_string_lossy().into_owned(),
    ]);
    Ok(CommandSpec::new("jsign", args))
}

/// Returns the staged unsigned path (`<target>.unsigned`) used by `osslsigncode`.
pub fn staged_unsigned_path(target_path: &Path) -> PathBuf {
    let mut os = OsString::from(target_path.as_os_str());
    os.push(".unsigned");
    PathBuf::from(os)
}

/// Collects PE targets inside `win_dir` to sign in Stage 1: primary `<exe>` first, followed by
/// all nested `.exe` and `.dll` files sorted deterministically by path.
pub fn collect_win_dir_sign_targets(
    win_dir: &Path,
    exe_name: &str,
) -> Result<Vec<PathBuf>, CliError> {
    collect_win_dir_sign_targets_with_excludes(win_dir, exe_name, &[])
}

/// Like [`collect_win_dir_sign_targets`], skipping nested `.exe` and `.dll` files whose
/// `win_dir`-relative path matches `excludes` (exact path, `dir/`, `dir/*`, or `dir/**`,
/// case-insensitive). The primary `<exe>` is always kept first when present.
pub fn collect_win_dir_sign_targets_with_excludes(
    win_dir: &Path,
    exe_name: &str,
    excludes: &[String],
) -> Result<Vec<PathBuf>, CliError> {
    let win_meta = fs::metadata(win_dir).map_err(|err| {
        error_fmt(format_args!("failed to stat {}: {err}", win_dir.display()))
    })?;
    if !win_meta.is_dir() {
        return Err(error_fmt(format_args!(
            "Windows bundle directory is not a directory: {}",
            win_dir.display()
        )));
    }
    let mut targets = Vec::new();
    let primary = win_dir.join(exe_name);
    match fs::symlink_metadata(&primary) {
        Ok(_) => {
            let meta = non_symlink_metadata(&primary)?;
            if meta.is_file() {
                targets.push(primary);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(error_fmt(format_args!(
                "failed to stat {}: {err}",
                primary.display()
            )));
        }
    }
    let mut extras = Vec::new();
    collect_pe_files_recursive(win_dir, exe_name, excludes, &mut extras)?;
    rune_core::sort::small_sort_unstable_by(&mut extras, |a, b| a < b);
    targets.extend(extras);
    Ok(targets)
}

fn collect_pe_files_recursive(
    dir: &Path,
    exe_name: &str,
    excludes: &[String],
    out: &mut Vec<PathBuf>,
) -> Result<(), CliError> {
    let primary_rel = crate::bundle::nested_sign::normalize_rel_path(exe_name);
    walk_dir_regular_files(dir, |path, _meta| {
        let is_pe = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("dll") || e.eq_ignore_ascii_case("exe"));
        if is_pe {
            let rel = path
                .strip_prefix(dir)
                .map(|p| crate::bundle::nested_sign::normalize_rel_path(&p.to_string_lossy()))
                .unwrap_or_default();
            if !rel.eq_ignore_ascii_case(&primary_rel)
                && !crate::bundle::nested_sign::is_excluded_rel_path(&rel, excludes)
            {
                out.push(path);
            }
        }
        Ok(ControlFlow::Continue(()))
    })
}

/// Signs `target_path` using `method` and `tool`.
///
/// Cross-OS signing is enabled whenever `WINDOWS_SIGN_CMD`, `WINDOWS_SIGN_TOOL=osslsigncode`,
/// or `WINDOWS_SIGN_TOOL=jsign` is active; only `signtool` requires a Windows host.
pub fn sign_windows_file(
    target_path: &Path,
    method: &WindowsSignMethod,
    tool: WindowsSignTool,
    pfx_password: Option<&str>,
    host_os: BundleTargetOs,
) -> Result<(), CliError> {
    if let WindowsSignMethod::CustomCommand { template } = method {
        let spec = build_custom_sign_command(template, target_path)?;
        let env_pair = [(OsStr::new("RUNE_SIGN_TARGET"), target_path.as_os_str())];
        return run_command_spec_with_env(&spec, &env_pair, "WINDOWS_SIGN_CMD");
    }

    match tool {
        WindowsSignTool::Signtool => {
            if host_os != BundleTargetOs::Windows {
                return Err(CliError::new(
                    "Windows Authenticode signing with `signtool` requires a Windows host \
                     (set `WINDOWS_SIGN_TOOL=osslsigncode|jsign` or `WINDOWS_SIGN_CMD` to sign \
                     from Linux/macOS)",
                ));
            }
            let spec = build_signtool_command(target_path, method, pfx_password);
            run_command_spec(&spec, "signtool")
        }
        WindowsSignTool::Osslsigncode => {
            let staged = staged_unsigned_path(target_path);
            if staged.exists() {
                fs::remove_file(&staged).ok();
            }
            fs::rename(target_path, &staged).map_err(|err| {
                error_fmt(format_args!(
                    "failed to stage {} -> {} for osslsigncode: {err}",
                    target_path.display(),
                    staged.display()
                ))
            })?;
            let spec = match build_osslsigncode_command(&staged, target_path, method, pfx_password) {
                Ok(spec) => spec,
                Err(err) => {
                    fs::rename(&staged, target_path).ok();
                    return Err(err);
                }
            };
            if let Err(err) = run_command_spec(&spec, "osslsigncode") {
                fs::remove_file(target_path).ok();
                fs::rename(&staged, target_path).ok();
                return Err(err);
            }
            if !target_path.is_file() {
                fs::rename(&staged, target_path).ok();
                return Err(error_fmt(format_args!(
                    "`osslsigncode` exited successfully but did not create {}",
                    target_path.display()
                )));
            }
            fs::remove_file(&staged).ok();
            Ok(())
        }
        WindowsSignTool::Jsign => {
            let spec = build_jsign_command(target_path, method, pfx_password)?;
            run_command_spec(&spec, "jsign")
        }
    }
}
