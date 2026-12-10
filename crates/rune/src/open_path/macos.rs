use super::{OpenPathError, PathAction, PathRequest, resolve_path};

pub(super) fn dispatch_native(request: PathRequest) -> Result<(), OpenPathError> {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Result<mpsc::Sender<PathRequest>, String>> = OnceLock::new();
    let tx = WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<PathRequest>();
            std::thread::Builder::new()
                .name("rune-open-path".into())
                .spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let verb = req.action.verb();
                        let display = req.path.display().to_string();
                        if let Err(e) = run_macos(req) {
                            eprintln!("rune: {verb}({display}): {e}");
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .as_ref()
        .map_err(|e| OpenPathError::Failed(e.clone()))?;
    tx.send(request).map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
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
