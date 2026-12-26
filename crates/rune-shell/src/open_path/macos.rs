use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use super::{
    OpenPathError, OpenWithReply, OpenWithRequest, PathAction, PathRequest, macos_app_bundle_dir,
    resolve_path, spawn_application,
};

enum MacosJob {
    Path(PathRequest),
    OpenWith(OpenWithRequest, Option<OpenWithReply>),
    QuickLook(PathBuf),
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
                            MacosJob::OpenWith(req, on_done) => {
                                run_macos_open_with(req, on_done);
                            }
                            MacosJob::QuickLook(path) => {
                                let display = path.display().to_string();
                                if let Err(e) = super::quick_look_macos::run_macos(path) {
                                    eprintln!("rune: quick_look_path({display}): {e}");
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

#[doc(hidden)] pub fn dispatch_open_with_native(
    request: OpenWithRequest,
    on_done: Option<OpenWithReply>,
) -> Result<(), OpenPathError> {
    worker()?
        .send(MacosJob::OpenWith(request, on_done))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

#[doc(hidden)] pub fn dispatch_quick_look_native(path: PathBuf) -> Result<(), OpenPathError> {
    worker()?
        .send(MacosJob::QuickLook(path))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

#[doc(hidden)] pub fn build_macos_file_url(
    path: &str,
    is_dir: bool,
) -> Option<rune_objc::Retained<rune_objc::foundation::NSURL>> {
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
                let Some(url) = build_macos_file_url(&path_str, is_dir) else {
                    eprintln!("rune: open_path({path_str}): invalid file URL path");
                    return;
                };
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

fn finish_reply(slot: &Arc<Mutex<Option<OpenWithReply>>>, result: Result<(), OpenPathError>) {
    if let Some(reply) = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        reply.send(result);
    }
}

fn run_macos_open_with(request: OpenWithRequest, on_done: Option<OpenWithReply>) {
    if let Some(bundle_dir) = macos_app_bundle_dir(&request.application) {
        launch_macos_app_bundle(&bundle_dir, &request, on_done);
        return;
    }
    let app = request.application.display().to_string();
    let res = spawn_application(&request);
    if let Err(ref e) = res {
        eprintln!("rune: open_paths_with({app}): {e}");
    }
    if let Some(done) = on_done {
        done.send(res);
    }
}

fn prepare_macos_bundle_args(
    resolved_app: &Path,
    request: &OpenWithRequest,
) -> Result<(String, Vec<(String, bool)>, Vec<String>), OpenPathError> {
    let app_str = resolved_app
        .to_str()
        .ok_or_else(|| OpenPathError::Failed("application path is not valid UTF-8".into()))?
        .to_owned();
    let mut targets = Vec::with_capacity(request.paths.len());
    for path in &request.paths {
        let resolved = resolve_path(path);
        let is_dir = std::fs::metadata(&resolved).map(|m| m.is_dir()).unwrap_or(false);
        let path_str = resolved
            .to_str()
            .ok_or_else(|| OpenPathError::Failed("path is not valid UTF-8".into()))?
            .to_owned();
        targets.push((path_str, is_dir));
    }
    let mut args = Vec::with_capacity(request.args_before.len() + request.args_after.len());
    for arg in request.args_before.iter().chain(request.args_after.iter()) {
        let s = arg
            .to_str()
            .ok_or_else(|| OpenPathError::Failed("argument is not valid UTF-8".into()))?
            .to_owned();
        args.push(s);
    }
    Ok((app_str, targets, args))
}

#[allow(unsafe_code)]
fn launch_macos_app_bundle(
    resolved_app: &Path,
    request: &OpenWithRequest,
    on_done: Option<OpenWithReply>,
) {
    use rune_objc::app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use rune_objc::foundation::{NSArray, NSError, NSOperationQueue};
    use rune_objc::{AnyObject, NSString, RcBlock, autoreleasepool, lookup_class};

    let (app_str, targets, args) = match prepare_macos_bundle_args(resolved_app, request) {
        Ok(parts) => parts,
        Err(err) => {
            eprintln!("rune: open_paths_with({}): {err}", resolved_app.display());
            if let Some(done) = on_done {
                done.send(Err(err));
            }
            return;
        }
    };
    let reply_slot = Arc::new(Mutex::new(on_done));

    // Hop to the main queue before calling AppKit's `NSWorkspace`
    // (`openURLs:withApplicationAtURL:configuration:completionHandler:` requires the main thread
    // on recent macOS). `NSWorkspace` delivers `paths` as Apple-event URLs and applies
    // `configuration.arguments` only when launching a fresh instance.
    autoreleasepool(|| {
        let block = RcBlock::new(move || {
            autoreleasepool(|| {
                let Some(app_url) = build_macos_file_url(&app_str, true) else {
                    let msg = "application path is not a valid file URL".to_owned();
                    eprintln!("rune: open_paths_with({app_str}): {msg}");
                    finish_reply(&reply_slot, Err(OpenPathError::Failed(msg)));
                    return;
                };
                let mut file_urls = Vec::with_capacity(targets.len());
                for (path_str, is_dir) in &targets {
                    let Some(url) = build_macos_file_url(path_str, *is_dir) else {
                        let msg = "path is not a valid file URL".to_owned();
                        eprintln!("rune: open_paths_with({app_str}): {msg}");
                        finish_reply(&reply_slot, Err(OpenPathError::Failed(msg)));
                        return;
                    };
                    file_urls.push(url);
                }
                let ptrs: Vec<*const AnyObject> =
                    file_urls.iter().map(|u| u.as_objc_ptr().cast_const()).collect();
                // SAFETY: `file_urls` keeps every `NSURL` alive across `NSArray::from_ptrs`.
                let urls = unsafe { NSArray::from_ptrs(&ptrs) };
                let workspace = NSWorkspace::shared_workspace();
                if lookup_class(c"NSWorkspaceOpenConfiguration").is_some() {
                    let config = NSWorkspaceOpenConfiguration::configuration();
                    if !args.is_empty() {
                        let ns_args: Vec<NSString> =
                            args.iter().map(|s| NSString::from_str(s)).collect();
                        let arg_ptrs: Vec<*const AnyObject> =
                            ns_args.iter().map(NSString::as_objc_ptr).collect();
                        // SAFETY: `ns_args` keeps every `NSString` alive across `NSArray::from_ptrs`.
                        let arg_array = unsafe { NSArray::from_ptrs(&arg_ptrs) };
                        // SAFETY: `arg_array` holds only valid `NSString` elements.
                        unsafe { config.set_arguments(&arg_array) };
                    }
                    let label_app = app_str.clone();
                    let done_slot = Arc::clone(&reply_slot);
                    let done = RcBlock::new(
                        move |_app: *mut NSRunningApplication, error: *mut NSError| {
                            // SAFETY: AppKit passes null or a live `NSError` valid for the completion callback.
                            let result = if let Some(err) = unsafe { error.as_ref() } {
                                let msg = err.localized_description().to_string_utf8();
                                eprintln!("rune: open_paths_with({label_app}): {msg}");
                                Err(OpenPathError::Failed(msg))
                            } else {
                                Ok(())
                            };
                            finish_reply(&done_slot, result);
                        },
                    );
                    // SAFETY: `urls` holds only valid `NSURL` elements and `done` captures only
                    // `Clone + Send + 'static` values; AppKit copies `done` before invoking it.
                    unsafe {
                        workspace.open_urls_with_application(&urls, &app_url, &config, Some(&done));
                    }
                } else {
                    let msg = "NSWorkspaceOpenConfiguration unavailable";
                    eprintln!("rune: open_paths_with({app_str}): {msg}");
                    finish_reply(&reply_slot, Err(OpenPathError::Failed(msg.into())));
                }
            });
        });
        let main = NSOperationQueue::main_queue();
        // SAFETY: `block` captures only `Clone + Send + 'static` values and dispatches
        // `NSWorkspace`/`NSURL` calls onto `NSOperationQueue.mainQueue`.
        unsafe { main.add_operation_with_block(&block) };
    });
}
