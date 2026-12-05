//! Native macOS `NSOpenPanel` support for mixed file-and-folder selection.
//!
//! When [`FileDialogOptions::allow_directories`] is enabled on an Open dialog, Rune configures
//! AppKit's `NSOpenPanel` directly so `canChooseFiles` and `canChooseDirectories` are both `YES`
//! simultaneously (which `rfd` does not expose). Pure configuration and response-mapping helpers
//! live outside `#[cfg(target_os = "macos")]` so unit tests compile and run on every platform.

use std::path::PathBuf;

use super::filter::extension_only_filter;
use super::{DialogAnswer, DialogOutcome, FileDialogKind, FileDialogOptions};

/// Returns `true` when macOS should present Rune's direct `NSOpenPanel` rather than `rfd`.
pub(super) fn uses_native_open_panel(kind: FileDialogKind, options: &FileDialogOptions) -> bool {
    kind == FileDialogKind::Open && options.allow_directories
}

/// Pure AppKit `NSOpenPanel` configuration derived from [`FileDialogKind`], multiplicity, and
/// [`FileDialogOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OpenPanelConfig {
    pub(super) can_choose_files: bool,
    pub(super) can_choose_directories: bool,
    pub(super) allows_multiple_selection: bool,
    pub(super) title: Option<String>,
    pub(super) directory: Option<PathBuf>,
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
            allows_multiple_selection: multiple && kind == FileDialogKind::Open,
            title: (!options.title.is_empty()).then(|| options.title.clone()),
            directory: options
                .directory
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
                .cloned(),
            allowed_file_types: collect_allowed_file_types(kind, &options.filters),
        }
    }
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

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
pub(super) mod live {
    use std::cell::RefCell;
    use std::future::Future;
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2_app_kit::{
        NSApplication, NSModalResponse, NSModalResponseOK, NSOpenPanel, NSWindow,
    };
    use objc2_foundation::{NSArray, NSString, NSURL};

    use super::{OpenPanelConfig, outcome_from_response, uses_native_open_panel};
    use crate::file_dialog::filter::extension_only_filter;
    use crate::file_dialog::{
        DialogAnswer, DialogOutcome, FileDialogError, FileDialogFilesResult, FileDialogKind,
        FileDialogOptions, FileDialogResult,
    };

    #[derive(Default)]
    struct DialogSlot {
        outcome: Option<DialogOutcome>,
        waker: Option<Waker>,
    }

    /// Future resolved when AppKit's `NSOpenPanel` completion handler runs.
    ///
    /// Holds only the shared `Arc<Mutex<DialogSlot>>` so it is `Send + Unpin` even though the
    /// `NSOpenPanel` itself lives strictly on the main thread.
    struct MacOpenPanelFuture {
        slot: Arc<Mutex<DialogSlot>>,
    }

    impl Future for MacOpenPanelFuture {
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

    /// Applies [`OpenPanelConfig`] to a freshly created AppKit [`NSOpenPanel`].
    pub(super) fn configure_panel(panel: &NSOpenPanel, config: &OpenPanelConfig) {
        panel.setCanChooseFiles(config.can_choose_files);
        panel.setCanChooseDirectories(config.can_choose_directories);
        panel.setAllowsMultipleSelection(config.allows_multiple_selection);

        if let Some(title) = &config.title {
            panel.setTitle(Some(&NSString::from_str(title)));
        }
        if let Some(directory) = &config.directory
            && let Some(dir_str) = directory.to_str()
        {
            let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(dir_str), true);
            panel.setDirectoryURL(Some(&url));
        }
        if let Some(exts) = &config.allowed_file_types {
            let ns_exts: Vec<Retained<NSString>> =
                exts.iter().map(|ext| NSString::from_str(ext)).collect();
            let array = NSArray::from_retained_slice(&ns_exts);
            #[allow(deprecated)]
            panel.setAllowedFileTypes(Some(&array));
        }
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

    fn start(
        multiple: bool,
        options: FileDialogOptions,
        parent: Option<Retained<NSWindow>>,
    ) -> MacOpenPanelFuture {
        let config = OpenPanelConfig::from_options(FileDialogKind::Open, multiple, &options);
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
        MacOpenPanelFuture { slot }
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
            start(false, options, None).await.map(DialogAnswer::into_single)
        } else {
            rfd_show(rfd_dialog(options), kind).await
        }
    }

    pub(in super::super) async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
        if uses_native_open_panel(FileDialogKind::Open, &options) {
            start(true, options, None).await.map(DialogAnswer::into_many)
        } else {
            rfd_show_files(rfd_dialog(options)).await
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
            Box::pin(start(multiple, options, parent))
        } else if multiple && kind == FileDialogKind::Open {
            let files = rfd_show_files(rfd_dialog(options).set_parent(window));
            Box::pin(async move { files.await.map(DialogAnswer::Many) })
        } else {
            let file = rfd_show(rfd_dialog(options).set_parent(window), kind);
            Box::pin(async move { file.await.map(DialogAnswer::Single) })
        }
    }
}

#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
pub(super) use live::{show, show_files, show_outcome};

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;