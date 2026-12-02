use super::*;

#[test]
fn validate_parent_xid_rejects_zero_and_self_parent() {
    assert_eq!(validate_parent_xid(0x100, 0), Err(TransientOutcome::ParentGone));
    assert_eq!(validate_parent_xid(0x100, 0x100), Err(TransientOutcome::ParentGone));
    assert_eq!(validate_parent_xid(0x100, 0x200), Ok(0x200));
}

#[test]
fn merge_atom_property_appends_dedupes_and_skips_zero() {
    assert_eq!(merge_atom_property(&[], 0), None);
    assert_eq!(merge_atom_property(&[], 42), Some(vec![42]));
    assert_eq!(merge_atom_property(&[10, 20], 42), Some(vec![10, 20, 42]));
    assert_eq!(merge_atom_property(&[10, 42, 20], 42), Some(vec![10, 42, 20]));
    assert_eq!(merge_atom_property(&[0, 10, 10, 0], 42), Some(vec![10, 42]));
}
