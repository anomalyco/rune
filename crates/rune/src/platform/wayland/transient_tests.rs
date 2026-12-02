use super::*;

#[test]
fn validate_foreign_handle_rejects_empty_and_embedded_nul() {
    assert_eq!(validate_foreign_handle("valid-handle"), Ok("valid-handle"));
    assert_eq!(validate_foreign_handle(""), Err(TransientOutcome::ParentGone));
    assert_eq!(validate_foreign_handle("bad\0handle"), Err(TransientOutcome::ParentGone));
}

#[test]
fn classify_foreign_import_distinguishes_destroyed_done_timeout_and_failure() {
    assert_eq!(classify_foreign_import(false, SyncResult::Done), TransientOutcome::Applied);
    assert_eq!(classify_foreign_import(false, SyncResult::TimedOut), TransientOutcome::Applied);
    assert_eq!(classify_foreign_import(false, SyncResult::Failed), TransientOutcome::Unsupported);
    assert_eq!(classify_foreign_import(true, SyncResult::Done), TransientOutcome::ParentGone);
    assert_eq!(classify_foreign_import(true, SyncResult::TimedOut), TransientOutcome::ParentGone);
    assert_eq!(classify_foreign_import(true, SyncResult::Failed), TransientOutcome::ParentGone);
}
