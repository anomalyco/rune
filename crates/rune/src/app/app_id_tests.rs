use std::borrow::Cow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{app_id, app_id_in, set_app_id_in};

#[test]
fn app_id_slot_accepts_static_str_and_first_call_wins() {
    let slot = OnceLock::new();
    assert_eq!(app_id_in(&slot), None);

    set_app_id_in(&slot, "dev.example.static");
    assert_eq!(app_id_in(&slot), Some("dev.example.static"));

    set_app_id_in(&slot, "dev.example.second");
    set_app_id_in(&slot, String::from("dev.example.third"));
    assert_eq!(app_id_in(&slot), Some("dev.example.static"));
}

#[test]
fn app_id_slot_accepts_owned_string_and_first_call_wins() {
    let slot = OnceLock::new();
    let suffix = "dev";
    let built = format!("dev.example.app-{suffix}");

    set_app_id_in(&slot, built);
    assert_eq!(app_id_in(&slot), Some("dev.example.app-dev"));

    set_app_id_in(&slot, "dev.example.other");
    set_app_id_in(&slot, String::from("dev.example.another"));
    assert_eq!(app_id_in(&slot), Some("dev.example.app-dev"));
}

#[test]
fn app_id_slot_accepts_non_static_str_cow_and_boxed_str() {
    let slot = OnceLock::new();
    {
        let local = String::from("dev.example.local-slice");
        let slice: &str = local.as_str();
        set_app_id_in(&slot, slice);
    }
    assert_eq!(app_id_in(&slot), Some("dev.example.local-slice"));

    let cow_borrowed = OnceLock::new();
    set_app_id_in(&cow_borrowed, Cow::Borrowed("dev.example.cow-borrowed"));
    assert_eq!(app_id_in(&cow_borrowed), Some("dev.example.cow-borrowed"));

    let cow_owned = OnceLock::new();
    set_app_id_in(&cow_owned, Cow::Owned(String::from("dev.example.cow-owned")));
    assert_eq!(app_id_in(&cow_owned), Some("dev.example.cow-owned"));

    let boxed = OnceLock::new();
    set_app_id_in(&boxed, Box::<str>::from("dev.example.boxed"));
    assert_eq!(app_id_in(&boxed), Some("dev.example.boxed"));
}

#[test]
fn app_id_slot_skips_conversion_after_first_call() {
    struct CountingId<'a> {
        value: &'a str,
        conversions: &'a AtomicUsize,
    }

    impl From<CountingId<'_>> for String {
        fn from(id: CountingId<'_>) -> Self {
            id.conversions.fetch_add(1, Ordering::Relaxed);
            id.value.to_owned()
        }
    }

    let slot = OnceLock::new();
    let conversions = AtomicUsize::new(0);

    set_app_id_in(&slot, CountingId { value: "dev.example.first", conversions: &conversions });
    set_app_id_in(&slot, CountingId { value: "dev.example.second", conversions: &conversions });

    assert_eq!(app_id_in(&slot), Some("dev.example.first"));
    assert_eq!(conversions.load(Ordering::Relaxed), 1);
}

#[test]
fn set_app_id_public_signature_accepts_static_and_owned_types() {
    // Compile-time checks against the public API without mutating process-global APP_ID.
    let _: fn(&'static str) = crate::set_app_id;
    let _: fn(String) = crate::set_app_id;
    let _: fn(Cow<'static, str>) = crate::set_app_id;
    let _: fn(Box<str>) = crate::set_app_id;
    let _: fn() -> Option<&'static str> = app_id;

    fn _accepts_non_static_str(id: &str) {
        crate::set_app_id(id);
    }
}
