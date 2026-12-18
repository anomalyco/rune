//! Modal masking regression tests for the web DOM accessibility mirror walk cache.

use super::*;

#[test]
fn modal_open_and_close_masks_background_without_tearing_down_or_rebuilding() {
    struct State {
        modal: bool,
        secret_hidden: bool,
        dlg_label: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut list = col().key("list").w_full();
        for i in 0..40 {
            list = list.child(
                text(format!("Row {i}"))
                    .key(format!("r{i}"))
                    .font(st)
                    .h(20.0),
            );
        }
        let mut secret = el()
            .key("secret-btn")
            .role("button")
            .label("Secret")
            .size(100.0, 24.0)
            .on_press(|_: &mut State| {});
        if s.secret_hidden {
            secret = secret.a11y_hidden();
        }
        let mut root = col()
            .key("root")
            .size(400.0, 500.0)
            .child(
                col()
                    .key("pane")
                    .w_full()
                    .h(200.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
            .child(
                el().key("bg-btn")
                    .role("button")
                    .label("Background")
                    .size(100.0, 24.0)
                    .on_press(|_: &mut State| {}),
            )
            .child(secret);
        if s.modal {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label(s.dlg_label)
                    .size(200.0, 120.0)
                    .modal(true, |s: &mut State| s.modal = false)
                    .child(text("Inside modal").key("dlg-t").font(st).h(20.0)),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State {
            modal: false,
            secret_hidden: false,
            dlg_label: "Confirm",
        },
        view,
        (400.0, 500.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "init");
    assert!(model.masked.is_empty());

    // Open modal and legitimately hide `secret-btn` on the same frame.
    rt.update(|s, _| {
        s.modal = true;
        s.secret_hidden = true;
    });
    rt.frame(0.0);
    let open = sync_and_check(&rt, &mut mirror, &mut model, "open").expect("open patch");
    let open_d: Vec<&str> = open
        .get("d")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).collect());
    assert!(
        open_d.iter().any(|k| k.ends_with("/secret-btn")),
        "a11y_hidden node must be deleted: {open_d:?}"
    );
    assert!(
        !open_d
            .iter()
            .any(|k| k.ends_with("/pane") || k.ends_with("/bg-btn") || k.contains("/list/r")),
        "background must stay alive: {open_d:?}"
    );
    let open_m: Vec<&str> = open["m"]
        .as_array()
        .expect("open masked roots")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        open_m.iter().any(|k| k.ends_with("/pane")),
        "pane root masked: {open_m:?}"
    );
    assert!(
        open_m.iter().any(|k| k.ends_with("/bg-btn")),
        "bg-btn root masked: {open_m:?}"
    );
    assert!(
        !open_m.iter().any(|k| k.contains("/list/r")),
        "descendant rows must not be listed in m: {open_m:?}"
    );
    assert!(
        !open_m.iter().any(|k| k.ends_with("/secret-btn")),
        "deleted node must not be masked: {open_m:?}"
    );
    let open_u = open["u"].as_array().expect("open upserts");
    assert!(
        open_u
            .iter()
            .any(|it| it["p"].as_str().is_some_and(|p| p.ends_with("/dlg")) && it["mo"] == true),
        "aria-modal preserved: {open_u:?}"
    );
    assert!(
        !open_u.iter().any(|it| it["p"]
            .as_str()
            .is_some_and(|p| p.ends_with("/pane") || p.contains("/list/r"))),
        "background not upserted on open: {open_u:?}"
    );
    assert!(
        !open
            .get("o")
            .and_then(Value::as_object)
            .is_some_and(|o| o.iter().any(|(k, _)| k.ends_with("/pane"))),
        "masked pane order untouched on open: {open}"
    );

    // Updating only the modal while open omits `m` (unchanged masked set).
    rt.update(|s, _| s.dlg_label = "Confirm action");
    rt.frame(0.0);
    let stay = sync_and_check(&rt, &mut mirror, &mut model, "stay-open").expect("stay-open patch");
    assert!(
        stay.get("m").is_none(),
        "unchanged masked set must be omitted: {stay}"
    );

    // Closing the modal clears `m` without deleting/upserting background rows or reviving `secret-btn`.
    rt.update(|s, _| s.modal = false);
    rt.frame(0.0);
    let close = sync_and_check(&rt, &mut mirror, &mut model, "close").expect("close patch");
    let close_d: Vec<&str> = close["d"]
        .as_array()
        .expect("close deletes")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        close_d.iter().any(|k| k.ends_with("/dlg")),
        "modal removed: {close_d:?}"
    );
    assert!(
        !close_d
            .iter()
            .any(|k| k.ends_with("/pane") || k.ends_with("/bg-btn")),
        "background kept: {close_d:?}"
    );
    assert!(
        close
            .get("u")
            .and_then(Value::as_array)
            .is_none_or(|a| a.is_empty()),
        "no background upserts on close: {close}"
    );
    assert_eq!(
        close["m"],
        rune_json::json!([]),
        "close clears masked roots: {close}"
    );
    assert!(
        !close
            .get("o")
            .and_then(Value::as_object)
            .is_some_and(|o| o.iter().any(|(k, _)| k.ends_with("/pane"))),
        "pane order untouched on close: {close}"
    );
    assert!(model.masked.is_empty());
    assert!(
        !model.nodes.keys().any(|k| k.ends_with("/secret-btn")),
        "a11y_hidden node stays absent after close"
    );
}

#[test]
fn nested_modals_mask_outer_modal_and_restore_on_close() {
    struct State {
        outer: bool,
        inner: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(400.0, 400.0).child(
            el().key("bg-btn")
                .role("button")
                .label("Background")
                .size(100.0, 24.0)
                .on_press(|_: &mut State| {}),
        );
        if s.outer {
            let mut dlg_a = col()
                .key("dlg-a")
                .role("dialog")
                .label("Outer")
                .size(240.0, 160.0)
                .modal(true, |s: &mut State| s.outer = false)
                .child(
                    el().key("a-btn")
                        .role("button")
                        .label("Outer action")
                        .size(100.0, 24.0)
                        .on_press(|_: &mut State| {}),
                );
            if s.inner {
                dlg_a = dlg_a.child(
                    col()
                        .key("dlg-b")
                        .role("dialog")
                        .label("Inner")
                        .size(160.0, 90.0)
                        .modal(true, |s: &mut State| s.inner = false)
                        .child(
                            el().key("b-btn")
                                .role("button")
                                .label("Inner action")
                                .size(100.0, 24.0)
                                .on_press(|_: &mut State| {}),
                        ),
                );
            }
            root = root.child(dlg_a);
        }
        root
    }

    let keys = |patch: &Value, field: &str| -> Vec<String> {
        patch
            .get(field)
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
    };

    let mut rt = Runtime::new(
        State {
            outer: false,
            inner: false,
        },
        view,
        (400.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "init");

    // Open modal A: page background is masked.
    rt.update(|s, _| s.outer = true);
    rt.frame(0.0);
    let open_a = sync_and_check(&rt, &mut mirror, &mut model, "open-a").expect("open-a patch");
    let open_a_m = keys(&open_a, "m");
    assert!(open_a_m.iter().any(|k| k.ends_with("/bg-btn")));
    assert!(!open_a_m.iter().any(|k| k.ends_with("/dlg-a")));

    // Open modal B inside modal A: both page background and modal A are masked (not A's child).
    rt.update(|s, _| s.inner = true);
    rt.frame(0.0);
    let open_b = sync_and_check(&rt, &mut mirror, &mut model, "open-b").expect("open-b patch");
    let open_b_d = keys(&open_b, "d");
    assert!(
        !open_b_d
            .iter()
            .any(|k| k.ends_with("/bg-btn") || k.ends_with("/dlg-a") || k.ends_with("/a-btn")),
        "page background and outer modal must stay alive: {open_b_d:?}"
    );
    let open_b_m = keys(&open_b, "m");
    assert!(open_b_m.iter().any(|k| k.ends_with("/bg-btn")));
    assert!(open_b_m.iter().any(|k| k.ends_with("/dlg-a")));
    assert!(
        !open_b_m
            .iter()
            .any(|k| k.ends_with("/a-btn") || k.ends_with("/dlg-b") || k.ends_with("/b-btn")),
        "only top-most masked roots should be listed: {open_b_m:?}"
    );

    // Close modal B: modal A unmasks without teardown while page background stays masked.
    rt.update(|s, _| s.inner = false);
    rt.frame(0.0);
    let close_b = sync_and_check(&rt, &mut mirror, &mut model, "close-b").expect("close-b patch");
    let close_b_d = keys(&close_b, "d");
    assert!(close_b_d.iter().any(|k| k.ends_with("/dlg-b")));
    assert!(
        !close_b_d
            .iter()
            .any(|k| k.ends_with("/bg-btn") || k.ends_with("/dlg-a") || k.ends_with("/a-btn")),
        "page background and outer modal must stay alive on inner close: {close_b_d:?}"
    );
    let close_b_m = keys(&close_b, "m");
    assert!(close_b_m.iter().any(|k| k.ends_with("/bg-btn")));
    assert!(
        !close_b_m
            .iter()
            .any(|k| k.ends_with("/dlg-a") || k.ends_with("/a-btn")),
        "outer modal must be unmasked after inner close: {close_b_m:?}"
    );

    // Close modal A: page background is restored with empty masked set.
    rt.update(|s, _| s.outer = false);
    rt.frame(0.0);
    let close_a = sync_and_check(&rt, &mut mirror, &mut model, "close-a").expect("close-a patch");
    let close_a_d = keys(&close_a, "d");
    assert!(close_a_d.iter().any(|k| k.ends_with("/dlg-a")));
    assert!(!close_a_d.iter().any(|k| k.ends_with("/bg-btn")));
    assert_eq!(close_a["m"], rune_json::json!([]));
    assert!(model.masked.is_empty());
}
