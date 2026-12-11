use accesskit::Action;

use super::RoleQueryError;
use crate::{
    ClickError, Cx, El, ElementInfo, Env, Link, Runtime, TextEdit, TextStyle, col, el, row, text,
    text_input,
};

#[test]
fn find_and_click_unkeyed_button_named_by_child_text() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col().size(240.0, 100.0).child(
                el().role("button")
                    .size(96.0, 32.0)
                    .on_press(|n: &mut u32| *n += 1)
                    .child(text("Save").font(TextStyle::new(14.0, 400.0))),
            )
        },
        (240.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let btn = rt
        .find_by_role("button", "Save")
        .expect("unkeyed Save button");
    assert_eq!(btn.key, None);
    assert_eq!(btn.role, "button");
    assert_eq!(btn.label, None);
    assert_eq!(btn.accessible_name.as_deref(), Some("Save"));

    rt.click_by_role("button", "Save");
    assert_eq!(rt.state, 1);

    // Works with case-insensitive role matching and without requiring a manual prior frame.
    let mut fresh = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col().size(240.0, 100.0).child(
                el().focusable(true)
                    .size(96.0, 32.0)
                    .on_press(|n: &mut u32| *n += 1)
                    .child(text("Save").font(TextStyle::new(14.0, 400.0))),
            )
        },
        (240.0, 100.0),
        Env::new(true, 1.0),
    );
    assert_eq!(fresh.try_click_by_role("Button", "Save"), Ok(()));
    assert_eq!(fresh.state, 1);
}

#[test]
fn find_and_click_element_and_inline_links_by_text() {
    #[derive(Default)]
    struct State {
        el_clicks: u32,
        inline_links: Vec<String>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(260.0, 120.0)
            .gap(8.0)
            .child(
                el().role("link")
                    .size(140.0, 28.0)
                    .on_press(|s: &mut State| s.el_clicks += 1)
                    .child(text("Documentation").font(style)),
            )
            .child(
                text("Read the docs here")
                    .font(style)
                    .link(Link::new(9..13, "docs-href"))
                    .on_link(|s: &mut State, id, _| s.inline_links.push(id.to_owned())),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (260.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let el_link = rt
        .find_by_role("link", "Documentation")
        .expect("element link");
    assert_eq!(el_link.key, None);
    assert_eq!(el_link.accessible_name.as_deref(), Some("Documentation"));

    let inline_link = rt.find_by_role("link", "docs").expect("inline link");
    assert_eq!(inline_link.role, "link");
    assert_eq!(inline_link.accessible_name.as_deref(), Some("docs"));

    rt.click_by_role("link", "Documentation");
    rt.click_by_role("link", "docs");
    assert_eq!(rt.state.el_clicks, 1);
    assert_eq!(rt.state.inline_links, vec![String::from("docs-href")]);
}

#[test]
fn scoped_role_search_disambiguates_duplicate_delete_buttons_in_rows() {
    #[derive(Default)]
    struct State {
        deleted: Vec<usize>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mut root = col().size(280.0, 180.0).gap(6.0);
        for idx in 1..=3usize {
            root = root.child(
                row()
                    .key(format!("row-{idx}"))
                    .size(260.0, 36.0)
                    .gap(8.0)
                    .child(text(format!("Item {idx}")).font(style))
                    .child(
                        el().role("button")
                            .size(80.0, 28.0)
                            .on_press(move |s: &mut State| s.deleted.push(idx))
                            .child(text("Delete").font(style)),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (280.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let all = rt.find_all_by_role("button", "Delete");
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|e| e.accessible_name.as_deref() == Some("Delete")));

    // Unscoped lookup and click reject ambiguous matches and list every candidate.
    let err = rt.find_by_role("button", "Delete").unwrap_err();
    match &err {
        RoleQueryError::Ambiguous { role, name, within, candidates } => {
            assert_eq!(role, "button");
            assert_eq!(name, "Delete");
            assert_eq!(*within, None);
            assert_eq!(candidates.len(), 3);
            assert!(candidates.iter().any(|c| c.contains("row-1")));
            assert!(candidates.iter().any(|c| c.contains("row-2")));
            assert!(candidates.iter().any(|c| c.contains("row-3")));
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
    assert!(err.to_string().contains("matched 3 elements"), "{err}");

    let click_err = rt.try_click_by_role("button", "Delete").unwrap_err();
    match &click_err {
        ClickError::Ambiguous { candidates, .. } => assert_eq!(candidates.len(), 3),
        other => panic!("expected ClickError::Ambiguous, got {other:?}"),
    }
    assert!(rt.state.deleted.is_empty(), "ambiguous click must not fire any handler");

    // Scoped lookup and click target only row-2's unkeyed Delete button.
    let scoped_all = rt.find_all_by_role_in("row-2", "button", "Delete");
    assert_eq!(scoped_all.len(), 1);
    let row2_btn = rt
        .find_by_role_in("row-2", "button", "Delete")
        .expect("row-2 Delete button");
    assert!(row2_btn.path.contains("row-2"));

    rt.click_by_role_in("row-2", "button", "Delete");
    assert_eq!(rt.state.deleted, vec![2]);

    // Missing scope returns a descriptive NotFound error.
    let missing_scope = rt.find_by_role_in("row-99", "button", "Delete").unwrap_err();
    assert!(matches!(
        missing_scope,
        RoleQueryError::NotFound {
            ref role,
            ref name,
            within: Some(ref w),
        } if role == "button" && name == "Delete" && w == "row-99"
    ));
    assert!(rt.find_all_by_role_in("row-99", "button", "Delete").is_empty());
}

#[test]
fn explicit_label_labelled_by_and_help_follow_accesskit_precedence() {
    struct Form {
        email: TextEdit,
        secret: TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(300.0, 220.0)
            .gap(6.0)
            .child(
                el().key("override-btn")
                    .role("button")
                    .label("Save draft")
                    .size(120.0, 28.0)
                    .child(text("Save").font(style)),
            )
            .child(text("Email address").key("email-lbl").font(style))
            .child(
                text_input(&s.email, style)
                    .single_line()
                    .size(180.0, 28.0)
                    .labelled_by("email-lbl"),
            )
            .child(
                el().key("icon-close")
                    .role("button")
                    .help("Close panel")
                    .size(28.0, 28.0),
            )
            .child(
                text_input(&s.secret, style)
                    .single_line()
                    .secure()
                    .key("pw")
                    .label("Password")
                    .size(180.0, 28.0),
            )
    }

    let mut rt = Runtime::new(
        Form {
            email: TextEdit::new("alice@example.com"),
            secret: TextEdit::new("hunter2").secure(),
        },
        view,
        (300.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Explicit El::label overrides child text content.
    let overridden = rt
        .find_by_role("button", "Save draft")
        .expect("explicit label overrides child text");
    assert_eq!(overridden.key.as_deref(), Some("override-btn"));
    assert_eq!(overridden.accessible_name.as_deref(), Some("Save draft"));
    assert!(matches!(
        rt.find_by_role("button", "Save"),
        Err(RoleQueryError::NotFound { .. })
    ));

    // El::labelled_by computes the accessible name from the referenced element's words.
    let field = rt
        .find_by_role("textbox", "Email address")
        .expect("textbox named by labelled_by");
    assert_eq!(field.accessible_name.as_deref(), Some("Email address"));

    // Non-truncation El::help acts as fallback accessible name when unlabelled.
    let close = rt
        .find_by_role("button", "Close panel")
        .expect("icon button named by help");
    assert_eq!(close.key.as_deref(), Some("icon-close"));
    assert_eq!(close.accessible_name.as_deref(), Some("Close panel"));

    // Secure elements never expose accessible_name or match queries.
    let pw = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("pw"))
        .expect("pw element");
    assert_eq!(pw.accessible_name, None);
    assert!(matches!(
        rt.find_by_role("textbox", "Password"),
        Err(RoleQueryError::NotFound { .. })
    ));
    assert_eq!(ElementInfo::stub("stub").accessible_name, None);
}

#[test]
fn missing_errors_focus_actions_and_hidden_or_modal_visibility() {
    #[derive(Default)]
    struct State {
        clicks: u32,
        modal_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mut root = col()
            .size(280.0, 200.0)
            .gap(6.0)
            .child(
                el().role("button")
                    .focusable(true)
                    .size(100.0, 30.0)
                    .on_press(|s: &mut State| s.clicks += 1)
                    .child(text("Apply").font(style)),
            )
            .child(
                el().role("button")
                    .size(100.0, 30.0)
                    .child(text("Static").font(style)),
            )
            .child(
                el().role("button")
                    .a11y_hidden()
                    .size(100.0, 30.0)
                    .child(text("Hidden").font(style)),
            );
        if s.modal_open {
            root = root.child(
                col()
                    .role("dialog")
                    .label("Confirm")
                    .modal(true, |s: &mut State| s.modal_open = false)
                    .size(160.0, 80.0)
                    .child(
                        el().role("button")
                            .focusable(true)
                            .size(80.0, 28.0)
                            .on_press(|s: &mut State| s.clicks += 10)
                            .child(text("OK").font(style)),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (280.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Missing match produces clean descriptive errors.
    let missing = rt.find_by_role("button", "Nope").unwrap_err();
    assert!(matches!(missing, RoleQueryError::NotFound { .. }));
    assert!(missing.to_string().contains("Nope"), "{missing}");
    assert!(matches!(
        rt.try_click_by_role("button", "Nope"),
        Err(ClickError::NotFound { .. })
    ));

    // a11y_hidden controls are excluded.
    assert!(matches!(
        rt.find_by_role("button", "Hidden"),
        Err(RoleQueryError::NotFound { .. })
    ));

    // Focus works on an unkeyed focusable control; non-focusable returns NotFocusable.
    rt.focus_by_role("button", "Apply");
    assert!(rt.find_by_role("button", "Apply").expect("Apply").focused);
    assert!(matches!(
        rt.try_focus_by_role("button", "Static"),
        Err(RoleQueryError::NotFocusable { .. })
    ));

    // Accessibility action works on an unkeyed control without knowing any key.
    assert_eq!(
        rt.accessibility_action_by_role("button", "Apply", Action::Click, None),
        Ok(true)
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);

    // Modal occlusion hides background controls from role queries while exposing modal controls.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.find_by_role("button", "Apply"),
        Err(RoleQueryError::NotFound { .. })
    ));
    rt.click_by_role("button", "OK");
    assert_eq!(rt.state.clicks, 11);
}

#[test]
fn inline_link_blank_label_and_help_match_accesskit_semantics() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(280.0, 140.0)
            .gap(6.0)
            .child(
                text("Read docs here")
                    .font(style)
                    .link(Link::new(5..9, "empty-lbl").label("").help("Open docs")),
            )
            .child(
                text("Read guide here")
                    .font(style)
                    .link(Link::new(5..10, "space-lbl").label(" ").help("Guide help")),
            )
            .child(
                text("Go   now")
                    .font(style)
                    .link(Link::new(2..5, "blank-spoken").help("Blank help")),
            )
    }

    let mut rt = Runtime::new((), view, (280.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let ak_tree = rt.accessibility_tree();
    let ak_label = |id: &str| {
        ak_tree
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(id))
            .unwrap_or_else(|| panic!("missing AccessKit node for {id}"))
            .1
            .label()
    };
    let elements = rt.elements();
    let el_acc_name = |id: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(id))
            .unwrap_or_else(|| panic!("missing ElementInfo for {id}"))
            .accessible_name
            .as_deref()
    };

    // Explicit empty label is preserved (Some("")), matching AccessKit, and never falls back to
    // the spoken slice or Link::help.
    assert_eq!(ak_label("empty-lbl"), Some(""));
    assert_eq!(el_acc_name("empty-lbl"), ak_label("empty-lbl"));
    assert!(matches!(
        rt.find_by_role("link", "docs"),
        Err(RoleQueryError::NotFound { .. })
    ));
    assert!(matches!(
        rt.find_by_role("link", "Open docs"),
        Err(RoleQueryError::NotFound { .. })
    ));

    // Explicit whitespace-only label is preserved verbatim, matching AccessKit, and never falls
    // back to the spoken slice or Link::help.
    assert_eq!(ak_label("space-lbl"), Some(" "));
    assert_eq!(el_acc_name("space-lbl"), ak_label("space-lbl"));
    let space_match = rt
        .find_by_role("link", " ")
        .expect("whitespace-labeled link");
    assert_eq!(space_match.key.as_deref(), Some("space-lbl"));
    assert_eq!(space_match.accessible_name.as_deref(), Some(" "));
    assert!(matches!(
        rt.find_by_role("link", "guide"),
        Err(RoleQueryError::NotFound { .. })
    ));
    assert!(matches!(
        rt.find_by_role("link", "Guide help"),
        Err(RoleQueryError::NotFound { .. })
    ));

    // Unlabelled link over blank spoken text keeps the spoken slice and never falls back to help.
    assert_eq!(ak_label("blank-spoken"), Some("   "));
    assert_eq!(el_acc_name("blank-spoken"), ak_label("blank-spoken"));
    let blank_spoken = rt
        .find_by_role("link", "   ")
        .expect("blank-spoken link");
    assert_eq!(blank_spoken.key.as_deref(), Some("blank-spoken"));
    assert_eq!(blank_spoken.accessible_name.as_deref(), Some("   "));
    assert!(matches!(
        rt.find_by_role("link", "Blank help"),
        Err(RoleQueryError::NotFound { .. })
    ));
}