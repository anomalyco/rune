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

use std::fmt::Write as _;
use std::sync::Mutex;

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{NotificationSetting, ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Notifications::{INotificationActivationCallback, INotificationActivationCallback_Impl, NOTIFICATION_USER_INPUT_DATA};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HRESULT, HSTRING, IInspectable, Interface, Ref};

use super::windows_format::{self, ApartmentGuard, EventToken, PostedTracker, TrackedToast, XmlEscaped};
use super::{Click, Identity, Notification, Permission};

const _: () = assert!(HRESULT::from_win32(ERROR_NOT_FOUND.0).0 == windows_format::HRESULT_ERROR_NOT_FOUND);
const _: () = assert!(RPC_E_CHANGED_MODE.0 == windows_format::HRESULT_RPC_E_CHANGED_MODE);
const _: () = assert!(S_OK.0 == windows_format::HRESULT_S_OK);
const _: () = assert!(S_FALSE.0 == windows_format::HRESULT_S_FALSE);

/// Every toast this process posts goes in one group, so `remove` finds it by its tag.
const GROUP: &str = "rune";
/// Windows caps a toast's tag at 64 characters.
const TAG_MAX: usize = 64;

static APP_ID: Mutex<Option<String>> = Mutex::new(None);
/// `Identity::activation`'s scheme, lowercased.
static SCHEME: Mutex<Option<String>> = Mutex::new(None);
/// The host of a notification link.
const HOST: &str = "notification";
/// The user-info key a button's arguments carry the notification's id under.
const ID: &str = "rune.id";

struct ToastHandle {
    /// Held so its `Activated` handler stays wired until detached.
    toast: ToastNotification,
    /// Event registration token returned by `ToastNotification::Activated`.
    activated: EventToken,
}

impl ToastHandle {
    fn new(toast: ToastNotification, token: i64) -> Self {
        Self { toast, activated: EventToken::new(token) }
    }

    fn detach(&mut self) {
        let toast = &self.toast;
        self.activated.detach_with(|token| {
            toast.RemoveActivated(token).ok();
        });
    }
}

impl Drop for ToastHandle {
    fn drop(&mut self) {
        self.detach();
    }
}

fn detach_all(entries: Vec<TrackedToast<ToastHandle>>) {
    for mut entry in entries {
        entry.handle.detach();
    }
}

static POSTED: Mutex<PostedTracker<ToastHandle>> = Mutex::new(PostedTracker::new());

pub(super) fn set_click_retention(max: usize) -> usize {
    let (applied, evicted) = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        posted.set_limit(max)
    };
    if !evicted.is_empty() {
        let _apartment = enter_winrt_apartment();
        detach_all(evicted);
    }
    applied
}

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

pub(super) fn permission() -> Permission {
    let Some(app) = app_id() else {
        return Permission::Unavailable;
    };
    let Some(_apartment) = enter_winrt_apartment() else {
        return Permission::Unavailable;
    };
    let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(&app)) else {
        return Permission::Unavailable;
    };
    notifier_permission(&notifier)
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

/// Appends the scheme's link for `n` (`<scheme>://<HOST>/<id>?<user info>`) to `out`.
fn write_link(out: &mut String, scheme: &str, n: &Notification) {
    out.push_str(scheme);
    out.push_str("://");
    out.push_str(HOST);
    out.push('/');
    push_percent(out, &n.id);
    out.push('?');
    encode_into(out, &n.info, &[]);
}

pub(super) fn click_from_url(url: &str) -> Option<Click> {
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let (head, rest) = url.trim().split_once("://")?;
    let rest = rest.strip_prefix(HOST)?.strip_prefix('/')?;
    if !head.eq_ignore_ascii_case(&scheme) {
        return None;
    }
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    Some(Click { id: unpercent(id.trim_end_matches('/')), info: decode(query) })
}

pub(super) fn post(n: &Notification) -> bool {
    let Some(app) = app_id() else { return false };
    let Some(_apartment) = enter_winrt_apartment() else { return false };
    let tag = tag(&n.id);
    match show(&app, n, &tag) {
        Ok(Some(handle)) => {
            let displaced = {
                let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
                posted.insert(n.id.clone(), tag, handle)
            };
            detach_all(displaced);
            true
        }
        Ok(None) | Err(_) => false,
    }
}

fn show(app: &str, n: &Notification, tag: &str) -> windows::core::Result<Option<ToastHandle>> {
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app))?;
    if !windows_format::should_post_for_permission(notifier_permission(&notifier)) {
        return Ok(None);
    }
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml(n, scheme.as_deref())))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    // With a scheme the body's click comes back as a link; a button's still comes here, unless
    // the install's activator takes it (`serve`).
    let links = scheme.is_some();
    let token = toast.Activated(&TypedEventHandler::new(move |sender: Ref<ToastNotification>, args: Ref<IInspectable>| {
        // A WinRT event runs on COM's thread: a panic must not unwind through it, so it is logged
        // and this one click is dropped.
        super::caught("a toast click", Ok(()), || -> windows::core::Result<()> {
            let tag = sender.ok()?.Tag()?.to_string_lossy();
            let args = args.ok()?.cast::<ToastActivatedEventArgs>()?;
            let mut info = decode(&args.Arguments()?.to_string_lossy());
            if links && !info.iter().any(|(k, _)| k == super::ACTION) { return Ok(()); }
            info.extend(typed(&args));
            let id = POSTED.lock().unwrap_or_else(|e| e.into_inner()).id_for_tag(&tag).map_or(tag, str::to_owned);
            super::deliver(Click { id, info });
            Ok(())
        })
    }))?;
    let mut handle = ToastHandle::new(toast, token);
    if let Err(err) = notifier.Show(&handle.toast) {
        handle.detach();
        return Err(err);
    }
    Ok(Some(handle))
}

/// What the toast's text boxes held, under `rune.input.<id>`.
fn typed(args: &ToastActivatedEventArgs) -> Vec<(String, String)> {
    let Ok(set) = args.UserInput() else { return Vec::new() };
    let Ok(all) = set.First() else { return Vec::new() };
    let mut out = Vec::new();
    while all.HasCurrent().unwrap_or(false) {
        if let Ok(pair) = all.Current()
            && let (Ok(key), Ok(value)) = (pair.Key(), pair.Value())
            && let Ok(text) = value.cast::<windows::Foundation::IPropertyValue>().and_then(|v| v.GetString())
        {
            out.push(([super::INPUT, key.to_string_lossy().as_str()].concat(), text.to_string_lossy()));
        }
        if !all.MoveNext().unwrap_or(false) { break; }
    }
    out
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

pub(super) fn remove(ids: &[&str]) {
    let Some(app) = app_id() else { return };
    let Some(_apartment) = enter_winrt_apartment() else { return };
    let Ok(history) = ToastNotificationManager::History() else { return };
    let group = HSTRING::from(GROUP);
    let app_h = HSTRING::from(&app);
    let removed = {
        let mut posted = POSTED.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for id in ids {
            let tag = tag(id);
            history.RemoveGroupedTagWithId(&HSTRING::from(&tag), &group, &app_h).ok();
            out.extend(posted.remove_tag(&tag));
        }
        out
    };
    detach_all(removed);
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

/// A tag Windows accepts for `id`: the id itself, or a hash of a longer one.
fn tag(id: &str) -> String {
    // At most `TAG_MAX` bytes is at most `TAG_MAX` chars; past that, stop counting at the first
    // char beyond the limit instead of walking the whole id.
    if id.len() <= TAG_MAX || id.chars().nth(TAG_MAX).is_none() {
        return id.to_owned();
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// The toast's XML: a generic toast with the title and body, its buttons and text boxes, and no
/// sound. Its launch arguments are the user info, or with an activation scheme the link a click
/// opens. A button's arguments are the user info with its action and the notification's id;
/// it's a background activation when the install registered the app's activator (it reaches
/// `serve`, or starts the app for `wait`), else a foreground one the toast's own event takes in
/// the running app, which doesn't bring itself forward for it.
pub(super) fn xml(n: &Notification, scheme: Option<&str>) -> String {
    let mut out = String::with_capacity(192 + n.title.len() + n.body.len() + n.actions.len() * 128);
    let mut scratch = String::new();
    out.push_str("<toast ");
    match scheme {
        Some(scheme) => {
            write_link(&mut scratch, scheme, n);
            write!(out, "activationType=\"protocol\" launch=\"{}\"", XmlEscaped(&scratch)).ok();
        }
        None => {
            encode_into(&mut scratch, &n.info, &[]);
            write!(out, "launch=\"{}\"", XmlEscaped(&scratch)).ok();
        }
    }
    write!(out, "><visual><binding template=\"ToastGeneric\"><text>{}</text>", XmlEscaped(&n.title)).ok();
    if !n.body.is_empty() {
        write!(out, "<text>{}</text>", XmlEscaped(&n.body)).ok();
    }
    out.push_str("</binding></visual>");
    if !n.actions.is_empty() {
        let activation = if activator().is_some() { "background" } else { "foreground" };
        out.push_str("<actions>");
        // Inputs come before buttons in the schema.
        for a in n.actions.iter().take(5) {
            if let super::Action::Reply { id, placeholder, .. } = a {
                write!(
                    out,
                    "<input id=\"{}\" type=\"text\" placeHolderContent=\"{}\"/>",
                    XmlEscaped(id),
                    XmlEscaped(placeholder),
                )
                .ok();
            }
        }
        for a in n.actions.iter().take(5) {
            match a {
                super::Action::Button { id, label } => {
                    scratch.clear();
                    encode_into(&mut scratch, &n.info, &[(super::ACTION, id.as_str()), (ID, n.id.as_str())]);
                    write!(
                        out,
                        "<action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\"/>",
                        XmlEscaped(label),
                        XmlEscaped(&scratch),
                    )
                    .ok();
                }
                super::Action::Reply { id, label, .. } => {
                    scratch.clear();
                    encode_into(&mut scratch, &n.info, &[(super::ACTION, id.as_str()), (ID, n.id.as_str())]);
                    write!(
                        out,
                        "<action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\" hint-inputId=\"{}\"/>",
                        XmlEscaped(label),
                        XmlEscaped(&scratch),
                        XmlEscaped(id),
                    )
                    .ok();
                }
            }
        }
        out.push_str("</actions>");
    }
    if !n.sound {
        out.push_str("<audio silent=\"true\"/>");
    }
    out.push_str("</toast>");
    out
}

/// Appends user info as `key=value&key=value`, each part percent-encoded.
fn encode_into(out: &mut String, info: &[(String, String)], extra: &[(&str, &str)]) {
    let mut first = true;
    for (k, v) in info
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(extra.iter().copied())
    {
        if !first {
            out.push('&');
        }
        first = false;
        push_percent(out, k);
        out.push('=');
        push_percent(out, v);
    }
}

pub(super) fn decode(args: &str) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = args
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unpercent(k), unpercent(v))
        })
        .collect();
    pairs.sort_unstable();
    pairs
}

fn push_percent(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
}

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len()).then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
