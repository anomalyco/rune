use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};

use super::{
    OpenPathError, OpenWithRequest, PathAction, PathRequest, is_macos_app_bundle_extension,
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

pub(super) fn dispatch_native(request: PathRequest) -> Result<(), OpenPathError> {
    worker()?
        .send(MacosJob::Path(request))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

pub(super) fn dispatch_open_with_native(request: OpenWithRequest) -> Result<(), OpenPathError> {
    worker()?
        .send(MacosJob::OpenWith(request))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

pub(super) fn build_macos_file_url(path: &str, is_dir: bool) -> objc2::rc::Retained<objc2_foundation::NSURL> {
    use objc2_foundation::{NSString, NSURL};
    // `fileURLWithPath:isDirectory:` skips the synchronous `stat()` that `fileURLWithPath:` does.
    NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), is_dir)
}

#[allow(unsafe_code)]
fn run_macos(request: PathRequest) -> Result<(), OpenPathError> {
    use objc2::{rc::autoreleasepool, runtime::AnyClass};
    use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSError, NSOperationQueue};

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
    autoreleasepool(|_| {
        let block = block2::RcBlock::new(move || {
            autoreleasepool(|_| {
                let url = build_macos_file_url(&path_str, is_dir);
                let workspace = NSWorkspace::sharedWorkspace();
                match action {
                    PathAction::Open => {
                        if AnyClass::get(c"NSWorkspaceOpenConfiguration").is_some() {
                            let config = NSWorkspaceOpenConfiguration::configuration();
                            let label_path = path_str.clone();
                            let done = block2::RcBlock::new(move |_app: *mut NSRunningApplication, error: *mut NSError| {
                                // SAFETY: AppKit passes null or a live `NSError` valid for the completion callback.
                                if let Some(err) = unsafe { error.as_ref() } {
                                    eprintln!("rune: open_path({label_path}): {}", err.localizedDescription());
                                }
                            });
                            workspace.openURL_configuration_completionHandler(&url, &config, Some(&*done));
                            return;
                        }
                        if !workspace.openURL(&url) {
                            eprintln!("rune: open_path({path_str}): no app opened it");
                        }
                    }
                    PathAction::Reveal => {
                        let urls = NSArray::from_retained_slice(&[url]);
                        workspace.activateFileViewerSelectingURLs(&urls);
                    }
                }
            });
        });
        let main = NSOperationQueue::mainQueue();
        // SAFETY: `block` captures only `Send` values (`String`, `bool`, `PathAction`) and
        // dispatches `NSWorkspace`/`NSURL` calls onto `NSOperationQueue.mainQueue`.
        unsafe { main.addOperationWithBlock(&block) };
    });
    Ok(())
}

fn run_macos_open_with(request: OpenWithRequest) -> Result<(), OpenPathError> {
    if is_macos_app_bundle_extension(&request.application) {
        let resolved_app = resolve_path(&request.application);
        let meta = std::fs::metadata(&resolved_app)
            .map_err(|e| OpenPathError::Failed(e.to_string()))?;
        if meta.is_dir() {
            return launch_macos_app_bundle(&resolved_app, &request.paths);
        }
    }
    spawn_application(&request)
}

#[allow(unsafe_code)]
fn launch_macos_app_bundle(
    resolved_app: &Path,
    paths: &[PathBuf],
) -> Result<(), OpenPathError> {
    use objc2::{rc::autoreleasepool, runtime::AnyClass};
    use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSError, NSOperationQueue};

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
    autoreleasepool(|_| {
        let block = block2::RcBlock::new(move || {
            autoreleasepool(|_| {
                let app_url = build_macos_file_url(&app_str, true);
                let file_urls: Vec<_> = targets
                    .iter()
                    .map(|(path_str, is_dir)| build_macos_file_url(path_str, *is_dir))
                    .collect();
                let urls = NSArray::from_retained_slice(&file_urls);
                let workspace = NSWorkspace::sharedWorkspace();
                if AnyClass::get(c"NSWorkspaceOpenConfiguration").is_some() {
                    let config = NSWorkspaceOpenConfiguration::configuration();
                    let label_app = app_str.clone();
                    let done = block2::RcBlock::new(
                        move |_app: *mut NSRunningApplication, error: *mut NSError| {
                            // SAFETY: AppKit passes null or a live `NSError` valid for the completion callback.
                            if let Some(err) = unsafe { error.as_ref() } {
                                eprintln!(
                                    "rune: open_paths_with({label_app}): {}",
                                    err.localizedDescription(),
                                );
                            }
                        },
                    );
                    workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
                        &urls,
                        &app_url,
                        &config,
                        Some(&*done),
                    );
                } else {
                    eprintln!(
                        "rune: open_paths_with({app_str}): NSWorkspaceOpenConfiguration unavailable"
                    );
                }
            });
        });
        let main = NSOperationQueue::mainQueue();
        // SAFETY: `block` captures only `Send` values (`String`, `Vec<(String, bool)>`) and
        // dispatches `NSWorkspace`/`NSURL` calls onto `NSOperationQueue.mainQueue`.
        unsafe { main.addOperationWithBlock(&block) };
    });
    Ok(())
}
