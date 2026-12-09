use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use super::*;

const HRESULT_E_FAIL: i32 = 0x8000_4005_u32 as i32;
const HRESULT_E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
const HRESULT_E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
const HRESULT_ERROR_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

#[test]
fn setting_error_maps_only_error_not_found_to_allowed() {
    assert_eq!(
        permission_from_setting_error_code(HRESULT_ERROR_NOT_FOUND),
        Permission::Allowed
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_ERROR_FILE_NOT_FOUND),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_E_ACCESSDENIED),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_E_FAIL),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_RPC_E_CHANGED_MODE),
        Permission::Unavailable
    );
    assert_eq!(
        permission_from_setting_error_code(HRESULT_S_OK),
        Permission::Unavailable
    );
}

#[test]
fn classify_apartment_init_follows_com_balancing_contract() {
    assert_eq!(
        classify_apartment_init(HRESULT_S_OK),
        ApartmentInit::InitializedNeedsUninit
    );
    assert_eq!(
        classify_apartment_init(HRESULT_S_FALSE),
        ApartmentInit::InitializedNeedsUninit
    );
    assert_eq!(
        classify_apartment_init(HRESULT_RPC_E_CHANGED_MODE),
        ApartmentInit::AlreadyInitializedOtherMode
    );
    assert_eq!(
        classify_apartment_init(HRESULT_E_FAIL),
        ApartmentInit::Failed
    );
    assert_eq!(
        classify_apartment_init(HRESULT_E_OUTOFMEMORY),
        ApartmentInit::Failed
    );
}

#[test]
fn apartment_guard_uninitializes_on_s_ok_and_s_false() {
    for hr in [HRESULT_S_OK, HRESULT_S_FALSE] {
        let uninit_calls = Cell::new(0usize);
        {
            let guard = ApartmentGuard::enter(|| hr, || uninit_calls.set(uninit_calls.get() + 1))
                .expect("S_OK and S_FALSE must yield an active guard");
            assert!(guard.needs_uninit());
            assert_eq!(uninit_calls.get(), 0);
        }
        assert_eq!(uninit_calls.get(), 1);
    }
}

#[test]
fn apartment_guard_skips_uninit_on_rpc_e_changed_mode() {
    let uninit_calls = Cell::new(0usize);
    {
        let guard = ApartmentGuard::enter(
            || HRESULT_RPC_E_CHANGED_MODE,
            || uninit_calls.set(uninit_calls.get() + 1),
        )
        .expect("RPC_E_CHANGED_MODE reuses existing apartment");
        assert!(!guard.needs_uninit());
        assert_eq!(uninit_calls.get(), 0);
    }
    assert_eq!(uninit_calls.get(), 0);
}

#[test]
fn apartment_guard_returns_none_and_skips_uninit_on_failure() {
    for hr in [
        HRESULT_E_OUTOFMEMORY,
        HRESULT_E_FAIL,
        HRESULT_E_ACCESSDENIED,
    ] {
        let uninit_calls = Cell::new(0usize);
        let guard = ApartmentGuard::enter(|| hr, || uninit_calls.set(uninit_calls.get() + 1));
        assert!(guard.is_none());
        assert_eq!(uninit_calls.get(), 0);
    }
}

#[test]
fn apartment_guard_uninitializes_after_local_resources_on_unwind() {
    struct LocalResource {
        events: Rc<RefCell<Vec<&'static str>>>,
    }
    impl Drop for LocalResource {
        fn drop(&mut self) {
            self.events.borrow_mut().push("resource_drop");
        }
    }

    let events = Rc::new(RefCell::new(Vec::new()));
    let unwind_events = Rc::clone(&events);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let uninit_events = Rc::clone(&unwind_events);
        let _guard = ApartmentGuard::enter(
            || HRESULT_S_OK,
            move || uninit_events.borrow_mut().push("apartment_uninit"),
        )
        .expect("guard");
        let _resource = LocalResource {
            events: Rc::clone(&unwind_events),
        };
        panic!("simulated failure inside WinRT scope");
    }));
    assert!(result.is_err());
    assert_eq!(*events.borrow(), vec!["resource_drop", "apartment_uninit"]);
}

#[test]
fn write_app_id_values_preserves_existing_icon_uri_when_omitted() {
    let mut reg = BTreeMap::from([
        ("DisplayName".to_owned(), "Old Name".to_owned()),
        (
            "IconUri".to_owned(),
            r"C:\Program Files\App\installer.ico".to_owned(),
        ),
    ]);
    let identity = Identity::new("com.example.app", "New Name");

    let res = write_app_id_values(
        &identity,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    );

    assert_eq!(res, Ok(()));
    assert_eq!(reg.get("DisplayName").map(String::as_str), Some("New Name"));
    assert_eq!(
        reg.get("IconUri").map(String::as_str),
        Some(r"C:\Program Files\App\installer.ico")
    );
}

#[test]
fn write_app_id_values_sets_and_replaces_icon_uri_when_provided() {
    let mut reg = BTreeMap::new();
    let first = Identity::new("com.example.app", "Example").icon(r"C:\app\first.png");
    write_app_id_values(
        &first,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    )
    .expect("initial registration succeeds");
    assert_eq!(
        reg.get("IconUri").map(String::as_str),
        Some(r"C:\app\first.png")
    );

    let second = Identity::new("com.example.app", "").icon(r"C:\app\second.ico");
    write_app_id_values(
        &second,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    )
    .expect("update succeeds");
    assert_eq!(
        reg.get("DisplayName").map(String::as_str),
        Some("com.example.app")
    );
    assert_eq!(
        reg.get("IconUri").map(String::as_str),
        Some(r"C:\app\second.ico")
    );
}

#[test]
fn write_app_id_values_leaves_icon_uri_absent_on_fresh_key_when_omitted() {
    let mut reg = BTreeMap::new();
    let identity = Identity::new("com.example.dev", "Example Dev");

    write_app_id_values(
        &identity,
        |k, v| -> Result<(), &'static str> {
            reg.insert(k.to_owned(), v.to_owned());
            Ok(())
        },
        |k, e| format!("{k}: {e}"),
    )
    .expect("fresh registration succeeds");

    assert_eq!(
        reg.get("DisplayName").map(String::as_str),
        Some("Example Dev")
    );
    assert!(!reg.contains_key("IconUri"));
}

#[test]
fn write_app_id_values_propagates_errors_without_continuing() {
    let mut written = Vec::new();
    let identity = Identity::new("com.example.app", "Example").icon(r"C:\app\icon.png");

    let display_err = write_app_id_values(
        &identity,
        |k, _| -> Result<(), &'static str> {
            written.push(k.to_owned());
            Err("access denied")
        },
        |k, e| format!("{k}: {e}"),
    );
    assert_eq!(display_err, Err("DisplayName: access denied".to_owned()));
    assert_eq!(written, vec!["DisplayName"]);

    written.clear();
    let icon_err = write_app_id_values(
        &identity,
        |k, _| -> Result<(), &'static str> {
            written.push(k.to_owned());
            if k == "IconUri" {
                Err("disk full")
            } else {
                Ok(())
            }
        },
        |k, e| format!("{k}: {e}"),
    );
    assert_eq!(icon_err, Err("IconUri: disk full".to_owned()));
    assert_eq!(written, vec!["DisplayName", "IconUri"]);
}
