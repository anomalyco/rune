use super::A11ySourceLocation;
use crate::{A11yAuditRule, Cx, El, Env, Runtime, col, el};

#[test]
fn keyed_issue_records_debug_key_source_location_and_unkeyed_is_none() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let keyed = el().key("unnamed-keyed").role("button").size(32.0, 32.0).on_press(|_: &mut ()| {});
        let unkeyed = el().size(16.0, 16.0).on_background_press(|_: &mut ()| {});
        col().w_full().child(keyed).child(unkeyed)
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let issues = rt.a11y_audit();

    let keyed = issues
        .iter()
        .find(|i| i.key.as_deref() == Some("unnamed-keyed") && i.rule == A11yAuditRule::UnnamedControl)
        .expect("expected UnnamedControl on unnamed-keyed");
    #[cfg(debug_assertions)]
    {
        let loc: &A11ySourceLocation = keyed.location.as_ref().expect("expected source location in debug build");
        assert_eq!(loc.file, file!());
        assert_eq!(loc.line, 7);
        assert!(loc.column >= 1);
        assert!(loc.to_string().starts_with(&format!("{}:7:", file!())));
    }
    #[cfg(not(debug_assertions))]
    {
        let _: Option<&A11ySourceLocation> = keyed.location.as_ref();
        assert!(keyed.location.is_none());
    }

    let unkeyed = issues
        .iter()
        .find(|i| i.key.is_none() && i.rule == A11yAuditRule::SmallTarget)
        .expect("expected SmallTarget on unkeyed pressable");
    assert!(unkeyed.location.is_none());

    // `A11yAuditRule` is defined in `rune-core` and re-exported identically.
    assert_eq!(
        rune_core::A11yAuditRule::parse("unnamed-control"),
        Some(A11yAuditRule::UnnamedControl)
    );
    assert_eq!(rune_core::A11yAuditRule::ALL.len(), 8);
}
