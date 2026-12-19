//! Frozen `v1`-compatible `--apply-update` CLI argument builders, forward-compatible parsers
//! (skipping unknown `--flag` / `--key val` tokens before `--` per `R-02`), and process entrypoint
//! dispatch for out-of-process update helpers.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use crate::crypto::DigestProvider;

/// Frozen `v1`-compatible Windows `--apply-update` helper arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsApplyArgs {
    pub wait: u32,
    pub root: PathBuf,
    pub staged: PathBuf,
    pub exe: String,
    pub version: String,
    pub sha256: String,
    pub updates: PathBuf,
    pub cwd: PathBuf,
    pub relaunch: bool,
    pub rest: Vec<OsString>,
}

/// Frozen `v1`-compatible macOS `--apply-update` helper arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacosApplyArgs {
    pub wait: u32,
    pub dest: PathBuf,
    pub staged: PathBuf,
    pub ready_dir: PathBuf,
    pub exe_rel: PathBuf,
    pub version: String,
    pub sha256: String,
    pub updates: PathBuf,
    pub relaunch: bool,
    pub no_activate: bool,
    pub rest: Vec<OsString>,
}

/// Frozen `v1`-compatible Linux `--apply-update` helper arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinuxApplyArgs {
    pub wait: u32,
    pub dest: PathBuf,
    pub ready_dir: PathBuf,
    pub staged_name: String,
    pub parent_dev: u64,
    pub parent_ino: u64,
    pub staged_dev: u64,
    pub staged_ino: u64,
    pub staged_size: u64,
    pub staged_ctime: i64,
    pub version: String,
    pub sha256: String,
    pub updates: PathBuf,
    pub cwd: PathBuf,
    pub ctrl_fd: i32,
    pub relaunch: bool,
    pub extract_and_run: bool,
    pub unpacked: bool,
    pub bin_name: String,
    pub rest: Vec<OsString>,
}

/// Emits the exact frozen `v1` Windows `--apply-update` argv sequence (`argv[1] == "--apply-update"`,
/// `--staged <dir>` adjacent before `--`).
pub fn build_windows_apply_argv(a: &WindowsApplyArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("--apply-update"),
        OsString::from("--wait"),
        OsString::from(a.wait.to_string()),
        OsString::from("--root"),
        a.root.clone().into_os_string(),
        OsString::from("--staged"),
        a.staged.clone().into_os_string(),
        OsString::from("--exe"),
        OsString::from(&a.exe),
        OsString::from("--version"),
        OsString::from(&a.version),
        OsString::from("--sha256"),
        OsString::from(&a.sha256),
        OsString::from("--updates"),
        a.updates.clone().into_os_string(),
        OsString::from("--cwd"),
        a.cwd.clone().into_os_string(),
    ];
    if a.relaunch {
        out.push(OsString::from("--relaunch"));
    }
    out.push(OsString::from("--"));
    out.extend(a.rest.iter().cloned());
    out
}

/// Parses Windows `--apply-update` argv (starting with `--apply-update`), accepting 100% of `v1`
/// flags and skipping unknown `--flag` / `--key val` tokens before `--`.
pub fn parse_windows_apply_argv(argv: &[OsString]) -> Option<WindowsApplyArgs> {
    let mut it = argv.iter().peekable();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = WindowsApplyArgs::default();
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--root" => a.root = PathBuf::from(it.next()?),
            "--staged" => a.staged = PathBuf::from(it.next()?),
            "--exe" => a.exe = it.next()?.to_str()?.to_owned(),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--cwd" => a.cwd = PathBuf::from(it.next()?),
            "--relaunch" => a.relaunch = true,
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            other if other.starts_with("--") => skip_unknown_val(&mut it),
            _ => return None,
        }
    }
    (!a.root.as_os_str().is_empty() && !a.staged.as_os_str().is_empty() && !a.exe.is_empty())
        .then_some(a)
}

/// Emits the exact frozen `v1` macOS `--apply-update` argv sequence.
pub fn build_macos_apply_argv(a: &MacosApplyArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("--apply-update"),
        OsString::from("--wait"),
        OsString::from(a.wait.to_string()),
        OsString::from("--dest"),
        a.dest.clone().into_os_string(),
        OsString::from("--staged"),
        a.staged.clone().into_os_string(),
        OsString::from("--ready-dir"),
        a.ready_dir.clone().into_os_string(),
        OsString::from("--exe-rel"),
        a.exe_rel.clone().into_os_string(),
        OsString::from("--version"),
        OsString::from(&a.version),
        OsString::from("--sha256"),
        OsString::from(&a.sha256),
        OsString::from("--updates"),
        a.updates.clone().into_os_string(),
    ];
    if a.relaunch {
        out.push(OsString::from("--relaunch"));
    }
    if a.no_activate {
        out.push(OsString::from("--no-activate"));
    }
    out.push(OsString::from("--"));
    out.extend(a.rest.iter().cloned());
    out
}

/// Parses macOS `--apply-update` argv, accepting all `v1` flags and skipping unknown flags before `--`.
pub fn parse_macos_apply_argv(argv: &[OsString]) -> Option<MacosApplyArgs> {
    let mut it = argv.iter().peekable();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = MacosApplyArgs::default();
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = PathBuf::from(it.next()?),
            "--staged" => a.staged = PathBuf::from(it.next()?),
            "--ready-dir" => a.ready_dir = PathBuf::from(it.next()?),
            "--exe-rel" => a.exe_rel = PathBuf::from(it.next()?),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--relaunch" => a.relaunch = true,
            "--no-activate" => a.no_activate = true,
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            other if other.starts_with("--") => skip_unknown_val(&mut it),
            _ => return None,
        }
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.staged.as_os_str().is_empty()
        && !a.exe_rel.as_os_str().is_empty()
        && !a.updates.as_os_str().is_empty();
    valid.then_some(a)
}

/// Emits the exact frozen `v1` Linux `--apply-update` argv sequence.
pub fn build_linux_apply_argv(a: &LinuxApplyArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("--apply-update"),
        OsString::from("--wait"),
        OsString::from(a.wait.to_string()),
        OsString::from("--dest"),
        a.dest.clone().into_os_string(),
        OsString::from("--ready-dir"),
        a.ready_dir.clone().into_os_string(),
        OsString::from("--staged-name"),
        OsString::from(&a.staged_name),
        OsString::from("--parent-dev"),
        OsString::from(a.parent_dev.to_string()),
        OsString::from("--parent-ino"),
        OsString::from(a.parent_ino.to_string()),
        OsString::from("--staged-dev"),
        OsString::from(a.staged_dev.to_string()),
        OsString::from("--staged-ino"),
        OsString::from(a.staged_ino.to_string()),
        OsString::from("--staged-size"),
        OsString::from(a.staged_size.to_string()),
        OsString::from("--staged-ctime"),
        OsString::from(a.staged_ctime.to_string()),
        OsString::from("--version"),
        OsString::from(&a.version),
        OsString::from("--sha256"),
        OsString::from(&a.sha256),
        OsString::from("--updates"),
        a.updates.clone().into_os_string(),
        OsString::from("--cwd"),
        a.cwd.clone().into_os_string(),
    ];
    if a.relaunch {
        out.push(OsString::from("--relaunch"));
        out.push(OsString::from("--ctrl-fd"));
        out.push(OsString::from(a.ctrl_fd.to_string()));
    }
    if a.extract_and_run {
        out.push(OsString::from("--extract-and-run"));
    }
    if a.unpacked {
        out.push(OsString::from("--unpacked"));
    }
    if !a.bin_name.is_empty() {
        out.push(OsString::from("--bin-name"));
        out.push(OsString::from(&a.bin_name));
    }
    out.push(OsString::from("--"));
    out.extend(a.rest.iter().cloned());
    out
}

/// Parses Linux `--apply-update` argv, accepting all `v1` flags and skipping unknown flags before `--`.
pub fn parse_linux_apply_argv(argv: &[OsString]) -> Option<LinuxApplyArgs> {
    let mut it = argv.iter().peekable();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = LinuxApplyArgs {
        ctrl_fd: -1,
        ..LinuxApplyArgs::default()
    };
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = PathBuf::from(it.next()?),
            "--ready-dir" => a.ready_dir = PathBuf::from(it.next()?),
            "--staged-name" => a.staged_name = it.next()?.to_str()?.to_owned(),
            "--parent-dev" => a.parent_dev = it.next()?.to_str()?.parse().ok()?,
            "--parent-ino" => a.parent_ino = it.next()?.to_str()?.parse().ok()?,
            "--staged-dev" => a.staged_dev = it.next()?.to_str()?.parse().ok()?,
            "--staged-ino" => a.staged_ino = it.next()?.to_str()?.parse().ok()?,
            "--staged-size" => a.staged_size = it.next()?.to_str()?.parse().ok()?,
            "--staged-ctime" => a.staged_ctime = it.next()?.to_str()?.parse().ok()?,
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--cwd" => a.cwd = PathBuf::from(it.next()?),
            "--ctrl-fd" => a.ctrl_fd = it.next()?.to_str()?.parse().ok()?,
            "--relaunch" => a.relaunch = true,
            "--extract-and-run" => a.extract_and_run = true,
            "--unpacked" => a.unpacked = true,
            "--bin-name" => a.bin_name = it.next()?.to_str()?.to_owned(),
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            other if other.starts_with("--") => skip_unknown_val(&mut it),
            _ => return None,
        }
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.ready_dir.as_os_str().is_empty()
        && !a.staged_name.is_empty()
        && !a.updates.as_os_str().is_empty();
    valid.then_some(a)
}

fn skip_unknown_val<'a>(it: &mut std::iter::Peekable<std::slice::Iter<'a, OsString>>) {
    if let Some(next) = it.peek()
        && !next.as_encoded_bytes().starts_with(b"--")
    {
        let _ = it.next();
    }
}

/// Typed host configuration evaluated lazily by [`run_if_asked_with`] **only** when `argv[1]`
/// matches `--apply-update` (or Linux `--install-linux` / `--uninstall-linux`).
///
/// Preserves compiled-in host configuration (`companion_dll`, `ProductSpec`, `LinuxUpdateConfig`,
/// `SupervisorOptions`, `WarmConfig`, `digest_provider`, legacy env prefixes) across `v1 -> v2`
/// handoffs where the older parent process passes no `RUNE_UPDATE_*` environment variables.
///
/// Manifest signature verification runs inside [`crate::engine::UpdateEngine`] before spawning the
/// supervisor; the supervisor only swaps pre-verified staged artifacts and forwards
/// `digest_provider` to its digest checks (Linux cross-device AppImage copy and Windows bundle
/// identity checks).
pub struct ApplyHostConfig<D> {
    pub data_dir: D,
    #[cfg(target_os = "linux")]
    pub linux: Option<Box<dyn FnOnce() -> crate::linux::LinuxUpdateConfig>>,
    #[cfg(target_os = "macos")]
    pub macos: Option<Box<dyn FnOnce() -> crate::macos::SupervisorOptions>>,
    #[cfg(windows)]
    pub windows: Option<Box<dyn FnOnce() -> crate::windows::supervisor::SupervisorConfig>>,
    /// Optional [`DigestProvider`] forwarded to the `--apply-update` supervisor.
    ///
    /// Defaults to [`crate::crypto::ShaDigestProvider`] when `None`. The macOS supervisor verifies
    /// staged bundles through OS `codesign` and does not compute payload digests.
    pub digest_provider: Option<Arc<dyn DigestProvider>>,
}

impl<D> ApplyHostConfig<D> {
    /// Creates a zero-config [`ApplyHostConfig`] backed only by `data_dir`.
    pub fn new(data_dir: D) -> Self {
        Self {
            data_dir,
            #[cfg(target_os = "linux")]
            linux: None,
            #[cfg(target_os = "macos")]
            macos: None,
            #[cfg(windows)]
            windows: None,
            digest_provider: None,
        }
    }

    /// Sets the [`DigestProvider`] forwarded to the `--apply-update` supervisor.
    pub fn with_digest_provider(mut self, digest: Arc<dyn DigestProvider>) -> Self {
        self.digest_provider = Some(digest);
        self
    }

    #[cfg(target_os = "linux")]
    pub fn with_linux(
        mut self,
        make: impl FnOnce() -> crate::linux::LinuxUpdateConfig + 'static,
    ) -> Self {
        self.linux = Some(Box::new(make));
        self
    }

    #[cfg(target_os = "macos")]
    pub fn with_macos(
        mut self,
        make: impl FnOnce() -> crate::macos::SupervisorOptions + 'static,
    ) -> Self {
        self.macos = Some(Box::new(make));
        self
    }

    #[cfg(windows)]
    pub fn with_windows(
        mut self,
        make: impl FnOnce() -> crate::windows::supervisor::SupervisorConfig + 'static,
    ) -> Self {
        self.windows = Some(Box::new(make));
        self
    }
}

/// Intercepts `--apply-update` (and Linux `--install-linux`/`--uninstall-linux`) early in `main`
/// before GUI/storage initialization, preserving compiled-in host configuration.
pub fn run_if_asked_with<D: FnOnce() -> Option<PathBuf>>(cfg: ApplyHostConfig<D>) {
    #[cfg(target_os = "linux")]
    {
        let first = std::env::args_os().nth(1);
        let is_cli = first.as_deref().and_then(|s| s.to_str()).is_some_and(|s| {
            matches!(
                s,
                "--apply-update" | "--install-linux" | "--uninstall-linux"
            )
        });
        if !is_cli {
            return;
        }
        let linux_cfg = cfg.linux.map(|make| make());
        if let Some(digest) = cfg.digest_provider {
            crate::linux::xdg::run_if_asked_with_digest(
                cfg.data_dir,
                linux_cfg.as_ref(),
                digest.as_ref(),
            );
        } else if let Some(linux_cfg) = linux_cfg.as_ref() {
            crate::linux::run_if_asked_with_config(cfg.data_dir, linux_cfg);
        } else {
            crate::linux::run_if_asked(cfg.data_dir);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // macOS's supervisor delegates bundle integrity checks to OS `codesign`.
        let _ = &cfg.digest_provider;
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        if args.first().and_then(|s| s.to_str()) != Some("--apply-update") {
            return;
        }
        if let Some(make_macos) = cfg.macos {
            let Some(parsed) = parse_macos_apply_argv(&args) else {
                std::process::exit(2);
            };
            let opts = make_macos();
            std::process::exit(crate::macos::run_supervisor(
                &parsed,
                &opts,
                (cfg.data_dir)(),
            ));
        } else {
            crate::macos::run_if_asked(cfg.data_dir);
        }
    }
    #[cfg(windows)]
    {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        if args.first().and_then(|s| s.to_str()) == Some("--apply-update") {
            let digest_provider = cfg.digest_provider;
            if let Some(make_win) = cfg.windows {
                let Some(parsed) = parse_windows_apply_argv(&args) else {
                    std::process::exit(2);
                };
                let mut win_cfg = make_win();
                if win_cfg.digest_provider.is_none() {
                    win_cfg.digest_provider = digest_provider;
                }
                if let Some(dll) = std::env::var_os(crate::windows::supervisor::COMPANION_DLL_ENV)
                    .and_then(|v| v.into_string().ok())
                    .filter(|s| !s.is_empty())
                {
                    win_cfg.companion_dll = Some(dll);
                }
                #[cfg(all(feature = "win-install", any(test, feature = "test-hooks")))]
                if let Some(base) =
                    std::env::var_os(crate::windows::supervisor::TEST_UNINSTALL_KEY_ENV)
                        .and_then(|v| v.into_string().ok())
                        .filter(|s| !s.is_empty())
                {
                    win_cfg.registry_base = Some(base);
                }
                std::process::exit(crate::windows::supervisor::run_apply_args(
                    &parsed, &win_cfg,
                ));
            } else if let Some(digest) = digest_provider {
                crate::windows::run_if_asked_with(move || {
                    crate::windows::supervisor::SupervisorConfig {
                        digest_provider: Some(digest),
                        ..Default::default()
                    }
                });
            } else {
                crate::windows::run_if_asked(cfg.data_dir);
            }
            return;
        }
        #[cfg(feature = "win-install")]
        {
            let make_win = cfg.windows;
            crate::win_install::run_if_asked_with_product(
                move || make_win.and_then(|make| make().product),
                cfg.data_dir,
            );
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (cfg.data_dir, cfg.digest_provider);
    }
}

/// Intercepts `--apply-update` (and Linux `--install-linux`/`--uninstall-linux`) early in `main`
/// before GUI/storage initialization.
pub fn run_if_asked(data_dir: impl FnOnce() -> Option<PathBuf>) {
    run_if_asked_with(ApplyHostConfig::new(data_dir));
}
