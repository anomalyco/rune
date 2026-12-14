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

mod payload;
mod toast;

#[cfg(test)]
pub(super) use payload::xml;
pub(super) use payload::{click_from_url, decode, xml_with_images};
#[cfg(test)]
pub(super) use toast::delivered_for_app;
pub(super) use toast::{delivered, post, remove, remove_group, set_click_retention};

use std::sync::Mutex;

use windows::UI::Notifications::{NotificationSetting, ToastNotificationManager, ToastNotifier};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Notifications::{INotificationActivationCallback, INotificationActivationCallback_Impl, NOTIFICATION_USER_INPUT_DATA};
use windows::Win32::UI::Shell::{SetCurrentProcessExplicitAppUserModelID, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HRESULT, HSTRING, Interface, PCWSTR, Ref};

use super::windows_format::{self, ApartmentGuard, MtaDispatcher, MtaTask};
use super::{Click, Identity, Permission};

const _: () = assert!(HRESULT::from_win32(ERROR_NOT_FOUND.0).0 == windows_format::HRESULT_ERROR_NOT_FOUND);
const _: () = assert!(RPC_E_CHANGED_MODE.0 == windows_format::HRESULT_RPC_E_CHANGED_MODE);
const _: () = assert!(S_OK.0 == windows_format::HRESULT_S_OK);
const _: () = assert!(S_FALSE.0 == windows_format::HRESULT_S_FALSE);

static APP_ID: Mutex<Option<String>> = Mutex::new(None);
/// `Identity::activation`'s scheme, lowercased.
static SCHEME: Mutex<Option<String>> = Mutex::new(None);
/// The user-info key a button's arguments carry the notification's id under.
const ID: &str = windows_format::ARG_ID;

fn app_id() -> Option<String> {
    APP_ID.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) fn registered() -> bool {
    app_id().is_some()
}

fn uninit_winrt_apartment() {
    // SAFETY: invoked only by `ApartmentGuard::drop` when `RoInitialize` succeeded (`S_OK` or
    // `S_FALSE`) on this same thread (`ApartmentGuard` is `!Send`), after local WinRT handles drop.
    unsafe { RoUninitialize() };
}

/// Ensures the calling thread belongs to a WinRT apartment for the current scope.
///
/// Joins the multithreaded apartment (`RO_INIT_MULTITHREADED`) so uninitialized worker threads do
/// not create an unpumped STA window, reuses any existing STA/other apartment when `RoInitialize`
/// returns `RPC_E_CHANGED_MODE` without uninitializing it on drop, and returns `None` on other
/// errors.
pub(super) fn enter_winrt_apartment() -> Option<ApartmentGuard<fn()>> {
    ApartmentGuard::<fn()>::enter(
        || {
            // SAFETY: initializes WinRT MTA on the calling thread (or increments its reference
            // count if already MTA); paired with `RoUninitialize` only when `Ok(())` (`S_OK` or
            // `S_FALSE`) is returned.
            match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => S_OK.0,
                Err(err) => err.code().0,
            }
        },
        uninit_winrt_apartment,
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
    let _ = try_run_in_winrt_mta_async(Box::new(move || {
        let perm = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(&app))
            .map_or(Permission::Unavailable, |notifier| notifier_permission(&notifier));
        guard.deliver(perm);
    }));
}

fn notifier_permission(notifier: &ToastNotifier) -> Permission {
    match notifier.Setting() {
        Ok(setting) => permission_from_setting(setting),
        Err(err) => permission_from_setting_error(err.code()),
    }
}

pub(super) fn permission_from_setting(setting: NotificationSetting) -> Permission {
    match setting {
        NotificationSetting::Enabled => Permission::Allowed,
        NotificationSetting::DisabledForApplication
        | NotificationSetting::DisabledForUser
        | NotificationSetting::DisabledByGroupPolicy
        | NotificationSetting::DisabledByManifest => Permission::Denied,
        _ => Permission::Unavailable,
    }
}

pub(super) fn permission_from_setting_error(hr: HRESULT) -> Permission {
    windows_format::permission_from_setting_error_code(hr.0)
}

pub(super) fn register(identity: &Identity) -> Result<(), String> {
    check_id(&identity.id)?;
    let key = windows_registry::CURRENT_USER
        .create(["Software\\Classes\\AppUserModelId\\", identity.id.as_str()].concat())
        .map_err(|e| format!("AppUserModelId key: {e}"))?;
    let name = windows_format::display_name(identity);
    windows_format::write_app_id_values(
        identity,
        |value_name, value| key.set_string(value_name, value),
        |value_name, e| format!("{value_name}: {e}"),
    )?;
    if let Some(scheme) = &identity.scheme {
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
        // SAFETY: the HSTRING outlives the call, which copies it.
        unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(&identity.id)) }.map_err(|e| format!("SetCurrentProcessExplicitAppUserModelID: {e}"))?;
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

/// `scheme` lowercased, when it's a URL scheme.
fn valid_scheme(scheme: &str) -> Result<String, String> {
    let valid = scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return Err(format!("not a URL scheme: {scheme:?}"));
    }
    Ok(scheme.to_ascii_lowercase())
}

/// Points `scheme` at this executable for the user: what the shell runs when a toast's link opens.
fn register_scheme(scheme: &str, name: &str) -> Result<(), String> {
    let scheme = valid_scheme(scheme)?;
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let exe = exe.to_string_lossy();
    let classes = windows_registry::CURRENT_USER.create(["Software\\Classes\\", scheme.as_str()].concat()).map_err(|e| scheme_err(&scheme, " key", &e))?;
    classes.set_string("", ["URL:", name].concat()).map_err(|e| scheme_err(&scheme, "", &e))?;
    classes.set_string("URL Protocol", "").map_err(|e| scheme_err(&scheme, " URL Protocol", &e))?;
    let set = |path: &str, value: String| {
        classes.create(path).and_then(|k| k.set_string("", value)).map_err(|e| scheme_err(&scheme, &["\\", path].concat(), &e))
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
    FOUND.get_or_init(|| {
        let app = app_id()?;
        windows_registry::CURRENT_USER.open(["Software\\Classes\\AppUserModelId\\", app.as_str()].concat()).ok()?.get_string("CustomActivator").ok().filter(|c| !c.is_empty())
    }).clone()
}

/// The activator's class: each object it makes takes one toast activation.
#[windows::core::implement(IClassFactory)]
struct Factory {
    /// Where a wait (`wait`) takes its one activation; none when they go to the handler.
    once: Option<std::sync::mpsc::Sender<Click>>,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<windows::core::IUnknown>, iid: *const windows::core::GUID, out: *mut *mut std::ffi::c_void) -> windows::core::Result<()> {
        if outer.is_some() { return Err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION.into()); }
        let callback: INotificationActivationCallback = Callback { once: self.once.clone() }.into();
        // SAFETY: COM's out parameter for the interface `iid` names.
        unsafe { callback.query(iid, out).ok() }
    }

    fn LockServer(&self, _: BOOL) -> windows::core::Result<()> { Ok(()) }
}

#[windows::core::implement(INotificationActivationCallback)]
struct Callback {
    once: Option<std::sync::mpsc::Sender<Click>>,
}

impl INotificationActivationCallback_Impl for Callback_Impl {
    fn Activate(&self, _: &windows::core::PCWSTR, args: &windows::core::PCWSTR, data: *const NOTIFICATION_USER_INPUT_DATA, count: u32) -> windows::core::Result<()> {
        // COM calls this from its own threads: a panic must not unwind through this
        // `extern "system"` frame, and dropping one activation beats aborting the process.
        super::caught("a toast activation", Ok(()), || -> windows::core::Result<()> {
            // SAFETY: COM hands a NUL-terminated string and `count` key/value pairs, alive for the call.
            let (args, inputs) = unsafe {
                let args = if args.is_null() { String::new() } else { args.to_string().unwrap_or_default() };
                let inputs: Vec<(String, String)> = if data.is_null() { Vec::new() } else {
                    std::slice::from_raw_parts(data, count as usize).iter()
                        .map(|d| ([super::INPUT, d.Key.to_string().unwrap_or_default().as_str()].concat(), d.Value.to_string().unwrap_or_default()))
                        .collect()
                };
                (args, inputs)
            };
            let mut info = decode(&args);
            info.extend(inputs);
            let id = info.iter().find(|(k, _)| k == ID).map(|(_, v)| v.clone()).unwrap_or_default();
            let click = Click { id, info };
            match &self.once {
                Some(once) => { once.send(click).ok(); }
                None => super::deliver(click),
            }
            Ok(())
        })
    }
}

/// Registers the activator's class `clsid` on a thread of its own, in the multithreaded
/// apartment, so its calls arrive on COM's threads and nothing has to pump messages for them.
pub(super) fn serve(clsid: &str, once: Option<std::sync::mpsc::Sender<Click>>) -> Result<(), String> {
    let clsid = windows::core::GUID::try_from(clsid.trim_matches(|c| c == '{' || c == '}')).map_err(|_| format!("not a CLSID: {clsid}"))?;
    let (ready, done) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("rune-toast-activator".into()).spawn(move || {
        // SAFETY: this thread joins the multithreaded apartment and registers a class object it
        // keeps for the life of the process (or of the wait).
        let registered = unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().and_then(|()| {
                let factory: IClassFactory = Factory { once }.into();
                CoRegisterClassObject(&clsid, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
            })
        };
        ready.send(registered.map(|_| ()).map_err(|e| e.to_string())).ok();
        // The registration lasts while this thread's apartment does: park it.
        loop { std::thread::park(); }
    }).map_err(|e| e.to_string())?;
    done.recv().map_err(|e| e.to_string())?
}

pub(super) fn wait(clsid: &str, timeout: std::time::Duration) -> Option<Click> {
    let (to, from) = std::sync::mpsc::channel();
    serve(clsid, Some(to)).ok()?;
    from.recv_timeout(timeout).ok()
}

pub(super) fn open_settings() -> Result<(), super::OpenSettingsError> {
    let verb = HSTRING::from("open");
    let target = HSTRING::from(super::settings::WINDOWS_SETTINGS_URI);
    // SAFETY: `verb` and `target` are live NUL-terminated UTF-16 `HSTRING`s for the duration
    // of the call; `hwnd` is `None` and the optional parameters and working directory are null.
    let result = unsafe {
        ShellExecuteW(None, &verb, &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
    super::settings::windows_shell_execute_result(result.0 as usize)
}

pub(super) fn app_focused() -> bool {
    // SAFETY: plain reads of the foreground window and its owner.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

pub(super) fn bring_to_front() {
    let Some(hwnd) = main_window() else { return };
    // SAFETY: `hwnd` is one of this process's top-level windows, read just now.
    unsafe {
        _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        // Windows keeps the foreground from a process that doesn't hold it; joining the
        // foreground window's input queue for the call lets a clicked toast's app come forward.
        let them = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let us = GetCurrentThreadId();
        if them != 0 && them != us && AttachThreadInput(us, them, true).as_bool() {
            _ = BringWindowToTop(hwnd);
            _ = SetForegroundWindow(hwnd);
            _ = AttachThreadInput(us, them, false);
        }
    }
}

/// This process's frontmost visible, unowned app window (not a tool window).
fn main_window() -> Option<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` points at the `Option<HWND>` `main_window` passed, alive for the walk.
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() && !tool && !owned {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return BOOL(0);
            }
            BOOL(1)
        }
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only writes `found`, which outlives the enumeration. EnumWindows walks
    // the top-level windows front to back, so the first match is the frontmost.
    _ = unsafe { EnumWindows(Some(each), LPARAM(&mut found as *mut Option<HWND> as isize)) };
    found
}
