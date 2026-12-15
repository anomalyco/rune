//! Live AppKit `NSOpenPanel` / `NSSavePanel` presentation and `rfd` bridge for macOS.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSButton, NSControlStateValueOff, NSControlStateValueOn, NSLayoutAttribute,
    NSMenuItem, NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel,
    NSPopUpButton, NSSavePanel, NSStackView, NSTextField, NSUserInterfaceLayoutOrientation,
    NSView, NSWindow,
};
use objc2_foundation::{
    NSArray, NSEdgeInsets, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL,
};

use super::{
    OpenPanelConfig, PanelResponse, SaveFilterEntry, SavePanelConfig, outcome_from_panel_response,
    sanitize_rfd_options, save_outcome_from_panel_response, uses_native_open_panel,
    uses_native_save_panel,
};
use crate::file_dialog::filter::extension_only_filter;
use crate::file_dialog::{
    DialogAnswer, DialogOutcome, FileDialogCheckbox, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogResult, SaveFileChoice,
    SaveFileDialogResult, default_checked_ids,
};

static NEXT_PANEL_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Active AppKit panels registered on the main thread so dropping a [`MacPanelFuture`]
    /// mid-dialog (for example when an overlay explicitly hides or closes) dismisses the panel
    /// via `NSSavePanel::cancel(None)` without storing a `!Send` AppKit handle inside the future.
    static ACTIVE_PANELS: RefCell<HashMap<u64, Retained<NSSavePanel>>> = RefCell::new(HashMap::new());
}

fn register_active_panel(id: u64, panel: Retained<NSSavePanel>) {
    ACTIVE_PANELS.with(|panels| {
        panels.borrow_mut().insert(id, panel);
    });
}

fn take_active_panel(id: u64) -> Option<Retained<NSSavePanel>> {
    ACTIVE_PANELS.with(|panels| panels.borrow_mut().remove(&id))
}

fn cancel_panel_on_main(id: u64) {
    if let Some(panel) = take_active_panel(id) {
        // SAFETY: `cancel:` is a standard `NSSavePanel` action on the main thread that dismisses
        // an open standalone panel or sheet with `NSModalResponseCancel`.
        unsafe { panel.cancel(None) };
    }
}

#[derive(Default)]
struct DialogSlot {
    outcome: Option<DialogOutcome>,
    waker: Option<Waker>,
    cancelled: bool,
}

/// Future resolved when AppKit's `NSOpenPanel` or `NSSavePanel` completion handler runs.
///
/// Holds only the shared `Arc<Mutex<DialogSlot>>` and a monotonic panel token so it is
/// `Send + Unpin` even though the AppKit panel itself lives strictly on the main thread.
/// Dropping the future before completion cancels the active panel on the main thread.
struct MacPanelFuture {
    slot: Arc<Mutex<DialogSlot>>,
    cancel_id: Option<u64>,
}

impl Future for MacPanelFuture {
    type Output = DialogOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut slot = crate::sync::lock_unpoisoned(&this.slot);
        if let Some(outcome) = slot.outcome.take() {
            this.cancel_id = None;
            Poll::Ready(outcome)
        } else {
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl Drop for MacPanelFuture {
    fn drop(&mut self) {
        let Some(id) = self.cancel_id.take() else {
            return;
        };
        let still_pending = {
            let mut guard = crate::sync::lock_unpoisoned(&self.slot);
            guard.cancelled = true;
            guard.outcome.is_none()
        };
        if !still_pending {
            return;
        }
        if MainThreadMarker::new().is_some() {
            cancel_panel_on_main(id);
        } else {
            crate::platform::main_queue::on_main(move || {
                if MainThreadMarker::new().is_some() {
                    cancel_panel_on_main(id);
                }
            });
        }
    }
}

fn complete_slot(slot: &Arc<Mutex<DialogSlot>>, outcome: DialogOutcome) {
    let waker = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        if guard.outcome.is_some() {
            return;
        }
        guard.outcome = Some(outcome);
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

pub(super) struct SaveFilterState {
    panel: Retained<NSSavePanel>,
    filters: Vec<SaveFilterEntry>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneSavePanelFilterTarget"]
    #[ivars = SaveFilterState]
    pub(super) struct SaveFilterTarget;

    impl SaveFilterTarget {
        #[unsafe(method(runeSaveFilterChanged:))]
        fn filter_changed(&self, sender: &NSPopUpButton) {
            let idx = sender.indexOfSelectedItem();
            if let Some(entry) = usize::try_from(idx)
                .ok()
                .and_then(|i| self.ivars().filters.get(i))
            {
                apply_save_filter(&self.ivars().panel, entry);
            }
        }
    }
);

#[cfg(test)]
impl SaveFilterTarget {
    pub(super) fn invoke_filter_changed(&self, sender: &NSPopUpButton) {
        // SAFETY: `runeSaveFilterChanged:` is registered on `SaveFilterTarget` above with a
        // single `&NSPopUpButton` argument and `()` return value on the main thread.
        unsafe {
            let _: () = msg_send![self, runeSaveFilterChanged: sender];
        }
    }
}

/// Owns the format pop-up menu's ObjC target for the lifetime of an `NSSavePanel`, clearing
/// `NSControl`'s weak target/action on drop so no dangling pointer can remain.
pub(super) struct SaveFilterAccessory {
    pub(super) popup: Retained<NSPopUpButton>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) label: Retained<NSTextField>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) target: Retained<SaveFilterTarget>,
}

impl Drop for SaveFilterAccessory {
    fn drop(&mut self) {
        // SAFETY: `SaveFilterAccessory` is created and dropped on the main thread; clearing
        // target and action detaches the weak reference before `self.target` is released.
        unsafe {
            self.popup.setTarget(None);
            self.popup.setAction(None);
        }
    }
}

/// Owns the optional format pop-up accessory and checkbox buttons for an `NSSavePanel`.
pub(super) struct SavePanelAccessory {
    pub(super) filter: Option<SaveFilterAccessory>,
    pub(super) checkboxes: Vec<(String, Retained<NSButton>)>,
}

fn build_checkbox_buttons(
    mtm: MainThreadMarker,
    checkboxes: &[FileDialogCheckbox],
) -> Vec<(String, Retained<NSButton>)> {
    checkboxes
        .iter()
        .map(|cb| {
            let title = NSString::from_str(&cb.label);
            // SAFETY: main-thread AppKit checkbox creation with no target/action.
            let button = unsafe {
                NSButton::checkboxWithTitle_target_action(&title, None, None, mtm)
            };
            button.setState(if cb.checked {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            button.sizeToFit();
            (cb.id.clone(), button)
        })
        .collect()
}

fn attach_vertical_accessory(mtm: MainThreadMarker, panel: &NSSavePanel, rows: &[&NSView]) {
    let views = NSArray::from_slice(rows);
    let stack = NSStackView::stackViewWithViews(&views, mtm);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    stack.setAlignment(NSLayoutAttribute::Leading);
    stack.setSpacing(6.0);
    stack.setEdgeInsets(NSEdgeInsets {
        top: 8.0,
        left: 16.0,
        bottom: 8.0,
        right: 16.0,
    });
    let size = stack.fittingSize();
    stack.setFrameSize(size);
    let stack_view: &NSView = &stack;
    panel.setAccessoryView(Some(stack_view));
}

pub(super) fn collect_checked_ids(checkboxes: &[(String, Retained<NSButton>)]) -> Vec<String> {
    checkboxes
        .iter()
        .filter_map(|(id, button)| (button.state() == NSControlStateValueOn).then(|| id.clone()))
        .collect()
}

fn apply_save_filter(panel: &NSSavePanel, entry: &SaveFilterEntry) {
    if let Some(exts) = &entry.allowed_file_types {
        panel.setAllowsOtherFileTypes(false);
        let ns_exts: Vec<Retained<NSString>> =
            exts.iter().map(|ext| NSString::from_str(ext)).collect();
        let array = NSArray::from_retained_slice(&ns_exts);
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&array));
    } else {
        #[allow(deprecated)]
        panel.setAllowedFileTypes(None);
        panel.setAllowsOtherFileTypes(true);
    }
}

fn apply_common_panel_fields(
    panel: &NSSavePanel,
    title: Option<&str>,
    directory: Option<&Path>,
    file_name: Option<&str>,
    prompt: Option<&str>,
    message: Option<&str>,
) {
    if let Some(title) = title {
        panel.setTitle(Some(&NSString::from_str(title)));
    }
    if let Some(dir_str) = directory.and_then(|d| d.to_str()) {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(dir_str), true);
        panel.setDirectoryURL(Some(&url));
    }
    if let Some(file_name) = file_name {
        panel.setNameFieldStringValue(&NSString::from_str(file_name));
    }
    if let Some(prompt) = prompt {
        panel.setPrompt(Some(&NSString::from_str(prompt)));
    }
    if let Some(message) = message {
        panel.setMessage(Some(&NSString::from_str(message)));
    }
}

/// Applies [`OpenPanelConfig`] to a freshly created AppKit [`NSOpenPanel`] and attaches checkbox
/// buttons in an `NSStackView` accessory view when `config.checkboxes` is non-empty.
pub(super) fn configure_panel(
    mtm: MainThreadMarker,
    panel: &NSOpenPanel,
    config: &OpenPanelConfig,
) -> Vec<(String, Retained<NSButton>)> {
    panel.setCanChooseFiles(config.can_choose_files);
    panel.setCanChooseDirectories(config.can_choose_directories);
    if config.can_create_directories {
        panel.setCanCreateDirectories(true);
    }
    panel.setAllowsMultipleSelection(config.allows_multiple_selection);
    apply_common_panel_fields(
        panel,
        config.title.as_deref(),
        config.directory.as_deref(),
        config.file_name.as_deref(),
        config.prompt.as_deref(),
        config.message.as_deref(),
    );
    if let Some(exts) = &config.allowed_file_types {
        let ns_exts: Vec<Retained<NSString>> =
            exts.iter().map(|ext| NSString::from_str(ext)).collect();
        let array = NSArray::from_retained_slice(&ns_exts);
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&array));
    }
    let checkboxes = build_checkbox_buttons(mtm, &config.checkboxes);
    if !checkboxes.is_empty() {
        let rows: Vec<&NSView> = checkboxes.iter().map(|(_, b)| -> &NSView { b }).collect();
        attach_vertical_accessory(mtm, panel, &rows);
    }
    checkboxes
}

fn build_save_filter_row(
    mtm: MainThreadMarker,
    panel: &NSSavePanel,
    config: &SavePanelConfig,
) -> Option<(SaveFilterAccessory, Retained<NSStackView>)> {
    let first = config.filters.first()?;
    let label = NSTextField::labelWithString(&NSString::from_str(&config.filter_label), mtm);
    label.sizeToFit();
    let zero_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    let popup = NSPopUpButton::initWithFrame_pullsDown(mtm.alloc(), zero_rect, false);
    let empty = NSString::from_str("");
    if let Some(menu) = popup.menu() {
        for entry in &config.filters {
            let title = NSString::from_str(&entry.label);
            // SAFETY: main-thread `NSMenuItem` allocation with `None` action selector.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &title, None, &empty)
            };
            menu.addItem(&item);
        }
    } else {
        for entry in &config.filters {
            popup.addItemWithTitle(&NSString::from_str(&entry.label));
        }
    }
    popup.selectItemAtIndex(0);
    popup.sizeToFit();
    apply_save_filter(panel, first);
    let state = SaveFilterState { panel: panel.retain(), filters: config.filters.clone() };
    // SAFETY: `NSObject` initialization follows `set_ivars` on the main thread.
    let target: Retained<SaveFilterTarget> =
        unsafe { msg_send![super(mtm.alloc().set_ivars(state)), init] };
    // SAFETY: `popup` and `target` live on the main thread; `SaveFilterTarget` implements
    // `runeSaveFilterChanged:` and `SaveFilterAccessory::drop` clears target and action.
    unsafe {
        popup.setTarget(Some(&target));
        popup.setAction(Some(sel!(runeSaveFilterChanged:)));
    }
    let label_view: &NSView = &label;
    let popup_view: &NSView = &popup;
    let views = NSArray::from_slice(&[label_view, popup_view]);
    let row = NSStackView::stackViewWithViews(&views, mtm);
    row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    row.setAlignment(NSLayoutAttribute::CenterY);
    row.setSpacing(8.0);
    Some((SaveFilterAccessory { popup, label, target }, row))
}

/// Applies [`SavePanelConfig`] to a freshly created AppKit [`NSSavePanel`] and attaches the
/// format pop-up menu and/or checkbox buttons in an `NSStackView` accessory view.
pub(super) fn configure_save_panel(
    mtm: MainThreadMarker,
    panel: &NSSavePanel,
    config: &SavePanelConfig,
) -> Option<SavePanelAccessory> {
    panel.setCanCreateDirectories(true);
    apply_common_panel_fields(
        panel,
        config.title.as_deref(),
        config.directory.as_deref(),
        config.file_name.as_deref(),
        config.prompt.as_deref(),
        config.message.as_deref(),
    );
    if let Some(name_field_label) = &config.name_field_label {
        panel.setNameFieldLabel(Some(&NSString::from_str(name_field_label)));
    }
    let filter_pair = build_save_filter_row(mtm, panel, config);
    let checkboxes = build_checkbox_buttons(mtm, &config.checkboxes);
    if filter_pair.is_none() && checkboxes.is_empty() {
        return None;
    }
    let filter = match (filter_pair, checkboxes.is_empty()) {
        (Some((acc, row)), true) => {
            row.setEdgeInsets(NSEdgeInsets { top: 8.0, left: 16.0, bottom: 8.0, right: 16.0 });
            let size = row.fittingSize();
            row.setFrameSize(size);
            let row_view: &NSView = &row;
            panel.setAccessoryView(Some(row_view));
            Some(acc)
        }
        (Some((acc, row)), false) => {
            let mut rows: Vec<&NSView> = Vec::with_capacity(checkboxes.len() + 1);
            let row_view: &NSView = &row;
            rows.push(row_view);
            for (_, button) in &checkboxes {
                let btn_view: &NSView = button;
                rows.push(btn_view);
            }
            attach_vertical_accessory(mtm, panel, &rows);
            Some(acc)
        }
        (None, false) => {
            let rows: Vec<&NSView> = checkboxes.iter().map(|(_, b)| -> &NSView { b }).collect();
            attach_vertical_accessory(mtm, panel, &rows);
            None
        }
        (None, true) => unreachable!(),
    };
    Some(SavePanelAccessory { filter, checkboxes })
}

fn collect_paths(panel: &NSOpenPanel) -> Vec<PathBuf> {
    let urls = panel.URLs();
    let mut paths = Vec::with_capacity(urls.count());
    for url in urls.iter() {
        if let Some(path) = url.path() {
            paths.push(PathBuf::from(path.to_string()));
        }
    }
    paths
}

fn present_on_main(
    mtm: MainThreadMarker,
    config: OpenPanelConfig,
    parent: Option<Retained<NSWindow>>,
    slot: Arc<Mutex<DialogSlot>>,
    cancel_id: u64,
) {
    if crate::sync::lock_unpoisoned(&slot).cancelled {
        return;
    }
    autoreleasepool(|_| {
        let _app = NSApplication::sharedApplication(mtm);
        let panel = NSOpenPanel::openPanel(mtm);
        let checkboxes = configure_panel(mtm, &panel, &config);
        register_active_panel(cancel_id, Retained::into_super(Retained::clone(&panel)));

        let multiple = config.allows_multiple_selection;
        let panel_cell = RefCell::new(Some((Retained::clone(&panel), checkboxes)));
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let _ = take_active_panel(cancel_id);
            let Some((panel, checkboxes)) = panel_cell.borrow_mut().take() else {
                return;
            };
            let modal = PanelResponse::from_raw(response, NSModalResponseOK, NSModalResponseCancel);
            let (paths, checked) = if modal == PanelResponse::Ok {
                (collect_paths(&panel), collect_checked_ids(&checkboxes))
            } else {
                (Vec::new(), Vec::new())
            };
            drop(checkboxes);
            drop(panel);
            complete_slot(&slot, outcome_from_panel_response(modal, multiple, paths, checked));
        });

        if let Some(window) = parent {
            panel.beginSheetModalForWindow_completionHandler(&window, &handler);
        } else {
            panel.beginWithCompletionHandler(&handler);
        }
    });
}

fn present_save_on_main(
    mtm: MainThreadMarker,
    config: SavePanelConfig,
    parent: Option<Retained<NSWindow>>,
    slot: Arc<Mutex<DialogSlot>>,
    cancel_id: u64,
) {
    if crate::sync::lock_unpoisoned(&slot).cancelled {
        return;
    }
    autoreleasepool(|_| {
        let _app = NSApplication::sharedApplication(mtm);
        let panel = NSSavePanel::savePanel(mtm);
        let accessory = configure_save_panel(mtm, &panel, &config);
        register_active_panel(cancel_id, Retained::clone(&panel));
        let state_cell = RefCell::new(Some((Retained::clone(&panel), accessory, config.filters)));
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let _ = take_active_panel(cancel_id);
            let Some((panel, accessory, filters)) = state_cell.borrow_mut().take() else {
                return;
            };
            let modal = PanelResponse::from_raw(response, NSModalResponseOK, NSModalResponseCancel);
            let path = if modal == PanelResponse::Ok {
                panel
                    .URL()
                    .and_then(|u| u.path())
                    .map(|p| PathBuf::from(p.to_string()))
            } else {
                None
            };
            let selected = accessory
                .as_ref()
                .and_then(|acc| acc.filter.as_ref())
                .map_or(-1, |f| f.popup.indexOfSelectedItem());
            let checked = if modal == PanelResponse::Ok {
                accessory
                    .as_ref()
                    .map(|acc| collect_checked_ids(&acc.checkboxes))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            drop(accessory);
            drop(panel);
            complete_slot(
                &slot,
                save_outcome_from_panel_response(modal, path, selected, &filters, checked),
            );
        });

        if let Some(window) = parent {
            panel.beginSheetModalForWindow_completionHandler(&window, &handler);
        } else {
            panel.beginWithCompletionHandler(&handler);
        }
    });
}

fn start(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    parent: Option<Retained<NSWindow>>,
) -> MacPanelFuture {
    let config = OpenPanelConfig::from_options(kind, multiple, &options);
    let slot = Arc::new(Mutex::new(DialogSlot::default()));
    let cancel_id = NEXT_PANEL_ID.fetch_add(1, Ordering::Relaxed);
    if let Some(mtm) = MainThreadMarker::new() {
        present_on_main(mtm, config, parent, Arc::clone(&slot), cancel_id);
    } else {
        drop(parent);
        let slot_clone = Arc::clone(&slot);
        crate::platform::main_queue::on_main(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                present_on_main(mtm, config, None, slot_clone, cancel_id);
            } else {
                complete_slot(
                    &slot_clone,
                    Err(FileDialogError(
                        "macOS file dialogs require the main thread".into(),
                    )),
                );
            }
        });
    }
    MacPanelFuture {
        slot,
        cancel_id: Some(cancel_id),
    }
}

fn start_save(
    options: FileDialogOptions,
    parent: Option<Retained<NSWindow>>,
) -> MacPanelFuture {
    let config = SavePanelConfig::from_options(&options);
    let slot = Arc::new(Mutex::new(DialogSlot::default()));
    let cancel_id = NEXT_PANEL_ID.fetch_add(1, Ordering::Relaxed);
    if let Some(mtm) = MainThreadMarker::new() {
        present_save_on_main(mtm, config, parent, Arc::clone(&slot), cancel_id);
    } else {
        drop(parent);
        let slot_clone = Arc::clone(&slot);
        crate::platform::main_queue::on_main(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                present_save_on_main(mtm, config, None, slot_clone, cancel_id);
            } else {
                complete_slot(
                    &slot_clone,
                    Err(FileDialogError(
                        "macOS file dialogs require the main thread".into(),
                    )),
                );
            }
        });
    }
    MacPanelFuture {
        slot,
        cancel_id: Some(cancel_id),
    }
}

fn rfd_dialog(kind: FileDialogKind, options: FileDialogOptions) -> rfd::AsyncFileDialog {
    let options = sanitize_rfd_options(kind, options);
    let mut dialog = rfd::AsyncFileDialog::new().set_title(options.title);
    if let Some(directory) = options.directory {
        dialog = dialog.set_directory(directory);
    }
    if let Some(file_name) = options.file_name {
        dialog = dialog.set_file_name(file_name);
    }
    for (name, extensions) in options.filters {
        let exts = extension_only_filter(&extensions);
        if !exts.is_empty() {
            dialog = dialog.add_filter(name, &exts);
        }
    }
    dialog
}

/// Calling this starts the dialog (a sheet when parented); awaiting reads it.
fn rfd_show(
    dialog: rfd::AsyncFileDialog,
    kind: FileDialogKind,
) -> impl Future<Output = FileDialogResult> {
    let file: Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>> = match kind {
        FileDialogKind::Open => Box::pin(dialog.pick_file()),
        FileDialogKind::Save => Box::pin(dialog.save_file()),
        FileDialogKind::Folder => Box::pin(dialog.pick_folder()),
    };
    async move { Ok(file.await.map(|file| file.path().to_path_buf())) }
}

/// Calling this starts the multi-file Open dialog (a sheet when parented); awaiting reads it.
fn rfd_show_files(dialog: rfd::AsyncFileDialog) -> impl Future<Output = FileDialogFilesResult> {
    let files = dialog.pick_files();
    async move {
        Ok(files
            .await
            .map(|list| list.into_iter().map(|file| file.path().to_path_buf()).collect()))
    }
}

/// Calling this starts the multi-folder Open dialog (a sheet when parented); awaiting reads it.
fn rfd_show_folders(dialog: rfd::AsyncFileDialog) -> impl Future<Output = FileDialogFilesResult> {
    let folders = dialog.pick_folders();
    async move {
        Ok(folders
            .await
            .map(|list| list.into_iter().map(|folder| folder.path().to_path_buf()).collect()))
    }
}

pub(in super::super) async fn show(
    kind: FileDialogKind,
    options: FileDialogOptions,
) -> FileDialogResult {
    if uses_native_open_panel(kind, &options) {
        start(kind, false, options, None).await.map(DialogAnswer::into_single)
    } else if uses_native_save_panel(kind, &options) {
        start_save(options, None).await.map(DialogAnswer::into_single)
    } else {
        rfd_show(rfd_dialog(kind, options), kind).await
    }
}

pub(in super::super) async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
    if uses_native_open_panel(FileDialogKind::Open, &options) {
        start(FileDialogKind::Open, true, options, None).await.map(DialogAnswer::into_many)
    } else {
        rfd_show_files(rfd_dialog(FileDialogKind::Open, options)).await
    }
}

pub(in super::super) async fn show_folders(options: FileDialogOptions) -> FileDialogFilesResult {
    if uses_native_open_panel(FileDialogKind::Folder, &options) {
        start(FileDialogKind::Folder, true, options, None).await.map(DialogAnswer::into_many)
    } else {
        rfd_show_folders(rfd_dialog(FileDialogKind::Folder, options)).await
    }
}

pub(in super::super) async fn show_save(options: FileDialogOptions) -> SaveFileDialogResult {
    if uses_native_save_panel(FileDialogKind::Save, &options) {
        start_save(options, None)
            .await
            .map(DialogAnswer::into_save_choice)
    } else {
        rfd_show(rfd_dialog(FileDialogKind::Save, options), FileDialogKind::Save)
            .await
            .map(|opt| opt.map(|path| SaveFileChoice { path, filter_index: None }))
    }
}

pub(in super::super) async fn show_choice(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> FileDialogChoiceResult {
    let defaults = default_checked_ids(&options.checkboxes);
    let multiple = multiple && kind != FileDialogKind::Save;
    let outcome = if kind == FileDialogKind::Save {
        if uses_native_save_panel(kind, &options) {
            start_save(options, None).await
        } else {
            rfd_show(rfd_dialog(kind, options), kind).await.map(|opt| {
                DialogAnswer::Saved(opt.map(|path| SaveFileChoice { path, filter_index: None }))
            })
        }
    } else if uses_native_open_panel(kind, &options) {
        start(kind, multiple, options, None).await
    } else if multiple && kind == FileDialogKind::Open {
        rfd_show_files(rfd_dialog(FileDialogKind::Open, options))
            .await
            .map(DialogAnswer::Many)
    } else if multiple && kind == FileDialogKind::Folder {
        rfd_show_folders(rfd_dialog(FileDialogKind::Folder, options))
            .await
            .map(DialogAnswer::Many)
    } else {
        rfd_show(rfd_dialog(kind, options), kind)
            .await
            .map(DialogAnswer::Single)
    };
    outcome.map(|ans| ans.into_choice(multiple, &defaults))
}

pub(in super::super) fn show_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    window: &winit::window::Window,
) -> Pin<Box<dyn Future<Output = DialogOutcome>>> {
    if uses_native_open_panel(kind, &options) {
        let parent = crate::platform::macos::ns_window(window);
        Box::pin(start(kind, multiple, options, parent))
    } else if uses_native_save_panel(kind, &options) {
        let parent = crate::platform::macos::ns_window(window);
        Box::pin(start_save(options, parent))
    } else if multiple && kind == FileDialogKind::Open {
        let files = rfd_show_files(rfd_dialog(FileDialogKind::Open, options).set_parent(window));
        Box::pin(async move { files.await.map(DialogAnswer::Many) })
    } else if multiple && kind == FileDialogKind::Folder {
        let folders = rfd_show_folders(rfd_dialog(FileDialogKind::Folder, options).set_parent(window));
        Box::pin(async move { folders.await.map(DialogAnswer::Many) })
    } else if kind == FileDialogKind::Save {
        let file = rfd_show(rfd_dialog(kind, options).set_parent(window), kind);
        Box::pin(async move {
            file.await.map(|opt| {
                DialogAnswer::Saved(opt.map(|path| SaveFileChoice {
                    path,
                    filter_index: None,
                }))
            })
        })
    } else {
        let file = rfd_show(rfd_dialog(kind, options).set_parent(window), kind);
        Box::pin(async move { file.await.map(DialogAnswer::Single) })
    }
}

/// Presents a standalone macOS `NSOpenPanel` or `NSSavePanel` directly via
/// `beginWithCompletionHandler:` with `parent: None` so floating overlays never attach a sheet
/// to or reveal the app's main window.
pub(in super::super) fn show_standalone_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> Pin<Box<dyn Future<Output = DialogOutcome>>> {
    match kind {
        FileDialogKind::Save => Box::pin(start_save(options, None)),
        FileDialogKind::Open | FileDialogKind::Folder => {
            Box::pin(start(kind, multiple, options, None))
        }
    }
}

#[cfg(test)]
pub(super) fn active_panel_count_for_test() -> usize {
    ACTIVE_PANELS.with(|panels| panels.borrow().len())
}

#[cfg(test)]
pub(super) fn drop_cancels_registered_panel_for_test(panel: Retained<NSSavePanel>) {
    let slot = Arc::new(Mutex::new(DialogSlot::default()));
    let cancel_id = NEXT_PANEL_ID.fetch_add(1, Ordering::Relaxed);
    register_active_panel(cancel_id, panel);
    assert!(ACTIVE_PANELS.with(|panels| panels.borrow().contains_key(&cancel_id)));
    let future = MacPanelFuture {
        slot: Arc::clone(&slot),
        cancel_id: Some(cancel_id),
    };
    drop(future);
    assert!(!ACTIVE_PANELS.with(|panels| panels.borrow().contains_key(&cancel_id)));
    assert!(crate::sync::lock_unpoisoned(&slot).cancelled);
}
