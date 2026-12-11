//! Native macOS `NSOpenPanel` and `NSSavePanel` support.
//!
//! - When [`FileDialogOptions::allow_directories`] is enabled on an Open dialog, Rune configures
//!   AppKit's `NSOpenPanel` directly so `canChooseFiles` and `canChooseDirectories` are both `YES`
//!   simultaneously (which `rfd` does not expose).
//! - When a Save dialog supplies one or more extension/wildcard filters, Rune configures AppKit's
//!   `NSSavePanel` directly with a format `NSPopUpButton` accessory view so users can switch output
//!   formats live and Rune can return the chosen zero-based filter index.
//!
//! Pure configuration and response-mapping helpers live outside `#[cfg(target_os = "macos")]` so
//! unit tests compile and run on every platform.

use std::path::PathBuf;

use super::filter::extension_only_filter;
use super::{DialogAnswer, DialogOutcome, FileDialogKind, FileDialogOptions, SaveFileChoice};

/// Default label shown beside the macOS `NSSavePanel` format pop-up menu when
/// [`FileDialogOptions::filter_label`] is `None` or blank.
pub(super) const DEFAULT_SAVE_FILTER_LABEL: &str = "Format:";

/// Returns `Some(s)` when `opt` is non-blank and free of interior NUL characters.
pub(super) fn non_blank_label(opt: Option<&str>) -> Option<&str> {
    opt.filter(|s| !s.trim().is_empty() && !s.contains('\0'))
}

/// Returns `true` when macOS should present Rune's direct `NSOpenPanel` rather than `rfd`.
pub(super) fn uses_native_open_panel(kind: FileDialogKind, options: &FileDialogOptions) -> bool {
    let custom_text = non_blank_label(options.confirm_label.as_deref()).is_some()
        || non_blank_label(options.message.as_deref()).is_some();
    match kind {
        FileDialogKind::Open => options.allow_directories || custom_text,
        FileDialogKind::Folder => custom_text,
        FileDialogKind::Save => false,
    }
}

/// Returns `true` when macOS should present Rune's direct `NSSavePanel` rather than `rfd`.
pub(super) fn uses_native_save_panel(kind: FileDialogKind, options: &FileDialogOptions) -> bool {
    kind == FileDialogKind::Save
        && (!format_save_filters(&options.filters).is_empty()
            || non_blank_label(options.confirm_label.as_deref()).is_some()
            || non_blank_label(options.name_field_label.as_deref()).is_some()
            || non_blank_label(options.message.as_deref()).is_some())
}

/// Pure AppKit `NSOpenPanel` configuration derived from [`FileDialogKind`], multiplicity, and
/// [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OpenPanelConfig {
    pub(super) can_choose_files: bool,
    pub(super) can_choose_directories: bool,
    pub(super) can_create_directories: bool,
    pub(super) allows_multiple_selection: bool,
    pub(super) title: Option<String>,
    pub(super) directory: Option<PathBuf>,
    pub(super) file_name: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) message: Option<String>,
    pub(super) allowed_file_types: Option<Vec<String>>,
}

impl OpenPanelConfig {
    pub(super) fn from_options(
        kind: FileDialogKind,
        multiple: bool,
        options: &FileDialogOptions,
    ) -> Self {
        Self {
            can_choose_files: kind == FileDialogKind::Open,
            can_choose_directories: kind == FileDialogKind::Folder
                || (kind == FileDialogKind::Open && options.allow_directories),
            can_create_directories: kind == FileDialogKind::Folder,
            allows_multiple_selection: multiple && kind == FileDialogKind::Open,
            title: (!options.title.is_empty()).then(|| options.title.clone()),
            directory: options.directory.as_ref().filter(|p| !p.as_os_str().is_empty()).cloned(),
            file_name: if kind == FileDialogKind::Open {
                options.file_name.as_ref().filter(|s| !s.is_empty()).cloned()
            } else {
                None
            },
            prompt: non_blank_label(options.confirm_label.as_deref()).map(ToOwned::to_owned),
            message: non_blank_label(options.message.as_deref()).map(ToOwned::to_owned),
            allowed_file_types: collect_allowed_file_types(kind, &options.filters),
        }
    }
}

/// One selectable format entry in the macOS `NSSavePanel` accessory pop-up menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SaveFilterEntry {
    /// Original zero-based index in [`FileDialogOptions::filters`].
    pub(super) original_index: usize,
    /// Display title added to the `NSPopUpButton` menu.
    pub(super) label: String,
    /// Deduplicated extensions passed to `NSSavePanel::setAllowedFileTypes`, or `None` when the
    /// filter accepts any file extension (`*`).
    pub(super) allowed_file_types: Option<Vec<String>>,
}

/// Pure AppKit `NSSavePanel` configuration derived from [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavePanelConfig {
    pub(super) title: Option<String>,
    pub(super) directory: Option<PathBuf>,
    pub(super) file_name: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) name_field_label: Option<String>,
    pub(super) message: Option<String>,
    pub(super) filter_label: String,
    pub(super) filters: Vec<SaveFilterEntry>,
}

impl SavePanelConfig {
    pub(super) fn from_options(options: &FileDialogOptions) -> Self {
        Self {
            title: (!options.title.is_empty()).then(|| options.title.clone()),
            directory: options.directory.as_ref().filter(|p| !p.as_os_str().is_empty()).cloned(),
            file_name: options.file_name.as_ref().filter(|s| !s.is_empty()).cloned(),
            prompt: non_blank_label(options.confirm_label.as_deref()).map(ToOwned::to_owned),
            name_field_label: non_blank_label(options.name_field_label.as_deref())
                .map(ToOwned::to_owned),
            message: non_blank_label(options.message.as_deref()).map(ToOwned::to_owned),
            filter_label: non_blank_label(options.filter_label.as_deref())
                .unwrap_or(DEFAULT_SAVE_FILTER_LABEL)
                .to_owned(),
            filters: format_save_filters(&options.filters),
        }
    }
}

/// Converts [`FileDialogOptions::filters`] into selectable [`SaveFilterEntry`] items for macOS
/// `NSSavePanel`, skipping empty and MIME-only filters while preserving original zero-based
/// indices into `filters`.
pub(super) fn format_save_filters(filters: &[(String, Vec<String>)]) -> Vec<SaveFilterEntry> {
    filters
        .iter()
        .enumerate()
        .filter_map(|(original_index, (name, extensions))| {
            let parsed = extension_only_filter(extensions);
            if parsed.is_empty() {
                return None;
            }
            let mut has_wildcard = false;
            let mut deduped = Vec::new();
            let mut fallback_labels = Vec::new();
            for ext in parsed {
                if ext == "*" {
                    has_wildcard = true;
                    if name.is_empty() && !fallback_labels.iter().any(|l| l == "*") {
                        fallback_labels.push("*".to_owned());
                    }
                    continue;
                }
                if !deduped.contains(&ext) {
                    if name.is_empty() {
                        fallback_labels.push(format!("*.{ext}"));
                    }
                    deduped.push(ext);
                }
            }
            let label = if name.is_empty() {
                fallback_labels.join(", ")
            } else {
                name.clone()
            };
            let allowed_file_types = (!has_wildcard).then_some(deduped);
            Some(SaveFilterEntry {
                original_index,
                label,
                allowed_file_types,
            })
        })
        .collect()
}

/// Flattens `options.filters` into deduplicated file extensions for `NSOpenPanel`, returning
/// `None` (unrestricted) for folder dialogs, empty/MIME-only filter lists, or when any filter
/// contains a wildcard (`*`).
pub(super) fn collect_allowed_file_types(
    kind: FileDialogKind,
    filters: &[(String, Vec<String>)],
) -> Option<Vec<String>> {
    if kind != FileDialogKind::Open {
        return None;
    }
    let mut out = Vec::new();
    for (_, extensions) in filters {
        for ext in extension_only_filter(extensions) {
            if ext == "*" {
                return None;
            }
            if !out.contains(&ext) {
                out.push(ext);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Maps an `NSOpenPanel` completion outcome (`accepted == (response == NSModalResponseOK)`) and
/// its collected URLs into Rune's [`DialogOutcome`].
pub(super) fn outcome_from_response(
    accepted: bool,
    multiple: bool,
    paths: Vec<PathBuf>,
) -> DialogOutcome {
    if !accepted {
        return Ok(if multiple {
            DialogAnswer::Many(None)
        } else {
            DialogAnswer::Single(None)
        });
    }
    Ok(if multiple {
        DialogAnswer::Many(Some(paths))
    } else {
        DialogAnswer::Single(paths.into_iter().next())
    })
}

/// Maps an `NSSavePanel` completion outcome and the pop-up button's `indexOfSelectedItem` (`-1`
/// when nothing is selected) back to the original zero-based filter index in
/// [`FileDialogOptions::filters`].
pub(super) fn save_outcome_from_response(
    accepted: bool,
    path: Option<PathBuf>,
    selected_popup_index: isize,
    filters: &[SaveFilterEntry],
) -> DialogOutcome {
    if !accepted {
        return Ok(DialogAnswer::Saved(None));
    }
    let Some(path) = path else {
        return Ok(DialogAnswer::Saved(None));
    };
    let filter_index = usize::try_from(selected_popup_index)
        .ok()
        .and_then(|i| filters.get(i))
        .map(|entry| entry.original_index);
    Ok(DialogAnswer::Saved(Some(SaveFileChoice {
        path,
        filter_index,
    })))
}

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
#[allow(unsafe_code)]
pub(super) mod live {
    use std::cell::RefCell;
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use block2::RcBlock;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSLayoutAttribute, NSMenuItem, NSModalResponse, NSModalResponseOK,
        NSOpenPanel, NSPopUpButton, NSSavePanel, NSStackView, NSTextField,
        NSUserInterfaceLayoutOrientation, NSView, NSWindow,
    };
    use objc2_foundation::{
        NSArray, NSEdgeInsets, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL,
    };

    use super::{
        OpenPanelConfig, SaveFilterEntry, SavePanelConfig, outcome_from_response,
        save_outcome_from_response, uses_native_open_panel, uses_native_save_panel,
    };
    use crate::file_dialog::filter::extension_only_filter;
    use crate::file_dialog::{
        DialogAnswer, DialogOutcome, FileDialogError, FileDialogFilesResult, FileDialogKind,
        FileDialogOptions, FileDialogResult, SaveFileChoice, SaveFileDialogResult,
    };

    #[derive(Default)]
    struct DialogSlot {
        outcome: Option<DialogOutcome>,
        waker: Option<Waker>,
    }

    /// Future resolved when AppKit's `NSOpenPanel` or `NSSavePanel` completion handler runs.
    ///
    /// Holds only the shared `Arc<Mutex<DialogSlot>>` so it is `Send + Unpin` even though the
    /// AppKit panel itself lives strictly on the main thread.
    struct MacPanelFuture {
        slot: Arc<Mutex<DialogSlot>>,
    }

    impl Future for MacPanelFuture {
        type Output = DialogOutcome;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let mut slot = crate::sync::lock_unpoisoned(&self.slot);
            if let Some(outcome) = slot.outcome.take() {
                Poll::Ready(outcome)
            } else {
                slot.waker = Some(cx.waker().clone());
                Poll::Pending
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
    pub(super) struct SavePanelAccessory {
        pub(super) popup: Retained<NSPopUpButton>,
        #[cfg_attr(not(test), allow(dead_code))]
        pub(super) label: Retained<NSTextField>,
        #[cfg_attr(not(test), allow(dead_code))]
        pub(super) target: Retained<SaveFilterTarget>,
    }

    impl Drop for SavePanelAccessory {
        fn drop(&mut self) {
            // SAFETY: `SavePanelAccessory` is created and dropped on the main thread; clearing
            // target and action detaches the weak reference before `self.target` is released.
            unsafe {
                self.popup.setTarget(None);
                self.popup.setAction(None);
            }
        }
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

    /// Applies [`OpenPanelConfig`] to a freshly created AppKit [`NSOpenPanel`].
    pub(super) fn configure_panel(panel: &NSOpenPanel, config: &OpenPanelConfig) {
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
    }

    /// Applies [`SavePanelConfig`] to a freshly created AppKit [`NSSavePanel`] and attaches the
    /// format pop-up menu accessory view when `config.filters` is non-empty.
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
        let first = config.filters.first()?;

        let label = NSTextField::labelWithString(&NSString::from_str(&config.filter_label), mtm);
        label.sizeToFit();

        let zero_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
        let popup = NSPopUpButton::initWithFrame_pullsDown(mtm.alloc(), zero_rect, false);
        let empty = NSString::from_str("");
        // Insert items via `NSMenu::addItem` instead of `NSPopUpButton::addItemWithTitle` so
        // duplicate filter labels are preserved and item indices stay aligned with `filters`.
        if let Some(menu) = popup.menu() {
            for entry in &config.filters {
                let title = NSString::from_str(&entry.label);
                // SAFETY: main-thread `NSMenuItem` allocation with `None` action selector.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        None,
                        &empty,
                    )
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

        let state = SaveFilterState {
            panel: panel.retain(),
            filters: config.filters.clone(),
        };
        // SAFETY: `NSObject` initialization follows `set_ivars` on the main thread.
        let target: Retained<SaveFilterTarget> =
            unsafe { msg_send![super(mtm.alloc().set_ivars(state)), init] };
        // SAFETY: `popup` and `target` live on the main thread; `SaveFilterTarget` implements
        // `runeSaveFilterChanged:` and `SavePanelAccessory::drop` clears target and action.
        unsafe {
            popup.setTarget(Some(&target));
            popup.setAction(Some(sel!(runeSaveFilterChanged:)));
        }

        let label_view: &NSView = &label;
        let popup_view: &NSView = &popup;
        let views = NSArray::from_slice(&[label_view, popup_view]);
        let stack = NSStackView::stackViewWithViews(&views, mtm);
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        stack.setAlignment(NSLayoutAttribute::CenterY);
        stack.setSpacing(8.0);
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

        Some(SavePanelAccessory {
            popup,
            label,
            target,
        })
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
    ) {
        autoreleasepool(|_| {
            let _app = NSApplication::sharedApplication(mtm);
            let panel = NSOpenPanel::openPanel(mtm);
            configure_panel(&panel, &config);

            let multiple = config.allows_multiple_selection;
            let panel_cell = RefCell::new(Some(Retained::clone(&panel)));
            let handler = RcBlock::new(move |response: NSModalResponse| {
                let Some(panel) = panel_cell.borrow_mut().take() else {
                    return;
                };
                let accepted = response == NSModalResponseOK;
                let paths = if accepted {
                    collect_paths(&panel)
                } else {
                    Vec::new()
                };
                drop(panel);
                complete_slot(&slot, outcome_from_response(accepted, multiple, paths));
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
    ) {
        autoreleasepool(|_| {
            let _app = NSApplication::sharedApplication(mtm);
            let panel = NSSavePanel::savePanel(mtm);
            let accessory = configure_save_panel(mtm, &panel, &config);
            let state_cell = RefCell::new(Some((Retained::clone(&panel), accessory, config.filters)));
            let handler = RcBlock::new(move |response: NSModalResponse| {
                let Some((panel, accessory, filters)) = state_cell.borrow_mut().take() else {
                    return;
                };
                let accepted = response == NSModalResponseOK;
                let path = if accepted {
                    panel
                        .URL()
                        .and_then(|u| u.path())
                        .map(|p| PathBuf::from(p.to_string()))
                } else {
                    None
                };
                let selected = accessory
                    .as_ref()
                    .map_or(-1, |acc| acc.popup.indexOfSelectedItem());
                drop(accessory);
                drop(panel);
                complete_slot(
                    &slot,
                    save_outcome_from_response(accepted, path, selected, &filters),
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
        if let Some(mtm) = MainThreadMarker::new() {
            present_on_main(mtm, config, parent, Arc::clone(&slot));
        } else {
            drop(parent);
            let slot_clone = Arc::clone(&slot);
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    present_on_main(mtm, config, None, slot_clone);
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
        MacPanelFuture { slot }
    }

    fn start_save(
        options: FileDialogOptions,
        parent: Option<Retained<NSWindow>>,
    ) -> MacPanelFuture {
        let config = SavePanelConfig::from_options(&options);
        let slot = Arc::new(Mutex::new(DialogSlot::default()));
        if let Some(mtm) = MainThreadMarker::new() {
            present_save_on_main(mtm, config, parent, Arc::clone(&slot));
        } else {
            drop(parent);
            let slot_clone = Arc::clone(&slot);
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    present_save_on_main(mtm, config, None, slot_clone);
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
        MacPanelFuture { slot }
    }

    fn rfd_dialog(options: FileDialogOptions) -> rfd::AsyncFileDialog {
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

    pub(in super::super) async fn show(
        kind: FileDialogKind,
        options: FileDialogOptions,
    ) -> FileDialogResult {
        if uses_native_open_panel(kind, &options) {
            start(kind, false, options, None).await.map(DialogAnswer::into_single)
        } else if uses_native_save_panel(kind, &options) {
            start_save(options, None).await.map(DialogAnswer::into_single)
        } else {
            rfd_show(rfd_dialog(options), kind).await
        }
    }

    pub(in super::super) async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
        if uses_native_open_panel(FileDialogKind::Open, &options) {
            start(FileDialogKind::Open, true, options, None).await.map(DialogAnswer::into_many)
        } else {
            rfd_show_files(rfd_dialog(options)).await
        }
    }

    pub(in super::super) async fn show_save(options: FileDialogOptions) -> SaveFileDialogResult {
        if uses_native_save_panel(FileDialogKind::Save, &options) {
            start_save(options, None)
                .await
                .map(DialogAnswer::into_save_choice)
        } else {
            rfd_show(rfd_dialog(options), FileDialogKind::Save)
                .await
                .map(|opt| opt.map(|path| SaveFileChoice { path, filter_index: None }))
        }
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
            let files = rfd_show_files(rfd_dialog(options).set_parent(window));
            Box::pin(async move { files.await.map(DialogAnswer::Many) })
        } else if kind == FileDialogKind::Save {
            let file = rfd_show(rfd_dialog(options).set_parent(window), kind);
            Box::pin(async move {
                file.await.map(|opt| {
                    DialogAnswer::Saved(opt.map(|path| SaveFileChoice {
                        path,
                        filter_index: None,
                    }))
                })
            })
        } else {
            let file = rfd_show(rfd_dialog(options).set_parent(window), kind);
            Box::pin(async move { file.await.map(DialogAnswer::Single) })
        }
    }
}

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
pub(super) use live::{show, show_files, show_outcome, show_save};

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
