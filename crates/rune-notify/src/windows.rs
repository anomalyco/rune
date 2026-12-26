//! Toast notifications (`Windows.UI.Notifications`) for an app without a package: the process
//! takes its `AppUserModelID`, and `HKEY_CURRENT_USER\Software\Classes\AppUserModelId\<id>`
//! names it, so its toasts show the app's name and icon. A click raises the toast's `Activated`
//! event in the process that posted it, which hands it to `on_click`'s handler.
//!
//! With an activation scheme the toast is protocol-activated instead: a click opens
//! `<scheme>://notification/<id>?<user info>` through the shell, which starts the app (or, with
//! `rune::single_instance`, reaches the running one) with the link, whether or not the process
//! that posted it still runs. That is the documented way for an app without a package to be
//! started from its toasts without a COM activator. `click_from_url` reads the link back.

#![allow(unsafe_code)]

mod com;
mod payload;
mod toast;
mod vtbl;
mod winrt;

#[cfg(test)]
pub(super) use com::NotificationSetting;
#[cfg(test)]
pub(super) use payload::xml;
pub(super) use payload::{click_from_url, decode, xml_with_images};
#[cfg(test)]
pub(super) use toast::delivered_for_app;
pub(super) use toast::{delivered, post, remove, remove_group, set_click_retention};
#[cfg(test)]
pub(super) use vtbl::IToastNotification;
#[cfg(test)]
pub(super) use winrt::{
    create_toast_notification, load_xml, new_xml_document, on_toast_activated,
    remove_toast_activated, set_toast_group, set_toast_tag, toast_group, toast_tag,
};

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use rune_core::com::winrt::{RO_INIT_MULTITHREADED, RoGuard, ro_initialize};
use rune_core::com::{ComPtr, HResult};
use rune_core::win_reg::CURRENT_USER;
use rune_win32::Win32::Foundation::{ERROR_NOT_FOUND, HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use rune_win32::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
    CoUninitialize, REGCLS_MULTIPLEUSE,
};
use rune_win32::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use rune_win32::Win32::UI::Shell::{
    QUERY_USER_NOTIFICATION_STATE, QUNS_ACCEPTS_NOTIFICATIONS, SHQueryUserNotificationState,
    SetCurrentProcessExplicitAppUserModelID, ShellExecuteW,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow,
    GetWindowLongW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic,
    IsWindowVisible, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SetForegroundWindow, SetWindowPos, ShowWindow, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use rune_win32::core::{BOOL, PCWSTR, w};

use super::interruptions;
use super::windows_format::{self, ApartmentGuard, MtaDispatcher, MtaTask};
use super::{Click, Identity, Permission};
use com::{ActivatorFactory, NotificationSetting as Setting, NotificationUserInputData, parse_guid, pcwstr_to_string, wide_nul};
use vtbl::IToastNotifier;

const _: () = assert!(HResult::from_win32(ERROR_NOT_FOUND).0 == windows_format::HRESULT_ERROR_NOT_FOUND);
const _: () = assert!(RPC_E_CHANGED_MODE == windows_format::HRESULT_RPC_E_CHANGED_MODE);
const _: () = assert!(S_OK == windows_format::HRESULT_S_OK);
const _: () = assert!(S_FALSE == windows_format::HRESULT_S_FALSE);
const _: () = assert!(QUNS_ACCEPTS_NOTIFICATIONS == interruptions::QUNS_ACCEPTS_NOTIFICATIONS);

static APP_ID: Mutex<Option<String>> = Mutex::new(None);
/// `Identity::activation`'s scheme, lowercased.
static SCHEME: Mutex<Option<String>> = Mutex::new(None);

fn app_id() -> Option<String> {
    APP_ID.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) fn scheme() -> Option<String> {
    SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) fn registered() -> bool {
    app_id().is_some()
}

/// Ensures the calling thread belongs to a WinRT apartment for the current scope.
///
/// Joins the multithreaded apartment (`RO_INIT_MULTITHREADED`) so uninitialized worker threads do
/// not create an unpumped STA window, reuses any existing STA/other apartment when `RoInitialize`
/// returns `RPC_E_CHANGED_MODE` without uninitializing it on drop, and returns `None` on other
/// errors.
pub(super) fn enter_winrt_apartment() -> Option<ApartmentGuard<impl FnOnce() + 'static>> {
    let slot: Rc<Cell<Option<RoGuard>>> = Rc::new(Cell::new(None));
    let slot_uninit = Rc::clone(&slot);
    ApartmentGuard::enter(
        || match ro_initialize(RO_INIT_MULTITHREADED) {
            Ok(guard) => {
                slot.set(Some(guard));
                S_OK
            }
            Err(err) => err.code(),
        },
        move || {
            drop(slot_uninit.take());
        },
    )
}

static WINRT_MTA: MtaDispatcher = MtaDispatcher::new();
pub(super) const WINRT_MTA_THREAD_NAME: &str = "rune-toast-winrt";

/// Runs `f` synchronously on the dedicated persistent WinRT MTA worker thread so the caller's
/// thread (such as an STA/OLE UI thread) never enters or tears down a WinRT MTA apartment and
/// retained toast objects remain valid for the life of the process.
pub(super) fn run_in_winrt_mta<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    WINRT_MTA.run_sync(WINRT_MTA_THREAD_NAME, enter_winrt_apartment, f)
}

/// Enqueues `task` on the dedicated persistent WinRT MTA worker thread without blocking the
/// caller, returning `Err(task)` without dropping `task` if the worker is unavailable.
pub(super) fn try_run_in_winrt_mta_async(task: MtaTask) -> Result<(), MtaTask> {
    WINRT_MTA.try_run_async(WINRT_MTA_THREAD_NAME, enter_winrt_apartment, task)
}

/// Runs `task` synchronously on the dedicated persistent WinRT MTA worker thread, returning
/// `Err(task)` without dropping `task` if the worker is unavailable.
pub(super) fn try_run_in_winrt_mta_sync(task: MtaTask) -> Result<(), MtaTask> {
    WINRT_MTA.try_run_sync_unit(WINRT_MTA_THREAD_NAME, enter_winrt_apartment, task)
}

/// Invokes an async query callback exactly once: [`Self::deliver`] passes the query result,
/// and [`Drop`] passes the fallback value if the queued MTA task is dropped before delivery
/// (when the worker is unavailable, the channel disconnects, or the WinRT query panics).
pub(super) struct CallbackGuard<F: FnOnce(T), T>(Option<(F, T)>);

impl<F: FnOnce(T), T> CallbackGuard<F, T> {
    pub(super) fn new(cb: F, fallback: T) -> Self {
        Self(Some((cb, fallback)))
    }

    pub(super) fn deliver(mut self, value: T) {
        if let Some((cb, _fallback)) = self.0.take() {
            cb(value);
        }
    }
}

impl<F: FnOnce(T), T> Drop for CallbackGuard<F, T> {
    fn drop(&mut self) {
        if let Some((cb, fallback)) = self.0.take() {
            // Catch panics in the fallback callback so an unwind during a WinRT query panic
            // cannot trigger a double-panic process abort.
            crate::caught("a Windows notification query fallback", (), || cb(fallback));
        }
    }
}

pub(super) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let Some(app) = app_id() else {
        cb(Permission::Unavailable);
        return;
    };
    permission_for_app(app, cb);
}

pub(super) fn permission_for_app(app: String, cb: impl FnOnce(Permission) + Send + 'static) {
    let guard = CallbackGuard::new(cb, Permission::Unavailable);
    drop(try_run_in_winrt_mta_async(Box::new(move || {
        let perm = winrt::create_toast_notifier_with_id(&app)
            .map_or(Permission::Unavailable, |notifier| notifier_permission(&notifier));
        guard.deliver(perm);
    })));
}

fn notifier_permission(notifier: &ComPtr<IToastNotifier>) -> Permission {
    match winrt::notifier_setting(notifier) {
        Ok(setting) => permission_from_setting(setting),
        Err(err) => permission_from_setting_error(err),
    }
}

pub(super) fn permission_from_setting(setting: Setting) -> Permission {
    match setting {
        Setting::ENABLED => Permission::Allowed,
        Setting::DISABLED_FOR_APPLICATION
        | Setting::DISABLED_FOR_USER
        | Setting::DISABLED_BY_GROUP_POLICY
        | Setting::DISABLED_BY_MANIFEST => Permission::Denied,
        _ => Permission::Unavailable,
    }
}

pub(super) fn permission_from_setting_error(hr: HResult) -> Permission {
    windows_format::permission_from_setting_error_code(hr.0)
}

pub(super) fn register(identity: &Identity) -> Result<(), String> {
    check_id(&identity.id)?;
    let scheme = identity.scheme.as_deref().map(valid_scheme).transpose()?;
    let key = CURRENT_USER
        .create(&["Software\\Classes\\AppUserModelId\\", identity.id.as_str()].concat())
        .map_err(|e| format!("AppUserModelId key: {e}"))?;
    let name = windows_format::display_name(identity);
    windows_format::write_app_id_values(
        identity,
        |value_name, value| key.set_string(value_name, value),
        |value_name, e| format!("{value_name}: {e}"),
    )?;
    if let Some(scheme) = scheme.as_deref() {
        register_scheme(scheme, name)?;
    }
    adopt(identity)
}

/// Takes the identity in this process only: the `AppUserModelID` (set once per id, so a second
/// call with the same id leaves the taskbar alone) and the activation scheme.
pub(super) fn adopt(identity: &Identity) -> Result<(), String> {
    check_id(&identity.id)?;
    let scheme = identity.scheme.as_deref().map(valid_scheme).transpose()?;
    if app_id().as_deref() != Some(identity.id.as_str()) {
        let wide = wide_nul(&identity.id);
        // SAFETY: `wide` is NUL-terminated UTF-16 and outlives the call, which copies it.
        HResult(unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) })
            .ok()
            .map_err(|e| format!("SetCurrentProcessExplicitAppUserModelID: {e}"))?;
    }
    *SCHEME.lock().unwrap_or_else(|e| e.into_inner()) = scheme;
    *APP_ID.lock().unwrap_or_else(|e| e.into_inner()) = Some(identity.id.clone());
    Ok(())
}

fn check_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.contains('\\') {
        return Err(format!("not an app id: {id:?}"));
    }
    Ok(())
}

/// `scheme` lowercased, when it's a valid custom activation URL scheme.
pub(super) fn valid_scheme(scheme: &str) -> Result<String, String> {
    crate::protocol::valid_activation_scheme(scheme)
}

/// Points `scheme` at this executable for the user: what the shell runs when a toast's link opens.
fn register_scheme(scheme: &str, name: &str) -> Result<(), String> {
    let scheme = valid_scheme(scheme)?;
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let exe = exe.to_string_lossy();
    let classes = CURRENT_USER
        .create(&["Software\\Classes\\", scheme.as_str()].concat())
        .map_err(|e| scheme_err(&scheme, " key", &e))?;
    classes.set_string("", &["URL:", name].concat()).map_err(|e| scheme_err(&scheme, "", &e))?;
    classes.set_string("URL Protocol", "").map_err(|e| scheme_err(&scheme, " URL Protocol", &e))?;
    let set = |path: &str, value: String| {
        classes
            .create(path)
            .and_then(|k| k.set_string("", &value))
            .map_err(|e| scheme_err(&scheme, &["\\", path].concat(), &e))
    };
    set("DefaultIcon", ["\"", &*exe, "\",0"].concat())?;
    set("shell\\open\\command", ["\"", &*exe, "\" \"%1\""].concat())?;
    Ok(())
}

/// Formats a registry failure under `scheme`'s keys (`<scheme><what>: <e>`); outlined off the registration path.
#[cold]
#[inline(never)]
fn scheme_err(scheme: &str, what: &str, e: &dyn std::fmt::Display) -> String {
    format!("{scheme}{what}: {e}")
}

/// The toast activator the install registered for the app (`CustomActivator` under its
/// `AppUserModelId` key), read once, on the first toast.
fn activator() -> Option<String> {
    static FOUND: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FOUND
        .get_or_init(|| {
            let app = app_id()?;
            CURRENT_USER
                .open(&["Software\\Classes\\AppUserModelId\\", app.as_str()].concat())
                .ok()?
                .get_string("CustomActivator")
                .ok()
                .filter(|c| !c.is_empty())
        })
        .clone()
}

fn handle_activate(
    once: &Mutex<Option<Sender<Click>>>,
    args: PCWSTR,
    data: *const NotificationUserInputData,
    count: u32,
) {
    super::caught("a toast activation", (), || {
        // SAFETY: COM hands a NUL-terminated string and `count` key/value pairs, alive for the call.
        let (args, inputs) = unsafe {
            let args = pcwstr_to_string(args);
            let inputs: Vec<(String, String)> = if data.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(data, count as usize)
                    .iter()
                    .map(|d| {
                        (
                            [super::INPUT, pcwstr_to_string(d.key).as_str()].concat(),
                            pcwstr_to_string(d.value),
                        )
                    })
                    .collect()
            };
            (args, inputs)
        };
        let expected_scheme = scheme();
        let Some(click) =
            windows_format::parse_activation_args(&args, expected_scheme.as_deref(), inputs)
        else {
            return;
        };
        match once.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(tx) => {
                tx.send(click).ok();
            }
            None => super::deliver(click),
        }
    });
}

/// Registers the activator's class `clsid` on a thread of its own, in the multithreaded
/// apartment, so its calls arrive on COM's threads and nothing has to pump messages for them.
pub(super) fn serve(clsid: &str, once: Option<Sender<Click>>) -> Result<(), String> {
    let clsid = parse_guid(clsid).ok_or_else(|| format!("not a CLSID: {clsid}"))?;
    let (ready, done) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("rune-toast-activator".into())
        .spawn(move || {
            // SAFETY: this thread joins the multithreaded apartment and registers a class object it
            // keeps for the life of the process (or of the wait).
            let init_hr = HResult(unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) });
            let needs_uninit = if init_hr.is_ok() {
                true
            } else if init_hr == HResult::RPC_E_CHANGED_MODE {
                false
            } else {
                ready.send(Err(init_hr.to_string())).ok();
                return;
            };
            struct UninitGuard(bool, std::marker::PhantomData<*const ()>);
            impl Drop for UninitGuard {
                fn drop(&mut self) {
                    if self.0 {
                        // SAFETY: balances the successful `CoInitializeEx` on this same thread.
                        unsafe { CoUninitialize() };
                    }
                }
            }
            let _com = UninitGuard(needs_uninit, std::marker::PhantomData);
            let factory = ActivatorFactory::create(once, handle_activate);
            let clsid_sys = clsid.to_sys();
            let mut cookie = 0u32;
            // SAFETY: `clsid_sys`, `factory`, and `cookie` are valid for `CoRegisterClassObject`.
            let registered = HResult(unsafe {
                CoRegisterClassObject(
                    &clsid_sys,
                    factory.as_raw(),
                    CLSCTX_LOCAL_SERVER,
                    REGCLS_MULTIPLEUSE as u32,
                    &mut cookie,
                )
            })
            .ok();
            let ok = registered.is_ok();
            ready.send(registered.map_err(|e| e.to_string())).ok();
            if !ok {
                return;
            }
            // The registration lasts while this thread's apartment does: park it.
            loop {
                std::thread::park();
            }
        })
        .map_err(|e| e.to_string())?;
    done.recv().map_err(|e| e.to_string())?
}

pub(super) fn wait(clsid: &str, timeout: std::time::Duration) -> Option<Click> {
    let (to, from) = std::sync::mpsc::channel();
    serve(clsid, Some(to)).ok()?;
    from.recv_timeout(timeout).ok()
}

pub(super) fn open_settings() -> Result<(), super::OpenSettingsError> {
    let target = wide_nul(super::settings::WINDOWS_SETTINGS_URI);
    // SAFETY: `w!("open")` and `target` are live NUL-terminated UTF-16 strings for the call;
    // `hwnd` and optional parameters/directory are null.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            w!("open"),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    super::settings::windows_shell_execute_result(result as usize)
}

pub(super) fn interruptions_allowed() -> Option<bool> {
    let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
    // SAFETY: `state` is a valid, writable `QUERY_USER_NOTIFICATION_STATE` for the duration of
    // the synchronous `SHQueryUserNotificationState` call.
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    interruptions::from_windows_notification_state(hr, state)
}

pub(super) fn app_focused() -> bool {
    // SAFETY: plain reads of the foreground window and its owner.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(fg, &mut pid);
        pid == GetCurrentProcessId()
    }
}

struct WinForeground(HWND);

impl windows_format::ForegroundOps for WinForeground {
    fn restore_or_show(&mut self) {
        // SAFETY: `self.0` is a top-level window owned by this process; `SW_SHOW` preserves
        // maximized state while `SW_RESTORE` unminimizes an iconic window.
        unsafe {
            let _ = ShowWindow(self.0, if IsIconic(self.0) != 0 { SW_RESTORE } else { SW_SHOW });
        }
    }

    fn set_foreground(&mut self) -> bool {
        // SAFETY: `self.0` is a top-level window handle; Win32 validates it and returns nonzero
        // only when it succeeds.
        unsafe { SetForegroundWindow(self.0) != 0 }
    }

    fn bring_to_top(&mut self) {
        // SAFETY: `self.0` is a top-level window handle owned by this process.
        unsafe {
            let _ = BringWindowToTop(self.0);
        }
    }

    fn pulse_topmost(&mut self) {
        const FLAGS: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        // SAFETY: `self.0` is a top-level window handle; preserve `WS_EX_TOPMOST` if already pinned.
        unsafe {
            let was_topmost = GetWindowLongW(self.0, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
            let _ = SetWindowPos(self.0, HWND_TOPMOST, 0, 0, 0, 0, FLAGS);
            if !was_topmost {
                let _ = SetWindowPos(self.0, HWND_NOTOPMOST, 0, 0, 0, 0, FLAGS);
            }
        }
    }

    fn current_thread(&self) -> u32 {
        // SAFETY: plain read of the calling thread's Win32 identifier.
        unsafe { GetCurrentThreadId() }
    }

    fn owner_thread(&self) -> u32 {
        // SAFETY: `self.0` is a top-level window handle; null PID pointer is allowed.
        unsafe { GetWindowThreadProcessId(self.0, std::ptr::null_mut()) }
    }

    fn foreground_thread(&self) -> u32 {
        // SAFETY: plain read of the foreground window's owning thread (`0` if none).
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() { 0 } else { GetWindowThreadProcessId(fg, std::ptr::null_mut()) }
        }
    }

    fn attach_thread_input(&mut self, from: u32, to: u32, attach: bool) -> bool {
        // SAFETY: `from` and `to` are distinct nonzero thread IDs checked by `raise_window`.
        unsafe { AttachThreadInput(from, to, i32::from(attach)) != 0 }
    }
}

pub(super) fn bring_to_front() {
    let Some(hwnd) = main_window() else { return };
    let _ = windows_format::raise_window(&mut WinForeground(hwnd));
}

/// This process's frontmost visible, unowned app window (not a tool window).
fn main_window() -> Option<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the exposed address of `Option<HWND>` in `main_window`, alive for the walk.
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0;
            let owned = !GetWindow(hwnd, GW_OWNER).is_null();
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd) != 0 && !tool && !owned {
                std::ptr::with_exposed_provenance_mut::<Option<HWND>>(found as usize)
                    .write(Some(hwnd));
                return 0;
            }
            1
        }
    }
    let mut found: Option<HWND> = None;
    let addr = (&raw mut found).expose_provenance() as LPARAM;
    // SAFETY: the callback only writes `found`, which outlives the enumeration. EnumWindows walks
    // the top-level windows front to back, so the first match is the frontmost.
    let _ = unsafe { EnumWindows(Some(each), addr) };
    found
}
