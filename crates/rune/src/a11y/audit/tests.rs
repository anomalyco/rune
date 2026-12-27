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
            // Visible text appears in label after a prefix (valid WCAG 2.5.3 containment).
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
    assert_eq!(issues.len(), 1, "got: {issues:#?}");
    assert!(find_issue(&issues, Some("bad-label"), A11yAuditRule::LabelInNameMismatch).is_some());
    assert!(find_issue(&issues, Some("mid-label"), A11yAuditRule::LabelInNameMismatch).is_none());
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

#[test]
fn label_in_name_mismatch_skips_values_and_checks_word_containment() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(4.0)
            // Value-bearing controls: visible child text is the current value, not the label.
            .child(
                row().key("combo-val")
                    .role("combobox")
                    .label("Project")
                    .focusable(true)
                    .size(160.0, 32.0)
                    .child(text("Bridge")),
            )
            .child(
                row().key("spin-val")
                    .role("spinbutton")
                    .label("Year")
                    .focusable(true)
                    .size(80.0, 32.0)
                    .child(text("2026")),
            )
            // File-picker button carrying its filename in `a11y_value`.
            .child(
                row().key("file-ok")
                    .role("button")
                    .label("Attachment")
                    .a11y_value("bridge.pdf")
                    .size(160.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("bridge.pdf")),
            )
            // Non-value visible word ("Upload") remains and must appear in the label.
            .child(
                row().key("file-missing-word")
                    .role("button")
                    .label("Attachment")
                    .a11y_value("bridge.pdf")
                    .size(180.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Upload bridge.pdf")),
            )
            // Reordered words and trailing note / ellipsis punctuation match by word containment.
            .child(
                row().key("badge-ok")
                    .role("button")
                    .label("Tasks, 3 new")
                    .size(120.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("3 Tasks")),
            )
            .child(
                row().key("docs-ok")
                    .role("link")
                    .label("Docs (opens outside the app)")
                    .size(120.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut ()| {})
                    .child(text("Docs…")),
            )
            // Whole-word match only ("cat" must not match "catalog"; "3" must not match "33").
            .child(
                row().key("partial-word")
                    .role("button")
                    .label("catalog")
                    .size(100.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("cat")),
            )
            .child(
                row().key("partial-digit")
                    .role("button")
                    .label("Tasks, 33 new")
                    .size(100.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("3 Tasks")),
            )
            // Missing word ("draft" absent from "Save") and repeated-word multiplicity.
            .child(
                row().key("missing-word")
                    .role("button")
                    .label("Save")
                    .size(100.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Save draft")),
            )
            .child(
                row().key("dup-word")
                    .role("button")
                    .label("Save")
                    .size(100.0, 32.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Save save")),
            )
            // Value-bearing control with explicit visible `labelled_by`: matching passes, mismatch fails.
            .child(text("Project").key("project-lbl"))
            .child(
                row().key("combo-ok-lbl")
                    .role("combobox")
                    .label("Project (required)")
                    .labelled_by("project-lbl")
                    .focusable(true)
                    .size(160.0, 32.0)
                    .child(text("Bridge")),
            )
            .child(
                row().key("combo-bad-lbl")
                    .role("combobox")
                    .label("Workspace")
                    .labelled_by("project-lbl")
                    .focusable(true)
                    .size(160.0, 32.0)
                    .child(text("Bridge")),
            )
            // `labelled_by` compares visible text ("Project"), not the target's `.label()` override.
            .child(el().key("override-lbl").label("Workspace").child(text("Project")))
            .child(
                row().key("combo-override-lbl")
                    .role("combobox")
                    .label("Workspace")
                    .labelled_by("override-lbl")
                    .focusable(true)
                    .size(160.0, 32.0)
                    .child(text("Bridge")),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 640.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let issues = rt.a11y_audit();
    let expected = [
        "file-missing-word",
        "partial-word",
        "partial-digit",
        "missing-word",
        "dup-word",
        "combo-bad-lbl",
        "combo-override-lbl",
    ];
    assert_eq!(issues.len(), expected.len(), "got: {issues:#?}");
    for k in expected {
        assert!(
            find_issue(&issues, Some(k), A11yAuditRule::LabelInNameMismatch).is_some(),
            "expected LabelInNameMismatch on {k}, got: {issues:#?}"
        );
    }
    for k in ["combo-val", "spin-val", "file-ok", "badge-ok", "docs-ok", "combo-ok-lbl"] {
        assert!(
            find_issue(&issues, Some(k), A11yAuditRule::LabelInNameMismatch).is_none(),
            "unexpected LabelInNameMismatch on {k}, got: {issues:#?}"
        );
    }
}

#[test]
fn small_target_expands_for_textbox_wrapper_and_hit_box_only() {
    #[derive(Default)]
    struct State {
        ok: TextEdit,
        short: TextEdit,
        with_btn: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().gap(8.0)
            // 300x36 textbox wrapper expands inner 280x18 text_input -> passes SmallTarget.
            .child(
                row().role("textbox")
                    .size(300.0, 36.0)
                    .center_y()
                    .child(
                        text_input(&s.ok, crate::tok::type_::BODY)
                            .key("ti-ok")
                            .single_line()
                            .label("Title")
                            .size(280.0, 18.0)
                            .on_edit(|s: &mut State| &mut s.ok),
                    ),
            )
            // 300x20 textbox wrapper stays under 24 pt height -> still fails SmallTarget.
            .child(
                row().role("textbox")
                    .size(300.0, 20.0)
                    .center_y()
                    .child(
                        text_input(&s.short, crate::tok::type_::BODY)
                            .key("ti-short")
                            .single_line()
                            .label("Short")
                            .size(280.0, 18.0)
                            .on_edit(|s: &mut State| &mut s.short),
                    ),
            )
            // 16x16 trailing button inside 300x36 textbox wrapper keeps its own target size.
            .child(
                row().role("textbox")
                    .size(300.0, 36.0)
                    .center_y()
                    .child(
                        text_input(&s.with_btn, crate::tok::type_::BODY)
                            .key("ti-with-btn")
                            .single_line()
                            .label("Search")
                            .size(260.0, 18.0)
                            .on_edit(|s: &mut State| &mut s.with_btn),
                    )
                    .child(
                        el().key("ti-clear")
                            .role("button")
                            .label("Clear")
                            .size(16.0, 16.0)
                            .on_press(|_: &mut State| {}),
                    ),
            )
            // 120x36 a11y_hit_box expands 22x18 spinbutton without its own press handler;
            // 16x16 button with its own on_press inside a11y_hit_box is not expanded.
            .child(
                row().role("group")
                    .size(120.0, 36.0)
                    .center_y()
                    .a11y_hit_box()
                    .child(
                        row().key("seg-ok")
                            .role("spinbutton")
                            .label("Year")
                            .focusable(true)
                            .size(22.0, 18.0)
                            .child(text("2026")),
                    )
                    .child(
                        el().key("seg-picker")
                            .role("button")
                            .label("Choose date")
                            .size(16.0, 16.0)
                            .on_press(|_: &mut State| {}),
                    ),
            )
            // 120x20 a11y_hit_box stops expansion even inside a larger outer hit box.
            .child(
                col().size(200.0, 48.0).a11y_hit_box().child(
                    row().role("group")
                        .size(120.0, 20.0)
                        .center_y()
                        .a11y_hit_box()
                        .child(
                            row().key("seg-short")
                                .role("spinbutton")
                                .label("Month")
                                .focusable(true)
                                .size(22.0, 18.0)
                                .child(text("12")),
                        ),
                ),
            )
            // 22x26 spinbutton inside 120x20 a11y_hit_box must not combine axes into 120x26.
            .child(
                row().role("group")
                    .size(120.0, 20.0)
                    .center_y()
                    .a11y_hit_box()
                    .child(
                        row().key("seg-tall-in-short")
                            .role("spinbutton")
                            .label("Day")
                            .focusable(true)
                            .size(22.0, 26.0)
                            .child(text("20")),
                    ),
            )
            // 16x16 standalone button inside 400x400 col is not expanded.
            .child(
                col().size(400.0, 400.0).child(
                    el().key("standalone-tiny")
                        .role("button")
                        .label("Tiny")
                        .size(16.0, 16.0)
                        .on_press(|_: &mut State| {}),
                ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (420.0, 720.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let issues = rt.a11y_audit();
    let expected = [
        "ti-short",
        "ti-clear",
        "seg-picker",
        "seg-short",
        "seg-tall-in-short",
        "standalone-tiny",
    ];
    assert_eq!(issues.len(), expected.len(), "got: {issues:#?}");
    for k in expected {
        assert!(
            find_issue(&issues, Some(k), A11yAuditRule::SmallTarget).is_some(),
            "expected SmallTarget on {k}, got: {issues:#?}"
        );
    }
    for k in ["ti-ok", "ti-with-btn", "seg-ok"] {
        assert!(
            find_issue(&issues, Some(k), A11yAuditRule::SmallTarget).is_none(),
            "unexpected SmallTarget on {k}, got: {issues:#?}"
        );
    }
}

#[test]
fn small_target_unkeyed_pressable_uses_drawn_width_and_height_at_nonzero_origin() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().pl(20.0).pt(20.0).gap(80.0)
            // 40x40 at (20, 20): compliant; r[2] - r[0] would be 20 < 24 (false positive).
            .child(
                el().key("ok-offset")
                    .role("presentation")
                    .size(40.0, 40.0)
                    .on_press(|_: &mut ()| {}),
            )
            // 10x10 at (20, 140): too small; r[2] - r[0] and r[3] - r[1] would be negative (false negative).
            .child(
                el().key("tiny-offset")
                    .role("presentation")
                    .size(10.0, 10.0)
                    .on_press(|_: &mut ()| {}),
            )
            // 24x24 at (20, 230): exact default WCAG 2.5.8 floor must pass at non-zero origin.
            .child(el().size(24.0, 24.0).on_background_press(|_: &mut ()| {}))
    }

    let rt = run_frame(view);
    let issues = rt.a11y_audit();
    assert_eq!(issues.len(), 1, "expected only tiny-offset SmallTarget, got: {issues:#?}");
    let issue = find_issue(&issues, Some("tiny-offset"), A11yAuditRule::SmallTarget)
        .expect("expected SmallTarget on tiny-offset");
    assert_eq!(issue.detail, "hit target 10.0x10.0 pt is smaller than 24x24 pt");
}