use super::{DuplicateKey, FakeStrictEnv, resolve_strict};
use crate::{App, AppSpec, Cx, El, Env, GrowthSpec, OverlayTarget, Runtime, ScrollSpec, col, el};

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else {
        String::new()
    }
}

fn duplicate_chips_view(duplicate: &bool, _: &mut Cx<bool>) -> El {
    let second_key = if *duplicate { "chip-rust" } else { "chip-go" };
    col().key("row").size(200.0, 120.0).children([
        el().key("chip-rust").size(40.0, 20.0),
        el().key(second_key).size(40.0, 20.0),
        el().key("chip-other").size(40.0, 20.0),
    ])
}

#[test]
fn duplicate_keys_report_across_independent_runtimes_without_warn_once_silencing() {
    // First runtime triggers warn_once for "chip-rust".
    let mut rt1 = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
    rt1.frame(0.0);
    assert_eq!(rt1.duplicate_keys().len(), 1, "{:?}", rt1.duplicate_keys());
    let first = &rt1.duplicate_keys()[0];
    assert_eq!(first.key, "chip-rust");
    assert_eq!(first.parent_path, "row");
    assert_eq!(first.sibling_count, 3);
    assert!(first.message.contains("\"chip-rust\""), "{}", first.message);
    assert!(first.message.contains("\"row\""), "{}", first.message);

    // Second independent headless runtime using the exact same duplicate key still records it,
    // even though process/thread warn_once already printed for "chip-rust".
    let mut rt2 = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
    rt2.frame(0.0);
    assert_eq!(rt2.duplicate_keys().len(), 1, "{:?}", rt2.duplicate_keys());
    assert_eq!(rt2.duplicate_keys()[0].key, "chip-rust");
    assert_eq!(rt2.duplicate_keys()[0].parent_path, "row");
    assert_eq!(rt2.duplicate_keys()[0].sibling_count, 3);

    // take_duplicate_keys drains the buffer.
    let taken: Vec<DuplicateKey> = rt2.take_duplicate_keys();
    assert_eq!(taken.len(), 1);
    assert!(rt2.duplicate_keys().is_empty());

    // Resolving the duplicate on a later commit clears duplicate_keys automatically.
    rt1.update(|dup, _| *dup = false);
    rt1.frame(1.0 / 60.0);
    assert!(rt1.duplicate_keys().is_empty(), "{:?}", rt1.duplicate_keys());
}

#[test]
fn public_enable_key_warnings_and_key_warnings_match_duplicate_keys() {
    let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
    assert!(rt.key_warnings().is_none());
    rt.enable_key_warnings();
    rt.frame(0.0);

    let warnings = rt.key_warnings().expect("warnings enabled");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(rt.duplicate_keys().len(), 1);
    assert_eq!(warnings[0], rt.duplicate_keys()[0].message);

    rt.update(|dup, _| *dup = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.key_warnings().expect("warnings enabled").is_empty());
    assert!(rt.duplicate_keys().is_empty());
}

#[test]
fn default_mode_repairs_duplicate_siblings_to_dup_suffix_without_panicking() {
    let _env = FakeStrictEnv::new(None, None);
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col().key("cards").size(200.0, 120.0).children([
                el().key("card").size(20.0, 20.0),
                el().key("card").size(20.0, 20.0),
                el().key("card").size(20.0, 20.0),
            ])
        },
        (200.0, 120.0),
        Env::default(),
    );
    assert!(!rt.is_strict_keys());
    rt.frame(0.0);

    let keys: Vec<_> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| k.starts_with("card") && k != "cards")
        .collect();
    assert_eq!(keys, ["card", "card#dup1", "card#dup2"]);
    assert_eq!(rt.duplicate_keys().len(), 2);
    assert!(rt.duplicate_keys().iter().all(|d| d.key == "card" && d.parent_path == "cards" && d.sibling_count == 3));
}

#[test]
fn strict_keys_panics_with_key_parent_path_and_sibling_count_and_passes_when_unique() {
    let _env = FakeStrictEnv::new(None, None);

    // Unique keys pass cleanly under Runtime::strict_keys(true).
    let mut clean_rt = Runtime::new(false, duplicate_chips_view, (200.0, 120.0), Env::default())
        .strict_keys(true);
    assert!(clean_rt.is_strict_keys());
    clean_rt.frame(0.0);
    assert!(clean_rt.duplicate_keys().is_empty());

    // Duplicate keys panic with key, parent path, and sibling count.
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default())
            .strict_keys(true);
        rt.frame(0.0);
    }))
    .expect_err("strict_keys(true) must panic on duplicate sibling keys");
    let msg = panic_text(err);
    assert!(msg.contains("chip-rust"), "expected duplicate key in panic: {msg}");
    assert!(msg.contains("\"row\""), "expected parent path in panic: {msg}");
    assert!(msg.contains("3 siblings"), "expected sibling count in panic: {msg}");

    // App::strict_keys(true) flows through headless_runtime too.
    let app_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let spec = AppSpec::new("strict-demo", (200.0, 120.0), || true, duplicate_chips_view);
        let mut rt = App::new(spec)
            .strict_keys(true)
            .headless_runtime((200.0, 120.0), Env::default());
        assert!(rt.is_strict_keys());
        rt.frame(0.0);
    }))
    .expect_err("App::strict_keys(true) must panic on duplicate sibling keys");
    let app_msg = panic_text(app_err);
    assert!(app_msg.contains("chip-rust"), "expected duplicate key in App panic: {app_msg}");
    assert!(app_msg.contains("\"row\""), "expected parent path in App panic: {app_msg}");
    assert!(app_msg.contains("3 siblings"), "expected sibling count in App panic: {app_msg}");

    // In-place set_strict_keys(true) toggles strict mode mid-session.
    let toggle_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut rt = Runtime::new(false, duplicate_chips_view, (200.0, 120.0), Env::default());
        rt.frame(0.0);
        rt.set_strict_keys(true);
        rt.update(|dup, _| *dup = true);
        rt.frame(1.0 / 60.0);
    }))
    .expect_err("set_strict_keys(true) must panic when duplicates appear on a later commit");
    assert!(panic_text(toggle_err).contains("chip-rust"));
}

#[test]
fn strict_keys_env_var_resolution_and_runtime_behavior() {
    // Pure precedence matrix for explicit override, RUNE_STRICT_KEYS, and RUNE_KEYS_STRICT.
    assert!(!resolve_strict(None, None, None));
    assert!(resolve_strict(None, Some("1"), None));
    assert!(resolve_strict(None, Some("true"), None));
    assert!(resolve_strict(None, Some("YES"), None));
    assert!(resolve_strict(None, Some("on"), None));
    assert!(!resolve_strict(None, Some("0"), None));
    assert!(!resolve_strict(None, Some("false"), None));
    assert!(!resolve_strict(None, Some("0"), Some("1")));
    assert!(resolve_strict(None, None, Some("1")));
    assert!(resolve_strict(Some(true), None, None));
    assert!(resolve_strict(Some(true), Some("0"), None));
    assert!(!resolve_strict(Some(false), Some("1"), None));
    assert!(!resolve_strict(Some(false), None, Some("1")));

    // End-to-end RUNE_STRICT_KEYS=1 makes default headless runtimes panic on duplicates.
    {
        let _env = FakeStrictEnv::new(Some("1"), None);
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
            assert!(rt.is_strict_keys());
            rt.frame(0.0);
        }))
        .expect_err("RUNE_STRICT_KEYS=1 must panic on duplicate sibling keys");
        let msg = panic_text(err);
        assert!(msg.contains("chip-rust"), "{msg}");
        assert!(msg.contains("\"row\""), "{msg}");
        assert!(msg.contains("3 siblings"), "{msg}");

        // Explicit strict_keys(false) opts out even when RUNE_STRICT_KEYS=1 is set.
        let mut opt_out = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default())
            .strict_keys(false);
        assert!(!opt_out.is_strict_keys());
        opt_out.frame(0.0);
        assert_eq!(opt_out.duplicate_keys().len(), 1);
    }

    // Compatibility alias RUNE_KEYS_STRICT=1 works when RUNE_STRICT_KEYS is unset.
    {
        let _env = FakeStrictEnv::new(None, Some("1"));
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
            assert!(rt.is_strict_keys());
            rt.frame(0.0);
        }))
        .expect_err("RUNE_KEYS_STRICT=1 must panic on duplicate sibling keys");
        assert!(panic_text(err).contains("chip-rust"));
    }

    // RUNE_STRICT_KEYS=0 keeps default warn-and-repair behavior.
    {
        let _env = FakeStrictEnv::new(Some("0"), Some("1"));
        let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
        assert!(!rt.is_strict_keys());
        rt.frame(0.0);
        assert_eq!(rt.duplicate_keys().len(), 1);
    }
}

#[test]
fn duplicate_keys_capture_virtual_rows_and_portals() {
    let _env = FakeStrictEnv::new(None, None);

    // Virtual row duplicates are recorded with parent path and total row count.
    fn virtual_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        3,
                        40.0,
                        |_: &(), i| if i < 2 { "same".into() } else { "unique".into() },
                        |_: &(), _| el().h(20.0),
                    ),
            )
    }
    let mut vrt = Runtime::new((), virtual_view, (200.0, 200.0), Env::default());
    vrt.frame(0.0);
    assert_eq!(vrt.duplicate_keys().len(), 1, "{:?}", vrt.duplicate_keys());
    assert_eq!(vrt.duplicate_keys()[0].key, "same");
    assert_eq!(vrt.duplicate_keys()[0].parent_path, "scroll/rows");
    assert_eq!(vrt.duplicate_keys()[0].sibling_count, 3);

    // Portal subtree duplicates are recorded too.
    fn portal_view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").size(200.0, 200.0).children([
            el().key("host").overlay_target(OverlayTarget::new("layer")),
            el().key("owner").portal(
                OverlayTarget::new("layer"),
                col().key("menu").children([el().key("act"), el().key("act")]),
            ),
        ])
    }
    let mut prt = Runtime::new((), portal_view, (200.0, 200.0), Env::default());
    prt.frame(0.0);
    assert_eq!(prt.duplicate_keys().len(), 1, "{:?}", prt.duplicate_keys());
    assert_eq!(prt.duplicate_keys()[0].key, "act");
    assert_eq!(prt.duplicate_keys()[0].parent_path, "menu");
    assert_eq!(prt.duplicate_keys()[0].sibling_count, 2);
}
