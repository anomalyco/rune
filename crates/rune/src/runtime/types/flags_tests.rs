use super::NodeFlags;

#[test]
fn same_for_epoch_ignores_commit_marks_and_virtual_mount_only() {
    let ignored = [
        NodeFlags::REBUILT,
        NodeFlags::REPAINTED,
        NodeFlags::VIRTUAL_MOUNT,
    ];
    let ignored_mask = ignored.into_iter().fold(0u32, |acc, b| acc | b);
    assert_eq!(NodeFlags::EPOCH_IGNORE, ignored_mask);

    for shift in 0..32u32 {
        let bit = 1u32 << shift;
        let zero = NodeFlags(0);
        let one = NodeFlags(bit);
        let all = NodeFlags(!0u32);
        let without = NodeFlags(!bit);

        if ignored.contains(&bit) {
            assert!(zero.same_for_epoch(one), "bit 1 << {shift} must be ignored");
            assert!(one.same_for_epoch(zero), "bit 1 << {shift} must be ignored");
            assert!(all.same_for_epoch(without), "bit 1 << {shift} must be ignored");
        } else {
            assert!(!zero.same_for_epoch(one), "bit 1 << {shift} must be compared");
            assert!(!one.same_for_epoch(zero), "bit 1 << {shift} must be compared");
            assert!(!all.same_for_epoch(without), "bit 1 << {shift} must be compared");
        }
    }

    let base = NodeFlags(!ignored_mask);
    let with_ignored = NodeFlags(!0u32);
    assert!(base.same_for_epoch(with_ignored));

    let mut cleared = NodeFlags(ignored_mask);
    cleared.clear_commit_marks();
    assert!(!cleared.has(NodeFlags::REBUILT));
    assert!(!cleared.has(NodeFlags::REPAINTED));
    assert!(cleared.has(NodeFlags::VIRTUAL_MOUNT));
}
