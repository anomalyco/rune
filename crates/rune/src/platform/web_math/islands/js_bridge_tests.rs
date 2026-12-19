use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune_json::Value;

use super::js_bridge::{
    ActiveIslandSlot, DEFAULT_EVENT_DETAIL_JSON, DEFAULT_ISLAND_SIZE, DEFAULT_PROPS_JSON,
    JsIslandRegistry, UNMOUNTED_ERROR, encode_event_value, normalize_event_detail_json,
    normalize_props_json, parse_props_value, validate_event_type, validate_island_name,
};

#[test]
fn validates_island_names_and_event_types() {
    assert_eq!(validate_island_name("composer"), Ok("composer"));
    assert_eq!(validate_island_name("panel:v2/main"), Ok("panel:v2/main"));
    assert!(validate_island_name("").is_err());
    assert!(validate_island_name("   \t\n").is_err());
    assert!(validate_island_name("bad\0name").is_err());

    assert_eq!(validate_event_type("rune-action"), Ok("rune-action"));
    assert!(validate_event_type("").is_err());
    assert!(validate_event_type("  ").is_err());
    assert!(validate_event_type("bad\0event").is_err());
}

#[test]
fn normalizes_props_and_event_detail_defaults() {
    assert_eq!(DEFAULT_PROPS_JSON, "{}");
    assert_eq!(DEFAULT_EVENT_DETAIL_JSON, "null");
    assert!(DEFAULT_ISLAND_SIZE.0.is_finite() && DEFAULT_ISLAND_SIZE.0 > 0.0);
    assert!(DEFAULT_ISLAND_SIZE.1.is_finite() && DEFAULT_ISLAND_SIZE.1 > 0.0);
    assert!(!UNMOUNTED_ERROR.is_empty());

    assert_eq!(normalize_props_json(None), "{}");
    assert_eq!(normalize_props_json(Some("")), "{}");
    assert_eq!(normalize_props_json(Some(" \n\t ")), "{}");
    assert_eq!(normalize_props_json(Some("null")), "null");
    assert_eq!(normalize_props_json(Some(r#"{"count":3}"#)), r#"{"count":3}"#);

    assert_eq!(normalize_event_detail_json(""), "null");
    assert_eq!(normalize_event_detail_json("   "), "null");
    assert_eq!(normalize_event_detail_json(r#"{"ok":true}"#), r#"{"ok":true}"#);
}

#[test]
fn parses_props_and_encodes_events_with_rune_json() {
    let parsed = parse_props_value(r#"{"label":"Inbox","count":7,"active":true}"#).unwrap();
    assert_eq!(parsed.get("label").and_then(Value::as_str), Some("Inbox"));
    assert_eq!(parsed.get("count").and_then(Value::as_i64), Some(7));
    assert!(parse_props_value("{not valid json").is_err());
    assert!(parse_props_value("").is_err());

    let detail = Value::Object(vec![
        ("count".into(), Value::Int(8)),
        ("note".into(), Value::String("saved".into())),
    ]);
    let encoded = encode_event_value(&detail).unwrap();
    let round_trip = parse_props_value(&encoded).unwrap();
    assert_eq!(round_trip.get("count").and_then(Value::as_i64), Some(8));
    assert_eq!(round_trip.get("note").and_then(Value::as_str), Some("saved"));
}

#[test]
fn registry_supports_register_replace_unregister_and_reentrant_mount() {
    let registry: Rc<RefCell<JsIslandRegistry<&'static str, String>>> = Rc::default();

    assert!(
        registry
            .borrow_mut()
            .register("   ".into(), Rc::new(|_, _| Ok(String::new())))
            .is_err()
    );
    assert!(registry.borrow().get("missing").is_none());

    let prev = registry
        .borrow_mut()
        .register(
            "counter".into(),
            Rc::new(|host, props| Ok(format!("v1:{host}:{props}"))),
        )
        .unwrap();
    assert!(prev.is_none());

    let child_reg = Rc::clone(&registry);
    let prev = registry
        .borrow_mut()
        .register(
            "counter".into(),
            Rc::new(move |host, props| {
                // Re-entrantly read and register while mounting to ensure the outer borrow ended.
                let nested = child_reg.borrow_mut().register(
                    "badge".into(),
                    Rc::new(|h, p| Ok(format!("badge:{h}:{p}"))),
                )?;
                assert!(nested.is_none());
                Ok(format!("v2:{host}:{props}"))
            }),
        )
        .unwrap();
    assert!(prev.is_some());
    drop(prev);

    let factory = registry.borrow().get("counter").unwrap();
    assert_eq!(factory("host-a", "{}").unwrap(), "v2:host-a:{}");

    let badge = registry.borrow().get("badge").unwrap();
    assert_eq!(badge("host-b", "1").unwrap(), "badge:host-b:1");

    let removed = registry.borrow_mut().unregister("counter");
    assert!(removed.is_some());
    drop(removed);
    assert!(registry.borrow().get("counter").is_none());
    assert!(registry.borrow_mut().unregister("counter").is_none());
}

#[test]
fn active_slot_handles_updates_multiple_islands_and_idempotent_unmount() {
    trait MockMounted {
        fn push_update(&self, json: &str);
        fn unmount_once(&self);
    }

    struct MockIsland {
        updates: RefCell<Vec<String>>,
        unmounts: Cell<u32>,
    }

    impl MockMounted for MockIsland {
        fn push_update(&self, json: &str) {
            self.updates.borrow_mut().push(json.into());
        }

        fn unmount_once(&self) {
            self.unmounts.set(self.unmounts.get() + 1);
        }
    }

    struct Cleanup(Rc<Cell<u32>>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let cleaned_a = Rc::new(Cell::new(0));
    let cleaned_b = Rc::new(Cell::new(0));
    let island_a = Rc::new(MockIsland {
        updates: RefCell::default(),
        unmounts: Cell::new(0),
    });
    let island_b = Rc::new(MockIsland {
        updates: RefCell::default(),
        unmounts: Cell::new(0),
    });

    let dyn_a: Rc<dyn MockMounted> = Rc::clone(&island_a) as Rc<dyn MockMounted>;
    let dyn_b: Rc<dyn MockMounted> = Rc::clone(&island_b) as Rc<dyn MockMounted>;
    let slot_a = RefCell::new(ActiveIslandSlot::new(dyn_a, Cleanup(Rc::clone(&cleaned_a))));
    let slot_b = RefCell::new(ActiveIslandSlot::new(dyn_b, Cleanup(Rc::clone(&cleaned_b))));

    // Cloned Rc allows an update to unmount its own slot re-entrantly without BorrowMutError.
    let active_a = slot_a.borrow().mounted().unwrap();
    active_a.push_update(r#"{"n":1}"#);
    if let Some((mounted, cleanup)) = slot_a.borrow_mut().take() {
        mounted.unmount_once();
        drop(cleanup);
    }
    drop(active_a);

    assert!(slot_a.borrow().mounted().is_none());
    assert!(slot_a.borrow_mut().take().is_none());
    assert_eq!(island_a.unmounts.get(), 1);
    assert_eq!(cleaned_a.get(), 1);
    assert_eq!(&*island_a.updates.borrow(), &[r#"{"n":1}"#]);

    // Sibling island stays live and unaffected until its own unmount.
    let active_b = slot_b.borrow().mounted().unwrap();
    active_b.push_update(r#"{"n":2}"#);
    assert_eq!(island_b.unmounts.get(), 0);
    assert_eq!(cleaned_b.get(), 0);
}
