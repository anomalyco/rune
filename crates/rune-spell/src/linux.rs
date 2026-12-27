//! Linux spell checker using installed system Hunspell dictionaries via `rune-hunspell`.
//!
//! Dictionary discovery follows the Hunspell / freedesktop Linux lookup order (`DICPATH`,
//! `$XDG_DATA_HOME/hunspell` or `~/.local/share/hunspell`, `$XDG_DATA_DIRS/*/hunspell`,
//! `/usr/local/share/hunspell`, `/usr/share/hunspell`, `/usr/share/myspell/dicts`,
//! `/usr/share/myspell`), and preferred languages follow POSIX locale precedence
//! (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`).
//!
//! `OFF_THREAD = true` ensures dictionary scanning, parsing and word checking run on the
//! `rune-spell` background worker thread rather than doing file I/O on the UI thread.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use super::{hunspell, tags_match};

/// Dictionary discovery, parsing and checking run on the `rune-spell` worker thread so the UI
/// thread never touches the filesystem during frames.
#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) const OFF_THREAD: bool = true;

/// Upper bound on discovered dictionary entries cached from search directories.
const MAX_DISCOVERED_DICTS: usize = 256;
/// Maximum byte size accepted for a single `.aff` or `.dic` file before reading it into memory.
const MAX_DICT_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum number of active dictionaries kept loaded simultaneously.
const MAX_LOADED_DICTS: usize = 8;
/// Maximum combined source bytes (`.aff` + `.dic`) across simultaneously loaded dictionaries.
const MAX_LOADED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of learned words retained in memory and loaded from the personal dictionary.
const MAX_LEARNED_WORDS: usize = 4096;
/// Maximum byte length of a single learned word.
const MAX_LEARNED_WORD_BYTES: usize = 256;
/// Maximum byte size accepted for the user's personal dictionary file.
const MAX_PERSONAL_DICT_BYTES: u64 = 2 * 1024 * 1024;

/// System Hunspell dictionary directories checked after user overrides.
const SYSTEM_DIRS: &[&str] = &[
    "/usr/local/share/hunspell",
    "/usr/share/hunspell",
    "/usr/share/myspell/dicts",
    "/usr/share/myspell",
];

/// A discovered Hunspell dictionary pair on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DictEntry {
    /// Normalized BCP 47 language tag (e.g. `en-US`, `de-DE`, `fr`).
    pub(crate) tag: String,
    pub(crate) aff: PathBuf,
    pub(crate) dic: PathBuf,
}

struct LoadedDict {
    tag: String,
    bytes: usize,
    dict: Arc<RwLock<rune_hunspell::Dictionary>>,
}

struct LoadedState {
    generation: u64,
    rest_epoch: u64,
    dicts: Vec<LoadedDict>,
    learned: Vec<String>,
    learned_loaded: bool,
}

impl Default for LoadedState {
    fn default() -> Self {
        Self {
            generation: u64::MAX,
            rest_epoch: 0,
            dicts: Vec::new(),
            learned: Vec::new(),
            learned_loaded: false,
        }
    }
}

/// Process-shared Linux Hunspell backend state.
///
/// Kept as a struct so unit tests can instantiate isolated backends against synthetic temporary
/// dictionary directories without touching global environment variables or host system folders.
pub(crate) struct LinuxBackend {
    dirs: Box<dyn Fn() -> Vec<PathBuf> + Send + Sync>,
    preferred: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    personal_dict: Option<PathBuf>,
    catalog: OnceLock<Vec<DictEntry>>,
    state: Mutex<LoadedState>,
}

impl LinuxBackend {
    #[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
    fn system() -> Self {
        Self {
            dirs: Box::new(|| search_dirs_from(rune_core::env::var_os)),
            preferred: Box::new(|| preferred_from(rune_core::env::var)),
            personal_dict: personal_dict_path_from(rune_core::env::var_os),
            catalog: OnceLock::new(),
            state: Mutex::new(LoadedState::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_dirs(dirs: Vec<PathBuf>, preferred: Vec<String>) -> Self {
        Self::with_dirs_and_personal_dict(dirs, preferred, None)
    }

    #[cfg(test)]
    pub(crate) fn with_dirs_and_personal_dict(
        dirs: Vec<PathBuf>,
        preferred: Vec<String>,
        personal_dict: Option<PathBuf>,
    ) -> Self {
        Self {
            dirs: Box::new(move || dirs.clone()),
            preferred: Box::new(move || preferred.clone()),
            personal_dict,
            catalog: OnceLock::new(),
            state: Mutex::new(LoadedState::default()),
        }
    }

    /// Loads persisted learned words from `personal_dict` at most once, reading outside the lock.
    fn ensure_learned_loaded(&self) {
        let Some(path) = self.personal_dict.as_deref() else {
            return;
        };
        if self.state.lock().unwrap_or_else(|e| e.into_inner()).learned_loaded {
            return;
        }
        let disk_words = load_personal_dict(path);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.learned_loaded {
            return;
        }
        state.learned_loaded = true;
        for word in disk_words {
            if state.learned.len() >= MAX_LEARNED_WORDS {
                break;
            }
            if !state.learned.iter().any(|w| w == &word) {
                state.learned.push(word);
            }
        }
    }

    pub(crate) fn catalog(&self) -> &[DictEntry] {
        self.catalog.get_or_init(|| discover_in(&(self.dirs)()))
    }

    pub(crate) fn available(&self) -> Vec<String> {
        self.catalog().iter().map(|entry| entry.tag.clone()).collect()
    }

    pub(crate) fn preferred(&self) -> Vec<String> {
        (self.preferred)()
    }

    #[cfg(test)]
    pub(crate) fn loaded_tags(&self) -> Vec<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).dicts.iter().map(|d| d.tag.clone()).collect()
    }

    /// Drops cached Hunspell dictionaries outside the state lock while preserving `learned` words,
    /// resetting `generation` to the unloaded `u64::MAX` sentinel and bumping `rest_epoch` so any
    /// concurrent in-flight load finishes without re-pinning dictionaries during rest.
    pub(crate) fn rest_clear(&self) {
        let dropped = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.generation = u64::MAX;
            state.rest_epoch = state.rest_epoch.wrapping_add(1);
            std::mem::take(&mut state.dicts)
        };
        drop(dropped);
    }

    /// Returns the loaded dictionaries for `generation` and `active`, reading and parsing any
    /// newly active `.aff`/`.dic` pairs outside the state lock and dropping deselected ones.
    fn ensure_loaded(&self, generation: u64, active: &[String], current_generation: impl Fn() -> u64) -> Vec<Arc<RwLock<rune_hunspell::Dictionary>>> {
        self.ensure_learned_loaded();
        let (existing, learned, rest_epoch) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.generation == generation {
                return state.dicts.iter().map(|d| Arc::clone(&d.dict)).collect();
            }
            let existing: Vec<(String, usize, Arc<RwLock<rune_hunspell::Dictionary>>)> =
                state.dicts.iter().map(|d| (d.tag.clone(), d.bytes, Arc::clone(&d.dict))).collect();
            (existing, state.learned.clone(), state.rest_epoch)
        };

        let catalog = self.catalog();
        let mut next: Vec<LoadedDict> = Vec::with_capacity(active.len().min(MAX_LOADED_DICTS));
        let mut newly_created: Vec<Arc<RwLock<rune_hunspell::Dictionary>>> = Vec::new();
        let mut total_bytes: usize = 0;

        for wanted in active.iter().take(MAX_LOADED_DICTS) {
            if next.iter().any(|d| tags_match(&d.tag, wanted)) {
                continue;
            }
            if let Some((tag, bytes, dict)) = existing.iter().find(|(t, _, _)| tags_match(t, wanted)) {
                if !next.is_empty() && total_bytes.saturating_add(*bytes) > MAX_LOADED_BYTES {
                    continue;
                }
                total_bytes = total_bytes.saturating_add(*bytes);
                next.push(LoadedDict { tag: tag.clone(), bytes: *bytes, dict: Arc::clone(dict) });
                continue;
            }
            let Some(entry) = catalog.iter().find(|e| tags_match(&e.tag, wanted)) else {
                continue;
            };
            let Some((aff, dic)) = read_pair(&entry.aff, &entry.dic) else {
                continue;
            };
            let file_bytes = aff.len().saturating_add(dic.len());
            if !next.is_empty() && total_bytes.saturating_add(file_bytes) > MAX_LOADED_BYTES {
                continue;
            }
            let Some(mut dict) = hunspell::parse(&aff, &dic) else {
                continue;
            };
            for word in &learned {
                let escaped = hunspell::escape_dic_word(word);
                dict.add(&escaped).ok();
            }
            let shared = Arc::new(RwLock::new(dict));
            newly_created.push(Arc::clone(&shared));
            total_bytes = total_bytes.saturating_add(file_bytes);
            next.push(LoadedDict { tag: entry.tag.clone(), bytes: file_bytes, dict: shared });
        }

        let (result, extra_learned) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // Words learned while this thread parsed: copied only on the paths that apply them.
            let extra = |state: &LoadedState| state.learned.get(learned.len()..).map_or_else(Vec::new, <[String]>::to_vec);
            if state.generation == generation {
                (state.dicts.iter().map(|d| Arc::clone(&d.dict)).collect(), Vec::new())
            } else if state.rest_epoch == rest_epoch && current_generation() == generation {
                let handles: Vec<Arc<RwLock<rune_hunspell::Dictionary>>> = next.iter().map(|d| Arc::clone(&d.dict)).collect();
                let extra = extra(&state);
                state.generation = generation;
                state.dicts = next;
                (handles, extra)
            } else {
                (next.into_iter().map(|d| d.dict).collect(), extra(&state))
            }
        };

        if !extra_learned.is_empty() {
            for dict in newly_created {
                let mut guard = dict.write().unwrap_or_else(|e| e.into_inner());
                for word in &extra_learned {
                    let escaped = hunspell::escape_dic_word(word);
                    guard.add(&escaped).ok();
                }
            }
        }

        result
    }

    pub(crate) fn misspelled(&self, generation: u64, active: &[String], text: &str, current_generation: impl Fn() -> u64) -> Vec<(usize, usize)> {
        let dicts = self.ensure_loaded(generation, active, current_generation);
        if dicts.is_empty() {
            return Vec::new();
        }
        let guards: Vec<_> = dicts.iter().map(|d| d.read().unwrap_or_else(|e| e.into_inner())).collect();
        let refs: Vec<&rune_hunspell::Dictionary> = guards.iter().map(|g| &**g).collect();
        hunspell::misspelled(&refs, text)
    }

    pub(crate) fn suggest(&self, generation: u64, active: &[String], word: &str, current_generation: impl Fn() -> u64) -> Vec<String> {
        let dicts = self.ensure_loaded(generation, active, current_generation);
        if dicts.is_empty() {
            return Vec::new();
        }
        let guards: Vec<_> = dicts.iter().map(|d| d.read().unwrap_or_else(|e| e.into_inner())).collect();
        let refs: Vec<&rune_hunspell::Dictionary> = guards.iter().map(|g| &**g).collect();
        hunspell::suggest(&refs, word)
    }

    pub(crate) fn learn(&self, word: &str) {
        let Some(word) = sanitize_learned_word(word) else {
            return;
        };
        self.ensure_learned_loaded();
        let (dicts, added): (Vec<Arc<RwLock<rune_hunspell::Dictionary>>>, bool) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let added = state.learned.len() < MAX_LEARNED_WORDS
                && !state.learned.iter().any(|w| w == word);
            if added {
                state.learned.push(word.to_owned());
            }
            (state.dicts.iter().map(|d| Arc::clone(&d.dict)).collect(), added)
        };
        let escaped = hunspell::escape_dic_word(word);
        for dict in dicts {
            let mut guard = dict.write().unwrap_or_else(|e| e.into_inner());
            guard.add(&escaped).ok();
        }
        if added && let Some(path) = self.personal_dict.as_deref() {
            append_personal_dict(path, word);
        }
    }
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
static BACKEND: OnceLock<LinuxBackend> = OnceLock::new();

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
fn backend() -> &'static LinuxBackend {
    BACKEND.get_or_init(|| {
        rune_core::rest_hooks::register_global_rest_hook(clear_dicts_on_rest);
        LinuxBackend::system()
    })
}

/// Drops cached system Hunspell dictionaries on idle rest without initializing the backend.
#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(crate) fn clear_dicts_on_rest() {
    if let Some(backend) = BACKEND.get() {
        backend.rest_clear();
    }
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn misspelled(text: &str) -> Vec<(usize, usize)> {
    let generation = super::generation();
    let active = super::languages();
    backend().misspelled(generation, &active, text, super::generation)
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn suggest(word: &str) -> Vec<String> {
    let generation = super::generation();
    let active = super::languages();
    backend().suggest(generation, &active, word, super::generation)
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn learn(word: &str) {
    backend().learn(word);
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn available() -> Vec<String> {
    backend().available()
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn preferred() -> Vec<String> {
    backend().preferred()
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn english_name(tag: &str) -> String {
    tag.to_owned()
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn name_in(_: &str, _: &str) -> Option<String> {
    None
}

#[cfg_attr(not(all(target_os = "linux", feature = "hunspell")), allow(dead_code))]
pub(super) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool {
    false
}

/// Normalizes a Hunspell filename stem or POSIX locale tag into a canonical BCP 47 tag
/// (`en_US` -> `en-US`, `zh_hans` -> `zh-Hans`, `de_at` -> `de-AT`).
/// Returns `None` for empty, non-ASCII, or malformed tags.
pub(crate) fn normalize_tag(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    for (idx, part) in raw.split(['-', '_']).enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        if idx == 0 {
            if !(2..=8).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_alphabetic()) {
                return None;
            }
            out.extend(part.bytes().map(|b| char::from(b.to_ascii_lowercase())));
        } else {
            out.push('-');
            if idx == 1 && part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
                // BCP 47 script subtag (e.g. Hans, Hant, Latn).
                let mut bytes = part.bytes();
                if let Some(first) = bytes.next() {
                    out.push(char::from(first.to_ascii_uppercase()));
                }
                out.extend(bytes.map(|b| char::from(b.to_ascii_lowercase())));
            } else if (idx == 1 || idx == 2) && part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
                // BCP 47 ISO 3166-1 alpha-2 region subtag (e.g. US, GB, DE).
                out.extend(part.bytes().map(|b| char::from(b.to_ascii_uppercase())));
            } else {
                out.push_str(part);
            }
        }
    }
    Some(out)
}

/// Resolves the Linux Hunspell search directories in priority order from environment lookup `var`.
pub(crate) fn search_dirs_from(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !dirs.contains(&path) {
            dirs.push(path);
        }
    };

    if let Some(dicpath) = var("DICPATH").filter(|v| !v.is_empty()) {
        for p in std::env::split_paths(&dicpath) {
            if !p.as_os_str().is_empty() {
                push_unique(p);
            }
        }
    }

    let xdg_data_home = var("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| is_xdg_absolute(p));
    // Each base path is owned already: push onto it instead of `join`ing a fresh copy per part.
    if let Some(mut data_home) = xdg_data_home {
        data_home.push("hunspell");
        push_unique(data_home);
    } else if let Some(mut home) = var("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) {
        home.extend([".local", "share", "hunspell"]);
        push_unique(home);
    }

    if let Some(data_dirs) = var("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        for mut p in std::env::split_paths(&data_dirs) {
            if is_xdg_absolute(&p) {
                p.push("hunspell");
                push_unique(p);
            }
        }
    }

    // Probe each fixed system directory by borrow: one already listed (from `DICPATH`, say)
    // never allocates a `PathBuf` only to drop it.
    for sys in SYSTEM_DIRS.iter().map(Path::new) {
        if !dirs.iter().any(|d| d == sys) {
            dirs.push(sys.to_path_buf());
        }
    }

    dirs
}

/// Parses POSIX preferred languages from `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, and `LANG`.
/// Strips `.codeset` and `@modifier`, skips `C` and `POSIX`, normalizes tags, and deduplicates.
pub(crate) fn preferred_from(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let names = var("LANGUAGE").unwrap_or_default();
    let singles = ["LC_ALL", "LC_MESSAGES", "LANG"].map(|name| var(name).unwrap_or_default());
    for raw in names.split(':').chain(singles.iter().map(String::as_str)) {
        let base = raw.split_once(['.', '@']).map_or(raw, |(b, _)| b).trim();
        if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
            continue;
        }
        let Some(tag) = normalize_tag(base) else {
            continue;
        };
        if !out.iter().any(|existing| tags_match(existing, &tag)) {
            out.push(tag);
        }
    }
    out
}

/// Scans `dirs` in priority order for `<stem>.aff` + `<stem>.dic` pairs.
/// Earlier directories win on duplicate language tags. Follows symlinks via `Path::is_file`.
pub(crate) fn discover_in(dirs: &[PathBuf]) -> Vec<DictEntry> {
    let mut found: Vec<DictEntry> = Vec::new();
    for dir in dirs {
        if found.len() >= MAX_DISCOVERED_DICTS {
            break;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        // Collect per-stem .aff and .dic paths in deterministic stem order.
        let mut pairs: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name = Path::new(&file_name);
            let Some(ext) = name.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let is_aff = ext.eq_ignore_ascii_case("aff");
            let is_dic = ext.eq_ignore_ascii_case("dic");
            if !is_aff && !is_dic {
                continue;
            }
            let Some(stem) = name.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let path = match entry.file_type() {
                Ok(ft) if ft.is_file() => entry.path(),
                Ok(ft) if !ft.is_symlink() => continue,
                Ok(_) | Err(_) => {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    path
                }
            };
            let fill = |slot: &mut (Option<PathBuf>, Option<PathBuf>)| {
                if is_aff {
                    slot.0 = Some(path);
                } else {
                    slot.1 = Some(path);
                }
            };
            // Probe by borrow first: a pair's second file finds its stem without a new `String`.
            match pairs.get_mut(stem) {
                Some(slot) => fill(slot),
                None => {
                    let mut slot = (None, None);
                    fill(&mut slot);
                    pairs.insert(stem.to_owned(), slot);
                }
            }
        }
        for (stem, (aff, dic)) in pairs {
            if found.len() >= MAX_DISCOVERED_DICTS {
                break;
            }
            let (Some(aff), Some(dic)) = (aff, dic) else {
                continue;
            };
            let Some(tag) = normalize_tag(&stem) else {
                continue;
            };
            if found.iter().any(|existing| tags_match(&existing.tag, &tag)) {
                continue;
            }
            found.push(DictEntry { tag, aff, dic });
        }
    }
    found
}

fn is_xdg_absolute(path: &Path) -> bool {
    path.is_absolute() || path.to_str().is_some_and(|s| s.starts_with('/'))
}

/// Resolves the user's persisted personal dictionary path from `XDG_DATA_HOME` (falling back to
/// `$HOME/.local/share`), returning `None` when neither is set to an absolute path.
pub(crate) fn personal_dict_path_from(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(mut data_home) = var("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| is_xdg_absolute(p))
    {
        data_home.extend(["rune", "spell", "personal.dic"]);
        return Some(data_home);
    }
    let mut home = var("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| is_xdg_absolute(p))?;
    home.extend([".local", "share", "rune", "spell", "personal.dic"]);
    Some(home)
}

fn sanitize_learned_word(raw: &str) -> Option<&str> {
    let word = raw.trim();
    if word.is_empty() || word.len() > MAX_LEARNED_WORD_BYTES || word.chars().any(char::is_control) {
        return None;
    }
    Some(word)
}

fn load_personal_dict(path: &Path) -> Vec<String> {
    let Some(buf) = read_bounded_with_limit(path, MAX_PERSONAL_DICT_BYTES) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (idx, raw_line) in buf.split(|&b| b == b'\n').enumerate() {
        if out.len() >= MAX_LEARNED_WORDS {
            break;
        }
        let Ok(line) = std::str::from_utf8(raw_line) else {
            continue;
        };
        let line = if idx == 0 { line.strip_prefix('\u{feff}').unwrap_or(line) } else { line };
        let Some(word) = sanitize_learned_word(line) else {
            continue;
        };
        if seen.insert(word) {
            out.push(word.to_owned());
        }
    }
    out
}

fn append_personal_dict(path: &Path, word: &str) {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let needs_leading_nl = if meta.len() > 0 && file.seek(SeekFrom::End(-1)).is_ok() {
        let mut last = [0u8; 1];
        file.read_exact(&mut last).is_ok() && last[0] != b'\n'
    } else {
        false
    };
    let extra = (word.len() as u64).saturating_add(if needs_leading_nl { 2 } else { 1 });
    if meta.len().saturating_add(extra) > MAX_PERSONAL_DICT_BYTES {
        return;
    }
    let mut line = Vec::with_capacity(extra as usize);
    if needs_leading_nl {
        line.push(b'\n');
    }
    line.extend_from_slice(word.as_bytes());
    line.push(b'\n');
    file.write_all(&line).ok();
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    read_bounded_with_limit(path, MAX_DICT_FILE_BYTES)
}

fn read_bounded_with_limit(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let cap = if meta.len() > 0 { (meta.len() as usize).saturating_add(1) } else { 0 };
    let mut buf = Vec::with_capacity(cap);
    file.take(limit + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(buf)
}

fn read_pair(aff: &Path, dic: &Path) -> Option<(Vec<u8>, Vec<u8>)> {
    Some((read_bounded(aff)?, read_bounded(dic)?))
}
