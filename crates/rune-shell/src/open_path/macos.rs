use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};

use super::{
    OpenPathError, OpenWithRequest, PathAction, PathRequest, macos_app_bundle_dir,
    resolve_path, spawn_application,
};

enum MacosJob {
    Path(PathRequest),
    OpenWith(OpenWithRequest),
}

fn worker() -> Result<&'static mpsc::Sender<MacosJob>, OpenPathError> {
    static WORKER: OnceLock<Result<mpsc::Sender<MacosJob>, String>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<MacosJob>();
            std::thread::Builder::new()
                .name("rune-open-path".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        match job {
                            MacosJob::Path(req) => {
                                let verb = req.action.verb();
                                let display = req.path.display().to_string();
                                if let Err(e) = run_macos(req) {
                                    eprintln!("rune: {verb}({display}): {e}");
                                }
                            }
                            MacosJob::OpenWith(req) => {
                                let app = req.application.display().to_string();
                                if let Err(e) = run_macos_open_with(req) {
                                    eprintln!("rune: open_paths_with({app}): {e}");
                                }
                            }
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .as_ref()
        .map_err(|e| OpenPathError::Failed(e.clone()))
}

#[doc(hidden)] pub fn dispatch_native(request: PathRequest) -> Result<(), OpenPathError> {
    worker()?
        .send(MacosJob::Path(request))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

#[doc(hidden)] pub fn dispatch_open_with_native(request: OpenWithRequest) -> Result<(), OpenPathError> {
    worker()?
        .send(MacosJob::OpenWith(request))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

#[doc(hidden)] pub fn build_macos_file_url(
    path: &str,
    is_dir: bool,
) -> rune_objc::Retained<rune_objc::foundation::NSURL> {
    use rune_objc::NSString;
    use rune_objc::foundation::NSURL;
    // `fileURLWithPath:isDirectory:` skips the synchronous `stat()` that `fileURLWithPath:` does.
    NSURL::file_url_with_path_is_directory(&NSString::from_str(path), is_dir)
}

#[allow(unsafe_code)]
fn run_macos(request: PathRequest) -> Result<(), OpenPathError> {
    use rune_objc::app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use rune_objc::foundation::{NSArray, NSError, NSOperationQueue};
    use rune_objc::{RcBlock, autoreleasepool, lookup_class};

    // Resolve and stat off the main thread so the UI thread never performs filesystem I/O.
    let resolved = resolve_path(&request.path);
    let meta = match request.action {
        PathAction::Open => std::fs::metadata(&resolved),
        PathAction::Reveal => std::fs::symlink_metadata(&resolved),
    }
    .map_err(|e| OpenPathError::Failed(e.to_string()))?;
    let is_dir = meta.is_dir();
    let path_str = resolved
        .to_str()
        .ok_or_else(|| OpenPathError::Failed("path is not valid UTF-8".into()))?
        .to_owned();
    let action = request.action;

    // Hop to the main queue before calling AppKit's `NSWorkspace` (`activateFileViewerSelectingURLs:`
    // and `openURL:configuration:completionHandler:` require the main thread on recent macOS).
    autoreleasepool(|| {
        let block = RcBlock::new(move || {
            autoreleasepool(|| {
                let url = build_macos_file_url(&path_str, is_dir);
                let workspace = NSWorkspace::shared_workspace();
                match action {
                    PathAction::Open => {
                        if lookup_class(c"NSWorkspaceOpenConfiguration").is_some() {
                            let config = NSWorkspaceOpenConfiguration::configuration();
                            let label_path = path_str.clone();
                            let done = RcBlock::new(
                                move |_app: *mut NSRunningApplication, error: *mut NSError| {
                                    // SAFETY: AppKit passes null or a live `NSError` valid for the completion callback.
                                    if let Some(err) = unsafe { error.as_ref() } {
                                        eprintln!(
                                            "rune: open_path({label_path}): {}",
                                            err.localized_description().to_string_utf8(),
                                        );
                                    }
                                },
                            );
                            // SAFETY: `done` captures only `String` (`Send + 'static`); AppKit
                            // copies the block before invoking it asynchronously.
                            unsafe { workspace.open_url_with_configuration(&url, &config, Some(&done)) };
                            return;
                        }
                        if !workspace.open_url(&url) {
                            eprintln!("rune: open_path({path_str}): no app opened it");
                        }
                    }
                    PathAction::Reveal => {
                        let ptrs = [url.as_objc_ptr().cast_const()];
                        // SAFETY: `url` is a live `NSURL` retained across `NSArray::from_ptrs`.
                        let urls = unsafe { NSArray::from_ptrs(&ptrs) };
                        // SAFETY: `urls` contains only the valid `NSURL` constructed above.
                        unsafe { workspace.activate_file_viewer_selecting_urls(&urls) };
                    }
                }
            });
        });
        let main = NSOperationQueue::main_queue();
        // SAFETY: `block` captures only `Send` values (`String`, `bool`, `PathAction`) and
        // dispatches `NSWorkspace`/`NSURL` calls onto `NSOperationQueue.mainQueue`.
        unsafe { main.add_operation_with_block(&block) };
    });
    Ok(())
}

fn run_macos_open_with(request: OpenWithRequest) -> Result<(), OpenPathError> {
    if let Some(bundle_dir) = macos_app_bundle_dir(&request.application) {
        return launch_macos_app_bundle(&bundle_dir, &request.paths);
    }
    spawn_application(&request)
}

#[allow(unsafe_code)]
fn launch_macos_app_bundle(
    resolved_app: &Path,
    paths: &[PathBuf],
) -> Result<(), OpenPathError> {
    use rune_objc::app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use rune_objc::foundation::{NSArray, NSError, NSOperationQueue};
    use rune_objc::{AnyObject, RcBlock, autoreleasepool, lookup_class};

    let app_str = resolved_app
        .to_str()
        .ok_or_else(|| OpenPathError::Failed("application path is not valid UTF-8".into()))?
        .to_owned();
    let mut targets = Vec::with_capacity(paths.len());
    for path in paths {
        let resolved = resolve_path(path);
        let is_dir = std::fs::metadata(&resolved).map(|m| m.is_dir()).unwrap_or(false);
        let path_str = resolved
            .to_str()
            .ok_or_else(|| OpenPathError::Failed("path is not valid UTF-8".into()))?
            .to_owned();
        targets.push((path_str, is_dir));
    }

    // Hop to the main queue before calling AppKit's `NSWorkspace`
    // (`openURLs:withApplicationAtURL:configuration:completionHandler:` requires the main thread
    // on recent macOS).
    autoreleasepool(|| {
        let block = RcBlock::new(move || {
            autoreleasepool(|| {
                let app_url = build_macos_file_url(&app_str, true);
                let file_urls: Vec<_> = targets
                    .iter()
                    .map(|(path_str, is_dir)| build_macos_file_url(path_str, *is_dir))
                    .collect();
                let ptrs: Vec<*const AnyObject> =
                    file_urls.iter().map(|u| u.as_objc_ptr().cast_const()).collect();
                // SAFETY: `file_urls` keeps every `NSURL` alive across `NSArray::from_ptrs`.
                let urls = unsafe { NSArray::from_ptrs(&ptrs) };
                let workspace = NSWorkspace::shared_workspace();
                if lookup_class(c"NSWorkspaceOpenConfiguration").is_some() {
                    let config = NSWorkspaceOpenConfiguration::configuration();
                    let label_app = app_str.clone();
                    let done = RcBlock::new(
                        move |_app: *mut NSRunningApplication, error: *mut NSError| {
                            // SAFETY: AppKit passes null or a live `NSError` valid for the completion callback.
                            if let Some(err) = unsafe { error.as_ref() } {
                                eprintln!(
                                    "rune: open_paths_with({label_app}): {}",
                                    err.localized_description().to_string_utf8(),
                                );
                            }
                        },
                    );
                    // SAFETY: `urls` holds only valid `NSURL` elements and `done` captures only
                    // `String` (`Send + 'static`); AppKit copies `done` before invoking it.
                    unsafe {
                        workspace.open_urls_with_application(&urls, &app_url, &config, Some(&done));
                    }
                } else {
                    eprintln!(
                        "rune: open_paths_with({app_str}): NSWorkspaceOpenConfiguration unavailable"
                    );
                }
            });
        });
        let main = NSOperationQueue::main_queue();
        // SAFETY: `block` captures only `Send` values (`String`, `Vec<(String, bool)>`) and
        // dispatches `NSWorkspace`/`NSURL` calls onto `NSOperationQueue.mainQueue`.
        unsafe { main.add_operation_with_block(&block) };
    });
    Ok(())
}
