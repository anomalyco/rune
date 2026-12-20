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
    let axes = [
        (NodeLayoutFlags::from_style(&crate::row().style), false, false),
        (NodeLayoutFlags::from_style(&crate::col().style), true, true),
        (NodeLayoutFlags::from_style(&crate::col_reverse().style), true, false),
    ];
    for (base, vert, fwd) in axes {
        assert_eq!(base.stacks_vertically(), vert);
        assert_eq!(base.stacks_forward_vertically(), fwd);
        for (tr, expected_tag) in presets {
            assert_eq!(NodeLayoutFlags::encode_transition(&tr), expected_tag);
            assert!(NodeLayoutFlags::is_inline_transition(&tr));
            let tagged = base.with_transition_tag(expected_tag);
            assert!(tagged.has_inline_transition());
            assert_eq!(tagged.inline_transition(), Some(tr));
            assert_eq!(tagged.stacks_vertically(), vert);
            assert_eq!(tagged.stacks_forward_vertically(), fwd);

            let node = super::super::Node {
                id: rune_motion::NodeId(1),
                path: super::super::NodePath::empty(),
                key: super::super::NodeKey::NONE,
                handlers: Default::default(),
                cold: Default::default(),
                vis: crate::el::Visual::default(),
                taffy: rune_layout::SlotId(0),
                epoch: 0,
                flags: NodeFlags::default(),
                parent_idx: super::super::ParentIdx::from_option(None),
                role_tag: crate::el::RoleTag::GROUP,
                vis_flags: crate::el::VisualFlags::default(),
                hover_within_idx: super::super::NodeTables::NO_HOVER_WITHIN,
                motion_idx: super::super::NodeTables::DEFAULT_MOTION,
                geom_flags: super::super::NodeGeomFlags::ZERO,
                layout_flags: tagged,
                lang_idx: super::super::NodeTables::NO_LANG,
            };
            let stub = super::super::Node::moved_stub(&node);
            assert!(!stub.has_inline_transition());
            assert_eq!(stub.transition(), None);
            assert_eq!(stub.layout_flags.stacks_vertically(), vert);
            assert_eq!(stub.layout_flags.stacks_forward_vertically(), fwd);

            let cleared = tagged.without_transition();
            assert!(!cleared.has_inline_transition());
            assert_eq!(cleared.inline_transition(), None);
            assert_eq!(cleared.stacks_vertically(), vert);
            assert_eq!(cleared.stacks_forward_vertically(), fwd);
        }
        let reset = base
            .with_transition_tag(NodeLayoutFlags::TRANSITION_OPACITY)
            .with_transition_tag(NodeLayoutFlags::TRANSITION_COLD);
        assert_eq!(reset, base);
    }

    let neg_zero = crate::Transition::offset(-0.0, 0.0);
    assert_eq!(neg_zero, crate::Transition::identity());
    assert_eq!(NodeLayoutFlags::encode_transition(&neg_zero), NodeLayoutFlags::TRANSITION_COLD);
    assert!(!NodeLayoutFlags::is_inline_transition(&neg_zero));

    let nan = crate::Transition::offset(f32::NAN, 0.0);
    assert_eq!(NodeLayoutFlags::encode_transition(&nan), NodeLayoutFlags::TRANSITION_COLD);
    assert!(!NodeLayoutFlags::is_inline_transition(&nan));

    let custom = crate::Transition::scale(0.9);
    assert_eq!(NodeLayoutFlags::encode_transition(&custom), NodeLayoutFlags::TRANSITION_COLD);
    assert!(!NodeLayoutFlags::is_inline_transition(&custom));
    assert!(!NodeLayoutFlags::default().has_inline_transition());
    assert_eq!(NodeLayoutFlags::default().inline_transition(), None);
}
