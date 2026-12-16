//! A window's accessibility tree through UI Automation, as Narrator and automation tools see
//! it: a UIA client on another thread finds the window's elements by AutomationId, reads their
//! names, control types and values, invokes a button and sets a field's value, and checks the
//! app saw both through its own handlers. Opens a native window, so it only runs with
//! RUNE_GUI_TESTS=1 in a desktop session (a locked one works: nothing here needs a frame on
//! screen).

#![allow(unsafe_code)]

pub fn main() { win::main() }

#[cfg(target_os = "windows")]
mod win {
    use core::ffi::c_void;
    use core::mem::{offset_of, size_of};
    use core::ptr;
    use rune::*;
    use rune_core::com::{BStr, ComInterface, ComPtr, ComResult, Guid, HResult, IUnknownVtbl, co_create};
    use std::sync::{Mutex, OnceLock, mpsc};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
    };

    struct CoGuard;

    impl Drop for CoGuard {
        fn drop(&mut self) {
            // SAFETY: Balances the successful `CoInitializeEx` (`S_OK` / `S_FALSE`) on this
            // thread after every COM interface pointer bound after this guard has dropped.
            unsafe { CoUninitialize() };
        }
    }
    use windows_sys::Win32::UI::Accessibility::{
        TreeScope, TreeScope_Descendants, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
        UIA_EditControlTypeId, UIA_InvokePatternId, UIA_PATTERN_ID, UIA_ValuePatternId,
    };
    use windows_sys::core::BSTR;

    const CLSID_CUI_AUTOMATION: Guid = Guid::from_u128(0xff48dba4_60ef_4201_aa87_54103eef594e);

    struct IUIAutomation;
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IUIAutomationVtbl {
        base: IUnknownVtbl,
        _slots_3_5: [usize; 3],
        ElementFromHandle:
            unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HResult,
        _slots_7_20: [usize; 14],
        CreateTrueCondition: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
        _slots_22_57: [usize; 36],
    }
    const _: () = {
        assert!(size_of::<IUIAutomationVtbl>() == 58 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationVtbl, ElementFromHandle) == 6 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationVtbl, CreateTrueCondition) == 21 * size_of::<usize>());
    };
    // SAFETY: `IUIAutomationVtbl` matches the exact 58-slot Windows `IUIAutomation` ABI.
    unsafe impl ComInterface for IUIAutomation {
        type Vtbl = IUIAutomationVtbl;
        const IID: Guid = Guid::from_u128(0x30cbe57d_d9d0_452a_ab13_7ac5ac4825ee);
    }

    struct IUIAutomationCondition;
    // SAFETY: `IUIAutomationCondition` is a 3-slot `IUnknown` marker interface.
    unsafe impl ComInterface for IUIAutomationCondition {
        type Vtbl = IUnknownVtbl;
        const IID: Guid = Guid::from_u128(0x352ffba8_0973_437c_a61f_f64cafd81df9);
    }

    struct IUIAutomationElement;
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IUIAutomationElementVtbl {
        base: IUnknownVtbl,
        _slots_3_5: [usize; 3],
        FindAll: unsafe extern "system" fn(
            *mut c_void,
            TreeScope,
            *mut c_void,
            *mut *mut c_void,
        ) -> HResult,
        _slots_7_13: [usize; 7],
        GetCurrentPatternAs: unsafe extern "system" fn(
            *mut c_void,
            UIA_PATTERN_ID,
            *const Guid,
            *mut *mut c_void,
        ) -> HResult,
        _slots_15_20: [usize; 6],
        CurrentControlType:
            unsafe extern "system" fn(*mut c_void, *mut UIA_CONTROLTYPE_ID) -> HResult,
        _slot_22: usize,
        CurrentName: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HResult,
        _slots_24_28: [usize; 5],
        CurrentAutomationId: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HResult,
        _slots_30_84: [usize; 55],
    }
    const _: () = {
        assert!(size_of::<IUIAutomationElementVtbl>() == 85 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationElementVtbl, FindAll) == 6 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationElementVtbl, GetCurrentPatternAs) == 14 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationElementVtbl, CurrentControlType) == 21 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationElementVtbl, CurrentName) == 23 * size_of::<usize>());
        assert!(offset_of!(IUIAutomationElementVtbl, CurrentAutomationId) == 29 * size_of::<usize>());
    };
    // SAFETY: `IUIAutomationElementVtbl` matches the exact 85-slot `IUIAutomationElement` ABI.
    unsafe impl ComInterface for IUIAutomationElement {
        type Vtbl = IUIAutomationElementVtbl;
        const IID: Guid = Guid::from_u128(0xd22108aa_8ac5_49a5_837b_37bbb3d7591e);
    }

    struct IUIAutomationElementArray;
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IUIAutomationElementArrayVtbl {
        base: IUnknownVtbl,
        Length: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
        GetElement: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HResult,
    }
    const _: () = assert!(size_of::<IUIAutomationElementArrayVtbl>() == 5 * size_of::<usize>());
    // SAFETY: `IUIAutomationElementArrayVtbl` matches the exact 5-slot ABI.
    unsafe impl ComInterface for IUIAutomationElementArray {
        type Vtbl = IUIAutomationElementArrayVtbl;
        const IID: Guid = Guid::from_u128(0x14314595_b4bc_4055_95f2_58f2e42c9855);
    }

    struct IUIAutomationInvokePattern;
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IUIAutomationInvokePatternVtbl {
        base: IUnknownVtbl,
        Invoke: unsafe extern "system" fn(*mut c_void) -> HResult,
    }
    const _: () = assert!(size_of::<IUIAutomationInvokePatternVtbl>() == 4 * size_of::<usize>());
    // SAFETY: `IUIAutomationInvokePatternVtbl` matches the exact 4-slot ABI.
    unsafe impl ComInterface for IUIAutomationInvokePattern {
        type Vtbl = IUIAutomationInvokePatternVtbl;
        const IID: Guid = Guid::from_u128(0xfb377fbe_8ea6_46d5_9c73_6499642d3059);
    }

    struct IUIAutomationValuePattern;
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IUIAutomationValuePatternVtbl {
        base: IUnknownVtbl,
        SetValue: unsafe extern "system" fn(*mut c_void, BSTR) -> HResult,
        _slots_4_7: [usize; 4],
    }
    const _: () = assert!(size_of::<IUIAutomationValuePatternVtbl>() == 8 * size_of::<usize>());
    // SAFETY: `IUIAutomationValuePatternVtbl` matches the exact 8-slot ABI.
    unsafe impl ComInterface for IUIAutomationValuePattern {
        type Vtbl = IUIAutomationValuePatternVtbl;
        const IID: Guid = Guid::from_u128(0xa94cd8b1_0844_4cd6_9d2d_640537ab39e9);
    }

    #[derive(Default)]
    struct State { presses: u32, name: TextEdit }

    static WINDOW: OnceLock<WindowHandle> = OnceLock::new();

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().gap(8.0).padding(12.0)
            .child(text("Account").key("title").role("heading").level(1))
            .child(row().key("save").role("button").focusable(true).on_press(|s: &mut State| s.presses += 1).child(text("Save")))
            .child(row().key("close").role("button").label("Close").focusable(true).on_press(|s: &mut State| s.presses += 10)
                .child(el().size(12.0, 12.0)))
            .child(text_input(&s.name, rune::tok::type_::BODY).key("name").label("Name").single_line().w(200.0).on_edit(|s: &mut State| &mut s.name))
            .child(text(format!("Pressed {} times", s.presses)).key("count"))
    }

    struct Found { name: String, id: String, control: i32, element: ComPtr<IUIAutomationElement> }

    unsafe fn get_pattern<P: ComInterface>(
        el: &ComPtr<IUIAutomationElement>,
        pattern_id: UIA_PATTERN_ID,
    ) -> ComResult<ComPtr<P>> {
        let mut out = ptr::null_mut();
        // SAFETY: `el` is a valid live `IUIAutomationElement` on this COM thread.
        unsafe { (el.vtbl().GetCurrentPatternAs)(el.as_raw(), pattern_id, &P::IID, &mut out) }
            .ok()?;
        // SAFETY: `GetCurrentPatternAs` succeeded and transferred ownership of `out` for `P::IID`.
        unsafe { ComPtr::from_raw(out) }.ok_or(HResult::E_NOINTERFACE)
    }

    fn all(uia: &ComPtr<IUIAutomation>, hwnd: isize) -> ComResult<Vec<Found>> {
        // SAFETY: COM calls on interfaces this thread created.
        unsafe {
            let mut root_raw = ptr::null_mut();
            (uia.vtbl().ElementFromHandle)(uia.as_raw(), hwnd as HWND, &mut root_raw).ok()?;
            let root = ComPtr::<IUIAutomationElement>::from_raw(root_raw).ok_or(HResult::E_FAIL)?;

            let mut cond_raw = ptr::null_mut();
            (uia.vtbl().CreateTrueCondition)(uia.as_raw(), &mut cond_raw).ok()?;
            let cond =
                ComPtr::<IUIAutomationCondition>::from_raw(cond_raw).ok_or(HResult::E_FAIL)?;

            let mut arr_raw = ptr::null_mut();
            (root.vtbl().FindAll)(root.as_raw(), TreeScope_Descendants, cond.as_raw(), &mut arr_raw)
                .ok()?;
            let found =
                ComPtr::<IUIAutomationElementArray>::from_raw(arr_raw).ok_or(HResult::E_FAIL)?;

            let mut len = 0i32;
            (found.vtbl().Length)(found.as_raw(), &mut len).ok()?;
            let mut out = Vec::new();
            for i in 0..len {
                let mut el_raw = ptr::null_mut();
                (found.vtbl().GetElement)(found.as_raw(), i, &mut el_raw).ok()?;
                let e = ComPtr::<IUIAutomationElement>::from_raw(el_raw).ok_or(HResult::E_FAIL)?;

                let mut name_raw = ptr::null();
                (e.vtbl().CurrentName)(e.as_raw(), &mut name_raw).ok()?;
                let name = BStr::from_raw(name_raw).to_string_lossy();

                let mut id_raw = ptr::null();
                (e.vtbl().CurrentAutomationId)(e.as_raw(), &mut id_raw).ok()?;
                let id = BStr::from_raw(id_raw).to_string_lossy();

                let mut control = 0;
                (e.vtbl().CurrentControlType)(e.as_raw(), &mut control).ok()?;
                out.push(Found { name, id, control, element: e });
            }
            Ok(out)
        }
    }

    fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let start = rune::time::now();
        loop {
            if let Some(v) = f() { return v; }
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn main() {
        if std::env::var_os("RUNE_GUI_TESTS").is_none() {
            println!("accessibility_windows: skipped (set RUNE_GUI_TESTS=1 in a desktop session)");
            return;
        }
        std::thread::spawn(|| { std::thread::sleep(Duration::from_secs(60)); eprintln!("timeout"); std::process::exit(2) });
        let spec = AppSpec::new("Accessible", (360.0, 240.0), State::default, view);
        let (ready_tx, ready_rx) = mpsc::channel();
        let window = &WINDOW;
        let app = App::new(spec).args(Vec::new()).keep_running().on_ready(move |w| { window.set(w.clone()).ok(); ready_tx.send(()).ok(); });
        let handle = app.handle();
        let result = std::sync::Arc::new(Mutex::new(None));
        let out = result.clone();
        std::thread::spawn(move || {
            let run = std::panic::catch_unwind(|| {
                ready_rx.recv_timeout(Duration::from_secs(10)).expect("window ready");
                // The handle reads on the window's thread.
                let (tx, rx) = mpsc::channel();
                handle.update(move |_, _| {
                    tx.send(window.get().unwrap().with_raw_handle(|raw| match raw.as_raw() {
                        rune::raw_window_handle::RawWindowHandle::Win32(h) => h.hwnd.get(),
                        _ => panic!("not Win32"),
                    }).expect("window handle")).ok();
                });
                let hwnd = rx.recv_timeout(Duration::from_secs(5)).expect("hwnd");
                // SAFETY: Initializes COM on this worker thread as multithreaded.
                let init_hr = HResult(unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) });
                assert!(
                    init_hr == HResult::S_OK || init_hr == HResult::S_FALSE,
                    "CoInitializeEx failed: {init_hr}"
                );
                let _co_guard = CoGuard;
                // SAFETY: COM is initialized on this thread for the lifetime of `_co_guard`.
                let uia: ComPtr<IUIAutomation> = unsafe {
                    co_create(&CLSID_CUI_AUTOMATION, CLSCTX_INPROC_SERVER).expect("CUIAutomation")
                };
                // The first query activates the tree; it fills in within a turn.
                let found = wait("the tree", || all(&uia, hwnd).ok().filter(|f| f.iter().any(|e| e.id == "save")));
                for f in &found { println!("accessibility_windows: {:>6} {:?} id={:?}", f.control, f.name, f.id); }
                let by = |id: &str| found.iter().find(|f| f.id == id).unwrap_or_else(|| panic!("no element {id}"));
                assert_eq!((by("save").control, by("save").name.as_str()), (UIA_ButtonControlTypeId, "Save"));
                assert_eq!(by("close").name, "Close", "an icon-only button takes its label");
                assert_eq!(by("title").name, "Account");
                assert_eq!((by("name").control, by("name").name.as_str()), (UIA_EditControlTypeId, "Name"));
                // SAFETY: COM calls on interfaces this thread created.
                unsafe {
                    let invoke: ComPtr<IUIAutomationInvokePattern> =
                        get_pattern(&by("save").element, UIA_InvokePatternId).expect("Invoke");
                    (invoke.vtbl().Invoke)(invoke.as_raw()).ok().expect("invoke");
                    let value: ComPtr<IUIAutomationValuePattern> =
                        get_pattern(&by("name").element, UIA_ValuePatternId).expect("Value");
                    let val = BStr::new("Ada").expect("BStr");
                    (value.vtbl().SetValue)(value.as_raw(), val.as_raw()).ok().expect("set value");
                }
                let state = wait("the app to see the press and the value", || {
                    let (tx, rx) = mpsc::channel();
                    handle.update(move |s, _| { tx.send((s.presses, s.name.text.clone())).ok(); });
                    rx.recv_timeout(Duration::from_secs(5)).ok().filter(|(p, n)| *p == 1 && n == "Ada")
                });
                println!("accessibility_windows: presses {} name {:?}", state.0, state.1);
                let count = wait("the label to follow", || all(&uia, hwnd).ok()?.into_iter().find(|f| f.id == "count" && f.name == "Pressed 1 times"));
                println!("accessibility_windows: {:?}", count.name);
            });
            *out.lock().unwrap() = Some(run.is_ok());
            handle.quit();
        });
        app.run();
        assert_eq!(*result.lock().unwrap(), Some(true), "accessibility_windows failed");
        println!("accessibility_windows: ok");
    }
}