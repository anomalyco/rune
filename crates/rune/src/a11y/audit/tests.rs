use crate::color::Color;
use crate::pixels::Pixels;
use crate::tok::TextStyle;
use crate::{
    A11yAuditOptions, A11yAuditRule, A11yIssue, Cx, El, Env, Gradient, Link, Runtime, TextEdit,
    col, el, row, text, text_input,
};

fn run_frame(view: fn(&(), &mut Cx<()>) -> El) -> Runtime<()> {
    let mut rt = Runtime::new((), view, (400.0, 500.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

fn find_issue<'a>(issues: &'a [A11yIssue], key: Option<&str>, rule: A11yAuditRule) -> Option<&'a A11yIssue> {
    issues
        .iter()
        .find(|i| i.key.as_deref() == key && i.rule == rule)
}

#[test]
fn done_when_unnamed_icon_button_and_small_pressable_return_exact_two_issues() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            .child(
                el().key("icon-btn")
                    .role("button")
                    .size(32.0, 32.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("tiny-hit")
                    .size(16.0, 16.0)
                    .on_background_press(|_: &mut ()| {}),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 2, "expected exact 2 issues, got: {issues:#?}");
    assert!(
        find_issue(&issues, Some("icon-btn"), A11yAuditRule::UnnamedControl).is_some(),
        "expected UnnamedControl on icon-btn, got: {issues:#?}"
    );
    assert!(
        find_issue(&issues, Some("tiny-hit"), A11yAuditRule::SmallTarget).is_some(),
        "expected SmallTarget on tiny-hit, got: {issues:#?}"
    );
}

#[test]
fn rule_slug_round_trip_and_default_options() {
    let all_rules = [
        (A11yAuditRule::UnnamedControl, "unnamed-control"),
        (A11yAuditRule::FocusRoleMismatch, "focus-role-mismatch"),
        (A11yAuditRule::SmallTarget, "small-target"),
        (A11yAuditRule::UnnamedImage, "unnamed-image"),
        (A11yAuditRule::LabelInNameMismatch, "label-in-name-mismatch"),
        (A11yAuditRule::DuplicateSiblingName, "duplicate-sibling-name"),
        (A11yAuditRule::LowTextContrast, "low-text-contrast"),
        (A11yAuditRule::DanglingControls, "dangling-controls"),
    ];
    let defaults = A11yAuditOptions::new();
    let all = A11yAuditOptions::all();
    for (rule, slug) in all_rules {
        assert_eq!(rule.as_str(), slug);
        assert_eq!(rule.to_string(), slug);
        assert_eq!(A11yAuditRule::parse(slug), Some(rule));
        assert!(all.is_enabled(rule));
        if matches!(rule, A11yAuditRule::LowTextContrast | A11yAuditRule::DanglingControls) {
            assert!(!defaults.is_enabled(rule));
        } else {
            assert!(defaults.is_enabled(rule));
        }
    }
    assert_eq!(A11yAuditRule::parse("unknown-rule"), None);
    assert!(defaults.clone().with_contrast(true).is_enabled(A11yAuditRule::LowTextContrast));
    assert!(!all.with_contrast(false).is_enabled(A11yAuditRule::LowTextContrast));
}

#[test]
fn unnamed_control_rule_triggers_disables_and_allows_key() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().gap(8.0)
            .child(
                el().key("unnamed-btn")
                    .role("button")
                    .size(32.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut State| {}),
            )
            .child(
                text_input(&s.edit, crate::tok::type_::BODY)
                    .key("unnamed-field")
                    .single_line()
                    .size(160.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            .child(
                row().key("named-btn")
                    .role("button")
                    .size(80.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut State| {})
                    .child(text("Save")),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 2, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("unnamed-btn"), A11yAuditRule::UnnamedControl).is_some());
    assert!(find_issue(&issues, Some("unnamed-field"), A11yAuditRule::UnnamedControl).is_some());

    let filtered = rt.a11y_audit_with(&A11yAuditOptions::new().allow_key("unnamed-btn"));
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].key.as_deref(), Some("unnamed-field"));

    let disabled = rt.a11y_audit_with(&A11yAuditOptions::new().disable(A11yAuditRule::UnnamedControl));
    assert!(disabled.is_empty(), "got: {disabled:#?}");
}

#[test]
fn focus_role_mismatch_flags_proxy_and_non_focusable_controls_only() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.web_focus();
        col().w_full().gap(8.0)
            // Focusable generic box without an interactive role (#6519).
            .child(el().key("focus-proxy").focusable(true).size(40.0, 40.0))
            // Non-focusable interactive control.
            .child(
                el().key("dead-cb")
                    .role("checkbox")
                    .label("Agree")
                    .size(32.0, 32.0),
            )
            // Valid focusable button.
            .child(
                el().key("ok-btn")
                    .role("button")
                    .label("Submit")
                    .size(80.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 2, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("focus-proxy"), A11yAuditRule::FocusRoleMismatch).is_some());
    assert!(find_issue(&issues, Some("dead-cb"), A11yAuditRule::FocusRoleMismatch).is_some());

    let allowed = rt.a11y_audit_with(
        &A11yAuditOptions::new()
            .allow_key("focus-proxy")
            .allow_key("dead-cb"),
    );
    assert!(allowed.is_empty(), "got: {allowed:#?}");

    let disabled = rt.a11y_audit_with(&A11yAuditOptions::new().disable(A11yAuditRule::FocusRoleMismatch));
    assert!(disabled.is_empty(), "got: {disabled:#?}");
}

#[test]
fn application_role_passes_audit_focusable_and_non_focusable() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.web_focus();
        col().w_full().gap(8.0)
            .child(el().key("app-map").role("application").label("Map").focusable(true).size(200.0, 200.0))
            .child(el().key("app-static").role("application").size(200.0, 200.0))
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit_with(&A11yAuditOptions::all());
    assert!(issues.iter().all(|i| i.rule != A11yAuditRule::FocusRoleMismatch), "got: {issues:#?}");
    assert!(issues.is_empty(), "got: {issues:#?}");
}

#[test]
fn small_target_catches_unkeyed_on_press_and_respects_threshold() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            // Unkeyed pressable omitted from AccessKit must still be audited.
            .child(el().size(14.0, 14.0).on_background_press(|_: &mut ()| {}))
            // Keyed small button.
            .child(
                el().key("small-btn")
                    .role("button")
                    .label("Compact")
                    .size(20.0, 20.0)
                    .on_press(|_: &mut ()| {}),
            )
            // 24x24 meets default WCAG 2.5.8 target size.
            .child(
                el().key("ok-24")
                    .role("button")
                    .label("Exact")
                    .size(24.0, 24.0)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 2, "got: {issues:#?}");
    assert!(find_issue(&issues, None, A11yAuditRule::SmallTarget).is_some());
    assert!(find_issue(&issues, Some("small-btn"), A11yAuditRule::SmallTarget).is_some());

    let relaxed = rt.a11y_audit_with(&A11yAuditOptions::new().min_target_size(14.0));
    assert!(relaxed.is_empty(), "got: {relaxed:#?}");

    let disabled = rt.a11y_audit_with(&A11yAuditOptions::new().disable(A11yAuditRule::SmallTarget));
    assert!(disabled.is_empty(), "got: {disabled:#?}");
}

#[test]
fn unnamed_image_flags_visible_unlabelled_image_and_skips_hidden_or_named() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            .child(el().key("bad-img").role("img").size(64.0, 64.0))
            .child(el().key("good-img").role("img").label("Mountain view").size(64.0, 64.0))
            .child(el().key("deco-img").role("img").a11y_hidden().size(64.0, 64.0))
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 1, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("bad-img"), A11yAuditRule::UnnamedImage).is_some());

    let disabled = rt.a11y_audit_with(&A11yAuditOptions::new().disable(A11yAuditRule::UnnamedImage));
    assert!(disabled.is_empty());

    let allowed = rt.a11y_audit_with(&A11yAuditOptions::new().allow_key("bad-img"));
    assert!(allowed.is_empty());
}

#[test]
fn label_in_name_mismatch_flags_divergent_label_and_skips_icon_glyph() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            // Mismatched label vs visible text.
            .child(
                row().key("bad-label")
                    .role("button")
                    .label("Submit")
                    .size(80.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Save")),
            )
            // Visible text appears in label, but not at the start (WCAG 2.5.3).
            .child(
                row().key("mid-label")
                    .role("button")
                    .label("Confirm Save")
                    .size(100.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Save")),
            )
            // Valid prefix match (case-insensitive).
            .child(
                row().key("good-label")
                    .role("button")
                    .label("Save changes")
                    .size(100.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Save")),
            )
            // Non-alphanumeric icon glyph "×" with descriptive label must not false-positive.
            .child(
                row().key("close-tab")
                    .role("button")
                    .label("Close tab")
                    .size(32.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("×")),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 2, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("bad-label"), A11yAuditRule::LabelInNameMismatch).is_some());
    assert!(find_issue(&issues, Some("mid-label"), A11yAuditRule::LabelInNameMismatch).is_some());
    assert!(find_issue(&issues, Some("close-tab"), A11yAuditRule::LabelInNameMismatch).is_none());

    let disabled =
        rt.a11y_audit_with(&A11yAuditOptions::new().disable(A11yAuditRule::LabelInNameMismatch));
    assert!(disabled.is_empty());
}

#[test]
fn duplicate_sibling_name_flags_duplicates_in_toolbar_and_listbox() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            .child(
                row().key("bar").role("toolbar").gap(4.0)
                    .child(
                        el().key("edit-1")
                            .role("button")
                            .label("Edit")
                            .size(48.0, 32.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    )
                    .child(
                        el().key("edit-2")
                            .role("button")
                            .label("Edit")
                            .size(48.0, 32.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    )
                    .child(
                        el().key("delete")
                            .role("button")
                            .label("Delete")
                            .size(64.0, 32.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    ),
            )
            .child(
                col().key("list")
                    .role("listbox")
                    .label("Choices")
                    .focusable(true)
                    .active_descendant("opt-1")
                    .child(el().key("opt-1").role("option").label("Alpha").size(100.0, 28.0))
                    .child(el().key("opt-2").role("option").label("Alpha").size(100.0, 28.0)),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 2, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("edit-2"), A11yAuditRule::DuplicateSiblingName).is_some());
    assert!(find_issue(&issues, Some("opt-2"), A11yAuditRule::DuplicateSiblingName).is_some());

    let disabled =
        rt.a11y_audit_with(&A11yAuditOptions::new().disable(A11yAuditRule::DuplicateSiblingName));
    assert!(disabled.is_empty());
}

#[test]
fn low_text_contrast_is_opt_in_and_skips_unresolvable_backdrops() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let img = Pixels::from_rgba(2, 2, vec![255; 16]);
        col().w_full().fill(Color::WHITE).gap(8.0)
            // Low contrast (~2.85:1) on solid white.
            .child(text("Muted caption").key("low-c").color(Color::srgb(0x999999)))
            // High contrast (21:1) on solid white.
            .child(text("Crisp body").key("high-c").color(Color::BLACK))
            // Large text (18pt) with ~3.5:1 passes 3.0:1 threshold.
            .child(
                text("Large heading")
                    .key("large-ok")
                    .font(TextStyle::new(18.0, 400.0))
                    .color(Color::srgb(0x888888)),
            )
            // Gradient backdrop: must be skipped.
            .child(
                col().size(200.0, 40.0)
                    .gradient(Color::WHITE, Color::srgb(0xeeeeee))
                    .child(text("On gradient").key("grad-txt").color(Color::srgb(0xcccccc))),
            )
            // Image backdrop: must be skipped.
            .child(
                col().size(200.0, 40.0)
                    .pixels(&img)
                    .child(text("On image").key("img-txt").color(Color::srgb(0xcccccc))),
            )
            // Gradient-painted text: must be skipped instead of checking its flat fallback color.
            .child(
                text("Gradient ink")
                    .key("grad-ink")
                    .color(Color::srgb(0xcccccc))
                    .text_gradient(Gradient::linear(
                        0.0,
                        [(0.0, Color::BLACK), (1.0, Color::srgb(0x222222))],
                    )),
            )
    }

    let rt = run_frame(view);
    // Opt-in: off by default.
    assert!(rt.a11y_audit().is_empty());

    let issues = rt.a11y_audit_with(&A11yAuditOptions::new().with_contrast(true));
    assert_eq!(issues.len(), 1, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("low-c"), A11yAuditRule::LowTextContrast).is_some());

    // Translucent root without opaque backing fill must be skipped cleanly.
    fn translucent_view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full()
            .fill(Color::WHITE.alpha(0.5))
            .child(text("Over glass").key("glass-txt").color(Color::srgb(0xcccccc)))
    }
    let rt_glass = run_frame(translucent_view);
    let glass_issues = rt_glass.a11y_audit_with(&A11yAuditOptions::all());
    assert!(glass_issues.is_empty(), "got: {glass_issues:#?}");
}

#[test]
fn zero_false_positives_for_desktop_buttons_inline_links_active_descendant_and_modals() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            // Desktop clickable button without Action::Focus when !web_focus.
            .child(
                row().key("desktop-btn")
                    .role("button")
                    .size(80.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Desktop OK")),
            )
            // Inline text link (narrow glyph box, parent label focus host).
            .child(
                text("Read the docs")
                    .key("inline-host")
                    .link(Link::new(9..13, "https://example.com/docs"))
                    .on_link(|_: &mut (), _, _| {}),
            )
            // Active-descendant composite listbox options.
            .child(
                col().key("picker")
                    .role("listbox")
                    .label("Fruits")
                    .focusable(true)
                    .active_descendant("opt-a")
                    .child(el().key("opt-a").role("option").label("Apple").size(100.0, 28.0))
                    .child(el().key("opt-b").role("option").label("Banana").size(100.0, 28.0)),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert!(issues.is_empty(), "expected zero false positives, got: {issues:#?}");
}

#[test]
fn modal_inert_background_controls_are_skipped_while_modal_content_is_audited() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            // Background issues behind the open modal must be ignored.
            .child(
                el().key("bg-unnamed")
                    .role("button")
                    .size(32.0, 32.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("bg-tiny")
                    .size(12.0, 12.0)
                    .on_background_press(|_: &mut ()| {}),
            )
            // Open modal dialog containing one real issue.
            .child(
                col().key("confirm-modal")
                    .label("Confirm action")
                    .modal(true, |_: &mut ()| {})
                    .child(
                        el().key("modal-unnamed")
                            .role("button")
                            .size(32.0, 32.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    ),
            )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 1, "expected only modal issue, got: {issues:#?}");
    assert!(find_issue(&issues, Some("modal-unnamed"), A11yAuditRule::UnnamedControl).is_some());
}

#[test]
fn secure_node_details_are_redacted_for_strict_inspect_audit() {
    #[derive(Default)]
    struct SecretState {
        secret: TextEdit,
    }
    fn view(s: &SecretState, _: &mut Cx<SecretState>) -> El {
        col().w_full().gap(8.0)
            .child(
                text_input(&s.secret, crate::tok::type_::BODY)
                    .key("secret-field")
                    .single_line()
                    .secure()
                    .size(160.0, 32.0)
                    .on_edit(|s: &mut SecretState| &mut s.secret),
            )
    }

    let mut rt = Runtime::new(
        SecretState { secret: TextEdit::new("hunter2").secure() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let redacted = rt.core().a11y_audit_redacted(&A11yAuditOptions::new(), true);
    assert_eq!(redacted.len(), 1, "got: {redacted:#?}");
    assert_eq!(redacted[0].key.as_deref(), Some("secret-field"));
    assert_eq!(redacted[0].rule, A11yAuditRule::UnnamedControl);
    assert!(redacted[0].detail.contains("redacted"), "got: {:?}", redacted[0].detail);
    assert!(!redacted[0].detail.contains("hunter2"));
}

#[test]
fn containers_like_dialog_do_not_trigger_label_in_name_mismatch() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0).child(
            col().key("settings-dlg")
                .role("dialog")
                .label("Settings")
                .size(300.0, 200.0)
                .child(text("Choose your preferred notification cadence.")),
        )
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert!(issues.is_empty(), "dialog container must not trigger LabelInNameMismatch, got: {issues:#?}");
}

#[test]
fn strict_redaction_never_leaks_secure_child_image_label_into_public_ancestor_detail() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            // Public button wrapping a secure image with a sensitive label.
            .child(
                row().key("public-btn")
                    .role("button")
                    .label("Submit")
                    .size(80.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(
                        el().key("secret-badge")
                            .role("img")
                            .secure()
                            .label("SECRET_CHILD_TOKEN")
                            .size(16.0, 16.0),
                    ),
            )
            // Toolbar with two public buttons whose only child is a secure image carrying a secret.
            .child(
                row().key("bar")
                    .role("toolbar")
                    .gap(4.0)
                    .child(
                        row().key("dup-a")
                            .role("button")
                            .size(48.0, 32.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {})
                            .child(
                                el().key("sec-img-a")
                                    .role("img")
                                    .secure()
                                    .label("SECRET_SIBLING_NAME")
                                    .size(16.0, 16.0),
                            ),
                    )
                    .child(
                        row().key("dup-b")
                            .role("button")
                            .size(48.0, 32.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {})
                            .child(
                                el().key("sec-img-b")
                                    .role("img")
                                    .secure()
                                    .label("SECRET_SIBLING_NAME")
                                    .size(16.0, 16.0),
                            ),
                    ),
            )
    }

    let rt = run_frame(view);
    let unredacted = rt.a11y_audit();
    assert!(
        find_issue(&unredacted, Some("public-btn"), A11yAuditRule::LabelInNameMismatch).is_some(),
        "expected unredacted audit to detect LabelInNameMismatch, got: {unredacted:#?}"
    );
    assert!(
        find_issue(&unredacted, Some("dup-b"), A11yAuditRule::DuplicateSiblingName).is_some(),
        "expected unredacted audit to detect DuplicateSiblingName, got: {unredacted:#?}"
    );

    let redacted = rt.core().a11y_audit_redacted(&A11yAuditOptions::new(), true);
    for issue in &redacted {
        assert!(
            !issue.detail.contains("SECRET_CHILD_TOKEN")
                && !issue.detail.contains("SECRET_SIBLING_NAME"),
            "secure child label leaked into public ancestor issue detail: {issue:#?}"
        );
    }
}

#[test]
fn dangling_controls_is_opt_in_and_reports_unmounted_disclosure_targets() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(8.0)
            .child(
                el().key("disc-missing")
                    .role("button")
                    .label("Collapsed section")
                    .expanded(false)
                    .controls("missing-panel")
                    .size(48.0, 48.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("disc-ok")
                    .role("button")
                    .label("Open section")
                    .expanded(true)
                    .controls("ok-panel")
                    .size(48.0, 48.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(el().key("ok-panel").role("group").label("Panel").size(48.0, 48.0))
    }

    let rt = run_frame(view);
    assert!(
        find_issue(&rt.a11y_audit(), Some("disc-missing"), A11yAuditRule::DanglingControls).is_none(),
        "DanglingControls must remain opt-in so collapsed disclosures stay clean by default"
    );

    let opts = A11yAuditOptions::new().with_dangling_controls(true);
    let issues = rt.a11y_audit_with(&opts);
    let hit = find_issue(&issues, Some("disc-missing"), A11yAuditRule::DanglingControls)
        .expect("expected DanglingControls on collapsed disclosure");
    assert!(hit.detail.contains("missing-panel") && hit.detail.contains("collapsed"), "{hit:?}");
    assert!(
        find_issue(&issues, Some("disc-ok"), A11yAuditRule::DanglingControls).is_none(),
        "mounted controls target must not fire"
    );
    assert!(
        find_issue(
            &rt.a11y_audit_with(&A11yAuditOptions::all().with_dangling_controls(false)),
            Some("disc-missing"),
            A11yAuditRule::DanglingControls,
        )
        .is_none()
    );
}