//! Linux `--install-linux` / `--uninstall-linux` CLI bootstrapper, XDG/user-data prefix overlap
//! guards (`forbidden_data_dirs`, `$XDG_{DATA,CONFIG,STATE,CACHE}_HOME`), and user-data sentinel
//! protection.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;

use super::LinuxUpdateConfig;
use super::appimage;
use super::clone::LinuxCloner;
use super::dirfd::{self, VerifiedDir};
use super::unpacked::{
    ICON_SIZES, INSTALL_RECEIPT_NAME, INSTALL_SCHEMA, INSTALL_SEQ, InstallReceipt,
    copy_optional_file, copy_packaged_desktop, discover_source_share, now_unix_secs,
    read_install_receipt, sync_tree_binaries, write_install_receipt,
};
use super::xdg;

/// Returns `true` when `dir` contains user/server data sentinels (`storage`, `<slug>.sqlite*`,
/// `<slug>.db*`, or any configured sentinel prefix/name).
pub fn has_user_data_sentinels(dir: &Path, cfg: &LinuxUpdateConfig) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s == "storage" {
            return true;
        }
        if cfg
            .user_data_sentinels
            .iter()
            .any(|sent| !sent.is_empty() && (s == sent.as_str() || s.starts_with(sent.as_str())))
        {
            return true;
        }
    }
    false
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

const MAX_POSIX_SYMLINK_HOPS: usize = 40;

enum PosixStep {
    Root,
    Parent,
    Normal(OsString),
}

fn push_path_steps_front(path: &Path, queue: &mut VecDeque<PosixStep>) {
    let mut steps = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => steps.push(PosixStep::Root),
            Component::CurDir => {}
            Component::ParentDir => steps.push(PosixStep::Parent),
            Component::Normal(seg) => steps.push(PosixStep::Normal(seg.to_os_string())),
        }
    }
    for step in steps.into_iter().rev() {
        queue.push_front(step);
    }
}

/// Resolves `path` component-by-component following POSIX VFS semantics: every symlink component is
/// expanded BEFORE any subsequent `..` (`ParentDir`) is applied, and non-existing trailing segments
/// are preserved. Returns `None` if symlink expansion exceeds `MAX_POSIX_SYMLINK_HOPS` (40) or a
/// symlink cannot be read (callers fail closed).
fn resolve_posix_path(path: &Path) -> Option<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut queue: VecDeque<PosixStep> = VecDeque::new();
    push_path_steps_front(&abs, &mut queue);

    let mut out = PathBuf::new();
    let mut hops: usize = 0;

    while let Some(step) = queue.pop_front() {
        match step {
            PosixStep::Root => out = PathBuf::from("/"),
            PosixStep::Parent => {
                out.pop();
            }
            PosixStep::Normal(seg) => {
                out.push(&seg);
                if let Ok(meta) = fs::symlink_metadata(&out)
                    && meta.file_type().is_symlink()
                {
                    hops += 1;
                    if hops > MAX_POSIX_SYMLINK_HOPS {
                        return None;
                    }
                    let target = fs::read_link(&out).ok()?;
                    out.pop();
                    if target.is_absolute() {
                        out = PathBuf::from("/");
                    }
                    push_path_steps_front(&target, &mut queue);
                }
            }
        }
    }
    if out.as_os_str().is_empty() {
        out = PathBuf::from("/");
    }
    Some(out)
}

fn paths_overlap_resolved(cand_lex: &Path, cand_posix: &Path, forb: &Path) -> bool {
    let forb_lex = normalize_lexical(forb);
    if cand_lex == forb_lex || cand_lex.starts_with(&forb_lex) || forb_lex.starts_with(cand_lex) {
        return true;
    }
    let Some(forb_posix) = resolve_posix_path(forb) else {
        return true;
    };
    cand_posix == forb_posix
        || cand_posix.starts_with(&forb_posix)
        || forb_posix.starts_with(cand_posix)
}

fn collect_xdg_base_dirs(
    home: Option<&Path>,
    xdg_paths: Option<&xdg::XdgPaths>,
    get_env: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(8);
    let mut push_abs = |p: PathBuf| {
        if p.is_absolute() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Some(paths) = xdg_paths {
        push_abs(paths.data_home.clone());
    }
    for key in [
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        if let Some(raw) = get_env(key).filter(|v| !v.is_empty()) {
            push_abs(PathBuf::from(raw));
        }
    }
    if let Some(h) = home {
        push_abs(h.join(".local/share"));
        push_abs(h.join(".config"));
        push_abs(h.join(".local/state"));
        push_abs(h.join(".cache"));
    }
    dirs
}

/// Returns `true` when `prefix` is a reserved system, home, XDG data/config/state/cache, or
/// configured `forbidden_data_dirs` directory (including POSIX symlink-before-`..` resolution and
/// ancestor/child overlap).
pub fn is_forbidden_prefix(prefix: &Path, cfg: &LinuxUpdateConfig) -> bool {
    is_forbidden_prefix_in(prefix, cfg, None)
}

pub(super) fn is_forbidden_prefix_in(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> bool {
    is_forbidden_prefix_with_env(prefix, cfg, xdg_paths, rune_core::env::var_os)
}

/// Same as [`is_forbidden_prefix`] with explicit `xdg_paths` and environment lookup closure.
pub fn is_forbidden_prefix_with_env(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
    get_env: impl Fn(&str) -> Option<OsString>,
) -> bool {
    if !prefix.is_absolute()
        || xdg::has_control_chars(prefix)
        || prefix
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return true;
    }
    let norm = normalize_lexical(prefix);
    let Some(posix) = resolve_posix_path(prefix) else {
        return true;
    };
    for sys in [Path::new("/"), Path::new("/usr"), Path::new("/usr/local")] {
        let Some(sys_posix) = resolve_posix_path(sys) else {
            return true;
        };
        if norm == sys || posix == sys || posix == sys_posix {
            return true;
        }
    }
    let home = xdg_paths
        .map(|p| p.home.clone())
        .or_else(|| get_env("HOME").map(PathBuf::from))
        .filter(|h| h.is_absolute());
    if let Some(ref h) = home {
        let h_lex = normalize_lexical(h);
        let Some(h_posix) = resolve_posix_path(h) else {
            return true;
        };
        if norm == h_lex || posix == h_posix {
            return true;
        }
    }

    let xdg_dirs = collect_xdg_base_dirs(home.as_deref(), xdg_paths, &get_env);
    for base in &xdg_dirs {
        if paths_overlap_resolved(&norm, &posix, base) {
            return true;
        }
    }

    overlaps_forbidden_data_dirs(&norm, &posix, home.as_deref(), &xdg_dirs, cfg)
}

fn overlaps_forbidden_data_dirs(
    norm: &Path,
    posix: &Path,
    home: Option<&Path>,
    xdg_dirs: &[PathBuf],
    cfg: &LinuxUpdateConfig,
) -> bool {
    for raw in &cfg.forbidden_data_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cand = Path::new(trimmed);
        if cand.is_absolute() {
            if paths_overlap_resolved(norm, posix, cand) {
                return true;
            }
            continue;
        }
        if let Some(h) = home
            && paths_overlap_resolved(norm, posix, &h.join(cand))
        {
            return true;
        }
        if xdg_dirs
            .iter()
            .any(|base| paths_overlap_resolved(norm, posix, &base.join(cand)))
        {
            return true;
        }
    }
    false
}

/// Narrowly allows updating, detecting, or uninstalling an **already-existing, receipt-backed**
/// `$XDG_DATA_HOME/<legacy_xdg_data_app_dir>` install when `prefix` matches that exact directory,
/// carries a valid channel-matching `install.json`, contains zero user-data sentinels, and never
/// overlaps any forbidden user-data or non-data XDG directory. Fresh installs are always refused.
pub(super) fn is_allowed_existing_legacy_xdg_install(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> bool {
    is_allowed_existing_legacy_xdg_install_with_env(prefix, cfg, xdg_paths, rune_core::env::var_os)
}

pub(super) fn is_allowed_existing_legacy_xdg_install_with_env(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
    get_env: impl Fn(&str) -> Option<OsString>,
) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Some(rel) = cfg
        .legacy_xdg_data_app_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && !s.contains('/')
                && !s.contains('\\')
                && !xdg::has_control_chars(Path::new(s))
        })
    else {
        return false;
    };
    if !prefix.is_absolute()
        || xdg::has_control_chars(prefix)
        || prefix
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let norm = normalize_lexical(prefix);
    let Some(posix) = resolve_posix_path(prefix) else {
        return false;
    };
    let home = xdg_paths
        .map(|p| p.home.clone())
        .or_else(|| get_env("HOME").map(PathBuf::from))
        .filter(|h| h.is_absolute());
    let effective_data_home = xdg_paths
        .map(|p| p.data_home.clone())
        .or_else(|| {
            get_env("XDG_DATA_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
        .filter(|p| p.is_absolute());
    let Some(data_home) = effective_data_home else {
        return false;
    };
    let expected = data_home.join(rel);
    let exp_lex = normalize_lexical(&expected);
    if !resolve_posix_path(&expected).is_some_and(|exp_posix| norm == exp_lex && posix == exp_posix)
    {
        return false;
    }
    for key in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
        if let Some(raw) = get_env(key).filter(|v| !v.is_empty())
            && paths_overlap_resolved(&norm, &posix, Path::new(&raw))
        {
            return false;
        }
    }
    if let Some(ref h) = home {
        for sub in [".config", ".local/state", ".cache"] {
            if paths_overlap_resolved(&norm, &posix, &h.join(sub)) {
                return false;
            }
        }
    }
    let xdg_dirs = collect_xdg_base_dirs(home.as_deref(), xdg_paths, &get_env);
    if overlaps_forbidden_data_dirs(&norm, &posix, home.as_deref(), &xdg_dirs, cfg) {
        return false;
    }
    let uid = dirfd::effective_uid();
    let Ok(meta) = fs::symlink_metadata(prefix) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() || (uid != 0 && meta.uid() != uid) {
        return false;
    }
    let bin_dir = prefix.join("bin");
    let Ok(bin_dir_meta) = fs::symlink_metadata(&bin_dir) else {
        return false;
    };
    if bin_dir_meta.file_type().is_symlink()
        || !bin_dir_meta.is_dir()
        || (uid != 0 && bin_dir_meta.uid() != uid)
    {
        return false;
    }
    let bin_path = bin_dir.join(&cfg.package_name);
    let Ok(bin_meta) = fs::symlink_metadata(&bin_path) else {
        return false;
    };
    if bin_meta.file_type().is_symlink()
        || !bin_meta.is_file()
        || (uid != 0 && bin_meta.uid() != uid)
    {
        return false;
    }
    !has_user_data_sentinels(prefix, cfg)
        && read_install_receipt(prefix).is_some_and(|r| cfg.receipt_matches_channel(&r.channel))
}

fn resolve_prefix(
    prefix_override: Option<&Path>,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> Result<PathBuf, String> {
    let prefix = match prefix_override {
        Some(p) if xdg::has_control_chars(p) => {
            return Err("install prefix must not contain control characters".into());
        }
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => std::env::current_dir()
            .map_err(|e| format!("could not resolve working directory: {e}"))?
            .join(p),
        None => match xdg_paths {
            Some(paths) => paths.default_install_prefix(&cfg.package_name),
            None => xdg::default_prefix(cfg)
                .ok_or_else(|| "could not resolve default install prefix".to_owned())?,
        },
    };
    if is_forbidden_prefix_in(&prefix, cfg, xdg_paths)
        && !is_allowed_existing_legacy_xdg_install(&prefix, cfg, xdg_paths)
    {
        return Err(format!(
            "refusing unsafe or reserved install prefix {}",
            prefix.display()
        ));
    }
    Ok(prefix)
}

/// Bootstraps or updates an unpacked user install at `prefix_override` (default
/// `~/.local/lib/<pkg>`) from `source_exe` (default `/proc/self/exe`).
pub fn install_linux(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
    source_exe: Option<&Path>,
    register_xdg: bool,
) -> Result<PathBuf, String> {
    install_linux_in(cfg, prefix_override, source_exe, register_xdg, None)
}

/// Same as [`install_linux`] with optional explicit [`xdg::XdgPaths`] (never touching real `$HOME`).
pub fn install_linux_in(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
    source_exe: Option<&Path>,
    register_xdg: bool,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> Result<PathBuf, String> {
    let prefix = resolve_prefix(prefix_override, cfg, xdg_paths)?;
    let parent = prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "install prefix has no parent directory".to_owned())?;
    let prefix_name = prefix
        .file_name()
        .ok_or_else(|| "install prefix has no name".to_owned())?;
    let prefix_cname = dirfd::entry_name_cstring(prefix_name, "install prefix name")?;
    let uid = dirfd::effective_uid();

    fs::create_dir_all(parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;

    let mut prev_installed_icons: Vec<String> = Vec::new();
    let existing_install = match parent_vdir.stat_entry(&prefix_cname) {
        Ok(st) => {
            if !st.is_dir || (uid != 0 && st.uid != uid) {
                return Err(format!(
                    "{} exists and is not a user-owned directory",
                    prefix.display()
                ));
            }
            let _ = parent_vdir.open_subdir(&prefix_cname, uid)?;
            if has_user_data_sentinels(&prefix, cfg) {
                return Err(format!(
                    "refusing to overwrite directory {} containing user/server data",
                    prefix.display()
                ));
            }
            let is_empty = fs::read_dir(&prefix)
                .map_err(|e| format!("cannot inspect {}: {e}", prefix.display()))?
                .next()
                .is_none();
            if !is_empty {
                let Some(prev) = read_install_receipt(&prefix) else {
                    return Err(format!(
                        "refusing to overwrite non-empty directory {} without a valid {INSTALL_RECEIPT_NAME}",
                        prefix.display()
                    ));
                };
                if !cfg.receipt_matches_channel(&prev.channel) {
                    return Err(format!(
                        "refusing to replace {} (channel '{}') with '{}' build",
                        prefix.display(),
                        prev.channel,
                        cfg.effective_build_channel()
                    ));
                }
                prev_installed_icons = prev.installed_icons;
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("cannot inspect {}: {e}", prefix.display())),
    };

    let exe_raw = match source_exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|e| format!("cannot resolve current executable: {e}"))?,
    };
    let exe_real = exe_raw.canonicalize().unwrap_or(exe_raw);
    appimage::validate_elf64_host_header(&exe_real, "source executable")?;

    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_name = format!(
        ".{}.install-{}-{seq}",
        prefix_name.to_string_lossy(),
        std::process::id()
    );
    let stage_cname = dirfd::entry_name_cstring(OsStr::new(&stage_name), "install stage dir")?;
    let stage_dir = parent.join(&stage_name);
    let mut db = DirBuilder::new();
    db.mode(0o755);
    db.create(&stage_dir)
        .map_err(|e| format!("could not create install staging dir: {e}"))?;

    let cloner = LinuxCloner::new();
    let pkg = &cfg.package_name;
    let populate = (|| -> Result<(), String> {
        let bin_dir = stage_dir.join("bin");
        fs::create_dir_all(&bin_dir).map_err(|e| format!("could not create bin dir: {e}"))?;
        let dst_bin = bin_dir.join(pkg);
        cloner
            .copy_path_or_reflink(&exe_real, &dst_bin, Some(0o755))
            .map_err(|e| format!("could not copy executable into {}: {e}", dst_bin.display()))?;

        if let Some((src_share, from_appdir)) = discover_source_share(&exe_real) {
            for rel in &cfg.updater.extra_warm_binaries {
                if let Some(sub) = rel.strip_prefix("share/")
                    && !sub.contains("..")
                {
                    let _ = copy_optional_file(
                        &cloner,
                        &src_share.join(sub),
                        &stage_dir.join("share").join(sub),
                        0o755,
                    )?;
                }
            }
            for rel in &cfg.extra_share_files {
                if !rel.is_empty() && !Path::new(rel).is_absolute() && !rel.contains("..") {
                    let _ = copy_optional_file(
                        &cloner,
                        &src_share.join(rel),
                        &stage_dir.join("share").join(rel),
                        0o644,
                    )?;
                }
            }
            let src_apps = src_share.join("applications");
            if src_apps.is_dir()
                && let Ok(entries) = fs::read_dir(&src_apps)
            {
                let dst_apps = stage_dir.join("share/applications");
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().ends_with(".desktop") {
                        copy_packaged_desktop(
                            &cloner,
                            &entry.path(),
                            &dst_apps.join(name),
                            pkg,
                            from_appdir,
                        )?;
                    }
                }
            }
            for &size in ICON_SIZES {
                let rel = format!("icons/hicolor/{size}x{size}/apps/{pkg}.png");
                let _ = copy_optional_file(
                    &cloner,
                    &src_share.join(&rel),
                    &stage_dir.join("share").join(&rel),
                    0o644,
                )?;
            }
            let src_doc = src_share.join("doc").join(pkg);
            if src_doc.is_dir()
                && let Ok(entries) = fs::read_dir(&src_doc)
            {
                let dst_doc = stage_dir.join("share/doc").join(pkg);
                for entry in entries.flatten() {
                    let _ = copy_optional_file(
                        &cloner,
                        &entry.path(),
                        &dst_doc.join(entry.file_name()),
                        0o644,
                    )?;
                }
            }
        }

        let channel = cfg
            .normalize_channel(cfg.effective_build_channel())
            .to_owned();
        let receipt = InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel,
            installed_at: now_unix_secs(),
            xdg_registered: false,
            installed_icons: prev_installed_icons.clone(),
        };
        write_install_receipt(&stage_dir, &receipt)?;
        sync_tree_binaries(&stage_dir, cfg)?;
        Ok(())
    })();

    if let Err(e) = populate {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(e);
    }

    if existing_install {
        match parent_vdir.exchange_with(&stage_cname, &parent_vdir, &prefix_cname) {
            Ok(()) => {
                parent_vdir.sync().ok();
                fs::remove_dir_all(&stage_dir).ok();
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
                ) =>
            {
                let bak_name = format!(
                    ".{}.rollback-{}.bak",
                    prefix_name.to_string_lossy(),
                    std::process::id()
                );
                let bak_cname = dirfd::entry_name_cstring(OsStr::new(&bak_name), "install backup")?;
                let bak_path = parent.join(&bak_name);
                fs::remove_dir_all(&bak_path).ok();
                parent_vdir
                    .rename_entry(&prefix_cname, &bak_cname)
                    .map_err(|err| {
                        fs::remove_dir_all(&stage_dir).ok();
                        format!("could not move existing install aside: {err}")
                    })?;
                if let Err(err) = parent_vdir.rename_entry(&stage_cname, &prefix_cname) {
                    let rb = parent_vdir.rename_entry(&bak_cname, &prefix_cname);
                    fs::remove_dir_all(&stage_dir).ok();
                    return match rb {
                        Ok(()) => Err(format!("could not move new install into place: {err}")),
                        Err(rbe) => Err(format!(
                            "could not move new install into place ({err}); rollback also failed ({rbe})"
                        )),
                    };
                }
                parent_vdir.sync().ok();
                fs::remove_dir_all(&bak_path).ok();
            }
            Err(e) => {
                fs::remove_dir_all(&stage_dir).ok();
                return Err(format!("could not replace existing install: {e}"));
            }
        }
    } else if let Err(e) = parent_vdir.rename_entry(&stage_cname, &prefix_cname) {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(format!(
            "could not finalize install at {}: {e}",
            prefix.display()
        ));
    } else {
        parent_vdir.sync().ok();
    }

    xdg::install_local_bin_symlink(&prefix, cfg, xdg_paths.map(|p| p.local_bin.as_path()))?;
    if register_xdg {
        let outcome = match xdg_paths {
            Some(p) => xdg::refresh_xdg_registration_in(
                &prefix,
                &prev_installed_icons,
                cfg,
                &p.data_home,
                xdg::DEFAULT_XDG_CACHE_TIMEOUT,
            )?,
            None => xdg::refresh_xdg_registration(&prefix, &prev_installed_icons, cfg)?,
        };
        let final_receipt = InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: cfg
                .normalize_channel(cfg.effective_build_channel())
                .to_owned(),
            installed_at: now_unix_secs(),
            xdg_registered: outcome.xdg_registered,
            installed_icons: outcome.installed_icons,
        };
        write_install_receipt(&prefix, &final_receipt)?;
    }
    Ok(prefix)
}

/// Cleanly removes an unpacked user install at `prefix_override` strictly after verifying
/// ownership, absence of user/server data, and `<prefix>/install.json`, removing only the managed
/// `~/.local/bin/<pkg>` symlink, managed `.desktop`, and icons recorded in `install.json`.
pub fn uninstall_linux(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
) -> Result<(), String> {
    uninstall_linux_in(cfg, prefix_override, None)
}

/// Same as [`uninstall_linux`] with optional explicit [`xdg::XdgPaths`] (never touching real `$HOME`).
pub fn uninstall_linux_in(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> Result<(), String> {
    let prefix = resolve_prefix(prefix_override, cfg, xdg_paths)?;
    if has_user_data_sentinels(&prefix, cfg) {
        return Err(format!(
            "refusing to uninstall {}: directory contains user/server data",
            prefix.display()
        ));
    }
    let parent = prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "install prefix has no parent directory".to_owned())?;
    let prefix_name = prefix
        .file_name()
        .ok_or_else(|| "install prefix has no name".to_owned())?;
    let prefix_cname = dirfd::entry_name_cstring(prefix_name, "install prefix name")?;
    let uid = dirfd::effective_uid();

    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let _root_vdir = parent_vdir.open_subdir(&prefix_cname, uid)?;
    let Some(receipt) = read_install_receipt(&prefix) else {
        return Err(format!(
            "refusing to uninstall {}: missing or foreign {INSTALL_RECEIPT_NAME}",
            prefix.display()
        ));
    };
    if !cfg.receipt_matches_channel(&receipt.channel) {
        return Err(format!(
            "refusing to uninstall {} (channel '{}' does not match '{}' build)",
            prefix.display(),
            receipt.channel,
            cfg.effective_build_channel()
        ));
    }

    xdg::remove_local_bin_symlink(&prefix, cfg, xdg_paths.map(|p| p.local_bin.as_path()));
    xdg::remove_xdg_registration(
        &prefix,
        &receipt,
        cfg,
        xdg_paths.map(|p| p.data_home.as_path()),
    );
    fs::remove_dir_all(&prefix)
        .map_err(|e| format!("could not remove {}: {e}", prefix.display()))?;
    parent_vdir.sync().ok();
    Ok(())
}
