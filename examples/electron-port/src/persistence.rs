//! Durable draft storage and serialized, revision-fenced asynchronous save helpers for
//! `electron-port`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune::Tx;

use crate::state::{Document, UnsavedPrompt, WindowSlot, Workspace, title_from_slug};

/// Snapshot of one dirty document queued for off-UI-thread disk persistence.
#[derive(Clone, Debug)]
pub(crate) struct DocWriteJob {
    pub(crate) instance_id: u64,
    pub(crate) submit_seq: u64,
    pub(crate) title: String,
    pub(crate) revision: u64,
    pub(crate) path: PathBuf,
    pub(crate) contents: String,
    pub(crate) create_parent: bool,
    pub(crate) explicit_path: Option<PathBuf>,
}

/// Result recorded for each document written by [`persist_doc_writes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedDoc {
    pub(crate) instance_id: u64,
    pub(crate) revision: u64,
    pub(crate) path: PathBuf,
}

/// Follow-up action gated on an in-flight save completing without newer edits or cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveIntent {
    SaveOnly(WindowSlot),
    CloseWindow(WindowSlot),
    Quit,
}

/// Active save-before-close/quit operation fenced by a monotonic `op_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingSave {
    pub(crate) op_id: u64,
    pub(crate) intent: SaveIntent,
    pub(crate) target_instance_ids: Vec<u64>,
}

/// Serializes all disk writes across background save tasks, tracking deleted instances, the
/// highest committed revision per `instance_id`, the highest committed submission sequence per
/// destination path, and the single allocated untitled-draft path per `instance_id`.
#[derive(Default)]
pub(crate) struct SaveCommitGate {
    next_submit_seq: AtomicU64,
    state: Mutex<SaveCommitState>,
}

impl SaveCommitGate {
    /// Allocates a strictly monotonic submission sequence number on the UI thread.
    pub(crate) fn next_seq(&self) -> u64 {
        self.next_submit_seq
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1)
    }

    /// Marks a deleted document instance invalid so any queued background save for it is skipped.
    pub(crate) fn invalidate_instance(&self, instance_id: u64) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.deleted_instances.insert(instance_id);
    }
}

#[derive(Default)]
struct SaveCommitState {
    deleted_instances: HashSet<u64>,
    committed_rev: HashMap<u64, u64>,
    committed_seq_by_path: HashMap<PathBuf, u64>,
    allocated_paths: HashMap<u64, PathBuf>,
    tmp_seq: u64,
}

fn normalize_path_key(path: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

/// Platform-standard persistent directory for saved untitled drafts across relaunches.
pub(crate) fn persistent_drafts_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .filter(|v| !v.is_empty())
        {
            return PathBuf::from(dir).join("rune-electron-port").join("drafts");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("rune-electron-port")
                .join("drafts");
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("rune-electron-port").join("drafts");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("rune-electron-port")
                .join("drafts");
        }
    }
    std::env::temp_dir().join("rune-electron-port-drafts")
}

fn trailing_numeric_suffix(id: &str) -> Option<usize> {
    id.rsplit_once('-')?.1.parse::<usize>().ok()
}

/// Loads previously persisted drafts from `drafts_dir`, updating matching built-in documents in
/// place, appending saved untitled drafts in deterministic order, and advancing `next_doc_num`
/// strictly past any numeric ID suffix present on disk.
pub(crate) fn load_saved_drafts(
    drafts_dir: &Path,
    docs: &mut Vec<Document>,
    next_instance_id: &mut u64,
    next_doc_num: &mut usize,
) {
    let Ok(entries) = std::fs::read_dir(drafts_dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
                return None;
            }
            let stem = path.file_stem()?.to_str()?.to_owned();
            if stem.is_empty() {
                return None;
            }
            Some((stem, path))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));

    for (id, path) in files {
        if let Some(num) = trailing_numeric_suffix(&id) {
            *next_doc_num = (*next_doc_num).max(num.saturating_add(1));
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(existing) = docs.iter_mut().find(|d| d.id == id) {
            existing.body.replace_text(contents);
            existing.path = Some(path);
            existing.dirty = false;
            existing.revision = 0;
        } else {
            let instance_id = *next_instance_id;
            *next_instance_id = next_instance_id.saturating_add(1);
            let mut restored =
                Document::new(instance_id, id.clone(), title_from_slug(&id), &contents);
            restored.path = Some(path);
            docs.push(restored);
        }
    }
}

fn allocate_new_draft_file(desired: &Path, contents: &str) -> Result<PathBuf, std::io::Error> {
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("draft");
    let ext = desired.extension().and_then(|s| s.to_str()).unwrap_or("md");

    for suffix in 0usize..10_000 {
        let candidate = if suffix == 0 {
            desired.to_path_buf()
        } else {
            parent.join(format!("{stem}-{suffix}.{ext}"))
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(err) = file
                    .write_all(contents.as_bytes())
                    .and_then(|()| file.flush())
                {
                    drop(file);
                    std::fs::remove_file(&candidate).ok();
                    return Err(err);
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique draft filename",
    ))
}

fn write_atomic_replace(
    target: &Path,
    contents: &str,
    tmp_seq: &mut u64,
) -> Result<(), std::io::Error> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("doc");
    *tmp_seq = tmp_seq.wrapping_add(1);
    let tmp_path = parent.join(format!(".{name}.tmp-{}-{}", std::process::id(), *tmp_seq));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    if let Err(err) = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.flush())
    {
        drop(file);
        std::fs::remove_file(&tmp_path).ok();
        return Err(err);
    }
    drop(file);
    if let Err(err) = std::fs::rename(&tmp_path, target) {
        std::fs::remove_file(&tmp_path).ok();
        return Err(err);
    }
    Ok(())
}

/// Writes every queued document snapshot to disk under `gate`, skipping any job whose `revision`
/// is older than the highest revision already committed for that `doc_id` and atomically replacing
/// existing files (or allocating a fresh non-colliding file for new untitled drafts).
pub(crate) fn persist_doc_writes(
    gate: &SaveCommitGate,
    jobs: Vec<DocWriteJob>,
) -> Result<Vec<SavedDoc>, (String, String)> {
    let mut guard = gate.state.lock().unwrap_or_else(|e| e.into_inner());
    let mut saved = Vec::with_capacity(jobs.len());
    for job in jobs {
        if guard.deleted_instances.contains(&job.instance_id) {
            continue;
        }
        if let Some(&latest) = guard.committed_rev.get(&job.instance_id)
            && job.revision < latest
        {
            continue;
        }
        let final_path = if let Some(explicit) = job.explicit_path {
            let path_key = normalize_path_key(&explicit);
            if let Some(&latest_seq) = guard.committed_seq_by_path.get(&path_key)
                && job.submit_seq < latest_seq
            {
                continue;
            }
            if job.create_parent
                && let Some(parent) = explicit.parent()
            {
                std::fs::create_dir_all(parent).map_err(|e| (job.title.clone(), e.to_string()))?;
            }
            write_atomic_replace(&explicit, &job.contents, &mut guard.tmp_seq)
                .map_err(|e| (job.title.clone(), e.to_string()))?;
            guard.committed_seq_by_path.insert(path_key, job.submit_seq);
            explicit
        } else if let Some(existing) = guard.allocated_paths.get(&job.instance_id).cloned() {
            let path_key = normalize_path_key(&existing);
            if let Some(&latest_seq) = guard.committed_seq_by_path.get(&path_key)
                && job.submit_seq < latest_seq
            {
                continue;
            }
            write_atomic_replace(&existing, &job.contents, &mut guard.tmp_seq)
                .map_err(|e| (job.title.clone(), e.to_string()))?;
            guard.committed_seq_by_path.insert(path_key, job.submit_seq);
            existing
        } else {
            if job.create_parent
                && let Some(parent) = job.path.parent()
            {
                std::fs::create_dir_all(parent).map_err(|e| (job.title.clone(), e.to_string()))?;
            }
            let allocated = allocate_new_draft_file(&job.path, &job.contents)
                .map_err(|e| (job.title.clone(), e.to_string()))?;
            let path_key = normalize_path_key(&allocated);
            guard
                .allocated_paths
                .insert(job.instance_id, allocated.clone());
            guard.committed_seq_by_path.insert(path_key, job.submit_seq);
            allocated
        };
        guard.committed_rev.insert(job.instance_id, job.revision);
        saved.push(SavedDoc {
            instance_id: job.instance_id,
            revision: job.revision,
            path: final_path,
        });
    }
    Ok(saved)
}

impl Workspace {
    pub(crate) fn dirty_write_jobs(&self, indices: &[usize]) -> Vec<DocWriteJob> {
        indices
            .iter()
            .filter_map(|&idx| {
                let doc = self.docs.get(idx)?;
                if !doc.dirty {
                    return None;
                }
                let (path, create_parent, explicit_path) = match &doc.path {
                    Some(existing) => (existing.clone(), false, Some(existing.clone())),
                    None => (self.drafts_dir.join(format!("{}.md", doc.id)), true, None),
                };
                Some(DocWriteJob {
                    instance_id: doc.instance_id,
                    submit_seq: self.save_gate.next_seq(),
                    title: doc.title.clone(),
                    revision: doc.revision,
                    path,
                    contents: doc.body.text.clone(),
                    create_parent,
                    explicit_path,
                })
            })
            .collect()
    }

    pub(crate) fn begin_pending_save(&mut self, intent: SaveIntent, jobs: &[DocWriteJob]) -> u64 {
        self.next_save_op_id = self.next_save_op_id.wrapping_add(1);
        let op_id = self.next_save_op_id;
        if matches!(intent, SaveIntent::CloseWindow(_) | SaveIntent::Quit) {
            self.pending_save = Some(PendingSave {
                op_id,
                intent,
                target_instance_ids: jobs.iter().map(|j| j.instance_id).collect(),
            });
        }
        op_id
    }

    pub(crate) fn apply_save_completion(
        &mut self,
        op_id: u64,
        intent: SaveIntent,
        result: Result<Vec<SavedDoc>, (String, String)>,
        tx: &mut Tx,
    ) -> bool {
        let slot = match intent {
            SaveIntent::SaveOnly(s) | SaveIntent::CloseWindow(s) => s,
            SaveIntent::Quit => WindowSlot::from_key(tx.window_key()),
        };
        match result {
            Ok(saved) => {
                for item in saved {
                    if let Some(doc) = self
                        .docs
                        .iter_mut()
                        .find(|d| d.instance_id == item.instance_id)
                    {
                        if doc.path.is_none() || doc.revision == item.revision {
                            doc.path = Some(item.path);
                        }
                        if doc.revision == item.revision {
                            doc.dirty = false;
                        }
                    }
                }
                match intent {
                    SaveIntent::SaveOnly(_) => {
                        let title = self.active_doc(slot).title.clone();
                        self.status = if self.active_doc(slot).dirty {
                            format!("Saved earlier revision of \"{title}\" (newer edits remain)")
                        } else {
                            format!("Saved \"{title}\"")
                        };
                        self.sync_window_chrome(slot, tx);
                        !self.active_doc(slot).dirty
                    }
                    SaveIntent::CloseWindow(_) => {
                        let Some(pending) = self.pending_save.take() else {
                            self.sync_window_chrome(slot, tx);
                            return false;
                        };
                        if pending.op_id != op_id {
                            self.pending_save = Some(pending);
                            self.sync_window_chrome(slot, tx);
                            return false;
                        }
                        let still_dirty = self.active_doc(slot).dirty
                            || pending.target_instance_ids.iter().any(|id| {
                                self.docs.iter().any(|d| d.instance_id == *id && d.dirty)
                            });
                        self.sync_window_chrome(slot, tx);
                        if still_dirty {
                            self.status =
                                "Newer edits arrived while saving — close cancelled".into();
                            false
                        } else {
                            self.prompt = UnsavedPrompt::None;
                            self.status = format!("Saved \"{}\"", self.active_doc(slot).title);
                            tx.close_window();
                            true
                        }
                    }
                    SaveIntent::Quit => {
                        let Some(pending) = self.pending_save.take() else {
                            self.sync_window_chrome(slot, tx);
                            return false;
                        };
                        if pending.op_id != op_id {
                            self.pending_save = Some(pending);
                            self.sync_window_chrome(slot, tx);
                            return false;
                        }
                        self.sync_window_chrome(slot, tx);
                        if self.unsaved_count() > 0 {
                            self.prompt = UnsavedPrompt::None;
                            tx.cancel_quit();
                            self.updater.on_quit_cancelled();
                            self.status =
                                "Newer edits arrived while saving — quit cancelled".into();
                            false
                        } else {
                            self.prompt = UnsavedPrompt::None;
                            self.status = "Saved all documents".into();
                            tx.quit();
                            true
                        }
                    }
                }
            }
            Err((failed_title, write_err)) => {
                if self.pending_save.as_ref().map(|p| p.op_id) == Some(op_id) {
                    self.pending_save = None;
                }
                if intent == SaveIntent::Quit {
                    self.prompt = UnsavedPrompt::None;
                    tx.cancel_quit();
                    self.updater.on_quit_cancelled();
                    self.status =
                        format!("Save failed for \"{failed_title}\": {write_err} — quit cancelled");
                } else {
                    self.status = format!("Save failed for \"{failed_title}\": {write_err}");
                }
                false
            }
        }
    }

    pub(crate) fn save_active(&mut self, slot: WindowSlot, tx: &mut Tx) -> bool {
        let idx = self.active_index(slot);
        let jobs = self.dirty_write_jobs(&[idx]);
        if jobs.is_empty() {
            let title = self.docs[idx].title.clone();
            self.status = format!("Saved \"{title}\"");
            self.sync_window_chrome(slot, tx);
            return true;
        }
        let intent = SaveIntent::SaveOnly(slot);
        let op_id = self.begin_pending_save(intent, &jobs);
        let gate = Arc::clone(&self.save_gate);
        if let Some(handle) = self.app_handle.clone() {
            self.status = format!("Saving \"{}\"…", self.docs[idx].title);
            if let Err(err) = rune::task::spawn("electron-port save doc", move || {
                let res = persist_doc_writes(&gate, jobs);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| {
                    let _ = s.apply_save_completion(op_id, intent, res, tx);
                });
            }) {
                self.status = format!("Save task failed: {err}");
                return false;
            }
            return true;
        }
        let res = persist_doc_writes(&gate, jobs);
        self.apply_save_completion(op_id, intent, res, tx)
    }

    pub(crate) fn save_active_and_close(&mut self, slot: WindowSlot, tx: &mut Tx) {
        let idx = self.active_index(slot);
        let jobs = self.dirty_write_jobs(&[idx]);
        if jobs.is_empty() {
            self.prompt = UnsavedPrompt::None;
            tx.close_window();
            return;
        }
        let intent = SaveIntent::CloseWindow(slot);
        let op_id = self.begin_pending_save(intent, &jobs);
        let gate = Arc::clone(&self.save_gate);
        if let Some(handle) = self.app_handle.clone() {
            self.status = format!("Saving \"{}\" before closing…", self.docs[idx].title);
            if let Err(err) = rune::task::spawn("electron-port save-close", move || {
                let res = persist_doc_writes(&gate, jobs);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| {
                    let _ = s.apply_save_completion(op_id, intent, res, tx);
                });
            }) {
                self.pending_save = None;
                self.status = format!("Save task failed: {err}");
            }
            return;
        }
        let res = persist_doc_writes(&gate, jobs);
        let _ = self.apply_save_completion(op_id, intent, res, tx);
    }

    #[cfg(test)]
    pub(crate) fn save_all(&mut self, tx: &mut Tx) -> Result<(), String> {
        let all: Vec<usize> = (0..self.docs.len()).collect();
        let jobs = self.dirty_write_jobs(&all);
        let gate = Arc::clone(&self.save_gate);
        let saved = persist_doc_writes(&gate, jobs).map_err(|(title, err)| {
            let msg = format!("Save failed for \"{title}\": {err}");
            self.status = msg.clone();
            msg
        })?;
        for item in saved {
            if let Some(doc) = self
                .docs
                .iter_mut()
                .find(|d| d.instance_id == item.instance_id)
            {
                if doc.path.is_none() || doc.revision == item.revision {
                    doc.path = Some(item.path);
                }
                if doc.revision == item.revision {
                    doc.dirty = false;
                }
            }
        }
        self.prompt = UnsavedPrompt::None;
        self.status = "Saved all documents".into();
        self.sync_window_chrome(WindowSlot::from_key(tx.window_key()), tx);
        Ok(())
    }

    pub(crate) fn save_all_and_quit(&mut self, tx: &mut Tx) {
        let all: Vec<usize> = (0..self.docs.len()).collect();
        let jobs = self.dirty_write_jobs(&all);
        if jobs.is_empty() {
            self.prompt = UnsavedPrompt::None;
            tx.quit();
            return;
        }
        let intent = SaveIntent::Quit;
        let op_id = self.begin_pending_save(intent, &jobs);
        let gate = Arc::clone(&self.save_gate);
        if let Some(handle) = self.app_handle.clone() {
            self.status = "Saving documents before quitting…".into();
            if let Err(err) = rune::task::spawn("electron-port save-all-quit", move || {
                let res = persist_doc_writes(&gate, jobs);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| {
                    let _ = s.apply_save_completion(op_id, intent, res, tx);
                });
            }) {
                self.pending_save = None;
                self.prompt = UnsavedPrompt::None;
                tx.cancel_quit();
                self.updater.on_quit_cancelled();
                self.status = format!("Save task failed: {err} — quit cancelled");
            }
            return;
        }
        let res = persist_doc_writes(&gate, jobs);
        let _ = self.apply_save_completion(op_id, intent, res, tx);
    }
}
