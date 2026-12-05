use windows::Win32::Foundation::{E_FAIL, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GetWindowDisplayAffinity, GetWindowLongPtrW,
    IsWindowVisible, SendMessageW, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_NCDESTROY, WM_NULL,
    WM_USER, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use super::{
    ComInitOutcome, SubclassAction, TaskbarListSeam, apply_ex_style, apply_hwnd_skip_taskbar,
    apply_taskbar_list_with, classify_com_init, classify_skip_taskbar_message, configure_hwnd,
    set_hwnd_exclude_from_capture, set_hwnd_skip_taskbar, taskbar_button_created_msg,
    taskbar_created_msg,
};
use crate::WindowsWindowOptions;

/// A top-level Win32 window created without `WS_VISIBLE` and never shown.
struct HiddenHwnd(HWND);

#[allow(unsafe_code)]
impl HiddenHwnd {
    fn new(ex_style: u32) -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: system STATIC class with no parent, menu, or WS_VISIBLE; never shown and
        // destroyed in Drop on the same thread.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                64,
                64,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed");
        // SAFETY: `hwnd` is a live window just created by `CreateWindowExW` on this thread.
        let visible = unsafe { IsWindowVisible(hwnd) };
        assert_eq!(visible, 0, "test window must remain hidden");
        Self(hwnd)
    }

    fn ex_style(&self) -> u32 {
        // SAFETY: `self.0` is a live window owned by this thread.
        unsafe { GetWindowLongPtrW(self.0, GWL_EXSTYLE) as u32 }
    }

    fn display_affinity(&self) -> u32 {
        let mut affinity = u32::MAX;
        // SAFETY: `self.0` is a live top-level window owned by this thread; `affinity` is a valid u32 out-parameter.
        let ok = unsafe { GetWindowDisplayAffinity(self.0, &mut affinity) };
        assert_ne!(ok, 0, "GetWindowDisplayAffinity failed");
        affinity
    }
}

#[allow(unsafe_code)]
impl Drop for HiddenHwnd {
    fn drop(&mut self) {
        // SAFETY: destroys the test window created on this thread.
        unsafe { DestroyWindow(self.0) };
    }
}

struct RecordingTaskbarSeam {
    init_outcome: ComInitOutcome,
    create_ok: bool,
    hr_init_ok: bool,
    tab_ok: bool,
    events: Vec<&'static str>,
}

impl RecordingTaskbarSeam {
    fn new(init_outcome: ComInitOutcome) -> Self {
        Self {
            init_outcome,
            create_ok: true,
            hr_init_ok: true,
            tab_ok: true,
            events: Vec::new(),
        }
    }
}

impl TaskbarListSeam for RecordingTaskbarSeam {
    type List = ();

    fn com_init(&mut self) -> ComInitOutcome {
        self.events.push("com_init");
        self.init_outcome
    }

    fn create_list(&mut self) -> Option<Self::List> {
        self.events.push("create_list");
        self.create_ok.then_some(())
    }

    fn hr_init(&mut self, (): &Self::List) -> bool {
        self.events.push("hr_init");
        self.hr_init_ok
    }

    fn delete_tab(&mut self, (): &Self::List, _hwnd: HWND) -> bool {
        self.events.push("delete_tab");
        self.tab_ok
    }

    fn add_tab(&mut self, (): &Self::List, _hwnd: HWND) -> bool {
        self.events.push("add_tab");
        self.tab_ok
    }

    fn drop_list(&mut self, (): Self::List) {
        self.events.push("drop_list");
    }

    fn com_uninit(&mut self) {
        self.events.push("com_uninit");
    }
}

#[test]
fn apply_ex_style_toggles_only_requested_bits_and_clears_appwindow_for_tool_windows() {
    let base = WS_EX_APPWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP;
    assert_eq!(apply_ex_style(base, false, false), base);
    assert_eq!(apply_ex_style(base, true, false), base | WS_EX_NOACTIVATE);
    assert_eq!(
        apply_ex_style(base, false, true),
        (base | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
    );
    assert_eq!(
        apply_ex_style(base, true, true),
        (base | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
    );
}

#[test]
fn configure_hwnd_default_options_leave_styles_and_affinity_unchanged() {
    let win = HiddenHwnd::new(WS_EX_APPWINDOW);
    let before = win.ex_style();
    configure_hwnd(win.0, &WindowsWindowOptions::default(), None);
    assert_eq!(win.ex_style(), before);
    assert_eq!(win.display_affinity(), WDA_NONE);
}

#[test]
fn configure_hwnd_applies_no_activate_tool_window_and_capture_exclusion() {
    let win = HiddenHwnd::new(WS_EX_APPWINDOW);
    let opts = WindowsWindowOptions::default()
        .no_activate(true)
        .tool_window(true)
        .exclude_from_capture(true);
    configure_hwnd(win.0, &opts, None);

    let ex = win.ex_style();
    assert_ne!(ex & WS_EX_NOACTIVATE, 0, "WS_EX_NOACTIVATE should be set");
    assert_ne!(ex & WS_EX_TOOLWINDOW, 0, "WS_EX_TOOLWINDOW should be set");
    assert_eq!(ex & WS_EX_APPWINDOW, 0, "WS_EX_APPWINDOW should be cleared for tool_window");
    assert_eq!(win.display_affinity(), WDA_EXCLUDEFROMCAPTURE);
    // SAFETY: `win.0` is a live window owned by this thread.
    #[allow(unsafe_code)]
    let visible = unsafe { IsWindowVisible(win.0) };
    assert_eq!(visible, 0, "configuring styles must not show the hidden window");
}

#[test]
fn set_hwnd_exclude_from_capture_transitions_between_excluded_and_none() {
    let win = HiddenHwnd::new(0);
    assert_eq!(win.display_affinity(), WDA_NONE);
    assert!(set_hwnd_exclude_from_capture(win.0, true));
    assert_eq!(win.display_affinity(), WDA_EXCLUDEFROMCAPTURE);
    assert!(set_hwnd_exclude_from_capture(win.0, false));
    assert_eq!(win.display_affinity(), WDA_NONE);
    assert!(set_hwnd_exclude_from_capture(win.0, true));
    assert_eq!(win.display_affinity(), WDA_EXCLUDEFROMCAPTURE);
}

#[test]
fn configure_hwnd_portable_exclude_from_capture_overrides_windows_option() {
    let win = HiddenHwnd::new(0);
    let opts = WindowsWindowOptions::default().exclude_from_capture(false);
    configure_hwnd(win.0, &opts, Some(true));
    assert_eq!(win.display_affinity(), WDA_EXCLUDEFROMCAPTURE);

    let opts_true = WindowsWindowOptions::default().exclude_from_capture(true);
    configure_hwnd(win.0, &opts_true, Some(false));
    assert_eq!(win.display_affinity(), WDA_NONE);
}

#[test]
fn classify_com_init_balances_uninit_for_s_ok_and_s_false_only() {
    assert_eq!(classify_com_init(S_OK), ComInitOutcome::InitializedNeedsUninit);
    assert_eq!(classify_com_init(S_FALSE), ComInitOutcome::InitializedNeedsUninit);
    assert_eq!(
        classify_com_init(RPC_E_CHANGED_MODE),
        ComInitOutcome::AlreadyInitializedOtherMode
    );
    assert_eq!(classify_com_init(E_FAIL), ComInitOutcome::Failed);
}

#[test]
fn apply_taskbar_list_with_orders_hr_init_tab_call_drop_and_com_uninit() {
    let fake_hwnd = 1usize as HWND;

    let mut delete_seam = RecordingTaskbarSeam::new(ComInitOutcome::InitializedNeedsUninit);
    assert!(apply_taskbar_list_with(fake_hwnd, true, &mut delete_seam));
    assert_eq!(
        delete_seam.events,
        ["com_init", "create_list", "hr_init", "delete_tab", "drop_list", "com_uninit"]
    );

    let mut add_seam = RecordingTaskbarSeam::new(ComInitOutcome::InitializedNeedsUninit);
    assert!(apply_taskbar_list_with(fake_hwnd, false, &mut add_seam));
    assert_eq!(
        add_seam.events,
        ["com_init", "create_list", "hr_init", "add_tab", "drop_list", "com_uninit"]
    );

    let mut changed_mode = RecordingTaskbarSeam::new(ComInitOutcome::AlreadyInitializedOtherMode);
    assert!(apply_taskbar_list_with(fake_hwnd, true, &mut changed_mode));
    assert_eq!(
        changed_mode.events,
        ["com_init", "create_list", "hr_init", "delete_tab", "drop_list"]
    );

    let mut failed_init = RecordingTaskbarSeam::new(ComInitOutcome::Failed);
    assert!(!apply_taskbar_list_with(fake_hwnd, true, &mut failed_init));
    assert_eq!(failed_init.events, ["com_init"]);

    let mut create_failed = RecordingTaskbarSeam::new(ComInitOutcome::InitializedNeedsUninit);
    create_failed.create_ok = false;
    assert!(!apply_taskbar_list_with(fake_hwnd, true, &mut create_failed));
    assert_eq!(create_failed.events, ["com_init", "create_list", "com_uninit"]);

    let mut hr_init_failed = RecordingTaskbarSeam::new(ComInitOutcome::InitializedNeedsUninit);
    hr_init_failed.hr_init_ok = false;
    assert!(!apply_taskbar_list_with(fake_hwnd, true, &mut hr_init_failed));
    assert_eq!(
        hr_init_failed.events,
        ["com_init", "create_list", "hr_init", "drop_list", "com_uninit"]
    );

    let mut null_seam = RecordingTaskbarSeam::new(ComInitOutcome::InitializedNeedsUninit);
    assert!(!apply_taskbar_list_with(std::ptr::null_mut(), true, &mut null_seam));
    assert!(null_seam.events.is_empty());
}

#[test]
fn classify_skip_taskbar_message_handles_taskbar_restart_button_created_and_destroy() {
    assert_eq!(
        classify_skip_taskbar_message(WM_NCDESTROY, 0xC001, 0xC002),
        SubclassAction::RemoveOnDestroy
    );
    assert_eq!(
        classify_skip_taskbar_message(0xC001, 0xC001, 0xC002),
        SubclassAction::ReapplyAfterDefault
    );
    assert_eq!(
        classify_skip_taskbar_message(0xC002, 0xC001, 0xC002),
        SubclassAction::ReapplyAfterDefault
    );
    // Registration failure (0) must never falsely match WM_NULL.
    assert_eq!(
        classify_skip_taskbar_message(WM_NULL, 0, 0),
        SubclassAction::PassThrough
    );
    assert_eq!(
        classify_skip_taskbar_message(WM_USER + 1, 0xC001, 0xC002),
        SubclassAction::PassThrough
    );
}

#[test]
fn configure_hwnd_skip_taskbar_preserves_ex_style_without_tool_window() {
    let win = HiddenHwnd::new(WS_EX_APPWINDOW);
    let before = win.ex_style();
    let opts = WindowsWindowOptions::default().skip_taskbar(true);
    configure_hwnd(win.0, &opts, None);

    let after = win.ex_style();
    assert_eq!(after, before, "skip_taskbar must not alter GWL_EXSTYLE");
    assert_eq!(after & WS_EX_TOOLWINDOW, 0, "skip_taskbar must not set WS_EX_TOOLWINDOW");
    assert_ne!(after & WS_EX_APPWINDOW, 0, "skip_taskbar must preserve WS_EX_APPWINDOW");
    assert_eq!(win.display_affinity(), WDA_NONE);
    // SAFETY: `win.0` is a live window owned by this thread.
    #[allow(unsafe_code)]
    let visible = unsafe { IsWindowVisible(win.0) };
    assert_eq!(visible, 0, "skip_taskbar must not show the hidden window");
}

#[test]
fn apply_hwnd_skip_taskbar_exercises_real_com_and_taskbar_restart_messages() {
    assert!(!set_hwnd_skip_taskbar(std::ptr::null_mut(), true));
    assert!(!apply_hwnd_skip_taskbar(std::ptr::null_mut(), true));

    let win = HiddenHwnd::new(WS_EX_APPWINDOW);
    let before = win.ex_style();

    // `DeleteTab` and `AddTab` on a live HWND leave `GWL_EXSTYLE` untouched and never show the
    // hidden window; Explorer restart (`TaskbarCreated`) and button recreation
    // (`TaskbarButtonCreated`) re-apply safely through the installed subclass.
    let _ = apply_hwnd_skip_taskbar(win.0, true);
    let created_msg = taskbar_created_msg();
    let button_msg = taskbar_button_created_msg();
    assert_ne!(created_msg, 0, "RegisterWindowMessageW(\"TaskbarCreated\") should succeed");
    assert_ne!(
        button_msg, 0,
        "RegisterWindowMessageW(\"TaskbarButtonCreated\") should succeed"
    );
    // SAFETY: `win.0` is a live window owned by this thread; registered taskbar messages carry no
    // pointer payloads.
    #[allow(unsafe_code)]
    unsafe {
        SendMessageW(win.0, created_msg, 0, 0);
        SendMessageW(win.0, button_msg, 0, 0);
    }
    assert_eq!(win.ex_style(), before, "TaskbarCreated re-apply must not set WS_EX_TOOLWINDOW");

    let _ = apply_hwnd_skip_taskbar(win.0, false);
    assert_eq!(win.ex_style(), before, "AddTab must not alter GWL_EXSTYLE");
    // SAFETY: `win.0` is a live window owned by this thread.
    #[allow(unsafe_code)]
    let visible = unsafe { IsWindowVisible(win.0) };
    assert_eq!(visible, 0, "skip_taskbar transitions must leave hidden window hidden");
}

#[test]
fn set_hwnd_skip_taskbar_tolerates_already_initialized_mta_thread() {
    let handle = std::thread::spawn(|| {
        // SAFETY: dedicated thread with no prior COM initialization; balanced by `CoUninitialize`
        // below after `HiddenHwnd` drops.
        #[allow(unsafe_code)]
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert!(hr.is_ok(), "MTA CoInitializeEx should succeed on a fresh thread: {hr:?}");
        {
            let win = HiddenHwnd::new(WS_EX_APPWINDOW);
            let before = win.ex_style();
            let _ = set_hwnd_skip_taskbar(win.0, true);
            let _ = set_hwnd_skip_taskbar(win.0, false);
            assert_eq!(win.ex_style(), before);
        }
        // If `set_hwnd_skip_taskbar` erroneously called `CoUninitialize` on `RPC_E_CHANGED_MODE`,
        // COM would already be torn down here. Calling `CoInitializeEx(COINIT_MULTITHREADED)`
        // again must report `S_FALSE` (still initialized) before we uninitialize both refs.
        // SAFETY: pairs with the initial MTA `CoInitializeEx` above.
        #[allow(unsafe_code)]
        unsafe {
            let still_mta = CoInitializeEx(None, COINIT_MULTITHREADED);
            assert_eq!(
                still_mta, S_FALSE,
                "set_hwnd_skip_taskbar must not call CoUninitialize on RPC_E_CHANGED_MODE"
            );
            CoUninitialize();
            CoUninitialize();
        }
    });
    handle.join().expect("MTA skip_taskbar thread panicked");
}