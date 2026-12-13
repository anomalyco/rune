//! Durable draft storage and revision-fenced asynchronous save helpers for `electron-port`.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use rune::Tx;

use crate::state::{Document, UnsavedPrompt, WindowSlot, Workspace, title_from_slug};

/// Snapshot of one dirty document queued for off-UI-thread disk persistence.
#[derive(Clone, Debug)]
pub(crate) struct DocWriteJob {
    pub(crate) doc_id: String,
    pub(crate) title: String,
    pub(crate) revision: u64,
    pub(crate) path: PathBuf,
    pub(crate) contents: String,
    pub(crate) create_parent: bool,
}

/// Result recorded for each document written by [`persist_doc_writes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedDoc {
    pub(crate) doc_id: String,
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
    pub(crate) target_doc_ids: Vec<String>,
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

/// Loads previously persisted drafts from `drafts_dir`, updating matching built-in documents in
/// place and appending any saved untitled drafts in deterministic filename order.
pub(crate) fn load_saved_drafts(
    drafts_dir: &Path,
    docs: &mut Vec<Document>,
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
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(num) = id
            .strip_prefix("draft-")
            .and_then(|s| s.parse::<usize>().ok())
        {
            *next_doc_num = (*next_doc_num).max(num + 1);
        }
        if let Some(existing) = docs.iter_mut().find(|d| d.id == id) {
            existing.body.replace_text(contents);
            existing.path = Some(path);
            existing.dirty = false;
            existing.revision = 0;
        } else {
            let mut restored = Document::new(id.clone(), title_from_slug(&id), &contents);
            restored.path = Some(path);
            docs.push(restored);
        }
    }
}

/// Writes every queued document snapshot to disk, returning the exact `(doc_id, revision, path)`
/// tuple for each completed write or the first `(title, error)` encountered.
pub(crate) fn persist_doc_writes(
    jobs: Vec<DocWriteJob>,
) -> Result<Vec<SavedDoc>, (String, String)> {
    let mut saved = Vec::with_capacity(jobs.len());
    for job in jobs {
        if job.create_parent
            && let Some(parent) = job.path.parent()
        {
            std::fs::create_dir_all(parent).map_err(|e| (job.title.clone(), e.to_string()))?;
        }
        std::fs::write(&job.path, job.contents).map_err(|e| (job.title.clone(), e.to_string()))?;
        saved.push(SavedDoc {
            doc_id: job.doc_id,
            revision: job.revision,
            path: job.path,
        });
    }
    Ok(saved)
}

impl Workspace {
    pub(crate) fn dirty_write_jobs(
        &self,
        indices: &[usize],
    ) -> Vec<crate::persistence::DocWriteJob> {
        indices
            .iter()
            .filter_map(|&idx| {
                let doc = self.docs.get(idx)?;
                if !doc.dirty {
                    return None;
                }
                let (path, create_parent) = match &doc.path {
                    Some(existing) => (existing.clone(), false),
                    None => (self.drafts_dir.join(format!("{}.md", doc.id)), true),
                };
                Some(crate::persistence::DocWriteJob {
                    doc_id: doc.id.clone(),
                    title: doc.title.clone(),
                    revision: doc.revision,
                    path,
                    contents: doc.body.text.clone(),
                    create_parent,
                })
            })
            .collect()
    }

    pub(crate) fn begin_pending_save(
        &mut self,
        intent: crate::persistence::SaveIntent,
        jobs: &[crate::persistence::DocWriteJob],
    ) -> u64 {
        self.next_save_op_id = self.next_save_op_id.wrapping_add(1);
        let op_id = self.next_save_op_id;
        if matches!(
            intent,
            crate::persistence::SaveIntent::CloseWindow(_) | crate::persistence::SaveIntent::Quit
        ) {
            self.pending_save = Some(crate::persistence::PendingSave {
                op_id,
                intent,
                target_doc_ids: jobs.iter().map(|j| j.doc_id.clone()).collect(),
            });
        }
        op_id
    }

    pub(crate) fn apply_save_completion(
        &mut self,
        op_id: u64,
        intent: crate::persistence::SaveIntent,
        result: Result<Vec<crate::persistence::SavedDoc>, (String, String)>,
        tx: &mut Tx,
    ) -> bool {
        let slot = match intent {
            crate::persistence::SaveIntent::SaveOnly(s)
            | crate::persistence::SaveIntent::CloseWindow(s) => s,
            crate::persistence::SaveIntent::Quit => WindowSlot::from_key(tx.window_key()),
        };
        match result {
            Ok(saved) => {
                for item in saved {
                    if let Some(doc) = self.docs.iter_mut().find(|d| d.id == item.doc_id) {
                        if doc.path.is_none() || doc.revision == item.revision {
                            doc.path = Some(item.path);
                        }
                        if doc.revision == item.revision {
                            doc.dirty = false;
                        }
                    }
                }
                match intent {
                    crate::persistence::SaveIntent::SaveOnly(_) => {
                        let title = self.active_doc(slot).title.clone();
                        self.status = if self.active_doc(slot).dirty {
                            format!("Saved earlier revision of \"{title}\" (newer edits remain)")
                        } else {
                            format!("Saved \"{title}\"")
                        };
                        self.sync_window_chrome(slot, tx);
                        !self.active_doc(slot).dirty
                    }
                    crate::persistence::SaveIntent::CloseWindow(_) => {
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
                            || pending
                                .target_doc_ids
                                .iter()
                                .any(|id| self.docs.iter().any(|d| d.id == *id && d.dirty));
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
                    crate::persistence::SaveIntent::Quit => {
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
                if intent == crate::persistence::SaveIntent::Quit {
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
        let intent = crate::persistence::SaveIntent::SaveOnly(slot);
        let op_id = self.begin_pending_save(intent, &jobs);
        if let Some(handle) = self.app_handle.clone() {
            self.status = format!("Saving \"{}\"…", self.docs[idx].title);
            if let Err(err) = rune::task::spawn("electron-port save doc", move || {
                let res = crate::persistence::persist_doc_writes(jobs);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| {
                    let _ = s.apply_save_completion(op_id, intent, res, tx);
                });
            }) {
                self.status = format!("Save task failed: {err}");
                return false;
            }
            return true;
        }
        let res = crate::persistence::persist_doc_writes(jobs);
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
        let intent = crate::persistence::SaveIntent::CloseWindow(slot);
        let op_id = self.begin_pending_save(intent, &jobs);
        if let Some(handle) = self.app_handle.clone() {
            self.status = format!("Saving \"{}\" before closing…", self.docs[idx].title);
            if let Err(err) = rune::task::spawn("electron-port save-close", move || {
                let res = crate::persistence::persist_doc_writes(jobs);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| {
                    let _ = s.apply_save_completion(op_id, intent, res, tx);
                });
            }) {
                self.pending_save = None;
                self.status = format!("Save task failed: {err}");
            }
            return;
        }
        let res = crate::persistence::persist_doc_writes(jobs);
        let _ = self.apply_save_completion(op_id, intent, res, tx);
    }

    #[cfg(test)]
    pub(crate) fn save_all(&mut self, tx: &mut Tx) -> Result<(), String> {
        let all: Vec<usize> = (0..self.docs.len()).collect();
        let jobs = self.dirty_write_jobs(&all);
        let saved = crate::persistence::persist_doc_writes(jobs).map_err(|(title, err)| {
            let msg = format!("Save failed for \"{title}\": {err}");
            self.status = msg.clone();
            msg
        })?;
        for item in saved {
            if let Some(doc) = self.docs.iter_mut().find(|d| d.id == item.doc_id) {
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
        let intent = crate::persistence::SaveIntent::Quit;
        let op_id = self.begin_pending_save(intent, &jobs);
        if let Some(handle) = self.app_handle.clone() {
            self.status = "Saving documents before quitting…".into();
            if let Err(err) = rune::task::spawn("electron-port save-all-quit", move || {
                let res = crate::persistence::persist_doc_writes(jobs);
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
        let res = crate::persistence::persist_doc_writes(jobs);
        let _ = self.apply_save_completion(op_id, intent, res, tx);
    }
}
