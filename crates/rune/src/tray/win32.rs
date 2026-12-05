//! `Shell_NotifyIcon` on a message-only window that owns its thread and message loop. By default
//! a left click activates and a right click sends `TrayEvent::MenuOpened` before opening a
//! `TrackPopupMenu` menu; with `TraySpec::menu_on_primary_click` a left click also opens the
//! menu while it has items. The icon comes back when Explorer restarts (`TaskbarCreated`).

#![allow(unsafe_code)]

use super::{Handler, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};
use std::{cell::Cell, ptr, sync::{Arc, Mutex, mpsc}, thread::JoinHandle};
use windows_sys::Win32::{Foundation::*, System::LibraryLoader::GetModuleHandleW, UI::{Shell::*, WindowsAndMessaging::*}};

const CALLBACK: u32 = WM_APP + 1;
const UPDATE: u32 = WM_APP + 2;
const ICON_ID: u32 = 1;

struct Model {
    tooltip: String,
    accessibility_label: String,
    menu: Vec<TrayItem>,
    menu_on_primary_click: bool,
    pending_icon: Option<TrayIcon>,
}
struct Context {
    model: Arc<Mutex<Model>>,
    on_event: Handler,
    icon: Cell<HICON>,
    taskbar_created: u32,
    showing_menu: Cell<bool>,
}

struct ShowingMenuGuard<'a>(&'a Cell<bool>);
impl Drop for ShowingMenuGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn dispatch_event(on_event: &Handler, event: TrayEvent) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(event))).is_err() {
        eprintln!("rune: tray callback panicked");
    }
}
pub(super) struct Native { window: isize, model: Arc<Mutex<Model>>, worker: Option<JoinHandle<()>> }

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
fn last_error(what: &str) -> TrayError {
    // SAFETY: Reads this thread's last Win32 status immediately after a failed call.
    TrayError::Backend(format!("{what} failed: Win32 error {}", unsafe { GetLastError() }))
}

/// Validates that every bitmap on `icon` has non-zero dimensions that fit `CreateIcon`.
fn validate_icon_dimensions(icon: &TrayIcon) -> Result<(), TrayError> {
    for bitmap in icon.bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
        }
        if i32::try_from(bitmap.width).is_err() || i32::try_from(bitmap.height).is_err() {
            return Err(TrayError::Backend("tray icon dimensions overflow".into()));
        }
    }
    Ok(())
}

fn target_icon_size() -> (u32, u32) {
    // SAFETY: `GetSystemMetrics` reads read-only system small-icon dimensions.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
    (u32::try_from(w).unwrap_or(16).max(1), u32::try_from(h).unwrap_or(16).max(1))
}

/// A 32-bit BGRA icon whose 1-bit AND mask marks its fully transparent pixels; Windows draws
/// with the alpha and falls back to the mask where it can't. When `icon` carries multiple
/// bitmaps, selects the one best matching `target_w × target_h`.
pub(super) fn create_icon_for_size(icon: &TrayIcon, target_w: u32, target_h: u32) -> HICON {
    if super::validate_icon(icon).is_err() || validate_icon_dimensions(icon).is_err() {
        return ptr::null_mut();
    }
    let bitmap = super::select_bitmap_for_size(icon, target_w, target_h);
    let (Ok(w), Ok(h)) = (i32::try_from(bitmap.width), i32::try_from(bitmap.height)) else {
        return ptr::null_mut();
    };
    let Some((mask, bgra)) = super::win32_icon_bits(bitmap.width, bitmap.height, bitmap.rgba) else {
        return ptr::null_mut();
    };
    // SAFETY: `mask` holds h WORD-aligned 1-bit rows and `bgra` h rows of w 32-bit pixels, the
    // sizes `CreateIcon` reads for these dimensions; both outlive the call, which copies them.
    unsafe { CreateIcon(ptr::null_mut(), w, h, 1, 32, mask.as_ptr(), bgra.as_ptr()) }
}

/// Builds a Win32 `HICON` using the representation best matching `SM_CXSMICON × SM_CYSMICON`.
pub(super) fn create_icon(icon: &TrayIcon) -> HICON {
    let (tw, th) = target_icon_size();
    create_icon_for_size(icon, tw, th)
}

/// Replaces `slot` with `next` when non-null and returns the previous handle so the caller can
/// destroy it after `Shell_NotifyIconW(NIM_MODIFY, ...)` completes.
pub(super) fn swap_icon(slot: &Cell<HICON>, next: HICON) -> Option<HICON> {
    if next.is_null() {
        return None;
    }
    let old = slot.replace(next);
    (!old.is_null()).then_some(old)
}

pub(super) fn icon_identifier(hwnd: HWND) -> NOTIFYICONIDENTIFIER {
    // SAFETY: NOTIFYICONIDENTIFIER is plain data; zero is its documented empty value.
    let mut id: NOTIFYICONIDENTIFIER = unsafe { std::mem::zeroed() };
    id.cbSize = size_of::<NOTIFYICONIDENTIFIER>() as u32;
    id.hWnd = hwnd;
    id.uID = ICON_ID;
    id
}

pub(super) fn rect_to_xywh(r: RECT) -> Option<[i32; 4]> {
    let w = r.right.checked_sub(r.left)?;
    let h = r.bottom.checked_sub(r.top)?;
    (w > 0 && h > 0).then_some([r.left, r.top, w, h])
}

pub(super) fn menu_item_flags(enabled: bool, checked: Option<bool>) -> u32 {
    let mut flags = MF_STRING;
    if !enabled {
        flags |= MF_GRAYED;
    }
    if let Some(is_checked) = checked {
        flags |= if is_checked { MF_CHECKED } else { MF_UNCHECKED };
    }
    flags
}

pub(super) fn data(hwnd: HWND, flags: u32) -> NOTIFYICONDATAW {
    // SAFETY: NOTIFYICONDATAW is plain data; zero is its documented empty value.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = ICON_ID;
    data.uFlags = flags;
    data
}
pub(super) fn set_tip(data: &mut NOTIFYICONDATAW, tooltip: &str) {
    let tip = super::truncate_utf16(tooltip, data.szTip.len() - 1);
    data.szTip[..tip.len()].copy_from_slice(&tip);
    data.szTip[tip.len()] = 0;
}
fn notify(hwnd: HWND, context: &Context, message: NOTIFY_ICON_MESSAGE) -> bool {
    let mut data = data(hwnd, NIF_MESSAGE | NIF_ICON | NIF_TIP);
    data.uCallbackMessage = CALLBACK;
    data.hIcon = context.icon.get();
    let tip = {
        let model = context.model.lock().unwrap_or_else(|e| e.into_inner());
        super::win32_resolved_tip(&model.tooltip, &model.accessibility_label).to_owned()
    };
    set_tip(&mut data, &tip);
    // SAFETY: `data` is fully initialized for this window's icon.
    unsafe { Shell_NotifyIconW(message, &data) != 0 }
}

/// Emits [`TrayEvent::MenuOpened`], snapshots the resulting menu items, and invokes `show`
/// while guarding against re-entrant opens. Skips `show` when the menu is empty.
fn with_menu_open<R>(context: &Context, show: impl FnOnce(&[TrayItem]) -> R) -> Option<R> {
    if context.showing_menu.get() {
        return None;
    }
    context.showing_menu.set(true);
    let _guard = ShowingMenuGuard(&context.showing_menu);
    dispatch_event(&context.on_event, TrayEvent::MenuOpened);
    let menu = context.model.lock().unwrap_or_else(|e| e.into_inner()).menu.clone();
    if menu.is_empty() {
        return None;
    }
    Some(show(&menu))
}

/// Shows the menu at the cursor and returns the picked item's id.
fn pick(hwnd: HWND, context: &Context) -> Option<String> {
    with_menu_open(context, |menu| {
        // SAFETY: The menu is created, shown and destroyed on this window's thread.
        unsafe {
            let popup = CreatePopupMenu();
            if popup.is_null() { return None; }
            for (index, item) in menu.iter().enumerate() {
                match item {
                    TrayItem::Action { label, enabled, .. } => {
                        let Ok(command) = u16::try_from(index + 1) else { break };
                        let flags = menu_item_flags(*enabled, None);
                        AppendMenuW(popup, flags, usize::from(command), wide(&super::win32_menu_label(label)).as_ptr());
                    }
                    TrayItem::Check { label, enabled, checked, .. } => {
                        let Ok(command) = u16::try_from(index + 1) else { break };
                        let flags = menu_item_flags(*enabled, Some(*checked));
                        AppendMenuW(popup, flags, usize::from(command), wide(&super::win32_menu_label(label)).as_ptr());
                    }
                    TrayItem::Separator => { AppendMenuW(popup, MF_SEPARATOR, 0, ptr::null()); }
                }
            }
            let mut at = POINT { x: 0, y: 0 };
            GetCursorPos(&mut at);
            // Without the foreground, the menu doesn't close when the user clicks elsewhere.
            SetForegroundWindow(hwnd);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | crate::popup_menu::layout();
            let picked = TrackPopupMenu(popup, flags, at.x, at.y, 0, hwnd, ptr::null());
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(popup);
            match menu.get((picked as usize).checked_sub(1)?) {
                Some(TrayItem::Action { id, enabled: true, .. } | TrayItem::Check { id, enabled: true, .. }) => Some(id.clone()),
                _ => None,
            }
        }
    })
    .flatten()
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows owns the message parameters. The context outlives the window and is only
    // used on its thread; it is cleared before destruction completes.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let Some(context) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Context).as_ref() else {
            return DefWindowProcW(hwnd, message, w, l);
        };
        match message {
            CALLBACK => {
                match l as u32 {
                    WM_LBUTTONUP => {
                        let open_menu = {
                            let model = context.model.lock().unwrap_or_else(|e| e.into_inner());
                            super::primary_click_opens_menu(
                                model.menu_on_primary_click,
                                !model.menu.is_empty(),
                            )
                        };
                        if open_menu {
                            if let Some(id) = pick(hwnd, context) {
                                dispatch_event(&context.on_event, TrayEvent::Menu(id));
                            }
                        } else {
                            dispatch_event(&context.on_event, TrayEvent::Activate { token: None });
                        }
                    }
                    WM_RBUTTONUP => {
                        if let Some(id) = pick(hwnd, context) {
                            dispatch_event(&context.on_event, TrayEvent::Menu(id));
                        }
                    }
                    _ => {}
                }
                0
            }
            UPDATE => {
                let pending = context.model.lock().unwrap_or_else(|e| e.into_inner()).pending_icon.take();
                let replaced = pending.and_then(|icon| swap_icon(&context.icon, create_icon(&icon)));
                notify(hwnd, context, NIM_MODIFY);
                if let Some(old) = replaced {
                    DestroyIcon(old);
                }
                0
            }
            WM_DESTROY => {
                Shell_NotifyIconW(NIM_DELETE, &data(hwnd, 0));
                PostQuitMessage(0);
                0
            }
            WM_NCDESTROY => { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); DefWindowProcW(hwnd, message, w, l) }
            m if m == context.taskbar_created => { notify(hwnd, context, NIM_ADD); 0 }
            _ => DefWindowProcW(hwnd, message, w, l),
        }
    }
}

/// Creates the window and icon on this thread; the context lives as long as the window.
fn create(context: &mut Context) -> Result<HWND, TrayError> {
    let class = wide("RuneTray");
    // SAFETY: Class name is NUL-terminated; the context is stable until the loop ends.
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS { return Err(last_error("RegisterClassW")); }
        let hwnd = CreateWindowExW(0, class.as_ptr(), ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, ptr::null_mut(), instance,
            (context as *mut Context).cast());
        if hwnd.is_null() { return Err(last_error("CreateWindowExW")); }
        if !notify(hwnd, context, NIM_ADD) { DestroyWindow(hwnd); return Err(last_error("Shell_NotifyIconW")); }
        Ok(hwnd)
    }
}

impl Native {
    pub(super) fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
        validate_icon_dimensions(&spec.icon)?;
        let model = Arc::new(Mutex::new(Model {
            tooltip: spec.tooltip.clone(),
            accessibility_label: String::new(),
            menu: spec.menu.clone(),
            menu_on_primary_click: spec.menu_on_primary_click,
            pending_icon: None,
        }));
        let shared = model.clone();
        let (ready, result) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("rune-tray".into()).spawn(move || {
            let icon = create_icon(&spec.icon);
            // SAFETY: The name is NUL-terminated.
            let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
            let mut context = Box::new(Context { model: shared, on_event, icon: Cell::new(icon), taskbar_created, showing_menu: Cell::new(false) });
            match create(&mut context) {
                Ok(hwnd) => { ready.send(Ok(hwnd as isize)).ok(); }
                Err(e) => {
                    let current = context.icon.replace(ptr::null_mut());
                    // SAFETY: The icon was created above and nothing else holds it.
                    if !current.is_null() { unsafe { DestroyIcon(current) }; }
                    ready.send(Err(e)).ok();
                    return;
                }
            }
            // SAFETY: A plain message loop for this thread's window; it ends with WM_QUIT.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 { TranslateMessage(&msg); DispatchMessageW(&msg); }
                let current = context.icon.replace(ptr::null_mut());
                if !current.is_null() { DestroyIcon(current); }
            }
            drop(context);
        }).map_err(|e| TrayError::Backend(e.to_string()))?;
        match result.recv() {
            Ok(Ok(window)) => {
                LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(window);
                Ok(Self { window, model, worker: Some(worker) })
            }
            Ok(Err(e)) => { worker.join().ok(); Err(e) }
            Err(_) => { worker.join().ok(); Err(TrayError::Backend("tray thread exited".into())) }
        }
    }
    fn update(&self) {
        // SAFETY: Posting to a window owned by the tray thread; a gone window drops the message.
        unsafe { PostMessageW(self.window as HWND, UPDATE, 0, 0) };
    }
    pub(super) fn set_menu(&self, menu: Vec<TrayItem>) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).menu = menu;
    }
    pub(super) fn set_tooltip(&self, tooltip: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).tooltip = tooltip;
        self.update();
    }
    pub(super) fn set_accessibility_label(&self, label: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).accessibility_label = label;
        self.update();
    }
    pub(super) fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        validate_icon_dimensions(&icon)?;
        self.model.lock().unwrap_or_else(|e| e.into_inner()).pending_icon = Some(icon);
        self.update();
        Ok(())
    }
    pub(super) fn set_icon_name(&self, _name: String) {}
    pub(super) fn set_title(&self, _title: String) {}
    pub(super) fn rect(&self) -> Option<[i32; 4]> {
        if self.window == 0 {
            return None;
        }
        let id = icon_identifier(self.window as HWND);
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: `id` is initialized with `cbSize` and names this tray's window and icon id;
        // `rect` is a valid out-pointer.
        let hr = unsafe { Shell_NotifyIconGetRect(&id, &mut rect) };
        (hr >= 0).then(|| rect_to_xywh(rect)).flatten()
    }
}

/// The windows of the trays alive now, so a fast exit can take their icons off the
/// notification area (an icon a process leaves behind stays until the pointer passes over it).
static LIVE: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Removes every tray icon at once, from whatever thread (`NIM_DELETE` names the icon by its
/// window and id); their threads and windows go with the process.
pub(super) fn remove_all() {
    for &window in LIVE.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        // SAFETY: `data` names an icon this process added; a removed one fails harmlessly.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data(window as HWND, 0)) };
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|&w| w != self.window);
        // SAFETY: WM_CLOSE destroys the window on its own thread, which then quits its loop.
        unsafe { PostMessageW(self.window as HWND, WM_CLOSE, 0, 0) };
        if let Some(worker) = self.worker.take() { worker.join().ok(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_swap_and_destroy_icon_handles_valid_and_zero_dimensions() {
        // Zero dimensions return null without calling CreateIcon.
        assert!(create_icon(&TrayIcon::rgba(0, 0, Vec::new())).is_null());
        assert!(create_icon(&TrayIcon::rgba(0, 16, Vec::new())).is_null());
        assert!(create_icon(&TrayIcon::rgba(16, 0, Vec::new())).is_null());
        assert!(create_icon(&TrayIcon::rgba(16, 16, vec![255; 15])).is_null());

        // One pixel wide: each AND-mask row is a whole WORD, which `CreateIcon` reads in full.
        let narrow = create_icon(&TrayIcon::rgba(1, 16, [0, 0, 0, 0, 255, 255, 255, 255].repeat(8)));
        assert!(!narrow.is_null());
        // SAFETY: `narrow` was created by `create_icon` and is owned by this test.
        unsafe { assert_ne!(DestroyIcon(narrow), 0) };

        // Creating, swapping, and destroying offscreen HICONs opens no window or taskbar item.
        let first = create_icon(&TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]));
        assert!(!first.is_null());
        let slot = Cell::new(first);

        // Null replacement keeps the existing handle.
        assert!(swap_icon(&slot, ptr::null_mut()).is_none());
        assert_eq!(slot.get(), first);

        let second = create_icon(&TrayIcon::rgba(16, 16, vec![255, 64, 64, 255].repeat(16 * 16)));
        assert!(!second.is_null());
        let old = swap_icon(&slot, second);
        assert_eq!(old, Some(first));
        assert_eq!(slot.get(), second);

        // SAFETY: Both HICONs were created by `create_icon` and are owned exclusively by this test.
        unsafe {
            assert_ne!(DestroyIcon(first), 0);
            assert_ne!(DestroyIcon(second), 0);
        }
    }

    #[test]
    fn create_icon_for_size_handles_multi_scale_and_rejects_invalid_variants() {
        let multi = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4])
            .with_rgba(32, 32, vec![128; 32 * 32 * 4]);
        let small = create_icon_for_size(&multi, 16, 16);
        let large = create_icon_for_size(&multi, 32, 32);
        assert!(!small.is_null());
        assert!(!large.is_null());
        // SAFETY: Both HICONs were created by `create_icon_for_size` and are owned by this test.
        unsafe {
            assert_ne!(DestroyIcon(small), 0);
            assert_ne!(DestroyIcon(large), 0);
        }

        let bad_zero = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]).with_rgba(0, 32, Vec::new());
        assert!(create_icon_for_size(&bad_zero, 16, 16).is_null());

        let bad_len = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]).with_rgba(32, 32, vec![0; 8]);
        assert!(create_icon_for_size(&bad_len, 16, 16).is_null());

        let bad_pt = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]).point_size(0.0, 16.0);
        assert!(create_icon_for_size(&bad_pt, 16, 16).is_null());
    }

    #[test]
    fn icon_identifier_and_rect_conversion_match_win32_layout() {
        let fake_hwnd = 0x1234usize as HWND;
        let id = icon_identifier(fake_hwnd);
        assert_eq!(id.cbSize, size_of::<NOTIFYICONIDENTIFIER>() as u32);
        assert_eq!(id.hWnd, fake_hwnd);
        assert_eq!(id.uID, ICON_ID);

        assert_eq!(rect_to_xywh(RECT { left: 1720, top: 1040, right: 1752, bottom: 1080 }), Some([1720, 1040, 32, 40]));
        assert_eq!(rect_to_xywh(RECT { left: -200, top: -40, right: -168, bottom: 0 }), Some([-200, -40, 32, 40]));
        assert_eq!(rect_to_xywh(RECT { left: 10, top: 10, right: 10, bottom: 30 }), None);
        assert_eq!(rect_to_xywh(RECT { left: 30, top: 10, right: 10, bottom: 30 }), None);
        assert_eq!(rect_to_xywh(RECT { left: i32::MIN, top: 0, right: 10, bottom: 10 }), None);
    }

    #[test]
    fn menu_item_flags_set_checked_unchecked_and_grayed() {
        assert_eq!(menu_item_flags(true, None), MF_STRING);
        assert_eq!(menu_item_flags(false, None), MF_STRING | MF_GRAYED);
        assert_eq!(menu_item_flags(true, Some(true)), MF_STRING | MF_CHECKED);
        assert_eq!(menu_item_flags(true, Some(false)), MF_STRING | MF_UNCHECKED);
        assert_eq!(menu_item_flags(false, Some(true)), MF_STRING | MF_GRAYED | MF_CHECKED);
        assert_eq!(menu_item_flags(false, Some(false)), MF_STRING | MF_GRAYED | MF_UNCHECKED);
    }

    #[test]
    fn set_tip_uses_accessibility_label_when_tooltip_is_empty() {
        let decode_tip = |d: &NOTIFYICONDATAW| {
            let len = d.szTip.iter().position(|&c| c == 0).unwrap_or(d.szTip.len());
            String::from_utf16(&d.szTip[..len]).unwrap()
        };

        let mut d = data(ptr::null_mut(), NIF_TIP);
        set_tip(&mut d, super::super::win32_resolved_tip("", "Agent unavailable"));
        assert_eq!(decode_tip(&d), "Agent unavailable");

        let mut d = data(ptr::null_mut(), NIF_TIP);
        set_tip(&mut d, super::super::win32_resolved_tip("Visible tip", "Agent unavailable"));
        assert_eq!(decode_tip(&d), "Visible tip");

        let mut d = data(ptr::null_mut(), NIF_TIP);
        set_tip(&mut d, super::super::win32_resolved_tip("", ""));
        assert_eq!(decode_tip(&d), "");
    }

    #[test]
    fn menu_opened_refreshes_items_before_display_and_skips_empty() {
        let model = Arc::new(Mutex::new(Model {
            tooltip: String::new(),
            accessibility_label: String::new(),
            menu: Vec::new(),
            menu_on_primary_click: false,
            pending_icon: None,
        }));
        let events = Arc::new(Mutex::new(Vec::new()));
        let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cb_model = model.clone();
        let cb_events = events.clone();
        let cb_phase = phase.clone();
        let context = Context {
            model,
            on_event: Arc::new(move |ev| {
                cb_events.lock().unwrap().push(ev.clone());
                if ev == TrayEvent::MenuOpened {
                    let step = cb_phase.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let next = match step {
                        0 => vec![TrayItem::action("fresh", "Fresh")],
                        1 => vec![TrayItem::check("sync", "Synced", true)],
                        _ => Vec::new(),
                    };
                    cb_model.lock().unwrap().menu = next;
                }
            }),
            icon: Cell::new(ptr::null_mut()),
            taskbar_created: 0,
            showing_menu: Cell::new(false),
        };

        // Starts empty, populated lazily during MenuOpened.
        let shown = with_menu_open(&context, |items| items.to_vec());
        assert_eq!(shown, Some(vec![TrayItem::action("fresh", "Fresh")]));

        // Replaces stale items synchronously during MenuOpened.
        let shown = with_menu_open(&context, |items| items.to_vec());
        assert_eq!(shown, Some(vec![TrayItem::check("sync", "Synced", true)]));

        // Clearing the menu during MenuOpened skips display.
        let mut called_show = false;
        let shown = with_menu_open(&context, |_| {
            called_show = true;
        });
        assert_eq!(shown, None);
        assert!(!called_show);

        assert_eq!(
            *events.lock().unwrap(),
            vec![TrayEvent::MenuOpened, TrayEvent::MenuOpened, TrayEvent::MenuOpened]
        );
        assert!(!context.showing_menu.get());
    }

    #[test]
    fn menu_opened_catches_panic_and_ignores_reentrant_open() {
        let model = Arc::new(Mutex::new(Model {
            tooltip: String::new(),
            accessibility_label: String::new(),
            menu: vec![TrayItem::action("open", "Open")],
            menu_on_primary_click: false,
            pending_icon: None,
        }));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cb_calls = calls.clone();
        let context = Context {
            model,
            on_event: Arc::new(move |_| {
                cb_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                panic!("boom");
            }),
            icon: Cell::new(ptr::null_mut()),
            taskbar_created: 0,
            showing_menu: Cell::new(false),
        };

        // Panicking MenuOpened is caught, still opens the existing menu, and blocks re-entrancy.
        let mut nested = Some(());
        let shown = with_menu_open(&context, |items| {
            nested = with_menu_open(&context, |_| ());
            items.len()
        });
        assert_eq!(shown, Some(1));
        assert_eq!(nested, None);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!context.showing_menu.get());

        // Subsequent open works after the guard resets.
        let again = with_menu_open(&context, |items| items.len());
        assert_eq!(again, Some(1));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
