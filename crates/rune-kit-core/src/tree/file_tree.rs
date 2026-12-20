use std::cmp::Ordering;
use std::collections::HashMap;

use rune::Icon;

use super::TreeModel;

/// Sentinel index for empty intrusive-list links and unindexed directory slots.
const NONE: usize = usize::MAX;
/// Sibling-directory count above which a directory spills to a per-directory SipHash map.
const SMALL_DIR_LIMIT: usize = 8;
/// Upper bound on upfront element capacity reserved from a speculative count.
const MAX_PREALLOC: usize = 1 << 20;
/// Upper bound on upfront bytes reserved for speculative arena buffers (keeps huge `D` payloads
/// safely below `isize::MAX` on `wasm32` and bounds peak memory).
const MAX_PREALLOC_BYTES: usize = 4 * 1024 * 1024;

/// A node of a file tree: a folder (`dir`) or a file carrying the app's data.
#[derive(Clone, Debug, PartialEq)]
pub struct FileNode<D> {
    /// What the row shows: the file or folder name, or `a/b/c` for folders compacted into one.
    pub name: String,
    /// The path from the root, which is also the node's id.
    pub path: String,
    pub dir: bool,
    /// The file's data; `None` for folders.
    pub data: Option<D>,
}

impl<D> FileNode<D> {
    pub fn label(&self) -> &str {
        &self.name
    }
    /// The folder or file icon for this node ([`file_icon`]).
    pub fn icon(&self, open: bool) -> &'static Icon {
        if self.dir {
            if open { &crate::glyphs::FOLDER_OPEN } else { &crate::glyphs::FOLDER }
        } else {
            file_icon(&self.name)
        }
    }
}

/// An icon for a file by its extension: code, text and docs, images, or a plain page.
pub fn file_icon(name: &str) -> &'static Icon {
    let raw_ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    if !raw_ext.is_ascii() || raw_ext.len() > 16 {
        return &crate::glyphs::FILE;
    }
    let mut buf = [0u8; 16];
    for (dst, &src) in buf.iter_mut().zip(raw_ext.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let ext = std::str::from_utf8(&buf[..raw_ext.len()]).unwrap_or("");
    match ext {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "swift" | "c" | "h" | "cc" | "cpp" | "hpp" | "m" | "mm"
        | "java" | "kt" | "rb" | "php" | "cs" | "zig" | "lua" | "sh" | "bash" | "zsh" | "fish" | "wgsl" | "glsl" | "metal" | "html"
        | "css" | "scss" | "vue" | "svelte" | "sql" | "ex" | "exs" | "hs" | "ml" | "scala" | "dart" => &crate::glyphs::FILE_CODE,
        "md" | "mdx" | "txt" | "rst" | "adoc" | "json" | "jsonc" | "toml" | "yaml" | "yml" | "lock" | "xml" | "csv" | "ini" | "cfg"
        | "conf" | "env" => &crate::glyphs::FILE_TEXT,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "bmp" | "tiff" | "avif" | "heic" => &crate::glyphs::FILE_IMAGE,
        _ => &crate::glyphs::FILE,
    }
}

/// Builds a [`TreeModel`] of [`FileNode`]s from file and folder paths (`/`-separated, relative to
/// a root).
///
/// By default folders sort before files, names sort as the interface's language sorts them
/// (`file2` before `file10`, case aside; [`natural_cmp`]), and a chain of folders that each
/// hold only one folder shows as one row named `a/b/c`, as an editor's compact folders do. Folders
/// start closed; open them on the model. Empty folders can be registered with [`Self::dir`],
/// [`Self::dirs`], [`Self::build_entries`], or [`Self::build_paths`].
pub struct FileTree {
    compact: bool,
    dirs_first: bool,
    key: Option<String>,
    dirs: Vec<String>,
}

impl Default for FileTree {
    fn default() -> Self {
        Self::new()
    }
}

impl FileTree {
    pub fn new() -> FileTree {
        FileTree { compact: true, dirs_first: true, key: None, dirs: Vec::new() }
    }
    /// Show a chain of single-folder folders as one `a/b/c` row (on by default).
    pub fn compact_folders(mut self, on: bool) -> Self {
        self.compact = on;
        self
    }
    /// Sort folders before files (on by default); off, they mix by name.
    pub fn dirs_first(mut self, on: bool) -> Self {
        self.dirs_first = on;
        self
    }
    /// The model's row-key prefix ([`TreeModel::key`], `"files"` here).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Ensures folder `path` (and its parent folders) exist in the built tree even when empty.
    /// Leading, trailing, and repeated `/` separators are ignored.
    pub fn dir(mut self, path: impl AsRef<str>) -> Self {
        self.push_dir_str(path.as_ref());
        self
    }
    fn push_dir_str(&mut self, path: &str) {
        self.dirs.push(path.to_owned());
    }
    /// Ensures every folder in `paths` exists in the built tree even when empty.
    pub fn dirs<P: AsRef<str>>(mut self, paths: impl IntoIterator<Item = P>) -> Self {
        self.dirs.extend(paths.into_iter().map(|p| p.as_ref().to_owned()));
        self
    }

    /// Builds a file tree from `(path, data)` file entries plus any folders registered with
    /// [`Self::dir`] / [`Self::dirs`].
    pub fn build<P: AsRef<str>, D>(self, files: impl IntoIterator<Item = (P, D)>) -> TreeModel<FileNode<D>> {
        self.build_entries(files.into_iter().map(|(p, d)| (p, Some(d))))
    }

    /// Builds a file tree from mixed entries where `(path, Some(data))` is a file and
    /// `(path, None)` is a folder (kept even when empty), combined with any folders registered
    /// via [`Self::dir`] / [`Self::dirs`].
    ///
    /// Empty or slash-only paths are ignored, repeated `/` segments are collapsed, duplicate
    /// folders are deduplicated, and when a file and a folder share the same path the folder
    /// branch is preserved cleanly.
    pub fn build_entries<P: AsRef<str>, D>(
        self,
        entries: impl IntoIterator<Item = (P, Option<D>)>,
    ) -> TreeModel<FileNode<D>> {
        let iter = entries.into_iter();
        let mut trie = FileTrie::with_capacity(self.dirs.len(), iter.size_hint().0);
        for dir_path in &self.dirs {
            trie.dirs.ensure_dir_path(dir_path);
        }
        for (path, data) in iter {
            match data {
                None => {
                    trie.file_hint = trie.file_hint.saturating_sub(1);
                    trie.dirs.ensure_dir_path(path.as_ref());
                }
                Some(data) => trie.insert_file_path(path.as_ref(), data),
            }
        }
        let key = self.key.unwrap_or_else(|| "files".to_owned());
        trie.finish(self.compact, self.dirs_first, key)
    }

    /// Convenience builder over `(path, is_dir)` pairs (`true` for a folder, `false` for a file)
    /// when file rows carry no extra payload data.
    pub fn build_paths<P: AsRef<str>>(
        self,
        entries: impl IntoIterator<Item = (P, bool)>,
    ) -> TreeModel<FileNode<()>> {
        self.build_entries(entries.into_iter().map(|(p, is_dir)| (p, (!is_dir).then_some(()))))
    }
}

/// Compares names as people sort them, in the interface's language (`rune::text::set_language`):
/// its alphabet, case aside, and runs of digits by value (`file2` before `file10`), delegating
/// to [`rune::text::compare_names`] (the platform/browser collator when available, or a
/// locale-tailored Latin natural fallback when no system collator or non-POSIX locale data is
/// present). Ties fall back to the exact text so the order is total.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    rune::text::compare_names(a, b)
}

struct DirNode {
    /// Segment name, moved into the parent's SipHash lookup map while indexed and moved back once
    /// insertion finishes (and finally extended in place when compacting a single-child chain).
    name: String,
    first_dir: usize,
    last_dir: usize,
    dir_count: usize,
    next_sibling: usize,
    first_file: usize,
    last_file: usize,
    file_count: usize,
    /// Slot in `DirArena::indices`, populated once `dir_count > SMALL_DIR_LIMIT`.
    index_slot: usize,
}

impl DirNode {
    fn new(name: String) -> Self {
        Self {
            name,
            first_dir: NONE,
            last_dir: NONE,
            dir_count: 0,
            next_sibling: NONE,
            first_file: NONE,
            last_file: NONE,
            file_count: 0,
            index_slot: NONE,
        }
    }
}

struct FileEntry<D> {
    name: String,
    data: Option<D>,
    next: usize,
}

/// Non-generic flat directory trie arena backed by intrusive sibling lists and lazy per-directory
/// SipHash (`std::collections::HashMap`) lookup tables for directories with more than
/// [`SMALL_DIR_LIMIT`] direct subdirectories.
struct DirArena {
    nodes: Vec<DirNode>,
    /// Uses `std`'s default `RandomState` (SipHash) because directory names come from untrusted paths.
    indices: Vec<HashMap<String, usize>>,
    /// Single-slot cache for the most recently resolved trimmed directory path.
    last_dir_raw: String,
    last_dir_idx: usize,
}

impl DirArena {
    fn with_capacity(dir_hint: usize) -> Self {
        let mut nodes = Vec::new();
        speculative_reserve(&mut nodes, dir_hint.saturating_add(1));
        nodes.push(DirNode::new(String::new()));
        Self { nodes, indices: Vec::new(), last_dir_raw: String::new(), last_dir_idx: 0 }
    }

    fn ensure_dir_path(&mut self, path: &str) -> usize {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() {
            return 0;
        }
        if self.last_dir_raw == trimmed {
            return self.last_dir_idx;
        }
        let mut cur = 0usize;
        for seg in trimmed.split('/').filter(|s| !s.is_empty()) {
            cur = self.ensure_child_dir(cur, seg);
        }
        self.last_dir_raw.clear();
        self.last_dir_raw.push_str(trimmed);
        self.last_dir_idx = cur;
        cur
    }

    fn ensure_child_dir(&mut self, parent: usize, seg: &str) -> usize {
        let slot = self.nodes[parent].index_slot;
        if slot != NONE {
            if let Some(&idx) = self.indices[slot].get(seg) {
                return idx;
            }
            let idx = self.push_dir(parent, String::new());
            self.indices[slot].insert(seg.to_owned(), idx);
            return idx;
        }
        let mut cur = self.nodes[parent].first_dir;
        while cur != NONE {
            if self.nodes[cur].name == seg {
                return cur;
            }
            cur = self.nodes[cur].next_sibling;
        }
        if self.nodes[parent].dir_count < SMALL_DIR_LIMIT {
            return self.push_dir(parent, seg.to_owned());
        }
        // Move existing segment names into the SipHash map without cloning them.
        let mut map: HashMap<String, usize> = HashMap::with_capacity(SMALL_DIR_LIMIT * 2);
        let mut cur = self.nodes[parent].first_dir;
        while cur != NONE {
            let existing = std::mem::take(&mut self.nodes[cur].name);
            map.insert(existing, cur);
            cur = self.nodes[cur].next_sibling;
        }
        let idx = self.push_dir(parent, String::new());
        map.insert(seg.to_owned(), idx);
        let slot = self.indices.len();
        self.indices.push(map);
        self.nodes[parent].index_slot = slot;
        idx
    }

    fn push_dir(&mut self, parent: usize, name: String) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(DirNode::new(name));
        let last = self.nodes[parent].last_dir;
        if last == NONE {
            self.nodes[parent].first_dir = idx;
        } else {
            self.nodes[last].next_sibling = idx;
        }
        self.nodes[parent].last_dir = idx;
        self.nodes[parent].dir_count += 1;
        idx
    }
}

fn speculative_reserve<T>(buf: &mut Vec<T>, hint: usize) {
    let elem = std::mem::size_of::<T>().max(1);
    let cap = hint.min(MAX_PREALLOC).min(MAX_PREALLOC_BYTES / elem);
    if cap > 0 {
        buf.try_reserve(cap).ok();
    }
}

struct FileTrie<D> {
    dirs: DirArena,
    files: Vec<FileEntry<D>>,
    /// Remaining speculative file count; reserved lazily on the first non-empty file entry.
    file_hint: usize,
}

impl<D> FileTrie<D> {
    fn with_capacity(dir_hint: usize, file_hint: usize) -> Self {
        Self { dirs: DirArena::with_capacity(dir_hint), files: Vec::new(), file_hint }
    }

    fn insert_file_path(&mut self, path: &str, data: D) {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() {
            return;
        }
        if self.file_hint > 0 {
            let hint = std::mem::take(&mut self.file_hint);
            speculative_reserve(&mut self.files, hint);
        }
        let (dir_idx, file_name) = match trimmed.rsplit_once('/') {
            Some((dir_part, name)) => (self.dirs.ensure_dir_path(dir_part), name),
            None => (0, trimmed),
        };
        let idx = self.files.len();
        self.files.push(FileEntry { name: file_name.to_owned(), data: Some(data), next: NONE });
        let dir = &mut self.dirs.nodes[dir_idx];
        let last = dir.last_file;
        if last == NONE {
            dir.first_file = idx;
        } else {
            self.files[last].next = idx;
        }
        dir.last_file = idx;
        dir.file_count += 1;
    }

    fn finish(mut self, compact: bool, dirs_first: bool, key: String) -> TreeModel<FileNode<D>> {
        let mut model = TreeModel::new().key(key);
        if self.dirs.nodes[0].dir_count == 0 && self.dirs.nodes[0].file_count == 0 {
            return model;
        }
        self.dirs.last_dir_raw = String::new();
        // Drop any file colliding with a sibling directory name before compacting merges
        // single-child folders into `a/b`, reusing any existing SipHash `dir_index` and moving
        // indexed child names back onto `DirNode::name` (parent indices are always `< child`).
        for dir_idx in 0..self.dirs.nodes.len() {
            prune_dir_files(&mut self.dirs.nodes, &self.dirs.indices, &mut self.files, dir_idx);
            let slot = self.dirs.nodes[dir_idx].index_slot;
            if slot != NONE {
                for (name, child_idx) in std::mem::take(&mut self.dirs.indices[slot]) {
                    self.dirs.nodes[child_idx].name = name;
                }
                self.dirs.nodes[dir_idx].index_slot = NONE;
            }
        }
        self.dirs.indices = Vec::new();

        let mut scratch = EmitScratch {
            compact,
            dirs_first,
            path_buf: String::new(),
            work: Vec::new(),
            dir_buf: Vec::new(),
            file_buf: Vec::new(),
            mixed_buf: Vec::new(),
        };
        scratch.schedule_children(&mut self.dirs.nodes, &mut self.files, 0, None, &mut model);
        while let Some(item) = scratch.work.pop() {
            match item {
                EmitWork::Truncate(len) => scratch.path_buf.truncate(len),
                EmitWork::File(file_idx) => {
                    emit_file(&mut self.files, file_idx, &mut model, &mut scratch.path_buf);
                }
                EmitWork::Dir(dir_idx) => {
                    let prefix_len = scratch.path_buf.len();
                    let name = std::mem::take(&mut self.dirs.nodes[dir_idx].name);
                    let has_children = self.dirs.nodes[dir_idx].dir_count > 0 || self.dirs.nodes[dir_idx].file_count > 0;
                    if !has_children {
                        emit_empty_dir(name, &mut model, &mut scratch.path_buf);
                        continue;
                    }
                    if prefix_len == 0 {
                        scratch.path_buf.push_str(&name);
                        let id = name.clone();
                        let path = name.clone();
                        model.insert_branch(None, id, FileNode { name, path, dir: true, data: None });
                    } else {
                        scratch.path_buf.push('/');
                        scratch.path_buf.push_str(&name);
                        let id = scratch.path_buf.clone();
                        let path = scratch.path_buf.clone();
                        model.insert_branch(
                            Some(&scratch.path_buf[..prefix_len]),
                            id,
                            FileNode { name, path, dir: true, data: None },
                        );
                    }
                    scratch.schedule_children(&mut self.dirs.nodes, &mut self.files, dir_idx, Some(prefix_len), &mut model);
                }
            }
        }
        model
    }
}

#[derive(Clone, Copy)]
enum Child {
    Dir(usize),
    File(usize),
}

#[derive(Clone, Copy)]
enum EmitWork {
    Dir(usize),
    File(usize),
    Truncate(usize),
}

struct EmitScratch {
    compact: bool,
    dirs_first: bool,
    path_buf: String,
    work: Vec<EmitWork>,
    dir_buf: Vec<usize>,
    file_buf: Vec<usize>,
    mixed_buf: Vec<Child>,
}

impl EmitScratch {
    fn schedule_children<D>(
        &mut self,
        dirs: &mut [DirNode],
        files: &mut [FileEntry<D>],
        dir_idx: usize,
        truncate_to: Option<usize>,
        model: &mut TreeModel<FileNode<D>>,
    ) {
        let dir_count = dirs[dir_idx].dir_count;
        let file_count = dirs[dir_idx].file_count;

        // Emit leaf-directory files inline so `work` stays empty for file-only folders.
        if dir_count == 0 {
            if file_count == 1 {
                let file_idx = dirs[dir_idx].first_file;
                if file_idx != NONE {
                    emit_file(files, file_idx, model, &mut self.path_buf);
                }
            } else if file_count > 1 {
                collect_and_sort_files(files, dirs[dir_idx].first_file, file_count, &mut self.file_buf);
                for &file_idx in &self.file_buf {
                    emit_file(files, file_idx, model, &mut self.path_buf);
                }
            }
            if let Some(len) = truncate_to {
                self.path_buf.truncate(len);
            }
            return;
        }

        if let Some(len) = truncate_to {
            self.work.push(EmitWork::Truncate(len));
        }

        if self.dirs_first || file_count == 0 {
            if file_count == 1 {
                let file_idx = dirs[dir_idx].first_file;
                if file_idx != NONE {
                    self.work.push(EmitWork::File(file_idx));
                }
            } else if file_count > 1 {
                collect_and_sort_files(files, dirs[dir_idx].first_file, file_count, &mut self.file_buf);
                self.work.extend(self.file_buf.iter().rev().map(|&idx| EmitWork::File(idx)));
            }
            if dir_count == 1 {
                let child = dirs[dir_idx].first_dir;
                if child != NONE {
                    let terminal = compact_dir(dirs, child, self.compact);
                    self.work.push(EmitWork::Dir(terminal));
                }
            } else {
                collect_and_sort_dirs(dirs, dirs[dir_idx].first_dir, dir_count, self.compact, &mut self.dir_buf);
                self.work.extend(self.dir_buf.iter().rev().map(|&idx| EmitWork::Dir(idx)));
            }
            return;
        }

        // Mixed order (`dirs_first == false`): compact child dirs first so sorting sees the final
        // display names, then sort dirs and files together.
        self.mixed_buf.clear();
        self.mixed_buf.reserve(dir_count + file_count);
        let mut child = dirs[dir_idx].first_dir;
        while child != NONE {
            let next = dirs[child].next_sibling;
            let terminal = compact_dir(dirs, child, self.compact);
            self.mixed_buf.push(Child::Dir(terminal));
            child = next;
        }
        let mut file = dirs[dir_idx].first_file;
        while file != NONE {
            self.mixed_buf.push(Child::File(file));
            file = files[file].next;
        }
        let dirs_ref: &[DirNode] = dirs;
        let files_ref: &[FileEntry<D>] = files;
        self.mixed_buf.sort_unstable_by(|a, b| {
            let (na, ka, ia) = child_sort_key(*a, dirs_ref, files_ref);
            let (nb, kb, ib) = child_sort_key(*b, dirs_ref, files_ref);
            natural_cmp(na, nb).then_with(|| ka.cmp(&kb)).then_with(|| ia.cmp(&ib))
        });
        self.mixed_buf.dedup_by(|later, first| {
            matches!((*later, *first), (Child::File(l), Child::File(f)) if files_ref[l].name == files_ref[f].name)
        });
        self.work.reserve(self.mixed_buf.len());
        for &child in self.mixed_buf.iter().rev() {
            match child {
                Child::Dir(idx) => self.work.push(EmitWork::Dir(idx)),
                Child::File(idx) => self.work.push(EmitWork::File(idx)),
            }
        }
    }
}

fn prune_dir_files<D>(
    dirs: &mut [DirNode],
    indices: &[HashMap<String, usize>],
    files: &mut [FileEntry<D>],
    dir_idx: usize,
) {
    if dirs[dir_idx].dir_count == 0 || dirs[dir_idx].file_count == 0 {
        return;
    }
    let slot = dirs[dir_idx].index_slot;
    let mut cur = dirs[dir_idx].first_file;
    let mut new_first = NONE;
    let mut prev = NONE;
    let mut kept = 0usize;
    while cur != NONE {
        let next = files[cur].next;
        let collides = {
            let name = files[cur].name.as_str();
            if slot != NONE {
                indices[slot].contains_key(name)
            } else {
                let mut child = dirs[dir_idx].first_dir;
                let mut found = false;
                while child != NONE {
                    if dirs[child].name == name {
                        found = true;
                        break;
                    }
                    child = dirs[child].next_sibling;
                }
                found
            }
        };
        if collides {
            files[cur].data = None;
        } else {
            if prev == NONE {
                new_first = cur;
            } else {
                files[prev].next = cur;
            }
            prev = cur;
            kept += 1;
        }
        cur = next;
    }
    if prev != NONE {
        files[prev].next = NONE;
    }
    dirs[dir_idx].first_file = new_first;
    dirs[dir_idx].last_file = prev;
    dirs[dir_idx].file_count = kept;
}

fn compact_dir(dirs: &mut [DirNode], start: usize, compact: bool) -> usize {
    if !compact || dirs[start].file_count != 0 || dirs[start].dir_count != 1 {
        return start;
    }
    // Measure the compacted chain first so `name` reallocates at most once with exact capacity.
    let mut extra = 0usize;
    let mut cur = start;
    while dirs[cur].file_count == 0 && dirs[cur].dir_count == 1 && dirs[cur].first_dir != NONE {
        let next = dirs[cur].first_dir;
        extra += 1 + dirs[next].name.len();
        cur = next;
    }
    let terminal = cur;
    if terminal == start {
        return start;
    }
    let mut name = std::mem::take(&mut dirs[start].name);
    name.reserve_exact(extra);
    cur = start;
    while cur != terminal {
        let next = dirs[cur].first_dir;
        name.push('/');
        name.push_str(&dirs[next].name);
        cur = next;
    }
    dirs[terminal].name = name;
    terminal
}

fn child_sort_key<'a, D>(child: Child, dirs: &'a [DirNode], files: &'a [FileEntry<D>]) -> (&'a str, u8, usize) {
    match child {
        Child::Dir(idx) => (dirs[idx].name.as_str(), 0, idx),
        Child::File(idx) => (files[idx].name.as_str(), 1, idx),
    }
}

fn collect_and_sort_dirs(dirs: &mut [DirNode], first: usize, count: usize, compact: bool, buf: &mut Vec<usize>) {
    buf.clear();
    buf.reserve(count);
    let mut child = first;
    while child != NONE {
        let next = dirs[child].next_sibling;
        let terminal = compact_dir(dirs, child, compact);
        buf.push(terminal);
        child = next;
    }
    if buf.len() > 1 {
        buf.sort_unstable_by(|&a, &b| natural_cmp(&dirs[a].name, &dirs[b].name).then_with(|| a.cmp(&b)));
    }
}

fn collect_and_sort_files<D>(files: &[FileEntry<D>], first: usize, count: usize, buf: &mut Vec<usize>) {
    buf.clear();
    buf.reserve(count);
    let mut file = first;
    while file != NONE {
        buf.push(file);
        file = files[file].next;
    }
    if buf.len() > 1 {
        buf.sort_unstable_by(|&a, &b| natural_cmp(&files[a].name, &files[b].name).then_with(|| a.cmp(&b)));
        // `file` indices grow in insertion order, so keeping the first element preserves first-wins.
        buf.dedup_by(|later, first| files[*later].name == files[*first].name);
    }
}

fn emit_file<D>(
    files: &mut [FileEntry<D>],
    file_idx: usize,
    model: &mut TreeModel<FileNode<D>>,
    path_buf: &mut String,
) {
    let Some(data) = files[file_idx].data.take() else {
        return;
    };
    let name = std::mem::take(&mut files[file_idx].name);
    let prefix_len = path_buf.len();
    if prefix_len == 0 {
        let id = name.clone();
        let path = name.clone();
        model.insert(None, id, FileNode { name, path, dir: false, data: Some(data) });
        return;
    }
    path_buf.push('/');
    path_buf.push_str(&name);
    let id = path_buf.clone();
    let path = path_buf.clone();
    model.insert(Some(&path_buf[..prefix_len]), id, FileNode { name, path, dir: false, data: Some(data) });
    path_buf.truncate(prefix_len);
}

fn emit_empty_dir<D>(name: String, model: &mut TreeModel<FileNode<D>>, path_buf: &mut String) {
    let prefix_len = path_buf.len();
    if prefix_len == 0 {
        let id = name.clone();
        let path = name.clone();
        model.insert_branch(None, id, FileNode { name, path, dir: true, data: None });
        return;
    }
    path_buf.push('/');
    path_buf.push_str(&name);
    let id = path_buf.clone();
    let path = path_buf.clone();
    model.insert_branch(Some(&path_buf[..prefix_len]), id, FileNode { name, path, dir: true, data: None });
    path_buf.truncate(prefix_len);
}

#[cfg(test)]
#[path = "file_tree_tests.rs"]
mod tests;
