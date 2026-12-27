use rune_core::A11yAuditRule;

use crate::a11y_check::{check_source, parse_unified_diff_ranges};
use crate::args::{Command, parse};

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn reports_unnamed_icon_button_at_key_line_and_kit_icon_button() {
    let src = r#"
fn view(kit: &Kit) -> El {
    col()
        .child(
            el()
                .key("close-btn")
                .on_press(|_: &mut ()| {})
                .child(icon(&icons::X)),
        )
        .child(IconButton::new(&icons::PLUS).build(kit))
        .child(IconButton::new(&icons::PLUS).label("Add").build(kit))
        .child(IconButton::new(&icons::PLUS).help("Add item").build(kit))
}
"#;
    let findings = check_source("src/view.rs", src);
    assert_eq!(findings.len(), 2, "got: {findings:#?}");
    assert_eq!(findings[0].file, "src/view.rs");
    assert_eq!(findings[0].line, 6);
    assert_eq!(findings[0].rule, A11yAuditRule::UnnamedControl);
    assert_eq!(findings[1].line, 10);
    assert_eq!(findings[1].rule, A11yAuditRule::UnnamedControl);
}

#[test]
fn reports_focus_role_mismatch_unnamed_image_and_label_in_name() {
    let src = r#"
fn view() -> El {
    col()
        .child(el().role("group").focusable(true))
        .child(el().role("checkbox").label("Accept").focusable(false))
        .child(el().role("checkbox").label("Accept").focusable(false).disabled(true))
        .child(image(pic))
        .child(image(pic).a11y_hidden())
        .child(image(pic).label("Avatar"))
        .child(el().label("Submit form").on_press(|_: &mut ()| {}).child(text("Cancel")))
        .child(el().label("Save changes").on_press(|_: &mut ()| {}).child(text("Save")))
}
"#;
    let findings = check_source("src/view.rs", src);
    let rules: Vec<(u32, A11yAuditRule)> = findings.iter().map(|f| (f.line, f.rule)).collect();
    assert_eq!(
        rules,
        vec![
            (4, A11yAuditRule::FocusRoleMismatch),
            (5, A11yAuditRule::FocusRoleMismatch),
            (7, A11yAuditRule::UnnamedImage),
            (10, A11yAuditRule::LabelInNameMismatch),
        ],
        "got: {findings:#?}"
    );
}

#[test]
fn stays_silent_on_ambiguous_chains_and_honors_allow_comments_with_reason() {
    let src = r#"
fn view(child_el: El, kit: &Kit) -> El {
    let mut btn = el().on_press(|_: &mut ()| {});
    btn = btn.label("Later");
    let unfinished = IconButton::new(&icons::PLUS);
    col()
        .child(btn)
        .child(unfinished.label("Done").build(kit))
        .child(el().on_press(|_: &mut ()| {}).child(child_el))
        .child(el().on_press(|_: &mut ()| {}).child(text("OK")))
        .child(el().on_press(|_: &mut ()| {}).when(true, |e| e.label("Dyn")))
        // rune-a11y-allow(unnamed-control): named by enclosing interactive row
        .child(el().on_press(|_: &mut ()| {}).child(icon(&icons::X)))
        // rune-a11y-allow(unnamed-control):
        .child(el().on_press(|_: &mut ()| {}).child(icon(&icons::X)))
}
"#;
    let findings = check_source("src/view.rs", src);
    assert_eq!(findings.len(), 1, "only empty-reason allow should still report: {findings:#?}");
    assert_eq!(findings[0].line, 15);
    assert_eq!(findings[0].rule, A11yAuditRule::UnnamedControl);
}

#[test]
fn parses_unified_diff_ranges_and_cli_flags() {
    let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -10,0 +11,3 @@ fn view() {
@@ -25 +28 @@ fn other() {
@@ -40,2 +42,0 @@ fn removed() {
";
    let ranges = parse_unified_diff_ranges(diff);
    assert_eq!(ranges.get("src/a.rs"), Some(&vec![(11, 13), (28, 28)]));

    let cmd = parse(&svec(&["rune", "check", "--a11y", "--base", "origin/main"])).expect("parse");
    let Command::Check(opts) = cmd else { panic!("expected Check") };
    assert!(opts.a11y);
    assert_eq!(opts.base.as_deref(), Some("origin/main"));

    assert!(parse(&svec(&["rune", "check", "--base", "origin/main"])).is_err());
    assert!(parse(&svec(&["rune", "check", "--a11y", "--base", ""])).is_err());
    assert!(parse(&svec(&["rune", "check", "--a11y", "--base", "--bad"])).is_err());
}
