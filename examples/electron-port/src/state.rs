//! Shared document workspace state, window placement persistence, deep links, and taskbar badge
//! updates. Replaces an Electron main-process store + IPC bridge with plain Rust state shared
//! across windows via `App::shared_window`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rune::prefs::Prefs;
use rune::{AppHandle, Taskbar, TextEdit, Tx, WindowHandle, WindowPlacement};

pub(crate) const APP_ID: &str = "dev.rune.electron-port";
pub(crate) const URL_SCHEME: &str = "electronport";
pub(crate) const MAIN_WINDOW_KEY: &str = "main";
pub(crate) const SECONDARY_WINDOW_KEY: &str = "secondary";

const PLACEMENT_MAIN_KEY: &str = "window.main";
const PLACEMENT_SECONDARY_KEY: &str = "window.secondary";

/// Tuple representation of [`WindowPlacement`] stored in [`Prefs`] without extra serde crates.
pub(crate) type SavedPlacement = (
    (i32, i32),
    (u32, u32),
    f64,
    bool,
    bool,
    Option<((i32, i32), (u32, u32))>,
);

pub(crate) fn encode_placement(p: WindowPlacement) -> SavedPlacement {
    (
        p.position,
        p.content_size,
        p.scale,
        p.maximized,
        p.full_screen,
        p.restore,
    )
}

pub(crate) fn decode_placement(s: SavedPlacement) -> WindowPlacement {
    WindowPlacement {
        position: s.0,
        content_size: s.1,
        scale: s.2,
        maximized: s.3,
        full_screen: s.4,
        restore: s.5,
        ..WindowPlacement::default()
    }
}

pub(crate) fn load_placement(prefs: &Prefs, slot: WindowSlot) -> Option<WindowPlacement> {
    prefs
        .get::<SavedPlacement>(slot.prefs_key())
        .map(decode_placement)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowSlot {
    Main,
    Secondary,
}

impl WindowSlot {
    pub(crate) fn from_key(key: Option<&str>) -> Self {
        if key == Some(SECONDARY_WINDOW_KEY) {
            Self::Secondary
        } else {
            Self::Main
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Main => MAIN_WINDOW_KEY,
            Self::Secondary => SECONDARY_WINDOW_KEY,
        }
    }

    pub(crate) fn other(self) -> Self {
        match self {
            Self::Main => Self::Secondary,
            Self::Secondary => Self::Main,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Main => "Main window",
            Self::Secondary => "Secondary window",
        }
    }

    pub(crate) fn prefs_key(self) -> &'static str {
        match self {
            Self::Main => PLACEMENT_MAIN_KEY,
            Self::Secondary => PLACEMENT_SECONDARY_KEY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnsavedPrompt {
    None,
    Close(WindowSlot),
    Quit,
    UpdateRestart,
}

pub(crate) struct Document {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) body: TextEdit,
    pub(crate) dirty: bool,
}

impl Document {
    pub(crate) fn new(id: impl Into<String>, title: impl Into<String>, body: &str) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            path: None,
            body: TextEdit::new(body),
            dirty: false,
        }
    }
}

pub(crate) struct Workspace {
    pub(crate) docs: Vec<Document>,
    pub(crate) next_doc_num: usize,
    pub(crate) main_doc: usize,
    pub(crate) secondary_doc: usize,
    pub(crate) prompt: UnsavedPrompt,
    pub(crate) quiet_mode: bool,
    pub(crate) status: String,
    pub(crate) last_deep_link: Option<String>,
    pub(crate) main_placement: Option<WindowPlacement>,
    pub(crate) secondary_placement: Option<WindowPlacement>,
    pub(crate) prefs: Arc<Mutex<Prefs>>,
    pub(crate) drafts_dir: PathBuf,
    pub(crate) updater: crate::update_demo::UpdateDemo,
    pub(crate) app_handle: Option<AppHandle<Workspace>>,
    pub(crate) main_window: Option<WindowHandle>,
    pub(crate) secondary_window: Option<WindowHandle>,
}

impl Workspace {
    pub(crate) fn new(
        prefs: Arc<Mutex<Prefs>>,
        main_placement: Option<WindowPlacement>,
        secondary_placement: Option<WindowPlacement>,
    ) -> Self {
        Self {
            docs: vec![
                Document::new(
                    "welcome",
                    "Migration checklist",
                    "Both windows read and mutate this Workspace directly without ipcMain or ipcRenderer.\n\nTry editing text, right-clicking a row in the list, or opening a deep link.",
                ),
                Document::new(
                    "ipc-notes",
                    "Single-process state",
                    "UI handlers mutate &mut Workspace on the UI thread.\nBackground tasks run on rune::task::spawn and push results back with AppHandle::update.",
                ),
                Document::new(
                    "packaging",
                    "Bundles & OS APIs",
                    "Window placement, menus, tray icons, file dialogs, and unsaved-close guards run from `cargo run`.\nNotifications on macOS and custom URL schemes need a platform bundle or registration.",
                ),
            ],
            next_doc_num: 4,
            main_doc: 0,
            secondary_doc: 1,
            prompt: UnsavedPrompt::None,
            quiet_mode: false,
            status: "Ready · two shared-state windows active".into(),
            last_deep_link: None,
            main_placement,
            secondary_placement,
            prefs,
            drafts_dir: std::env::temp_dir()
                .join(format!("rune-electron-port-drafts-{}", std::process::id())),
            updater: crate::update_demo::UpdateDemo::new(),
            app_handle: None,
            main_window: None,
            secondary_window: None,
        }
    }

    pub(crate) fn default_for_scene() -> Self {
        Self::new(Arc::new(Mutex::new(Prefs::memory())), None, None)
    }

    pub(crate) fn active_index(&self, slot: WindowSlot) -> usize {
        let idx = match slot {
            WindowSlot::Main => self.main_doc,
            WindowSlot::Secondary => self.secondary_doc,
        };
        idx.min(self.docs.len().saturating_sub(1))
    }

    pub(crate) fn set_active_index(&mut self, slot: WindowSlot, idx: usize) {
        let clamped = idx.min(self.docs.len().saturating_sub(1));
        match slot {
            WindowSlot::Main => self.main_doc = clamped,
            WindowSlot::Secondary => self.secondary_doc = clamped,
        }
    }

    pub(crate) fn active_doc(&self, slot: WindowSlot) -> &Document {
        &self.docs[self.active_index(slot)]
    }

    pub(crate) fn active_doc_mut(&mut self, slot: WindowSlot) -> &mut Document {
        let idx = self.active_index(slot);
        &mut self.docs[idx]
    }

    pub(crate) fn unsaved_count(&self) -> u32 {
        self.docs.iter().filter(|d| d.dirty).count() as u32
    }

    pub(crate) fn sync_window_chrome(&self, slot: WindowSlot, tx: &mut Tx) {
        let doc = self.active_doc(slot);
        tx.set_document_edited(doc.dirty);
        let dot = if doc.dirty { " •" } else { "" };
        tx.set_title(format!(
            "{}{dot} — {} (Electron Port)",
            doc.title,
            slot.label()
        ));
        self.sync_taskbar_badge();
    }

    pub(crate) fn sync_taskbar_badge(&self) {
        if let Some(handle) = &self.main_window {
            let count = self.unsaved_count();
            let desc = if count == 1 {
                "1 unsaved document".to_owned()
            } else {
                format!("{count} unsaved documents")
            };
            handle.set_taskbar(Taskbar::new().badge(count, desc));
        }
    }

    pub(crate) fn select_doc(&mut self, slot: WindowSlot, idx: usize, tx: &mut Tx) {
        if idx < self.docs.len() {
            self.set_active_index(slot, idx);
            self.status = format!("{}: opened \"{}\"", slot.label(), self.docs[idx].title);
            self.sync_window_chrome(slot, tx);
        }
    }

    pub(crate) fn new_doc(&mut self, slot: WindowSlot, tx: &mut Tx) {
        let n = self.next_doc_num;
        self.next_doc_num += 1;
        let id = format!("draft-{n}");
        let title = format!("Draft {n}");
        let mut doc = Document::new(id, title, "");
        doc.dirty = true;
        self.docs.push(doc);
        let idx = self.docs.len() - 1;
        self.set_active_index(slot, idx);
        self.status = format!("Created Draft {n} (unsaved)");
        self.sync_window_chrome(slot, tx);
    }

    pub(crate) fn duplicate_doc(&mut self, idx: usize, slot: WindowSlot, tx: &mut Tx) {
        let Some(src) = self.docs.get(idx) else {
            return;
        };
        let n = self.next_doc_num;
        self.next_doc_num += 1;
        let mut copy = Document::new(
            format!("{}-copy-{n}", src.id),
            format!("{} (Copy)", src.title),
            &src.body.text,
        );
        copy.dirty = true;
        self.docs.push(copy);
        let new_idx = self.docs.len() - 1;
        self.set_active_index(slot, new_idx);
        self.status = format!("Duplicated \"{}\"", self.docs[new_idx].title);
        self.sync_window_chrome(slot, tx);
    }

    pub(crate) fn delete_doc(&mut self, idx: usize, slot: WindowSlot, tx: &mut Tx) {
        if self.docs.len() <= 1 || idx >= self.docs.len() {
            return;
        }
        let removed = self.docs.remove(idx);
        self.main_doc = self.main_doc.min(self.docs.len() - 1);
        self.secondary_doc = self.secondary_doc.min(self.docs.len() - 1);
        self.status = format!("Deleted \"{}\"", removed.title);
        self.sync_window_chrome(slot, tx);
    }

    pub(crate) fn toggle_dirty(&mut self, idx: usize, slot: WindowSlot, tx: &mut Tx) {
        if let Some(doc) = self.docs.get_mut(idx) {
            doc.dirty = !doc.dirty;
            let state = if doc.dirty { "unsaved" } else { "saved" };
            self.status = format!("Marked \"{}\" {state}", doc.title);
            self.sync_window_chrome(slot, tx);
        }
    }

    pub(crate) fn mark_current_edited(&mut self, slot: WindowSlot, tx: &mut Tx) {
        let doc = self.active_doc_mut(slot);
        if !doc.dirty {
            doc.dirty = true;
            self.status = format!("Edited \"{}\"", doc.title);
            self.sync_window_chrome(slot, tx);
        }
    }

    fn dirty_write_plan(&self, indices: &[usize]) -> Vec<(usize, String, PathBuf, String, bool)> {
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
                Some((
                    idx,
                    doc.title.clone(),
                    path,
                    doc.body.text.clone(),
                    create_parent,
                ))
            })
            .collect()
    }

    pub(crate) fn save_active(&mut self, slot: WindowSlot, tx: &mut Tx) -> bool {
        let idx = self.active_index(slot);
        let plan = self.dirty_write_plan(&[idx]);
        if plan.is_empty() {
            let title = self.docs[idx].title.clone();
            self.status = format!("Saved \"{title}\"");
            self.sync_window_chrome(slot, tx);
            return true;
        }
        if let Some(handle) = self.app_handle.clone() {
            let title = self.docs[idx].title.clone();
            self.status = format!("Saving \"{title}\"…");
            if let Err(err) = rune::task::spawn("electron-port save doc", move || {
                let res = persist_doc_writes(plan);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| match res {
                    Ok(saved) => {
                        for (i, path) in saved {
                            if let Some(d) = s.docs.get_mut(i) {
                                d.path = Some(path);
                                d.dirty = false;
                            }
                        }
                        s.status = format!("Saved \"{title}\"");
                        s.sync_window_chrome(slot, tx);
                    }
                    Err((failed_title, write_err)) => {
                        s.status = format!("Save failed for \"{failed_title}\": {write_err}");
                    }
                });
            }) {
                self.status = format!("Save task failed: {err}");
                return false;
            }
            return true;
        }
        match persist_doc_writes(plan) {
            Ok(saved) => {
                for (i, path) in saved {
                    if let Some(d) = self.docs.get_mut(i) {
                        d.path = Some(path);
                        d.dirty = false;
                    }
                }
                let title = self.docs[idx].title.clone();
                self.status = format!("Saved \"{title}\"");
                self.sync_window_chrome(slot, tx);
                true
            }
            Err((failed_title, write_err)) => {
                self.status = format!("Save failed for \"{failed_title}\": {write_err}");
                false
            }
        }
    }

    pub(crate) fn save_active_and_close(&mut self, slot: WindowSlot, tx: &mut Tx) {
        let idx = self.active_index(slot);
        let plan = self.dirty_write_plan(&[idx]);
        if plan.is_empty() {
            self.prompt = UnsavedPrompt::None;
            tx.close_window();
            return;
        }
        if let Some(handle) = self.app_handle.clone() {
            let title = self.docs[idx].title.clone();
            self.status = format!("Saving \"{title}\" before closing…");
            if let Err(err) = rune::task::spawn("electron-port save-close", move || {
                let res = persist_doc_writes(plan);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| match res {
                    Ok(saved) => {
                        for (i, path) in saved {
                            if let Some(d) = s.docs.get_mut(i) {
                                d.path = Some(path);
                                d.dirty = false;
                            }
                        }
                        s.prompt = UnsavedPrompt::None;
                        s.status = format!("Saved \"{title}\"");
                        s.sync_window_chrome(slot, tx);
                        tx.close_window();
                    }
                    Err((failed_title, write_err)) => {
                        s.status = format!("Save failed for \"{failed_title}\": {write_err}");
                    }
                });
            }) {
                self.status = format!("Save task failed: {err}");
            }
            return;
        }
        if self.save_active(slot, tx) {
            self.prompt = UnsavedPrompt::None;
            tx.close_window();
        }
    }

    pub(crate) fn save_all(&mut self, tx: &mut Tx) -> Result<(), String> {
        let all: Vec<usize> = (0..self.docs.len()).collect();
        let plan = self.dirty_write_plan(&all);
        match persist_doc_writes(plan) {
            Ok(saved) => {
                for (i, path) in saved {
                    if let Some(d) = self.docs.get_mut(i) {
                        d.path = Some(path);
                        d.dirty = false;
                    }
                }
                self.prompt = UnsavedPrompt::None;
                self.status = "Saved all documents".into();
                self.sync_window_chrome(WindowSlot::from_key(tx.window_key()), tx);
                Ok(())
            }
            Err((failed_title, write_err)) => {
                let msg = format!("Save failed for \"{failed_title}\": {write_err}");
                self.status = msg.clone();
                Err(msg)
            }
        }
    }

    pub(crate) fn save_all_and_quit(&mut self, tx: &mut Tx) {
        let all: Vec<usize> = (0..self.docs.len()).collect();
        let plan = self.dirty_write_plan(&all);
        if plan.is_empty() {
            self.prompt = UnsavedPrompt::None;
            tx.quit();
            return;
        }
        if let Some(handle) = self.app_handle.clone() {
            self.status = "Saving documents before quitting…".into();
            if let Err(err) = rune::task::spawn("electron-port save-all-quit", move || {
                let res = persist_doc_writes(plan);
                handle.update(move |s: &mut Workspace, tx: &mut Tx| match res {
                    Ok(saved) => {
                        for (i, path) in saved {
                            if let Some(d) = s.docs.get_mut(i) {
                                d.path = Some(path);
                                d.dirty = false;
                            }
                        }
                        s.prompt = UnsavedPrompt::None;
                        s.status = "Saved all documents".into();
                        s.sync_window_chrome(WindowSlot::from_key(tx.window_key()), tx);
                        tx.quit();
                    }
                    Err((failed_title, write_err)) => {
                        s.prompt = UnsavedPrompt::None;
                        tx.cancel_quit();
                        s.updater.on_quit_cancelled();
                        s.status = format!(
                            "Save failed for \"{failed_title}\": {write_err} — quit cancelled"
                        );
                    }
                });
            }) {
                self.prompt = UnsavedPrompt::None;
                tx.cancel_quit();
                self.updater.on_quit_cancelled();
                self.status = format!("Save task failed: {err} — quit cancelled");
            }
            return;
        }
        match self.save_all(tx) {
            Ok(()) => tx.quit(),
            Err(err) => {
                self.prompt = UnsavedPrompt::None;
                tx.cancel_quit();
                self.updater.on_quit_cancelled();
                self.status = format!("{err} — quit cancelled");
            }
        }
    }

    pub(crate) fn discard_all(&mut self, tx: &mut Tx) {
        for doc in &mut self.docs {
            doc.dirty = false;
        }
        self.prompt = UnsavedPrompt::None;
        self.status = "Discarded unsaved changes".into();
        self.sync_window_chrome(WindowSlot::from_key(tx.window_key()), tx);
    }

    pub(crate) fn check_for_updates(&mut self) {
        self.status = self.updater.check_for_updates();
    }

    pub(crate) fn download_update(&mut self) {
        self.status = self.updater.download_update();
    }

    pub(crate) fn request_update_restart(&mut self, tx: &mut Tx) {
        self.status = self.updater.request_restart(tx);
    }

    pub(crate) fn cancel_prompt(&mut self, tx: &mut Tx) {
        let was_quit = matches!(
            self.prompt,
            UnsavedPrompt::Quit | UnsavedPrompt::UpdateRestart
        );
        self.prompt = UnsavedPrompt::None;
        if was_quit {
            tx.cancel_quit();
            self.updater.on_quit_cancelled();
            self.status = if let Some(ver) = self.updater.ready_version() {
                format!("Update restart cancelled — v{ver} still staged")
            } else {
                "Quit cancelled".into()
            };
        }
    }

    pub(crate) fn open_from_paths(&mut self, slot: WindowSlot, paths: Vec<PathBuf>, tx: &mut Tx) {
        if paths.is_empty() {
            return;
        }
        let mut last_idx = self.active_index(slot);
        let app_handle = self.app_handle.clone();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Untitled")
                .to_owned();
            let id = slug_from_name(&name, self.next_doc_num);
            self.next_doc_num += 1;
            let mut doc =
                Document::new(id.clone(), name.clone(), "Loading file off the UI thread…");
            doc.path = Some(path.clone());
            self.docs.push(doc);
            last_idx = self.docs.len() - 1;
            if let Some(handle) = app_handle.clone()
                && let Err(err) = rune::task::spawn("electron-port read file", move || {
                    let loaded = std::fs::read_to_string(&path);
                    handle.update(move |s: &mut Workspace, _: &mut Tx| {
                        if let Some(target) = s.docs.iter_mut().find(|d| d.id == id) {
                            match loaded {
                                Ok(contents) => {
                                    target.body.replace_text(contents);
                                    target.dirty = false;
                                    s.status = format!("Loaded \"{name}\"");
                                }
                                Err(read_err) => {
                                    target.body.replace_text(format!(
                                        "Could not read {}: {read_err}",
                                        path.display()
                                    ));
                                    s.status = format!("Could not read \"{name}\"");
                                }
                            }
                        }
                    });
                })
            {
                eprintln!("electron-port: file read task failed: {err}");
            }
        }
        self.set_active_index(slot, last_idx);
        self.status = format!("Opened {} in {}", self.docs[last_idx].title, slot.label());
        self.sync_window_chrome(slot, tx);
    }

    pub(crate) fn open_deep_link_state(&mut self, id: &str) -> WindowSlot {
        let existing = self.docs.iter().position(|d| d.id == id);
        let idx = match existing {
            Some(i) => i,
            None => {
                let title = title_from_slug(id);
                let body = ["Opened via deep link ", URL_SCHEME, "://open/", id, "."].concat();
                self.docs.push(Document::new(id, title, &body));
                self.docs.len() - 1
            }
        };
        let target = if self.secondary_doc == idx {
            WindowSlot::Secondary
        } else {
            self.main_doc = idx;
            WindowSlot::Main
        };
        self.last_deep_link = Some([URL_SCHEME, "://open/", id].concat());
        self.status = format!(
            "Deep link -> \"{}\" ({})",
            self.docs[idx].title,
            target.label()
        );
        target
    }

    pub(crate) fn open_deep_link(&mut self, url: &str, tx: &mut Tx) {
        if let Some(click) = rune_notify::click_from_url(url)
            && let Some(doc_id) = click.get("doc")
        {
            self.focus_document_from_notification(doc_id, click.activation_token(), tx);
            return;
        }
        let Some(id) = parse_deep_link(url) else {
            self.status = format!("Ignored unrecognized URL: {url}");
            return;
        };
        let target = self.open_deep_link_state(&id);
        self.sync_window_chrome(WindowSlot::from_key(tx.window_key()), tx);
        self.focus_slot(target, None, tx);
    }

    pub(crate) fn focus_document_from_notification(
        &mut self,
        doc_id: &str,
        token: Option<&str>,
        tx: &mut Tx,
    ) {
        let target = self.open_deep_link_state(doc_id);
        self.status = format!("Notification click -> {} ({})", doc_id, target.label());
        self.sync_window_chrome(WindowSlot::from_key(tx.window_key()), tx);
        self.focus_slot(target, token, tx);
    }

    pub(crate) fn focus_slot(&self, slot: WindowSlot, token: Option<&str>, tx: &mut Tx) {
        tx.focus_window(slot.key());
        match slot {
            WindowSlot::Main => {
                if let Some(handle) = &self.app_handle {
                    if let Some(tok) = token {
                        handle.activate(tok);
                    } else {
                        handle.open();
                    }
                }
            }
            WindowSlot::Secondary => {
                if let Some(handle) = &self.secondary_window {
                    if let Some(tok) = token {
                        handle.activate(tok);
                    } else {
                        handle.open();
                    }
                }
            }
        }
    }

    pub(crate) fn record_placement(&mut self, slot: WindowSlot, placement: WindowPlacement) {
        match slot {
            WindowSlot::Main => self.main_placement = Some(placement),
            WindowSlot::Secondary => self.secondary_placement = Some(placement),
        }
        let prefs = Arc::clone(&self.prefs);
        let key = slot.prefs_key();
        let encoded = encode_placement(placement);
        if let Err(err) = rune::task::spawn("electron-port save placement", move || {
            let mut guard = prefs.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_persistent()
                && let Err(save_err) = guard.set(key, &encoded)
            {
                eprintln!("electron-port: failed to persist placement: {save_err}");
            }
        }) {
            eprintln!("electron-port: spawn placement save failed: {err}");
        }
    }

    pub(crate) fn flush_placements_on_quit(&self) {
        let mut guard = self.prefs.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.is_persistent() {
            return;
        }
        if let Some(p) = self.main_placement
            && let Err(err) = guard.set(PLACEMENT_MAIN_KEY, &encode_placement(p))
        {
            eprintln!("electron-port: quit placement save (main): {err}");
        }
        if let Some(p) = self.secondary_placement
            && let Err(err) = guard.set(PLACEMENT_SECONDARY_KEY, &encode_placement(p))
        {
            eprintln!("electron-port: quit placement save (secondary): {err}");
        }
    }
}

fn persist_doc_writes(
    writes: Vec<(usize, String, PathBuf, String, bool)>,
) -> Result<Vec<(usize, PathBuf)>, (String, String)> {
    let mut saved = Vec::with_capacity(writes.len());
    for (idx, title, path, contents, create_parent) in writes {
        if create_parent && let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| (title.clone(), e.to_string()))?;
        }
        std::fs::write(&path, contents).map_err(|e| (title.clone(), e.to_string()))?;
        saved.push((idx, path));
    }
    Ok(saved)
}

/// Parses `electronport://open/<id>` into `<id>`, ignoring query strings and fragments.
pub(crate) fn parse_deep_link(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case(URL_SCHEME) {
        return None;
    }
    let path = rest.split(&['?', '#'][..]).next().unwrap_or(rest);
    let id = path.strip_prefix("open/")?.trim_matches('/');
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some(id.to_owned())
}

fn slug_from_name(name: &str, fallback_num: usize) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push(char::from(b.to_ascii_lowercase()));
        } else if matches!(b, b'-' | b'_' | b' ') && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        format!("doc-{fallback_num}")
    } else {
        out
    }
}

fn title_from_slug(slug: &str) -> String {
    let mut out = String::with_capacity(slug.len());
    for word in slug.split(['-', '_']).filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}
