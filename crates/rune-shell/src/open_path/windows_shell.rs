use std::sync::{OnceLock, mpsc};

use super::{
    OpenPathError, OpenWithReply, OpenWithRequest, PathAction, PathRequest, WINDOWS_OPEN_VERB,
    resolve_path, spawn_application, windows_shell_wide_from_units,
};

enum WindowsJob {
    Path(PathRequest),
    OpenWith(OpenWithRequest, Option<OpenWithReply>),
}

#[allow(unsafe_code)]
fn worker() -> Result<&'static mpsc::Sender<WindowsJob>, OpenPathError> {
    static WORKER: OnceLock<Result<mpsc::Sender<WindowsJob>, String>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<WindowsJob>();
            std::thread::Builder::new()
                .name("rune-open-path".into())
                .spawn(move || {
                    let _com = crate::platform::win32::win_com::ComGuard::enter_sta().ok();
                    while let Ok(job) = rx.recv() {
                        match job {
                            WindowsJob::Path(req) => {
                                let verb = req.action.verb();
                                let display = req.path.display().to_string();
                                if let Err(e) = run_windows(&req) {
                                    eprintln!("rune: {verb}({display}): {e}");
                                }
                            }
                            WindowsJob::OpenWith(req, on_done) => {
                                let app = req.application.display().to_string();
                                let res = spawn_application(&req);
                                if let Err(ref e) = res {
                                    eprintln!("rune: open_paths_with({app}): {e}");
                                }
                                if let Some(done) = on_done {
                                    done.send(res);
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
        .send(WindowsJob::Path(request))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

#[doc(hidden)] pub fn dispatch_open_with_native(
    request: OpenWithRequest,
    on_done: Option<OpenWithReply>,
) -> Result<(), OpenPathError> {
    worker()?
        .send(WindowsJob::OpenWith(request, on_done))
        .map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

#[doc(hidden)] pub fn build_shell_execute_info(wide_target: &[u16]) -> rune_win32::Win32::UI::Shell::SHELLEXECUTEINFOW {
    use rune_win32::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use rune_win32::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    debug_assert_eq!(wide_target.last(), Some(&0));
    // `SEE_MASK_NOASYNC` is required on the STA worker because it blocks on `rx.recv()` without
    // pumping a Win32 message loop (otherwise DDE launches can fail).
    SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: WINDOWS_OPEN_VERB.as_ptr(),
        lpFile: wide_target.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    }
}

#[allow(unsafe_code)]
fn run_windows(request: &PathRequest) -> Result<(), OpenPathError> {
    use std::os::windows::ffi::OsStrExt;
    use rune_core::com::HResult;
    use rune_win32::Win32::UI::Shell::{
        ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteExW,
    };

    let resolved = resolve_path(&request.path);
    let units: Vec<u16> = resolved.as_os_str().encode_wide().collect();
    let wide = windows_shell_wide_from_units(&units);
    match request.action {
        PathAction::Open => {
            let mut info = build_shell_execute_info(&wide);
            // SAFETY: `info` has exact `cbSize`, valid NUL-terminated UTF-16 `lpVerb` (static
            // `"open"`) and `lpFile` (`wide`, alive across this synchronous call), and
            // `SEE_MASK_FLAG_NO_UI` suppresses modal shell error dialogs on failure.
            if unsafe { ShellExecuteExW(&raw mut info) } != 0 {
                Ok(())
            } else {
                Err(OpenPathError::Failed(format!("ShellExecuteExW failed: {}", std::io::Error::last_os_error())))
            }
        }
        PathAction::Reveal => {
            // SAFETY: `wide` is NUL-terminated and outlives `ILCreateFromPathW`; non-null PIDL is
            // freed with `ILFree` right after `SHOpenFolderAndSelectItems`. Passing null/0 with a
            // full item PIDL opens its parent folder and selects the item.
            let pidl = unsafe { ILCreateFromPathW(wide.as_ptr()) };
            if pidl.is_null() {
                return Err(OpenPathError::Failed("path could not be resolved by the shell".into()));
            }
            // SAFETY: `pidl` is non-null from `ILCreateFromPathW` and remains valid until `ILFree` below.
            let hr = HResult(unsafe { SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0) });
            // SAFETY: `pidl` was allocated by `ILCreateFromPathW` above and is freed once here.
            unsafe { ILFree(pidl) };
            hr.ok().map_err(|e| OpenPathError::Failed(format!("SHOpenFolderAndSelectItems failed: {e}")))
        }
    }
}
