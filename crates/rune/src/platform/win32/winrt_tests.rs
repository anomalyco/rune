use super::{
    AnchorReport, ModulePinState, MtaAnchorState, WINRT_PINNED_DLLS, WinRtAnchorSeam,
    WinRtAnchorSlot, anchor_with,
};

#[derive(Debug, PartialEq, Eq)]
enum Op {
    IncrementMta,
    Load(String),
    Pin(usize),
}

struct FakeSeam {
    mta: Option<usize>,
    loads: Vec<(&'static str, Option<usize>)>,
    pin_ok: Vec<(usize, bool)>,
    ops: Vec<Op>,
}

impl FakeSeam {
    fn all_ok() -> Self {
        Self {
            mta: Some(0x1001),
            loads: vec![
                ("twinapi.appcore.dll", Some(0x2000)),
                ("Windows.UI.dll", Some(0x3000)),
            ],
            pin_ok: vec![(0x2000, true), (0x3000, true)],
            ops: Vec::new(),
        }
    }
}

impl WinRtAnchorSeam for FakeSeam {
    fn increment_mta_usage(&mut self) -> Option<usize> {
        self.ops.push(Op::IncrementMta);
        self.mta
    }

    fn load_system_dll(&mut self, name: &str) -> Option<usize> {
        self.ops.push(Op::Load(name.to_string()));
        self.loads
            .iter()
            .find(|(dll, _)| dll.eq_ignore_ascii_case(name))
            .and_then(|(_, handle)| *handle)
    }

    fn pin_module(&mut self, handle: usize) -> bool {
        self.ops.push(Op::Pin(handle));
        self.pin_ok
            .iter()
            .find(|(h, _)| *h == handle)
            .is_some_and(|(_, ok)| *ok)
    }
}

#[test]
fn anchors_mta_before_loading_and_pinning_system_dlls() {
    let mut seam = FakeSeam::all_ok();
    let report = anchor_with(&mut seam);

    assert_eq!(report.mta, MtaAnchorState::Anchored { cookie: 0x1001 });
    assert!(report.is_mta_anchored());
    assert!(report.is_pinned("twinapi.appcore.dll"));
    assert!(report.is_pinned("windows.ui.dll"));
    assert_eq!(report.pin_state("unrelated.dll"), None);
    assert_eq!(
        seam.ops,
        vec![
            Op::IncrementMta,
            Op::Load("twinapi.appcore.dll".into()),
            Op::Pin(0x2000),
            Op::Load("Windows.UI.dll".into()),
            Op::Pin(0x3000),
        ]
    );
}

#[test]
fn accepts_zero_cookie_when_mta_increment_succeeds() {
    let mut seam = FakeSeam::all_ok();
    seam.mta = Some(0);
    let report = anchor_with(&mut seam);

    assert_eq!(report.mta, MtaAnchorState::Anchored { cookie: 0 });
    assert!(report.is_mta_anchored());
}

#[test]
fn missing_or_null_dll_skips_pin_without_blocking_siblings() {
    let mut seam = FakeSeam {
        mta: Some(0x1001),
        loads: vec![
            ("twinapi.appcore.dll", None),
            ("Windows.UI.dll", Some(0x3000)),
        ],
        pin_ok: vec![(0x3000, true)],
        ops: Vec::new(),
    };
    let report = anchor_with(&mut seam);

    assert_eq!(report.pin_state("twinapi.appcore.dll"), Some(ModulePinState::Missing));
    assert_eq!(report.pin_state("Windows.UI.dll"), Some(ModulePinState::Pinned));
    assert_eq!(
        seam.ops,
        vec![
            Op::IncrementMta,
            Op::Load("twinapi.appcore.dll".into()),
            Op::Load("Windows.UI.dll".into()),
            Op::Pin(0x3000),
        ]
    );

    let mut null_seam = FakeSeam {
        mta: Some(0x1001),
        loads: vec![
            ("twinapi.appcore.dll", Some(0)),
            ("Windows.UI.dll", Some(0x3000)),
        ],
        pin_ok: vec![(0x3000, true)],
        ops: Vec::new(),
    };
    let null_report = anchor_with(&mut null_seam);
    assert_eq!(null_report.pin_state("twinapi.appcore.dll"), Some(ModulePinState::Missing));
    assert!(!null_seam.ops.contains(&Op::Pin(0)));
}

#[test]
fn pin_failure_keeps_cached_reference_and_continues() {
    let mut seam = FakeSeam::all_ok();
    seam.pin_ok = vec![(0x2000, false), (0x3000, true)];
    let report = anchor_with(&mut seam);

    assert_eq!(report.pin_state("twinapi.appcore.dll"), Some(ModulePinState::HeldUnpinned));
    assert!(!report.is_pinned("twinapi.appcore.dll"));
    assert!(report.is_pinned("Windows.UI.dll"));
}

#[test]
fn mta_failure_still_pins_winrt_dlls() {
    let mut seam = FakeSeam::all_ok();
    seam.mta = None;
    let report = anchor_with(&mut seam);

    assert_eq!(report.mta, MtaAnchorState::Failed);
    assert!(!report.is_mta_anchored());
    for dll in WINRT_PINNED_DLLS {
        assert!(report.is_pinned(dll), "{dll} should still be pinned when MTA fails");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn anchor_slot_initializes_once_across_concurrent_threads() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    let slot = Arc::new(WinRtAnchorSlot::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));

    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let slot = Arc::clone(&slot);
            let calls = Arc::clone(&calls);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                slot.ensure_with(|| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    FakeSeam::all_ok()
                })
            })
        })
        .collect();

    let reports: Vec<AnchorReport> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let expected = reports[0];
    assert!(expected.is_mta_anchored());
    assert!(reports.iter().all(|r| *r == expected));
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows_live {
    use rune_core::com::HResult;
    use windows_sys::Win32::System::Com::{
        APTTYPE, APTTYPE_MTA, APTTYPEQUALIFIER, APTTYPEQUALIFIER_IMPLICIT_MTA,
        COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoFreeUnusedLibrariesEx,
        CoGetApartmentType, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    use super::super::{ModulePinState, WINRT_PINNED_DLLS, anchor_report, ensure_anchored, new_ui_settings};

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn is_module_loaded(name: &str) -> bool {
        let w = wide(name);
        // SAFETY: `w` is NUL-terminated UTF-16; `GetModuleHandleW` is a read-only loader query
        // that does not alter module reference counts.
        unsafe { !GetModuleHandleW(w.as_ptr()).is_null() }
    }

    #[test]
    fn anchor_pins_winrt_dlls_and_survives_mta_uninit_and_cofree() {
        let report = anchor_report();
        assert!(report.is_mta_anchored(), "CoIncrementMTAUsage must anchor process MTA");

        for dll in WINRT_PINNED_DLLS {
            let state = report.pin_state(dll).expect("expected dll entry");
            if state != ModulePinState::Missing {
                assert_eq!(state, ModulePinState::Pinned, "{dll} should be pinned once loaded");
                assert!(is_module_loaded(dll), "{dll} should be loaded after anchor");
            }
        }

        // Run a balanced MTA CoInitializeEx/CoUninitialize + CoFreeUnusedLibrariesEx cycle on a
        // dedicated worker thread (no GUI windows or subprocesses).
        std::thread::spawn(|| {
            // SAFETY: fresh thread with balanced `CoUninitialize` when `CoInitializeEx` succeeds.
            unsafe {
                let hr = HResult(CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32));
                let settings = new_ui_settings().ok();
                drop(settings);
                if hr.is_ok() {
                    CoUninitialize();
                }
                CoFreeUnusedLibrariesEx(0, 0);
            }
        })
        .join()
        .expect("MTA cycle worker panicked");

        for dll in WINRT_PINNED_DLLS {
            if report.is_pinned(dll) {
                assert!(
                    is_module_loaded(dll),
                    "{dll} must stay loaded across CoUninitialize and CoFreeUnusedLibrariesEx"
                );
            }
        }

        // A fresh uninitialized thread must still see the anchored implicit process MTA.
        let (apt, qual) = std::thread::spawn(|| {
            let mut apt = APTTYPE::default();
            let mut qual = APTTYPEQUALIFIER::default();
            // SAFETY: valid aligned out-pointers on a fresh thread.
            HResult(unsafe { CoGetApartmentType(&raw mut apt, &raw mut qual) })
                .ok()
                .expect("implicit process MTA must remain active after CoUninitialize");
            (apt, qual)
        })
        .join()
        .expect("apartment probe worker panicked");

        assert_eq!(apt, APTTYPE_MTA);
        assert_eq!(qual, APTTYPEQUALIFIER_IMPLICIT_MTA);
    }

    #[test]
    fn anchor_leaves_calling_thread_free_to_enter_and_leave_sta() {
        let sta_ok = std::thread::spawn(|| {
            ensure_anchored();
            // SAFETY: fresh worker thread; `ensure_anchored` must not initialize this thread's own
            // apartment, so STA `CoInitializeEx` must succeed and be balanced by `CoUninitialize`.
            unsafe {
                let hr = HResult(CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32));
                let ok = hr.is_ok();
                let settings = new_ui_settings().ok();
                drop(settings);
                if ok {
                    CoUninitialize();
                }
                ok
            }
        })
        .join()
        .expect("STA worker panicked");

        assert!(sta_ok, "ensure_anchored must not lock the calling thread into MTA");

        // After the STA thread tears down, implicit MTA must still be active on other threads.
        let apt = std::thread::spawn(|| {
            let mut apt = APTTYPE::default();
            let mut qual = APTTYPEQUALIFIER::default();
            // SAFETY: valid aligned out-pointers on a fresh thread.
            HResult(unsafe { CoGetApartmentType(&raw mut apt, &raw mut qual) })
                .ok()
                .expect("implicit process MTA must survive STA CoUninitialize");
            apt
        })
        .join()
        .expect("post-STA probe worker panicked");

        assert_eq!(apt, APTTYPE_MTA);
    }
}
