use super::{NodeFlags, NodeLayoutFlags};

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

#[test]
fn layout_flags_inline_transition_preserves_axis_bits_and_size_locks() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<NodeLayoutFlags>(), 1);
        assert_eq!(std::mem::size_of::<super::super::Node>(), 104);
        assert_eq!(std::mem::size_of::<crate::El>(), 160);
        assert!(std::mem::size_of::<super::super::NodeCold>() <= 160);
    }

    let presets = [
        (crate::Transition::none(), NodeLayoutFlags::TRANSITION_NONE),
        (crate::Transition::identity(), NodeLayoutFlags::TRANSITION_IDENTITY),
        (crate::Transition::opacity(), NodeLayoutFlags::TRANSITION_OPACITY),
    ];
    for (tr, expected_tag) in presets {
        assert_eq!(NodeLayoutFlags::encode_transition(&tr), expected_tag);
        assert!(NodeLayoutFlags::is_inline_transition(&tr));
        let tagged = NodeLayoutFlags::default().with_transition_tag(expected_tag);
        assert!(tagged.has_inline_transition());
        assert_eq!(tagged.inline_transition(), Some(tr));
        assert!(!tagged.stacks_vertically());
        assert!(!tagged.stacks_forward_vertically());
        let cleared = tagged.without_transition();
        assert!(!cleared.has_inline_transition());
        assert_eq!(cleared.inline_transition(), None);
    }

    let custom = crate::Transition::scale(0.9);
    assert_eq!(NodeLayoutFlags::encode_transition(&custom), NodeLayoutFlags::TRANSITION_COLD);
    assert!(!NodeLayoutFlags::is_inline_transition(&custom));
    assert!(!NodeLayoutFlags::default().has_inline_transition());
    assert_eq!(NodeLayoutFlags::default().inline_transition(), None);
}
