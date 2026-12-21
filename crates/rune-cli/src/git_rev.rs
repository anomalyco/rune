//! Git revision and upstream repository resolution shared by `build.rs` and `rune new`.
//!
//! Kept free of third-party crate dependencies so `build.rs` can include it directly without
//! duplicating URL normalization or git-remote verification logic.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const MAX_SYMREF_DEPTH: usize = 8;
const GIT_FALLBACK_ENVS: &[&str] = &[
    "GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_CONFIG_NOSYSTEM",
];

/// Result of resolving an upstream `anomalyco/rune` commit locally without network access.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpstreamRevLookup {
    /// Commit SHA guaranteed to exist on an upstream `anomalyco/rune` remote tracking ref, if any.
    pub rev: Option<String>,
    /// Existing git metadata files (or the deepest existing ancestor under `refs/` for absent
    /// loose refs) that `build.rs` should watch via `cargo:rerun-if-changed`.
    pub watch_paths: Vec<PathBuf>,
}

/// Returns `true` if `sha` looks like a Git hexadecimal commit object ID (7..=40 hex chars).
pub fn is_valid_git_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_git_repo_parts(url: &str) -> Option<(&str, &str)> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return None;
        }
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host_port
            .split_once(':')
            .map_or(host_port, |(h, _)| h)
            .trim();
        let norm_path = strip_repo_path(path);
        if host.is_empty() || norm_path.is_empty() {
            return None;
        }
        return Some((host, norm_path));
    }

    // SCP-like syntax: `[user@]host:owner/repo[.git]` (skip single-letter Windows drive prefixes).
    let (host_part, path) = trimmed.split_once(':')?;
    if host_part.len() <= 1 || host_part.contains('/') || host_part.contains('\\') {
        return None;
    }
    let host = host_part.rsplit_once('@').map_or(host_part, |(_, h)| h).trim();
    let norm_path = strip_repo_path(path);
    if host.is_empty() || norm_path.is_empty() {
        return None;
    }
    Some((host, norm_path))
}

/// Parses a remote Git URL into canonical lowercase `(host, path)` with trailing `/` and
/// optional `.git` stripped. Returns `None` for local paths and `file://` URLs.
pub fn canonical_git_repo(url: &str) -> Option<(String, String)> {
    let (host, norm_path) = parse_git_repo_parts(url)?;
    Some((host.to_ascii_lowercase(), norm_path.to_ascii_lowercase()))
}

fn strip_repo_path(path: &str) -> &str {
    let mut s = path.trim().trim_matches('/');
    // Byte compare: a `str` slice at `len - 4` panics when that lands inside a multi-byte char.
    if s.len() >= 4 && s.as_bytes()[s.len() - 4..].eq_ignore_ascii_case(b".git") {
        s = &s[..s.len() - 4];
    }
    s.trim_matches('/')
}

/// Returns `true` when `url` points directly to the upstream `anomalyco/rune` GitHub repository.
pub fn is_upstream_rune_url(url: &str) -> bool {
    parse_git_repo_parts(url).is_some_and(|(host, path)| {
        host.eq_ignore_ascii_case("github.com") && path.eq_ignore_ascii_case("anomalyco/rune")
    })
}

/// Returns `true` when `a` and `b` identify the same Git repository (ignoring protocol,
/// credentials, trailing slash, and `.git` suffix).
pub fn same_repo_url(a: &str, b: &str) -> bool {
    match (parse_git_repo_parts(a), parse_git_repo_parts(b)) {
        (Some((ha, pa)), Some((hb, pb))) => {
            ha.eq_ignore_ascii_case(hb) && pa.eq_ignore_ascii_case(pb)
        }
        _ => strip_repo_path(a).eq_ignore_ascii_case(strip_repo_path(b)),
    }
}

/// Reads the current `HEAD` commit SHA of the git repository containing `dir`.
pub fn git_head_rev(dir: &Path) -> Option<String> {
    match open_git_layout(dir) {
        GitLayoutProbe::Found(layout) => {
            let mut packed = None;
            if let Some(sha) = resolve_ref(&layout, "HEAD", &mut packed, None) {
                return Some(sha);
            }
        }
        GitLayoutProbe::NotRepo => return None,
        GitLayoutProbe::Fallback => {}
    }
    git_stdout(dir, &["rev-parse", "HEAD"]).filter(|sha| is_git_rev_sha(sha))
}

/// Extracts the commit revision from a Cargo git checkout directory
/// (`.../git/checkouts/<repo-hash>/<rev>/`) when built via `cargo install --git` or as a
/// Cargo git dependency where no `.git` metadata directory is present.
pub fn cargo_git_checkout_rev(dir: &Path) -> Option<String> {
    let mut cur = Some(dir);
    for _ in 0..4 {
        let candidate = cur?;
        if candidate.join(".cargo-ok").is_file() {
            let rev = candidate.file_name().and_then(|n| n.to_str())?;
            let in_cargo_checkouts = candidate
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "checkouts");
            if in_cargo_checkouts && is_valid_git_sha(rev) {
                return Some(rev.to_ascii_lowercase());
            }
        }
        cur = candidate.parent();
    }
    None
}

/// Resolves an upstream `anomalyco/rune` commit purely from local git state (zero network I/O).
///
/// Finds a local remote whose URL points to `github.com/anomalyco/rune` (preferring `upstream`,
/// then `origin`) and computes `merge-base(HEAD, refs/remotes/<remote>/dev)` (falling back to
/// `refs/remotes/<remote>/HEAD` or the tracking ref itself). This ensures:
/// - Clean or dirty checkouts on `origin/dev` resolve to `HEAD`.
/// - Local feature branches or forks with an `upstream` remote resolve to their upstream base
///   commit rather than an unpushed local or fork-only SHA.
/// - Forks without an `anomalyco/rune` remote, Cargo git-db checkouts, and source tarballs return
///   `None` so `rune new` never writes an unreachable fork SHA.
pub fn upstream_dev_rev(dir: &Path) -> UpstreamRevLookup {
    match open_git_layout(dir) {
        GitLayoutProbe::Found(layout) => upstream_dev_rev_direct(dir, &layout).unwrap_or_else(|| {
            upstream_dev_rev_cli(dir, Some(layout.git_dir.join("config.worktree")))
        }),
        GitLayoutProbe::NotRepo => UpstreamRevLookup::default(),
        GitLayoutProbe::Fallback => upstream_dev_rev_cli(dir, None),
    }
}

/// Extracts the commit SHA for `refs/heads/<branch>` from `git ls-remote` stdout.
pub fn parse_ls_remote_rev(stdout: &str, branch: &str) -> Option<String> {
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(sha) = parts.next() else {
            continue;
        };
        let Some(ref_name) = parts.next() else {
            continue;
        };
        if ref_name.strip_prefix("refs/heads/") == Some(branch) && is_valid_git_sha(sha) {
            return Some(sha.to_string());
        }
    }
    None
}

/// Queries `<url>`'s `dev` branch tip via `git ls-remote` without prompting for credentials.
pub fn resolve_remote_dev_rev(url: &str) -> Option<String> {
    let out = Command::new("git")
        .args([
            "-c",
            "http.lowSpeedLimit=1000",
            "-c",
            "http.lowSpeedTime=10",
            "ls-remote",
            "--heads",
            url,
            "dev",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_ls_remote_rev(&stdout, "dev")
}

/// Resolves a verified local upstream `anomalyco/rune` revision at scaffold time from the first
/// candidate directory belonging to a checkout with an upstream `anomalyco/rune` remote.
///
/// Uses [`upstream_dev_rev`] so unpushed local commits and fork-only checkouts are never pinned.
pub fn resolve_local_upstream_dev_rev(candidates: &[&Path]) -> Option<String> {
    for &dir in candidates {
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            continue;
        }
        if let Some(rev) = upstream_dev_rev(dir).rev {
            return Some(rev);
        }
    }
    None
}

/// Resolves the git `rev` to write into a newly scaffolded `Cargo.toml`.
///
/// Precedence:
/// 1. Explicit `--rev` passed by the user.
/// 2. Compile-time verified upstream `default_rev` when targeting `default_repo_url`.
/// 3. Live `refs/heads/dev` lookup on `target_url` via `lookup_remote_dev`.
/// 4. `None` (renders `branch = "dev"`) when offline or unreachable.
pub fn resolve_git_rev<F>(
    explicit_rev: Option<&str>,
    target_url: &str,
    default_repo_url: &str,
    default_rev: &str,
    lookup_remote_dev: F,
) -> Option<String>
where
    F: FnOnce(&str) -> Option<String>,
{
    resolve_git_rev_with_local(
        explicit_rev,
        target_url,
        default_repo_url,
        default_rev,
        || None,
        lookup_remote_dev,
    )
}

/// Resolves the git `rev` to write into a newly scaffolded `Cargo.toml`, checking a local
/// verified upstream checkout when compile-time `default_rev` is empty (untracked local builds).
///
/// Precedence:
/// 1. Explicit `--rev` passed by the user.
/// 2. Compile-time verified upstream `default_rev` when targeting `default_repo_url`.
/// 3. Scaffold-time verified local upstream checkout via `lookup_local_upstream` when targeting
///    `default_repo_url`.
/// 4. Live `refs/heads/dev` lookup on `target_url` via `lookup_remote_dev`.
/// 5. `None` (renders `branch = "dev"`) when offline or unreachable.
pub fn resolve_git_rev_with_local<L, R>(
    explicit_rev: Option<&str>,
    target_url: &str,
    default_repo_url: &str,
    default_rev: &str,
    lookup_local_upstream: L,
    lookup_remote_dev: R,
) -> Option<String>
where
    L: FnOnce() -> Option<String>,
    R: FnOnce(&str) -> Option<String>,
{
    if let Some(rev) = explicit_rev.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(rev.to_string());
    }
    if same_repo_url(target_url, default_repo_url) {
        if !default_rev.is_empty() {
            return Some(default_rev.to_string());
        }
        if let Some(rev) = lookup_local_upstream()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Some(rev);
        }
    }
    lookup_remote_dev(target_url)
}

struct GitLayout {
    git_dir: PathBuf,
    common_dir: PathBuf,
}

enum GitLayoutProbe {
    Found(GitLayout),
    NotRepo,
    Fallback,
}

#[derive(Default)]
struct ParsedGitConfig {
    remotes: Vec<(String, String)>,
    worktree_config: bool,
    has_non_files_ref_storage: bool,
    saw_extensions: bool,
    is_bare: bool,
}

enum ConfigSection {
    Other,
    Core,
    Remote(String),
    Extensions,
}

fn is_git_oid(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_git_rev_sha(sha: &str) -> bool {
    is_valid_git_sha(sha) || is_git_oid(sha)
}

fn is_git_bool_true(v: &str) -> bool {
    !v.is_empty()
        && !v.eq_ignore_ascii_case("false")
        && !v.eq_ignore_ascii_case("no")
        && !v.eq_ignore_ascii_case("off")
        && v != "0"
}

fn resolve_gitdir_file(ancestor: &Path, dot_git: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(dot_git).ok()?;
    let rel = raw.trim().strip_prefix("gitdir:")?.trim();
    if rel.is_empty() { return None; }
    let resolved = ancestor.join(rel);
    if resolved.is_dir() { Some(resolved) } else { None }
}

fn open_git_layout(dir: &Path) -> GitLayoutProbe {
    if !dir.is_dir() { return GitLayoutProbe::NotRepo; }
    if GIT_FALLBACK_ENVS.iter().any(|k| env::var_os(k).is_some()) {
        return GitLayoutProbe::Fallback;
    }
    let base = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        let Ok(cwd) = env::current_dir() else { return GitLayoutProbe::Fallback; };
        cwd.join(dir)
    };
    let start = if base.components().any(|c| matches!(c, Component::ParentDir)) {
        let Ok(canon) = fs::canonicalize(&base) else { return GitLayoutProbe::Fallback; };
        canon
    } else {
        base
    };
    let mut found = None;
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() { found = Some(dot_git); break; }
        if dot_git.is_file() {
            found = resolve_gitdir_file(ancestor, &dot_git);
            if found.is_none() { return GitLayoutProbe::Fallback; }
            break;
        }
        if ancestor.join("HEAD").is_file() && ancestor.join("objects").is_dir() {
            return GitLayoutProbe::Fallback;
        }
    }
    let Some(git_dir) = found else { return GitLayoutProbe::NotRepo; };
    let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(raw) if !raw.trim().is_empty() => git_dir.join(raw.trim()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => git_dir.clone(),
        _ => return GitLayoutProbe::Fallback,
    };
    if !git_dir.join("HEAD").is_file()
        || !common_dir.is_dir()
        || git_dir.join("reftable").is_dir()
        || common_dir.join("reftable").is_dir()
    {
        return GitLayoutProbe::Fallback;
    }
    GitLayoutProbe::Found(GitLayout { git_dir, common_dir })
}

fn is_safe_git_ref_name(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains(['\\', ':', '\0'])
        && !path.has_root()
        && !path.components().any(|c| matches!(c, Component::Prefix(_)))
        && name.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

fn is_per_worktree_ref(r: &str) -> bool {
    !r.starts_with("refs/")
        || ["refs/bisect/", "refs/worktree/", "refs/rewritten/"].iter().any(|p| r.starts_with(p))
}

fn lookup_packed_ref(packed: &str, ref_name: &str) -> Option<String> {
    packed.lines().map(str::trim).find_map(|line| {
        if line.is_empty() || line.starts_with(['#', '^']) { return None; }
        let (sha, name) = line.split_once(' ')?;
        (name.trim() == ref_name && is_git_oid(sha)).then(|| sha.to_ascii_lowercase())
    })
}

fn resolve_ref(
    layout: &GitLayout,
    start_ref: &str,
    packed: &mut Option<Option<String>>,
    mut watch: Option<&mut Vec<PathBuf>>,
) -> Option<String> {
    if !is_safe_git_ref_name(start_ref) { return None; }
    let mut current = start_ref.to_owned();
    for _ in 0..MAX_SYMREF_DEPTH {
        let per_worktree = is_per_worktree_ref(&current);
        let base = if per_worktree { &layout.git_dir } else { &layout.common_dir };
        if let Some(out) = watch.as_mut() { push_ref_watch_path(base, &current, out); }
        if let Ok(raw) = fs::read_to_string(base.join(&current)) {
            let trimmed = raw.trim();
            if is_git_oid(trimmed) { return Some(trimmed.to_ascii_lowercase()); }
            let next = trimmed.strip_prefix("ref:")?.trim();
            if !next.starts_with("refs/") || !is_safe_git_ref_name(next) { return None; }
            current.clear();
            current.push_str(next);
            continue;
        }
        if !per_worktree {
            let text = packed
                .get_or_insert_with(|| {
                    fs::read_to_string(layout.common_dir.join("packed-refs")).ok()
                })
                .as_deref();
            if let Some(sha) = text.and_then(|t| lookup_packed_ref(t, &current)) {
                return Some(sha);
            }
        }
        return None;
    }
    None
}

fn parse_config_section(line: &str) -> Option<ConfigSection> {
    let rest = line.strip_prefix('[')?;
    let name_end = rest.bytes().position(|b| !(b.is_ascii_alphanumeric() || b == b'-'))?;
    if name_end == 0 { return None; }
    let (name, after) = rest.split_at(name_end);
    let (subsection, tail) = match after.bytes().next()? {
        b']' => (None, &after[1..]),
        b'.' => {
            let (sub, tail) = after[1..].split_once(']')?;
            if sub.is_empty() || sub.contains(['"', '\\']) { return None; }
            (Some(sub.to_ascii_lowercase()), tail)
        }
        b' ' | b'\t' => {
            let quoted = after.trim_start_matches([' ', '\t']).strip_prefix('"')?;
            let (mut sub, mut escaped, mut close_idx) = (String::new(), false, None);
            for (idx, ch) in quoted.char_indices() {
                if escaped { sub.push(ch); escaped = false; }
                else if ch == '\\' { escaped = true; }
                else if ch == '"' { close_idx = Some(idx); break; }
                else { sub.push(ch); }
            }
            (Some(sub), quoted[close_idx? + 1..].strip_prefix(']')?)
        }
        _ => return None,
    };
    let tail = tail.trim_start_matches([' ', '\t']);
    if !tail.is_empty() && !tail.starts_with(['#', ';']) { return None; }
    if ["include", "includeif", "url"].iter().any(|s| name.eq_ignore_ascii_case(s)) { return None; }
    if name.eq_ignore_ascii_case("core") && subsection.is_none() {
        return Some(ConfigSection::Core);
    }
    if name.eq_ignore_ascii_case("extensions") && subsection.is_none() {
        return Some(ConfigSection::Extensions);
    }
    if name.eq_ignore_ascii_case("remote")
        && let Some(remote) = subsection
        && !remote.is_empty()
    {
        return Some(ConfigSection::Remote(remote));
    }
    Some(ConfigSection::Other)
}

fn parse_config_value(raw: &str) -> Option<String> {
    let (mut out, mut in_quotes, mut escaped, mut last_non_ws) = (String::new(), false, false, 0);
    for ch in raw.trim_start_matches([' ', '\t']).chars() {
        if escaped {
            let dec = match ch {
                '\\' | '"' => ch, 'n' => '\n', 't' => '\t', 'b' => '\x08', _ => return None,
            };
            out.push(dec);
            last_non_ws = out.len();
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && matches!(ch, '#' | ';') {
            break;
        } else {
            out.push(ch);
            if in_quotes || !ch.is_ascii_whitespace() { last_non_ws = out.len(); }
        }
    }
    if escaped || in_quotes { return None; }
    out.truncate(last_non_ws);
    Some(out)
}

fn parse_git_config(text: &str) -> Option<ParsedGitConfig> {
    let mut out = ParsedGitConfig::default();
    let mut section = ConfigSection::Other;
    for raw_line in text.strip_prefix('\u{feff}').unwrap_or(text).lines() {
        let line = raw_line.trim_start_matches([' ', '\t']);
        if line.is_empty() || line.starts_with(['#', ';']) { continue; }
        if line.starts_with('[') {
            section = parse_config_section(line)?;
            if matches!(section, ConfigSection::Extensions) { out.saw_extensions = true; }
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), parse_config_value(v)?),
            None => (line.split(['#', ';']).next().unwrap_or("").trim(), "true".to_owned()),
        };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        match &section {
            ConfigSection::Core if key.eq_ignore_ascii_case("bare") => {
                out.is_bare = is_git_bool_true(&value);
            }
            ConfigSection::Remote(name)
                if key.eq_ignore_ascii_case("url")
                    && !out.remotes.iter().any(|(existing, _)| existing == name) =>
            {
                out.remotes.push((name.clone(), value));
            }
            ConfigSection::Extensions if key.eq_ignore_ascii_case("refstorage") => {
                out.has_non_files_ref_storage = !value.eq_ignore_ascii_case("files");
            }
            ConfigSection::Extensions if key.eq_ignore_ascii_case("worktreeconfig") => {
                out.worktree_config = is_git_bool_true(&value);
            }
            _ => {}
        }
    }
    Some(out)
}

fn config_has_url_section(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(text) => text.strip_prefix('\u{feff}').unwrap_or(&text).lines().any(|raw| {
            let l = raw.trim_start_matches([' ', '\t']).as_bytes();
            l.len() >= 5 && l[..4].eq_ignore_ascii_case(b"[url")
                && matches!(l[4], b' ' | b'\t' | b'.')
        }),
        Err(err) => err.kind() != io::ErrorKind::NotFound,
    }
}

fn has_global_url_rewrite() -> bool {
    if config_has_url_section(Path::new("/etc/gitconfig")) { return true; }
    let xdg = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty());
    if xdg.as_deref().is_some_and(|d| config_has_url_section(&Path::new(d).join("git/config"))) {
        return true;
    }
    ["HOME", "USERPROFILE"].iter().any(|k| {
        let Some(home) = env::var_os(k).filter(|v| !v.is_empty()) else { return false; };
        let dir = Path::new(&home);
        config_has_url_section(&dir.join(".gitconfig"))
            || (xdg.is_none() && config_has_url_section(&dir.join(".config/git/config")))
    })
}

fn first_upstream_rev<F>(
    dir: &Path,
    head_sha: Option<&str>,
    mut matching: Vec<&str>,
    watch_paths: &mut Vec<PathBuf>,
    mut resolve_remote_ref: F,
) -> Option<String>
where
    F: FnMut(&str, &mut Vec<PathBuf>) -> Option<String>,
{
    matching.sort_by_key(|&n| (match n { "upstream" => 0u8, "origin" => 1, _ => 2 }, n));
    for remote in matching {
        for suffix in ["dev", "HEAD"] {
            let ref_name = ["refs/remotes/", remote, "/", suffix].concat();
            let Some(ref_sha) = resolve_remote_ref(&ref_name, watch_paths) else { continue; };
            if head_sha == Some(ref_sha.as_str()) { return Some(ref_sha); }
            return Some(
                git_stdout(dir, &["merge-base", "HEAD", &ref_name])
                    .filter(|sha| is_git_rev_sha(sha))
                    .map(|sha| sha.to_ascii_lowercase())
                    .unwrap_or(ref_sha),
            );
        }
    }
    None
}

fn upstream_dev_rev_direct(dir: &Path, layout: &GitLayout) -> Option<UpstreamRevLookup> {
    let config_path = layout.common_dir.join("config");
    let cfg = parse_git_config(&fs::read_to_string(&config_path).ok()?)?;
    if cfg.has_non_files_ref_storage || cfg.is_bare { return None; }
    if !cfg.remotes.is_empty() && has_global_url_rewrite() { return None; }

    let mut watch_paths = Vec::new();
    let mut packed = None;
    let head_sha = resolve_ref(layout, "HEAD", &mut packed, Some(&mut watch_paths));
    push_existing_file(&mut watch_paths, config_path);
    if cfg.worktree_config {
        let wt_path = layout.git_dir.join("config.worktree");
        match fs::read_to_string(&wt_path) {
            Ok(wt_text) => {
                let wt_cfg = parse_git_config(&wt_text)?;
                if wt_cfg.is_bare || wt_cfg.saw_extensions || !wt_cfg.remotes.is_empty() {
                    return None;
                }
                push_unique_path(&mut watch_paths, wt_path);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    push_existing_file(&mut watch_paths, layout.common_dir.join("packed-refs"));

    let matching: Vec<&str> = cfg
        .remotes
        .iter()
        .filter(|(_, url)| is_upstream_rune_url(url))
        .map(|(name, _)| name.as_str())
        .collect();
    let rev = first_upstream_rev(
        dir, head_sha.as_deref(), matching, &mut watch_paths,
        |ref_name, out| resolve_ref(layout, ref_name, &mut packed, Some(out)),
    );
    Some(UpstreamRevLookup { rev, watch_paths })
}

fn upstream_dev_rev_cli(dir: &Path, worktree_config: Option<PathBuf>) -> UpstreamRevLookup {
    let mut watch_paths = Vec::new();
    push_git_watch_path(dir, "HEAD", &mut watch_paths);
    if let Some(symref) = git_stdout(dir, &["symbolic-ref", "-q", "HEAD"]) {
        push_git_watch_path(dir, &symref, &mut watch_paths);
    }
    push_git_watch_path(dir, "config", &mut watch_paths);
    if let Some(wt_path) = worktree_config {
        push_existing_file(&mut watch_paths, wt_path);
    } else {
        push_git_watch_path(dir, "config.worktree", &mut watch_paths);
    }
    push_git_watch_path(dir, "packed-refs", &mut watch_paths);

    let Some(remotes_raw) = git_stdout(dir, &["remote"]) else {
        return UpstreamRevLookup { rev: None, watch_paths };
    };
    let matching: Vec<&str> = remotes_raw
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter(|name| {
            git_stdout(dir, &["remote", "get-url", name])
                .is_some_and(|url| is_upstream_rune_url(&url))
        })
        .collect();
    let rev = first_upstream_rev(dir, None, matching, &mut watch_paths, |ref_name, out| {
        push_git_watch_path(dir, ref_name, out);
        git_stdout(dir, &["rev-parse", "--verify", "--quiet", ref_name])
            .filter(|sha| is_git_rev_sha(sha))
            .map(|sha| sha.to_ascii_lowercase())
    });
    UpstreamRevLookup { rev, watch_paths }
}

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) { out.push(path); }
}

fn push_existing_file(out: &mut Vec<PathBuf>, path: PathBuf) {
    if path.is_file() { push_unique_path(out, path); }
}

fn push_deepest_existing_dir(target: &Path, refs_root: &Path, out: &mut Vec<PathBuf>) {
    for dir in target.ancestors().skip(1) {
        if !dir.starts_with(refs_root) { break; }
        if dir.is_dir() { push_unique_path(out, dir.to_path_buf()); return; }
    }
}

fn push_ref_watch_path(base: &Path, ref_name: &str, out: &mut Vec<PathBuf>) {
    let target = base.join(ref_name);
    if target.is_file() { push_unique_path(out, target); return; }
    // Cargo treats a missing `rerun-if-changed` path as stale (`StaleItem::MissingFile`),
    // so watch the deepest existing ancestor under `<base>/refs` (never `<base>` itself, which
    // also holds `index` and `objects/`) until the loose ref file appears.
    if ref_name.starts_with("refs/") {
        let refs_root = base.join("refs");
        if refs_root.is_dir() { push_deepest_existing_dir(&target, &refs_root, out); }
    }
}

fn push_git_watch_path(dir: &Path, git_rel: &str, out: &mut Vec<PathBuf>) {
    let Some(raw) = git_stdout(dir, &["rev-parse", "--git-path", git_rel]) else { return; };
    let resolved = dir.join(raw);
    if resolved.is_file() { push_unique_path(out, resolved); return; }
    if let Some(after_refs) = git_rel.strip_prefix("refs/") {
        let depth = after_refs.split('/').count();
        if let Some(refs_root) = resolved.ancestors().nth(depth)
            && refs_root.file_name() == Some(OsStr::new("refs"))
            && refs_root.is_dir()
        {
            push_deepest_existing_dir(&resolved, refs_root, out);
        }
    }
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(dir).output().ok()?;
    if !out.status.success() { return None; }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}
