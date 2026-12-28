//! Minimal native Win32 progress window and error message box for interactive `win-setup`
//! installs, uninstalls, and `--apply-update --relaunch` updates (zero GPU, zero ComCtl32 v6
//! manifest requirement).
//!
//! Suppressed automatically when `--quiet` is passed, and disabled in `test` / `test-hooks` builds
//! so automated installer and update tests never block on a modal dialog.

#[cfg(any(all(windows, feature = "in-app"), test))]
use std::path::Path;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Default `RT_GROUP_ICON` resource identifier emitted by `win_install::resources`.
pub const DEFAULT_ICON_RESOURCE_ID: u16 = 1;

/// Default grace delay before `--apply-update --relaunch` opens its progress window so fast
/// updates never flash a window.
pub const DEFAULT_UPDATE_UI_DELAY: Duration = Duration::from_millis(500);

/// Optional host-supplied strings and icon resource ID for the interactive `win-setup` and
/// `--apply-update` progress window and error dialog. Unset fields fall back to concise defaults
/// using the app's name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallUiText {
    /// Window title (defaults to `"{app_name} Setup"` for setup, `"{app_name} Update"` for updates).
    pub title: Option<String>,
    /// Status line shown while verifying the attached installer payload SHA-256.
    pub verifying: Option<String>,
    /// Status line shown while waiting for running instances to close.
    pub closing_running: Option<String>,
    /// Status line shown while extracting the payload archive.
    pub extracting: Option<String>,
    /// Status line shown while swapping files and registering shortcuts/associations.
    pub installing: Option<String>,
    /// Status line shown during interactive `--uninstall`.
    pub uninstalling: Option<String>,
    /// Status line shown while `--apply-update` swaps the installed app bundle.
    pub updating: Option<String>,
    /// Status line shown while `--apply-update` waits for the updated app to draw its first frame.
    pub starting: Option<String>,
    /// Status line shown when `--apply-update` rolls back and restores the previous version.
    pub restored: Option<String>,
    /// Caption for the error message box (defaults to `title`, or `"{app_name} Setup"` /
    /// `"{app_name} Update"`).
    pub error_title: Option<String>,
    /// Embedded `RT_GROUP_ICON` resource ID loaded from the running executable (defaults to `1`).
    pub icon_resource_id: Option<u16>,
}

impl InstallUiText {
    pub fn title(mut self, value: impl Into<String>) -> Self {
        self.title = Some(value.into());
        self
    }

    pub fn verifying(mut self, value: impl Into<String>) -> Self {
        self.verifying = Some(value.into());
        self
    }

    pub fn closing_running(mut self, value: impl Into<String>) -> Self {
        self.closing_running = Some(value.into());
        self
    }

    pub fn extracting(mut self, value: impl Into<String>) -> Self {
        self.extracting = Some(value.into());
        self
    }

    pub fn installing(mut self, value: impl Into<String>) -> Self {
        self.installing = Some(value.into());
        self
    }

    pub fn uninstalling(mut self, value: impl Into<String>) -> Self {
        self.uninstalling = Some(value.into());
        self
    }

    pub fn updating(mut self, value: impl Into<String>) -> Self {
        self.updating = Some(value.into());
        self
    }

    pub fn starting(mut self, value: impl Into<String>) -> Self {
        self.starting = Some(value.into());
        self
    }

    pub fn restored(mut self, value: impl Into<String>) -> Self {
        self.restored = Some(value.into());
        self
    }

    pub fn error_title(mut self, value: impl Into<String>) -> Self {
        self.error_title = Some(value.into());
        self
    }

    pub fn icon_resource_id(mut self, id: u16) -> Self {
        self.icon_resource_id = Some(id);
        self
    }

    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn resolved_title(&self, app_name: &str) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| format!("{app_name} Setup"))
    }

    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn resolved_error_title(&self, app_name: &str) -> String {
        self.error_title
            .clone()
            .or_else(|| self.title.clone())
            .unwrap_or_else(|| format!("{app_name} Setup"))
    }

    #[cfg(any(all(windows, feature = "in-app"), test))]
    pub(crate) fn resolved_update_title(&self, app_name: &str) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| format!("{app_name} Update"))
    }

    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn resolved_verifying(&self, app_name: &str) -> String {
        self.verifying
            .clone()
            .unwrap_or_else(|| format!("Verifying {app_name} installer..."))
    }

    pub(crate) fn resolved_closing(&self, app_name: &str) -> String {
        self.closing_running
            .clone()
            .unwrap_or_else(|| format!("Closing running {app_name}..."))
    }

    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn resolved_extracting(&self, app_name: &str) -> String {
        self.extracting
            .clone()
            .unwrap_or_else(|| format!("Extracting {app_name}..."))
    }

    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn resolved_installing(&self, app_name: &str) -> String {
        self.installing
            .clone()
            .unwrap_or_else(|| format!("Installing {app_name}..."))
    }

    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn resolved_uninstalling(&self, app_name: &str) -> String {
        self.uninstalling
            .clone()
            .unwrap_or_else(|| format!("Uninstalling {app_name}..."))
    }

    #[cfg(any(all(windows, feature = "in-app"), test))]
    pub(crate) fn resolved_updating(&self, app_name: &str) -> String {
        self.updating
            .clone()
            .unwrap_or_else(|| format!("Updating {app_name}..."))
    }

    #[cfg(any(all(windows, feature = "in-app"), test))]
    pub(crate) fn resolved_starting(&self, app_name: &str) -> String {
        self.starting
            .clone()
            .unwrap_or_else(|| format!("Starting {app_name}..."))
    }

    #[cfg(any(all(windows, feature = "in-app"), test))]
    pub(crate) fn resolved_restored(&self, app_name: &str) -> String {
        self.restored
            .clone()
            .unwrap_or_else(|| format!("Previous {app_name} was restored."))
    }

    pub(crate) fn resolved_icon_id(&self) -> u16 {
        self.icon_resource_id.unwrap_or(DEFAULT_ICON_RESOURCE_ID)
    }
}

/// Resolves the user-visible app name for `--apply-update` progress UI, preferring `ProductSpec::name`,
/// then the executable's file stem, then `"Application"`.
#[cfg(any(all(windows, feature = "in-app"), test))]
pub(crate) fn resolve_update_app_name(product_name: Option<&str>, exe_name: &str) -> String {
    if let Some(name) = product_name.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    if let Some(stem) = Path::new(exe_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stem.to_owned();
    }
    "Application".to_owned()
}

/// Returns `true` when `--apply-update` should enable its opt-in progress UI: only for `--relaunch`
/// when the host opted in via `SupervisorConfig::ui` (and `--quiet` did not clear `cfg.ui`).
#[cfg(any(all(windows, feature = "in-app"), test))]
pub(crate) const fn should_open_update_ui(relaunch: bool, has_ui: bool) -> bool {
    relaunch && has_ui
}

pub(crate) struct UiState {
    pub(crate) status: String,
    pub(crate) fraction: Option<f32>,
    #[cfg(windows)]
    pub(crate) tick: u32,
    pub(crate) closed: bool,
}

/// Waits up to `delay` unless `state.closed` becomes `true`. Returns `true` when the grace period
/// elapsed and the window should open, or `false` if closed early.
pub(crate) fn wait_grace_delay(state: &Mutex<UiState>, condvar: &Condvar, delay: Duration) -> bool {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if guard.closed {
        return false;
    }
    if delay.is_zero() {
        return true;
    }
    let deadline = rune_core::time::now() + delay;
    while !guard.closed {
        let now = rune_core::time::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            break;
        }
        let (next, _) = condvar
            .wait_timeout(guard, remaining)
            .unwrap_or_else(|e| e.into_inner());
        guard = next;
    }
    !guard.closed
}

/// Handle to a background-thread Win32 progress window; closes and joins cleanly on drop.
pub(crate) struct ProgressWindow {
    state: Arc<Mutex<UiState>>,
    condvar: Arc<Condvar>,
    hwnd_bits: Arc<AtomicUsize>,
    #[cfg(test)]
    shown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ProgressWindow {
    /// Opens a centered native Win32 progress window immediately when `quiet` is `false`. Returns
    /// `None` in quiet mode, in `test` / `test-hooks` builds, or if spawning the UI thread fails.
    #[cfg(any(all(windows, feature = "win-install"), test))]
    pub(crate) fn open(
        quiet: bool,
        title: String,
        initial_status: String,
        icon_id: u16,
    ) -> Option<Self> {
        Self::open_delayed(quiet, title, initial_status, icon_id, Duration::ZERO)
    }

    /// Like [`Self::open`], waiting up to `delay` before creating and showing the Win32 window so
    /// fast operations never flash a window or pay USER32/GDI initialization cost.
    pub(crate) fn open_delayed(
        quiet: bool,
        title: String,
        initial_status: String,
        icon_id: u16,
        delay: Duration,
    ) -> Option<Self> {
        if quiet || cfg!(any(test, feature = "test-hooks")) {
            return None;
        }
        Self::spawn_with_runner(initial_status, delay, move |st, _cv, hb| {
            win32::run_window_loop(title, icon_id, st, hb);
        })
    }

    fn spawn_with_runner(
        initial_status: String,
        delay: Duration,
        runner: impl FnOnce(Arc<Mutex<UiState>>, Arc<Condvar>, Arc<AtomicUsize>) + Send + 'static,
    ) -> Option<Self> {
        let state = Arc::new(Mutex::new(UiState {
            status: initial_status,
            fraction: None,
            #[cfg(windows)]
            tick: 0,
            closed: false,
        }));
        let condvar = Arc::new(Condvar::new());
        let hwnd_bits = Arc::new(AtomicUsize::new(0));
        #[cfg(test)]
        let shown = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&state);
        let cv = Arc::clone(&condvar);
        let hb = Arc::clone(&hwnd_bits);
        let thread = std::thread::Builder::new()
            .name("rune-win-setup-ui".to_owned())
            .spawn(move || {
                if !wait_grace_delay(&st, &cv, delay) {
                    return;
                }
                runner(st, cv, hb);
            })
            .ok()?;
        Some(Self {
            state,
            condvar,
            hwnd_bits,
            #[cfg(test)]
            shown,
            thread: Some(thread),
        })
    }

    #[cfg(test)]
    pub(crate) fn open_delayed_for_test(
        quiet: bool,
        initial_status: String,
        delay: Duration,
        runner: impl FnOnce(Arc<Mutex<UiState>>, Arc<Condvar>, Arc<AtomicUsize>, Arc<AtomicBool>)
            + Send
            + 'static,
    ) -> Option<Self> {
        if quiet {
            return None;
        }
        let state = Arc::new(Mutex::new(UiState {
            status: initial_status,
            fraction: None,
            #[cfg(windows)]
            tick: 0,
            closed: false,
        }));
        let condvar = Arc::new(Condvar::new());
        let hwnd_bits = Arc::new(AtomicUsize::new(0));
        let shown = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&state);
        let cv = Arc::clone(&condvar);
        let hb = Arc::clone(&hwnd_bits);
        let sh = Arc::clone(&shown);
        let thread = std::thread::Builder::new()
            .name("rune-win-setup-ui".to_owned())
            .spawn(move || {
                if !wait_grace_delay(&st, &cv, delay) {
                    return;
                }
                runner(st, cv, hb, sh);
            })
            .ok()?;
        Some(Self {
            state,
            condvar,
            hwnd_bits,
            shown,
            thread: Some(thread),
        })
    }

    /// Updates the displayed phase text and optional determinate progress (`0.0..=1.0`, or `None`
    /// for an animated indeterminate marquee bar).
    pub(crate) fn set_phase(&self, status: impl Into<String>, fraction: Option<f32>) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.status = status.into();
            guard.fraction = fraction.filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0));
        }
        self.condvar.notify_all();
        win32::post_refresh(self.hwnd_bits.load(Ordering::SeqCst));
    }

    /// Returns `true` once the window has actually opened and been shown on screen.
    #[cfg(test)]
    pub(crate) fn was_shown(&self) -> bool {
        self.shown.load(Ordering::Acquire)
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
        }
        self.condvar.notify_all();
        win32::post_close(self.hwnd_bits.load(Ordering::SeqCst));
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
    }
}

/// Shows a modal Win32 error `MessageBoxW` for a failed interactive install or uninstall.
///
/// No-op in `test` / `test-hooks` builds so automated tests never hang waiting for a click.
#[cfg(any(all(windows, feature = "win-install"), test))]
pub(crate) fn show_error_dialog(title: &str, message: &str) {
    if cfg!(any(test, feature = "test-hooks")) {
        return;
    }
    win32::message_box_error(title, message);
}

#[cfg(not(windows))]
mod win32 {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    use super::UiState;

    pub(super) fn post_refresh(_hwnd_bits: usize) {}
    pub(super) fn post_close(_hwnd_bits: usize) {}
    pub(super) fn message_box_error(_title: &str, _message: &str) {}
    pub(super) fn run_window_loop(
        _title: String,
        _icon_id: u16,
        _state: Arc<Mutex<UiState>>,
        _hwnd_bits: Arc<AtomicUsize>,
    ) {
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win32 {
    use std::cell::RefCell;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use rune_win32::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect,
        PAINTSTRUCT, SetBkMode, SetTextColor, UpdateWindow,
    };
    use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
    #[cfg(any(feature = "win-install", test))]
    use rune_win32::Win32::UI::WindowsAndMessaging::MessageBoxW;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, IsIconic,
        IsWindowVisible, KillTimer, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, MSG, PostMessageW,
        PostQuitMessage, RegisterClassExW, SM_CXSMICON, SM_CYSMICON, SW_RESTORE, SW_SHOW,
        SendMessageW, SetTimer, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
        WM_PAINT, WM_SETICON, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_DLGMODALFRAME,
        WS_OVERLAPPED, WS_SYSMENU,
    };

    use super::UiState;

    #[cfg(any(feature = "win-install", test))]
    const MB_OK: u32 = 0x0000_0000;
    #[cfg(any(feature = "win-install", test))]
    const MB_ICONERROR: u32 = 0x0000_0010;
    #[cfg(any(feature = "win-install", test))]
    const MB_SETFOREGROUND: u32 = 0x0001_0000;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const TRANSPARENT: i32 = 1;
    const DT_LEFT: u32 = 0x0000_0000;
    const DT_SINGLELINE: u32 = 0x0000_0020;
    const DT_NOPREFIX: u32 = 0x0000_0800;
    const DT_END_ELLIPSIS: u32 = 0x0000_8000;

    const WM_APP_REFRESH: u32 = WM_APP + 1;
    const WM_APP_CLOSE: u32 = WM_APP + 2;
    const TIMER_ID: usize = 1;
    const TIMER_MS: u32 = 40;

    const WIN_W: i32 = 420;
    const WIN_H: i32 = 128;
    // Win32 COLORREF is 0x00BBGGRR.
    const COLOR_BG: u32 = 0x00F3_F3F3;
    const COLOR_TEXT: u32 = 0x001F_1F1F;
    const COLOR_TRACK: u32 = 0x00DC_DCDC;
    const COLOR_ACCENT: u32 = 0x00D7_7800;

    rune_core::tls::thread_local! {
        static ACTIVE_UI: RefCell<Option<Arc<Mutex<UiState>>>> = const { RefCell::new(None) };
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn post_refresh(hwnd_bits: usize) {
        if hwnd_bits != 0 {
            let hwnd: HWND = ptr::with_exposed_provenance_mut(hwnd_bits);
            // SAFETY: `hwnd` was created and exposed by `run_window_loop`; `PostMessageW` is
            // thread-safe and safely fails if the window has already been destroyed.
            unsafe {
                PostMessageW(hwnd, WM_APP_REFRESH, 0, 0);
            }
        }
    }

    pub(super) fn post_close(hwnd_bits: usize) {
        if hwnd_bits != 0 {
            let hwnd: HWND = ptr::with_exposed_provenance_mut(hwnd_bits);
            // SAFETY: `hwnd` was created and exposed by `run_window_loop`; `PostMessageW` is
            // thread-safe and safely fails if the window has already been destroyed.
            unsafe {
                PostMessageW(hwnd, WM_APP_CLOSE, 0, 0);
            }
        }
    }

    #[cfg(any(feature = "win-install", test))]
    pub(super) fn message_box_error(title: &str, message: &str) {
        let caption = to_wide(title);
        let body = to_wide(message);
        // SAFETY: `body` and `caption` are NUL-terminated UTF-16 buffers valid for the call, and a
        // null owner HWND displays a standalone top-level message box.
        unsafe {
            MessageBoxW(
                ptr::null_mut(),
                body.as_ptr(),
                caption.as_ptr(),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            );
        }
    }

    pub(super) fn run_window_loop(
        title: String,
        icon_id: u16,
        state: Arc<Mutex<UiState>>,
        hwnd_bits: Arc<AtomicUsize>,
    ) {
        let class_name = to_wide("RuneWinSetupProgress");
        let title_w = to_wide(&title);
        // SAFETY: `GetModuleHandleW(null)` returns the current executable's module handle.
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        // SAFETY: `MAKEINTRESOURCEW(icon_id)` passes an integer resource ID with no provenance;
        // `LoadImageW` with `LR_SHARED` returns a shared handle (or null when absent) that Windows
        // owns without needing `DestroyIcon`.
        let icon_big = unsafe {
            LoadImageW(
                hinst,
                ptr::without_provenance(usize::from(icon_id)),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
        };
        // SAFETY: `GetSystemMetrics` takes plain metric indices and has no pointer arguments.
        let (sm_w, sm_h) =
            unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
        // SAFETY: same `MAKEINTRESOURCEW(icon_id)` + `LR_SHARED` contract for the caption-size icon.
        let icon_small_raw = unsafe {
            LoadImageW(
                hinst,
                ptr::without_provenance(usize::from(icon_id)),
                IMAGE_ICON,
                sm_w,
                sm_h,
                LR_SHARED,
            )
        };
        let icon_small = if icon_small_raw.is_null() {
            icon_big
        } else {
            icon_small_raw
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hIcon: icon_big,
            hIconSm: icon_small,
            lpszClassName: class_name.as_ptr(),
            ..WNDCLASSEXW::default()
        };
        // SAFETY: `wc` is initialized with a valid `cbSize`, `wndproc`, and NUL-terminated class name.
        unsafe {
            RegisterClassExW(&wc);
        }

        // SAFETY: `GetSystemMetrics` takes plain metric indices and has no pointer arguments.
        let (screen_w, screen_h) =
            unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let x = ((screen_w - WIN_W) / 2).max(0);
        let y = ((screen_h - WIN_H) / 2).max(0);

        ACTIVE_UI.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&state)));
        // SAFETY: `class_name` and `title_w` are valid NUL-terminated UTF-16 strings for this call.
        // Omit `WS_VISIBLE` so a window closed before `ShowWindow` never flashes on screen.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_DLGMODALFRAME,
                class_name.as_ptr(),
                title_w.as_ptr(),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                x,
                y,
                WIN_W,
                WIN_H,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            ACTIVE_UI.with(|slot| *slot.borrow_mut() = None);
            return;
        }

        hwnd_bits.store(hwnd.expose_provenance(), Ordering::SeqCst);
        let already_closed = state.lock().unwrap_or_else(|e| e.into_inner()).closed;
        if already_closed {
            // SAFETY: `hwnd` was just created on this thread and has not been destroyed yet.
            unsafe {
                DestroyWindow(hwnd);
            }
            hwnd_bits.store(0, Ordering::SeqCst);
            ACTIVE_UI.with(|slot| *slot.borrow_mut() = None);
            return;
        }

        // SAFETY: `hwnd` is owned by this thread; `WM_SETICON`, `SetTimer`, `ShowWindow`,
        // `IsIconic`/`IsWindowVisible`, `UpdateWindow`, and the message loop operate strictly on
        // this thread's window.
        unsafe {
            // `WS_EX_DLGMODALFRAME` suppresses class icons in the caption unless per-window
            // `WM_SETICON` is sent explicitly.
            if !icon_big.is_null() {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    ICON_BIG as WPARAM,
                    icon_big.expose_provenance() as LPARAM,
                );
            }
            if !icon_small.is_null() {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    ICON_SMALL as WPARAM,
                    icon_small.expose_provenance() as LPARAM,
                );
            }
            SetTimer(hwnd, TIMER_ID, TIMER_MS, None);
            ShowWindow(hwnd, SW_SHOW);
            // A GUI process's first `ShowWindow` ignores `SW_SHOW` when the parent passed
            // `STARTF_USESHOWWINDOW` (such as `SW_HIDE` from `windowsHide: true` or
            // `SW_SHOWMINNOACTIVE` from a minimized shortcut). Recover once if hidden or iconic.
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOW);
            }
            UpdateWindow(hwnd);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        hwnd_bits.store(0, Ordering::SeqCst);
        ACTIVE_UI.with(|slot| *slot.borrow_mut() = None);
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLOSE => {
                // Ignore user close clicks mid-install so an active file swap is not interrupted.
                0
            }
            WM_APP_CLOSE => {
                // SAFETY: `hwnd` belongs to this UI thread.
                unsafe {
                    KillTimer(hwnd, TIMER_ID);
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_APP_REFRESH => {
                // SAFETY: `hwnd` belongs to this UI thread; null rect invalidates the client area.
                unsafe {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                0
            }
            WM_TIMER => {
                let (closed, animate) = ACTIVE_UI.with(|slot| {
                    let Some(shared) = slot.borrow().clone() else {
                        return (true, false);
                    };
                    let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if g.closed {
                        return (true, false);
                    }
                    if g.fraction.is_none() {
                        g.tick = g.tick.wrapping_add(1);
                        (false, true)
                    } else {
                        (false, false)
                    }
                });
                // SAFETY: `hwnd` belongs to this UI thread.
                unsafe {
                    if closed {
                        KillTimer(hwnd, TIMER_ID);
                        DestroyWindow(hwnd);
                    } else if animate {
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                }
                0
            }
            WM_PAINT => {
                paint(hwnd);
                0
            }
            WM_DESTROY => {
                // SAFETY: posts WM_QUIT to this UI thread's own message queue.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                // SAFETY: forwards unhandled messages to the default Win32 window procedure.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    fn paint(hwnd: HWND) {
        let (status, fraction, tick) = ACTIVE_UI.with(|slot| {
            let Some(shared) = slot.borrow().clone() else {
                return (String::new(), None, 0);
            };
            let g = shared.lock().unwrap_or_else(|e| e.into_inner());
            (g.status.clone(), g.fraction, g.tick)
        });
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: `BeginPaint` is paired with `EndPaint` below on the same `hwnd` and `ps`.
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if hdc.is_null() {
            return;
        }
        let mut rc = RECT::default();
        // SAFETY: `rc` is a valid mutable `RECT` and `hwnd` is valid on this thread.
        unsafe {
            GetClientRect(hwnd, &mut rc);
            let bg = CreateSolidBrush(COLOR_BG);
            if !bg.is_null() {
                FillRect(hdc, &rc, bg);
                DeleteObject(bg);
            }

            let pad = 20;
            let mut text_rc = RECT {
                left: pad,
                top: 22,
                right: (rc.right - pad).max(pad),
                bottom: 48,
            };
            let status_w = to_wide(&status);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLOR_TEXT);
            DrawTextW(
                hdc,
                status_w.as_ptr(),
                -1,
                &mut text_rc,
                DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );

            let bar_left = pad;
            let bar_right = (rc.right - pad).max(bar_left + 1);
            let bar_w = bar_right - bar_left;
            let track_rc = RECT {
                left: bar_left,
                top: 56,
                right: bar_right,
                bottom: 64,
            };
            let track = CreateSolidBrush(COLOR_TRACK);
            if !track.is_null() {
                FillRect(hdc, &track_rc, track);
                DeleteObject(track);
            }

            let (fill_left, fill_right) = match fraction {
                Some(f) => (bar_left, bar_left + ((bar_w as f32) * f).round() as i32),
                None => {
                    let seg = (bar_w / 3).max(24);
                    let span = (bar_w + seg).max(1);
                    let pos = ((tick as i32).wrapping_mul(8).rem_euclid(span)) - seg;
                    (
                        (bar_left + pos).clamp(bar_left, bar_right),
                        (bar_left + pos + seg).clamp(bar_left, bar_right),
                    )
                }
            };
            if fill_right > fill_left {
                let fill_rc = RECT {
                    left: fill_left,
                    top: 56,
                    right: fill_right,
                    bottom: 64,
                };
                let accent = CreateSolidBrush(COLOR_ACCENT);
                if !accent.is_null() {
                    FillRect(hdc, &fill_rc, accent);
                    DeleteObject(accent);
                }
            }
            EndPaint(hwnd, &ps);
        }
    }
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
