//! Captures the compiled binary's git revision and Cargo build profile at compile time so
//! `perf-bench` reports accurate build provenance regardless of the working tree at run time.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

const MAX_SYMREF_DEPTH: usize = 8;
const GIT_FALLBACK_ENVS: &[&str] = &[
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_WORK_TREE",
];

struct GitLayout {
    git_dir: PathBuf,
    common_dir: PathBuf,
}

enum GitLayoutProbe {
    Found(GitLayout),
    NotRepo,
    Fallback,
}

enum SymrefStep {
    Hop(String),
    Final(String),
    Done,
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=RUNE_BENCH_GIT_REV");
    println!("cargo::rerun-if-env-changed=PROFILE");
    println!("cargo::rerun-if-env-changed=OPT_LEVEL");
    println!("cargo::rerun-if-env-changed=DEBUG");

    let rev = std::env::var_os("RUNE_BENCH_GIT_REV")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(git_rev_with_watches)
        .unwrap_or_else(|| "unknown".into());
    println!("cargo::rustc-env=RUNE_BENCH_GIT_REV={rev}");

    let profile = infer_cargo_profile();
    println!("cargo::rustc-env=RUNE_BENCH_PROFILE={profile}");
}

fn infer_cargo_profile() -> String {
    // Cargo sets `OUT_DIR` to `<target>/<profile>/build/<pkg>-<hash>/out` (or with `<triple>/`).
    // Inspecting `OUT_DIR` distinguishes custom profiles such as `perf` from plain `release`,
    // whereas `PROFILE` collapses all release-inheriting profiles to `"release"`.
    if let Some(out_dir) = std::env::var_os("OUT_DIR").map(PathBuf::from) {
        let components: Vec<String> = out_dir
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if let Some(pos) = components.iter().rposition(|c| c == "build")
            && pos >= 1
        {
            return components[pos - 1].clone();
        }
    }
    std::env::var_os("PROFILE")
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn is_git_oid(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_git_rev_sha(sha: &str) -> bool {
    is_git_oid(sha) || ((7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_safe_git_ref_name(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains(['\\', ':', '\0', '\r', '\n'])
        && !path.has_root()
        && !path.components().any(|c| matches!(c, Component::Prefix(_)))
        && name.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

fn is_per_worktree_ref(ref_name: &str) -> bool {
    !ref_name.starts_with("refs/")
        || ["refs/bisect/", "refs/worktree/", "refs/rewritten/"]
            .iter()
            .any(|prefix| ref_name.starts_with(prefix))
}

fn has_git_env_override() -> bool {
    let mut overridden = false;
    for key in GIT_FALLBACK_ENVS {
        println!("cargo::rerun-if-env-changed={key}");
        if std::env::var_os(key).is_some() {
            overridden = true;
        }
    }
    overridden
}

fn has_non_files_ref_storage(config_path: &Path) -> bool {
    let text = match fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let mut in_extensions = false;
    let mut non_files = false;
    for raw in text.strip_prefix('\u{feff}').unwrap_or(&text).lines() {
        let line = raw.trim_start_matches([' ', '\t']);
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            in_extensions = rest.split_once(']').is_some_and(|(hdr, tail)| {
                let tail = tail.trim_start_matches([' ', '\t']);
                hdr.eq_ignore_ascii_case("extensions")
                    && (tail.is_empty() || tail.starts_with(['#', ';']))
            });
            continue;
        }
        if in_extensions {
            let (key, val) = match line.split_once('=') {
                Some((k, v)) => (k.trim(), v.split(['#', ';']).next().unwrap_or("").trim()),
                None => (line.split(['#', ';']).next().unwrap_or("").trim(), "true"),
            };
            if key.eq_ignore_ascii_case("refstorage") {
                non_files = !val.trim_matches('"').eq_ignore_ascii_case("files");
            }
        }
    }
    non_files
}

fn resolve_gitdir_file(ancestor: &Path, dot_git: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(dot_git).ok()?;
    let rel = raw.trim().strip_prefix("gitdir:")?.trim();
    if rel.is_empty() {
        return None;
    }
    let resolved = ancestor.join(rel);
    resolved.is_dir().then_some(resolved)
}

fn open_git_layout(dir: &Path) -> GitLayoutProbe {
    if !dir.is_dir() {
        return GitLayoutProbe::NotRepo;
    }
    if has_git_env_override() {
        return GitLayoutProbe::Fallback;
    }
    let base = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return GitLayoutProbe::Fallback;
        };
        cwd.join(dir)
    };
    let start = if base.components().any(|c| matches!(c, Component::ParentDir)) {
        let Ok(canon) = fs::canonicalize(&base) else {
            return GitLayoutProbe::Fallback;
        };
        canon
    } else {
        base
    };
    let mut found = None;
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() {
            found = Some(dot_git);
            break;
        }
        if dot_git.is_file() {
            found = resolve_gitdir_file(ancestor, &dot_git);
            if found.is_none() {
                return GitLayoutProbe::Fallback;
            }
            break;
        }
        if ancestor.join("HEAD").is_file() && ancestor.join("objects").is_dir() {
            return GitLayoutProbe::Fallback;
        }
    }
    let Some(git_dir) = found else {
        return GitLayoutProbe::NotRepo;
    };
    let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(raw) if !raw.trim().is_empty() => git_dir.join(raw.trim()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => git_dir.clone(),
        _ => return GitLayoutProbe::Fallback,
    };
    if !git_dir.join("HEAD").is_file()
        || !common_dir.is_dir()
        || !common_dir.join("refs").is_dir()
        || git_dir.join("reftable").is_dir()
        || common_dir.join("reftable").is_dir()
        || has_non_files_ref_storage(&common_dir.join("config"))
    {
        return GitLayoutProbe::Fallback;
    }
    GitLayoutProbe::Found(GitLayout {
        git_dir,
        common_dir,
    })
}

fn lookup_packed_ref(packed: &str, ref_name: &str) -> Option<String> {
    packed.lines().map(str::trim).find_map(|line| {
        if line.is_empty() || line.starts_with(['#', '^']) {
            return None;
        }
        let (sha, name) = line.split_once(' ')?;
        (name.trim() == ref_name && is_git_oid(sha)).then(|| sha.to_ascii_lowercase())
    })
}

fn resolve_head_ref(layout: &GitLayout, watches: &mut Vec<PathBuf>) -> (Option<String>, bool) {
    let mut current = "HEAD".to_owned();
    let mut seen: Vec<String> = Vec::new();
    let mut saw_shared = false;
    for _ in 0..=MAX_SYMREF_DEPTH {
        let per_worktree = is_per_worktree_ref(&current);
        saw_shared |= !per_worktree;
        let base = if per_worktree { &layout.git_dir } else { &layout.common_dir };
        push_ref_watch_path(base, &current, watches);
        if let Ok(raw) = fs::read_to_string(base.join(&current)) {
            let trimmed = raw.trim();
            if is_git_oid(trimmed) {
                return (Some(trimmed.to_ascii_lowercase()), saw_shared);
            }
            let Some(rest) = trimmed.strip_prefix("ref:") else {
                return (None, saw_shared);
            };
            let next = rest.trim();
            if !next.starts_with("refs/")
                || !is_safe_git_ref_name(next)
                || seen.iter().any(|s| s.as_str() == next)
            {
                return (None, saw_shared);
            }
            seen.push(next.to_owned());
            current.clear();
            current.push_str(next);
            continue;
        }
        if !per_worktree {
            let sha = fs::read_to_string(layout.common_dir.join("packed-refs"))
                .ok()
                .and_then(|packed| lookup_packed_ref(&packed, &current));
            return (sha, saw_shared);
        }
        return (None, saw_shared);
    }
    (None, saw_shared)
}

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if out.contains(&path) { return; }
    if !out.is_empty()
        && let Ok(canon) = fs::canonicalize(&path)
        && out.iter().any(|p| fs::canonicalize(p).is_ok_and(|c| c == canon))
    {
        return;
    }
    out.push(path);
}

fn push_existing_file(out: &mut Vec<PathBuf>, path: PathBuf) {
    if path.is_file() {
        push_unique_path(out, path);
    }
}

fn push_deepest_existing_dir(target: &Path, refs_root: &Path, out: &mut Vec<PathBuf>) {
    for dir in target.ancestors().skip(1) {
        if !dir.starts_with(refs_root) {
            break;
        }
        if dir.is_dir() {
            push_unique_path(out, dir.to_path_buf());
            return;
        }
    }
}

fn push_ref_watch_path(base: &Path, ref_name: &str, out: &mut Vec<PathBuf>) {
    let target = base.join(ref_name);
    if target.is_file() {
        push_unique_path(out, target);
        return;
    }
    // Cargo treats a missing `rerun-if-changed` path as stale (`StaleItem::MissingFile`),
    // so watch the deepest existing ancestor under `<base>/refs` (never `<base>` itself, which
    // also holds `index` and `objects/`) until the loose ref file appears.
    if ref_name.starts_with("refs/") {
        let refs_root = base.join("refs");
        if refs_root.is_dir() {
            push_deepest_existing_dir(&target, &refs_root, out);
        }
    }
}

fn emit_watch_paths(paths: &[PathBuf]) {
    for path in paths {
        println!("cargo::rerun-if-changed={}", path.display());
    }
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn push_git_watch_path(dir: &Path, git_rel: &str, out: &mut Vec<PathBuf>) {
    // `join` keeps an absolute `--git-path` as it is.
    let Some(raw) = git_stdout(dir, &["rev-parse", "--git-path", git_rel]) else {
        return;
    };
    let resolved = dir.join(raw);
    if resolved.is_file() {
        push_unique_path(out, resolved);
        return;
    }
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

fn read_loose_symref(layout: &GitLayout, name: &str) -> Option<SymrefStep> {
    if !is_safe_git_ref_name(name) { return Some(SymrefStep::Done); }
    let base = if is_per_worktree_ref(name) { &layout.git_dir } else { &layout.common_dir };
    let ref_path = base.join(name);
    if !ref_path.is_file() { return None; }
    let raw = fs::read_to_string(&ref_path).ok()?;
    Some(raw.trim().strip_prefix("ref:").map_or(SymrefStep::Done, |t| SymrefStep::Hop(t.trim().to_owned())))
}

fn git_cli_layout(dir: &Path) -> Option<GitLayout> {
    let git_dir = dir.join(git_stdout(dir, &["rev-parse", "--git-dir"])?);
    let common_dir = git_stdout(dir, &["rev-parse", "--git-common-dir"])
        .map_or_else(|| git_dir.clone(), |raw| dir.join(raw));
    (git_dir.is_dir() && common_dir.is_dir()
        && !git_dir.join("reftable").is_dir()
        && !common_dir.join("reftable").is_dir()
        && !has_non_files_ref_storage(&common_dir.join("config")))
    .then_some(GitLayout { git_dir, common_dir })
}

fn git_symbolic_ref_step(
    dir: &Path,
    name: &str,
    no_recurse_unsupported: &mut bool,
    cli_layout: &mut Option<Option<GitLayout>>,
) -> SymrefStep {
    if !*no_recurse_unsupported {
        let Ok(out) = std::process::Command::new("git")
            .args(["symbolic-ref", "-q", "--no-recurse", name])
            .current_dir(dir)
            .output()
        else { return SymrefStep::Done; };
        if out.status.code() != Some(129) {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            return if out.status.success() && !text.is_empty() { SymrefStep::Hop(text) } else { SymrefStep::Done };
        }
        *no_recurse_unsupported = true;
    }
    if let Some(layout) = cli_layout.get_or_insert_with(|| git_cli_layout(dir)).as_ref()
        && let Some(step) = read_loose_symref(layout, name)
    {
        return step;
    }
    git_stdout(dir, &["symbolic-ref", "-q", name]).map_or(SymrefStep::Done, SymrefStep::Final)
}

fn git_head_rev(dir: &Path, watches: &mut Vec<PathBuf>) -> Option<String> {
    let rev = git_stdout(dir, &["rev-parse", "--short=12", "HEAD"])
        .filter(|s| is_git_rev_sha(s))
        .map(|s| s.to_ascii_lowercase());
    push_git_watch_path(dir, "HEAD", watches);
    push_git_watch_path(dir, "commondir", watches);
    let (mut current, mut seen, mut saw_shared) = ("HEAD".to_owned(), Vec::<String>::new(), false);
    let (mut no_recurse_unsupported, mut cli_layout) = (false, None);
    for _ in 0..MAX_SYMREF_DEPTH {
        let (next, stop) = match git_symbolic_ref_step(dir, &current, &mut no_recurse_unsupported, &mut cli_layout) {
            SymrefStep::Hop(next) => (next, false),
            SymrefStep::Final(next) => (next, true),
            SymrefStep::Done => break,
        };
        if !next.starts_with("refs/") || !is_safe_git_ref_name(&next) || seen.contains(&next) { break; }
        saw_shared |= !is_per_worktree_ref(&next);
        push_git_watch_path(dir, &next, watches);
        if stop { break; }
        seen.push(next.clone());
        current = next;
    }
    if saw_shared { push_git_watch_path(dir, "packed-refs", watches); }
    rev
}

/// Resolves `HEAD` directly from `.git` (including worktree `gitdir`/`commondir`, symref chains,
/// and `packed-refs`) without spawning `git`, falling back to `git` only when `GIT_*` env
/// overrides are set, the checkout uses a non-files ref backend, or `HEAD` cannot be resolved.
fn git_rev_with_watches() -> Option<String> {
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")?);
    let mut watches = Vec::new();
    let layout = match open_git_layout(&manifest_dir) {
        GitLayoutProbe::Found(layout) => layout,
        GitLayoutProbe::NotRepo => return None,
        GitLayoutProbe::Fallback => {
            let rev = git_head_rev(&manifest_dir, &mut watches);
            emit_watch_paths(&watches);
            return rev;
        }
    };
    if layout.git_dir != layout.common_dir {
        push_existing_file(&mut watches, layout.git_dir.join("commondir"));
    }
    let (sha, saw_shared) = resolve_head_ref(&layout, &mut watches);
    if saw_shared {
        push_existing_file(&mut watches, layout.common_dir.join("packed-refs"));
    }
    let rev = match sha {
        Some(mut sha) => {
            sha.truncate(12);
            Some(sha)
        }
        None => git_head_rev(&manifest_dir, &mut watches),
    };
    emit_watch_paths(&watches);
    rev
}
