//! Unit tests for compact [`super::Sent`] metadata, 128-bit `rune_a11y::Node` content hashing,
//! lazy rare-block allocation/in-place reuse, O(1) sticky-relation scroll updates, and `A11yTree`
//! heap accounting.

use rune_a11y::{
    Action, Affine, AriaCurrent, AutoComplete, Color, CustomAction, HasPopup, Invalid, ListStyle,
    Live, Node as AkNode, NodeId as AkId, Orientation, Rect as AkRect, Role, SortDirection,
    TextAlign, TextDecoration, TextDecorationStyle, TextDirection, TextPosition, TextSelection,
    Toggled, TreeId, VerticalOffset,
};

use super::{Sent, hash_node};
use crate::{AccessibilityLink, Cx, El, Env, Runtime, ScrollSpec, col, row, text};

#[test]
fn sent_meta_stays_compact_and_avoids_duplicating_node_payloads() {
    #[cfg(target_pointer_width = "64")]
    {
        assert!(std::mem::size_of::<Sent>() <= 88);
        assert!(Sent::rare_size() <= 128);
    }

    let mut run = AkNode::new(Role::TextRun);
    run.set_label("Long accessible label");
    run.set_value("A".repeat(32 * 1024));
    run.set_character_lengths(vec![1u8; 4096]);
    run.set_character_positions((0..4096).map(|i| i as f32 * 7.5).collect::<Vec<_>>());
    run.set_character_widths(vec![7.5f32; 4096]);
    run.set_bounds(AkRect {
        x0: 0.0,
        y0: 0.0,
        x1: 300.0,
        y1: 20.0,
    });

    let sent = Sent::from_node(42, 1, None, &run);
    assert_eq!(
        sent.heap_bytes(),
        0,
        "leaf TextRun with no children or rare attrs allocates 0 heap bytes"
    );
    assert!(sent.matches_node(&run));
    assert_eq!(sent.role(), Role::TextRun);
    assert_eq!(
        sent.bounds(),
        Some(AkRect {
            x0: 0.0,
            y0: 0.0,
            x1: 300.0,
            y1: 20.0
        })
    );
    assert!(sent.children().is_empty());
    assert!(sent.transform().is_none());

    // Exact byte delta for children + rare metadata.
    let mut with_kids = AkNode::new(Role::GenericContainer);
    with_kids.set_children(vec![AkId(10), AkId(11), AkId(12)]);
    let sent_kids = Sent::from_node(1, 1, None, &with_kids);
    assert_eq!(sent_kids.heap_bytes(), 3 * std::mem::size_of::<AkId>());

    with_kids.set_transform(Affine::translate((0.0, -40.0)));
    let mut sent_scroll = Sent::from_node(1, 1, None, &with_kids);
    assert_eq!(
        sent_scroll.heap_bytes(),
        3 * std::mem::size_of::<AkId>() + Sent::rare_size()
    );

    // Updating a scroll container's transform reuses the existing `Box<SentRare>` in place.
    let rare_before = sent_scroll
        .rare_ptr()
        .expect("transform allocates SentRare");
    with_kids.set_transform(Affine::translate((0.0, -80.0)));
    sent_scroll.update_from_node(2, 2, &with_kids);
    assert_eq!(
        sent_scroll.rare_ptr(),
        Some(rare_before),
        "scroll update must reuse Box<SentRare> in place without reallocating"
    );
    assert_eq!(
        sent_scroll.transform(),
        Some(&Affine::translate((0.0, -80.0)))
    );
}

#[test]
fn sent_rare_allocates_lazily_and_frees_when_cleared() {
    let mut node = AkNode::new(Role::Button);
    node.set_label("Save");
    let mut sent = Sent::from_node(1, 1, None, &node);
    assert_eq!(sent.heap_bytes(), 0);

    // Clearing an absent live_sig must not allocate `SentRare`.
    sent.set_live_sig(None);
    assert_eq!(sent.heap_bytes(), 0);

    // Setting a live_sig allocates `SentRare`; clearing it frees `SentRare`.
    sent.set_live_sig(Some(0x1234));
    assert_eq!(sent.heap_bytes(), Sent::rare_size());
    assert_eq!(sent.live_sig(), Some(0x1234));
    sent.set_live_sig(None);
    assert_eq!(sent.heap_bytes(), 0);
    assert_eq!(sent.live_sig(), None);
}

#[test]
fn hash_node_detects_every_field_mutation() {
    let base = AkNode::new(Role::Button);
    let base_hash = hash_node(&base);

    let mutations: Vec<(&str, Box<dyn FnOnce(&mut AkNode)>)> = vec![
        ("role", Box::new(|n| n.set_role(Role::CheckBox))),
        ("action", Box::new(|n| n.add_action(Action::Click))),
        (
            "child_action",
            Box::new(|n| n.add_child_action(Action::Focus)),
        ),
        ("disabled", Box::new(|n| n.set_disabled())),
        ("read_only", Box::new(|n| n.set_read_only())),
        ("busy", Box::new(|n| n.set_busy())),
        ("modal", Box::new(|n| n.set_modal())),
        ("clips_children", Box::new(|n| n.set_clips_children())),
        ("children", Box::new(|n| n.set_children(vec![AkId(9)]))),
        ("controls", Box::new(|n| n.set_controls(vec![AkId(10)]))),
        ("owns", Box::new(|n| n.set_owns(vec![AkId(11)]))),
        (
            "active_descendant",
            Box::new(|n| n.set_active_descendant(AkId(12))),
        ),
        ("next_on_line", Box::new(|n| n.set_next_on_line(AkId(13)))),
        ("label", Box::new(|n| n.set_label("Save"))),
        ("label empty vs none", Box::new(|n| n.set_label(""))),
        ("description", Box::new(|n| n.set_description("Saves file"))),
        ("value", Box::new(|n| n.set_value("hello"))),
        ("author_id", Box::new(|n| n.set_author_id("btn-save"))),
        ("class_name", Box::new(|n| n.set_class_name("primary"))),
        ("placeholder", Box::new(|n| n.set_placeholder("Type here"))),
        ("url", Box::new(|n| n.set_url("https://example.com"))),
        ("scroll_y", Box::new(|n| n.set_scroll_y(42.0))),
        ("numeric_value", Box::new(|n| n.set_numeric_value(0.5))),
        ("font_size", Box::new(|n| n.set_font_size(14.0))),
        ("row_count", Box::new(|n| n.set_row_count(5))),
        ("size_of_set", Box::new(|n| n.set_size_of_set(10))),
        ("position_in_set", Box::new(|n| n.set_position_in_set(2))),
        ("level", Box::new(|n| n.set_level(1))),
        (
            "color_value",
            Box::new(|n| {
                n.set_color_value(Color {
                    red: 1,
                    green: 2,
                    blue: 3,
                    alpha: 255,
                })
            }),
        ),
        (
            "underline",
            Box::new(|n| {
                n.set_underline(TextDecoration {
                    style: TextDecorationStyle::Solid,
                    color: Color {
                        red: 10,
                        green: 20,
                        blue: 30,
                        alpha: 255,
                    },
                })
            }),
        ),
        (
            "character_lengths",
            Box::new(|n| n.set_character_lengths(vec![1, 1])),
        ),
        ("word_starts", Box::new(|n| n.set_word_starts(vec![0]))),
        (
            "character_positions",
            Box::new(|n| n.set_character_positions(vec![0.0, 8.0])),
        ),
        (
            "character_widths",
            Box::new(|n| n.set_character_widths(vec![8.0, 8.0])),
        ),
        ("expanded false", Box::new(|n| n.set_expanded(false))),
        ("expanded true", Box::new(|n| n.set_expanded(true))),
        ("selected false", Box::new(|n| n.set_selected(false))),
        ("invalid", Box::new(|n| n.set_invalid(Invalid::True))),
        ("toggled", Box::new(|n| n.set_toggled(Toggled::True))),
        ("live", Box::new(|n| n.set_live(Live::Polite))),
        (
            "text_direction",
            Box::new(|n| n.set_text_direction(TextDirection::RightToLeft)),
        ),
        (
            "orientation",
            Box::new(|n| n.set_orientation(Orientation::Horizontal)),
        ),
        (
            "sort_direction",
            Box::new(|n| n.set_sort_direction(SortDirection::Ascending)),
        ),
        (
            "aria_current",
            Box::new(|n| n.set_aria_current(AriaCurrent::Page)),
        ),
        (
            "auto_complete",
            Box::new(|n| n.set_auto_complete(AutoComplete::List)),
        ),
        ("has_popup", Box::new(|n| n.set_has_popup(HasPopup::Menu))),
        (
            "list_style",
            Box::new(|n| n.set_list_style(ListStyle::Numeric)),
        ),
        (
            "text_align",
            Box::new(|n| n.set_text_align(TextAlign::Center)),
        ),
        (
            "vertical_offset",
            Box::new(|n| n.set_vertical_offset(VerticalOffset::Superscript)),
        ),
        (
            "transform",
            Box::new(|n| n.set_transform(Affine::translate((10.0, -20.0)))),
        ),
        (
            "bounds",
            Box::new(|n| {
                n.set_bounds(AkRect {
                    x0: 1.0,
                    y0: 2.0,
                    x1: 30.0,
                    y1: 40.0,
                })
            }),
        ),
        (
            "text_selection",
            Box::new(|n| {
                n.set_text_selection(TextSelection {
                    anchor: TextPosition {
                        node: AkId(5),
                        character_index: 1,
                    },
                    focus: TextPosition {
                        node: AkId(5),
                        character_index: 4,
                    },
                })
            }),
        ),
        ("tree_id", Box::new(|n| n.set_tree_id(TreeId::ROOT))),
        (
            "custom_actions",
            Box::new(|n| {
                n.set_custom_actions(vec![CustomAction {
                    id: 7,
                    description: "Pin".into(),
                }])
            }),
        ),
    ];

    for (name, mutate) in mutations {
        let mut mutated = AkNode::new(Role::Button);
        mutate(&mut mutated);
        assert_ne!(
            hash_node(&mutated),
            base_hash,
            "hash_node failed to detect mutation: {name}"
        );
    }

    // Signed zero normalizes identically to `PartialEq` (-0.0 == +0.0).
    let mut neg_zero = AkNode::new(Role::Button);
    neg_zero.set_scroll_y(-0.0);
    let mut pos_zero = AkNode::new(Role::Button);
    pos_zero.set_scroll_y(0.0);
    assert_eq!(hash_node(&neg_zero), hash_node(&pos_zero));
}

#[test]
fn a11y_gauge_is_independent_of_duplicated_node_string_and_run_payloads() {
    fn view(payload_len: &usize, _: &mut Cx<usize>) -> El {
        let word = "x".repeat(*payload_len);
        let mut root = col().key("root").size(600.0, 600.0);
        for i in 0..16 {
            root = root.child(
                text(format!("r{i}:{word}"))
                    .key(format!("row-{i}"))
                    .size(580.0, 20.0),
            );
        }
        root
    }

    let mut short_rt = Runtime::new(4usize, view, (600.0, 600.0), Env::new(true, 1.0));
    short_rt.frame(0.0);
    let mut short_link = AccessibilityLink::new();
    short_link.activate();
    let _ = short_link
        .service(&mut short_rt, "Window")
        .expect("short initial update");

    let mut huge_rt = Runtime::new(4096usize, view, (600.0, 600.0), Env::new(true, 1.0));
    huge_rt.frame(0.0);
    let mut huge_link = AccessibilityLink::new();
    huge_link.activate();
    let _ = huge_link
        .service(&mut huge_rt, "Window")
        .expect("huge initial update");

    if procwatch::gauges_enabled() {
        let short_bytes = short_rt.core().host.a11y().expect("active").gauge_bytes();
        let huge_bytes = huge_rt.core().host.a11y().expect("active").gauge_bytes();
        assert!(short_bytes > 0);
        assert_eq!(
            huge_bytes, short_bytes,
            "64 KiB of extra text payloads must add 0 bytes to A11yTree::sent gauge"
        );
    }
}

#[test]
fn sticky_header_with_keyed_relations_scrolls_without_building_key_index() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut scroller = col()
            .key("scroller")
            .scroll(ScrollSpec::default())
            .size(240.0, 120.0)
            .child(
                row()
                    .key("sticky-hdr")
                    .role("listbox")
                    .focusable(true)
                    .labelled_by("ext-title")
                    .described_by("ext-desc")
                    .controls("ext-panel")
                    .owns("ext-owned")
                    .active_descendant("opt-1")
                    .sticky_top(0.0)
                    .size(220.0, 24.0)
                    .child(
                        row()
                            .key("opt-1")
                            .role("option")
                            .label("Option 1")
                            .size(80.0, 18.0),
                    ),
            )
            .child(
                text("Sticky selectable line")
                    .key("sticky-txt")
                    .selectable(true)
                    .sticky_top(24.0)
                    .size(220.0, 20.0),
            );
        for i in 0..20 {
            scroller = scroller.child(
                text(format!("Row {i}: {}", "payload ".repeat(24)))
                    .key(format!("row-{i}"))
                    .selectable(true)
                    .size(220.0, 24.0),
            );
        }
        col()
            .key("root")
            .size(300.0, 260.0)
            .child(text("Board Title").key("ext-title").size(160.0, 18.0))
            .child(text("Board Description").key("ext-desc").size(160.0, 18.0))
            .child(
                col()
                    .key("ext-panel")
                    .role("region")
                    .label("Panel")
                    .size(100.0, 20.0),
            )
            .child(
                col()
                    .key("ext-owned")
                    .role("region")
                    .label("Owned")
                    .size(100.0, 20.0),
            )
            .child(scroller)
    }

    let mut rt = Runtime::new((), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Window").expect("initial update");
    assert!(initial.nodes.len() > 20);

    // Scroll down on the `scrolled_only` fast path; `check_sent` inside `update_with_revision`
    // verifies full-walk parity and precomputed relations avoid building `KeyIndex`.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroller", 0.0, 90.0);
        false
    });
    rt.frame(0.0);
    let scrolled = link.service(&mut rt, "Window").expect("scrolled update");
    assert!(
        !super::super::last_scroll_built_key_index(rt.core().semantic_view()),
        "scrolled_only sticky rebuild must not construct KeyIndex"
    );
    let (_, hdr) = scrolled
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("sticky-hdr"))
        .expect("sticky header bounds update emitted on scroll");
    assert_eq!(hdr.label(), Some("Board Title"));
    assert_eq!(hdr.description(), Some("Board Description"));
    assert_eq!(hdr.controls().len(), 1);
    assert_eq!(hdr.owns().len(), 1);
    assert!(hdr.active_descendant().is_some());
}

#[test]
fn lazy_hash_skips_plain_nodes_and_hashes_scroll_sticky_and_long_fields() {
    let mut run = AkNode::new(Role::TextRun);
    run.set_value("Hello lazy world");
    let mut lazy = Sent::from_node_lazy(7, 1, None, &run, false);
    assert_eq!(lazy.heap_bytes(), 0);
    assert!(!lazy.has_content_hash());
    assert!(!lazy.has_sub_nodes());
    assert!(!lazy.matches_hash([0, 0]));
    assert!(!lazy.matches_node(&run));
    let expected = hash_node(&run);
    assert_eq!(lazy.ensure_hashed(&run), expected);
    assert!(lazy.has_content_hash());
    assert!(lazy.matches_hash(expected));
    assert!(lazy.matches_node(&run));

    struct CheckSentReset(bool);
    impl Drop for CheckSentReset {
        fn drop(&mut self) {
            super::super::CHECK_SENT.set(self.0);
        }
    }
    struct S {
        big: crate::edit::TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut scroller = col()
            .key("scroller")
            .scroll(ScrollSpec::default())
            .size(260.0, 140.0)
            .child(
                text("Sticky selectable")
                    .key("sticky-txt")
                    .selectable(true)
                    .sticky_top(0.0)
                    .size(220.0, 20.0),
            );
        for i in 0..8 {
            scroller = scroller.child(
                text(format!("Plain row {i}"))
                    .key(format!("plain-{i}"))
                    .selectable(true)
                    .size(220.0, 20.0),
            );
        }
        col()
            .key("root")
            .size(320.0, 320.0)
            .child(scroller)
            .child(
                crate::text_input(&s.big, crate::tok::type_::BODY)
                    .key("long-field")
                    .size(260.0, 100.0)
                    .on_edit(|s: &mut S| &mut s.big),
            )
    }

    let big_text = "long line for lazy hash coverage\n".repeat(2500);
    let mut rt = Runtime::new(
        S {
            big: crate::edit::TextEdit::new(big_text),
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let _guard = CheckSentReset(super::super::CHECK_SENT.replace(false));
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.service(&mut rt, "Window").expect("initial update");

    let view = rt.core().semantic_view();
    let tree = view.a11y().expect("active tree");
    let find_nid = |k: &str| {
        view.nodes()
            .iter()
            .find(|n| n.key.as_deref() == Some(k))
            .unwrap_or_else(|| panic!("missing {k}"))
            .id
    };

    let plain_nid = find_nid("plain-0");
    let plain_sent = &tree.sent[&super::super::element_id(plain_nid).0];
    assert!(
        !plain_sent.has_content_hash(),
        "plain selectable row must skip hash_node"
    );
    assert!(
        plain_sent.has_sub_nodes(),
        "selectable row owns TextRun sub-nodes"
    );
    for &c in plain_sent.children() {
        assert!(
            !tree.sent[&c.0].has_content_hash(),
            "plain TextRun must skip hash_node"
        );
    }

    let scroller_nid = find_nid("scroller");
    assert!(
        tree.sent[&super::super::element_id(scroller_nid).0].has_content_hash(),
        "scroller must compute content_hash for scrolled_only diffing"
    );

    let sticky_nid = find_nid("sticky-txt");
    let sticky_sent = &tree.sent[&super::super::element_id(sticky_nid).0];
    assert!(
        sticky_sent.has_content_hash(),
        "sticky node must compute content_hash"
    );
    for &c in sticky_sent.children() {
        if super::super::split_id(c).1 != 0 {
            assert!(
                tree.sent[&c.0].has_content_hash(),
                "sticky sub-node must compute content_hash"
            );
        }
    }

    let lf_nid = find_nid("long-field");
    let lbox_id = super::super::lines_box_id(lf_nid);
    let lbox_sent = &tree.sent[&lbox_id.0];
    assert!(
        lbox_sent.has_content_hash(),
        "long-field lines_box must compute content_hash"
    );
    assert!(
        lbox_sent.has_sub_nodes(),
        "long-field lines_box owns drawn lines"
    );
    for &c in lbox_sent.children() {
        assert!(
            tree.sent[&c.0].has_content_hash(),
            "drawn_line_id must compute content_hash"
        );
    }
}

#[test]
fn sub_node_pruning_and_text_sub_print_reuse_preserve_full_build_parity() {
    struct S {
        body: String,
        label: &'static str,
        show_extra: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(300.0, 260.0)
            .child(
                text(s.body.clone())
                    .key("doc")
                    .selectable(true)
                    .label(s.label)
                    .link(crate::Link::new(0..4, "top"))
                    .size(280.0, 80.0),
            );
        if s.show_extra {
            root = root.child(
                text("Extra sibling")
                    .key("extra")
                    .selectable(true)
                    .size(200.0, 20.0),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            body: "Line one\nLine two\nLine three\nLine four".to_owned(),
            label: "v1",
            show_extra: true,
        },
        view,
        (300.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.service(&mut rt, "Window").expect("initial update");

    // 1. Non-text attribute change on selectable text: text_sub_print matches, so
    // walk::build_with_reuse skips emitting TextRun/Link sub-nodes while check_sent passes.
    rt.update(|s, _| s.label = "v2");
    rt.frame(0.0);
    let attr_upd = link.service(&mut rt, "Window").expect("label update");
    let doc_nid = rt
        .core()
        .semantic_view()
        .nodes()
        .iter()
        .find(|n| n.key.as_deref() == Some("doc"))
        .expect("doc")
        .id;
    assert!(
        attr_upd
            .nodes
            .iter()
            .any(|(id, _)| *id == super::super::element_id(doc_nid)),
        "parent element node updates on label change"
    );
    assert!(
        !attr_upd.nodes.iter().any(|(id, _)| {
            super::super::split_id(*id).0 == doc_nid && super::super::split_id(*id).1 != 0
        }),
        "unchanged TextRun/Link sub-nodes must be reused without re-emission"
    );

    // 2. Shrink line count without unmounting any top-level slot: direct sub_stack pruning
    // removes obsolete TextRun sub-nodes while skipping full sent_retain; check_sent verifies.
    rt.update(|s, _| s.body = "Line one".to_owned());
    rt.frame(0.0);
    let _ = link.service(&mut rt, "Window").expect("shrink lines update");

    // 3. Unmount a top-level sibling: exercises sent_retain + sub_prints.retain; check_sent verifies.
    rt.update(|s, _| s.show_extra = false);
    rt.frame(0.0);
    let _ = link
        .service(&mut rt, "Window")
        .expect("unmount sibling update");
}

#[test]
fn line_cache_invalidates_on_in_place_resize_rebreak() {
    struct S {
        w: crate::Live<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(360.0, 200.0).child(
            col().key("box").w(320.0).h(160.0).live_width(&s.w).child(
                text("alpha beta gamma delta epsilon zeta eta theta")
                    .key("wrapped")
                    .wrap()
                    .selectable(true)
                    .w_full(),
            ),
        )
    }

    let w = crate::Live::new(320.0f32);
    let mut rt = Runtime::new(
        S { w: w.clone() },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.service(&mut rt, "Window").expect("initial update");

    let wrapped_info = |rt: &Runtime<S>| {
        let view = rt.core().semantic_view();
        let idx = view
            .nodes()
            .iter()
            .position(|n| n.key.as_deref() == Some("wrapped"))
            .expect("wrapped node");
        let n = &view.nodes()[idx];
        let tree = view.a11y().expect("active tree");
        let sent = &tree.sent[&super::super::element_id(n.id).0];
        let run_count = sent
            .children()
            .iter()
            .filter(|&&c| super::super::split_id(c).1 != 0)
            .count();
        (n.text_epoch(), run_count)
    };

    let (epoch_before, runs_wide) = wrapped_info(&rt);
    let commits_before = rt.core().semantic_view().commits();
    assert!(runs_wide >= 1);

    // Narrow via live_width: rebreaks wrapped layout in place without a commit or text_epoch bump.
    w.set(70.0);
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let _ = link
        .service(&mut rt, "Window")
        .expect("resize rebreak update");
    let (epoch_after, runs_narrow) = wrapped_info(&rt);
    assert_eq!(
        epoch_after, epoch_before,
        "in-place live_width resize keeps text_epoch unchanged"
    );
    assert!(
        runs_narrow > runs_wide,
        "narrower wrap width must invalidate LineCache and produce more TextRun lines: {runs_wide} -> {runs_narrow}"
    );
}

#[test]
fn caret_browsing_blur_clears_selection_even_when_text_sub_print_matches() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(400.0, 200.0)
            .child(
                text("Hello caret browsing world")
                    .key("cb")
                    .selectable(true)
                    .caret_browsing(true)
                    .size(300.0, 40.0),
            )
            .child(
                crate::el()
                    .key("other")
                    .role("button")
                    .label("Other")
                    .focusable(true)
                    .size(80.0, 30.0),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("CaretBlur");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial update");

    let cb_id = {
        let view = rt.core().semantic_view();
        let n = view
            .nodes()
            .iter()
            .find(|n| n.key.as_deref() == Some("cb"))
            .expect("cb");
        super::super::element_id(n.id)
    };

    let tab = crate::KeyEvent {
        key: crate::Key::Tab,
        mods: crate::Mods::default(),
    };
    // Focus caret-browsing text -> publishes collapsed caret selection.
    rt.key(tab.clone());
    rt.frame(0.0);
    let focus_upd = rt.a11y_update().expect("focus update");
    let focused_cb = focus_upd
        .nodes
        .iter()
        .find(|(id, _)| *id == cb_id)
        .map(|(_, n)| n)
        .expect("cb updated on focus");
    assert!(
        focused_cb.text_selection().is_some(),
        "focused caret-browsing node must publish text_selection"
    );

    // Tab to sibling button -> blurs cb while its text/lines/geometry stay unchanged
    // (text_sub_print matches); blur must clear text_selection rather than restoring stale selection.
    rt.key(tab);
    rt.frame(0.0);
    let blur_upd = rt.a11y_update().expect("blur update");
    let blurred_cb = blur_upd
        .nodes
        .iter()
        .find(|(id, _)| *id == cb_id)
        .map(|(_, n)| n)
        .expect("cb updated on blur");
    assert!(
        blurred_cb.text_selection().is_none(),
        "blurred caret-browsing node must clear text_selection even when sub-nodes are reused"
    );
    assert!(
        rt.core()
            .semantic_view()
            .a11y()
            .expect("active tree")
            .sent[&cb_id.0]
            .text_selection()
            .is_none(),
        "A11yTree::sent must also clear text_selection on blur"
    );
}

#[test]
fn ancestor_read_only_toggle_invalidates_spelling_error_runs() {
    let _guard = crate::spell::with_test_misspelled(|s| {
        s.find("wrnog").map(|p| vec![(p, p + 5)]).unwrap_or_default()
    });

    struct S {
        ro: bool,
        edit: crate::edit::TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .key("outer")
            .read_only(s.ro)
            .size(400.0, 120.0)
            .child(
                crate::text_input(&s.edit, crate::tok::type_::BODY)
                    .key("field")
                    .w(360.0)
                    .h(60.0)
                    .spellcheck(true)
                    .on_edit(|s: &mut S| &mut s.edit),
            )
    }

    let mut rt = Runtime::new(
        S {
            ro: false,
            edit: crate::edit::TextEdit::new("hello wrnog world"),
        },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("ReadOnlySpell");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial update");

    let has_spelling_run = |rt: &Runtime<S>| {
        let tree = rt.accessibility_tree();
        tree.nodes
            .iter()
            .any(|(_, n)| n.role() == Role::TextRun && n.is_spelling_error())
    };
    assert!(
        has_spelling_run(&rt),
        "writable spellchecked input must emit a spelling-error TextRun"
    );

    // Toggle ancestor read_only to true: text_sub_print must invalidate and clear spelling runs.
    rt.update(|s, _| s.ro = true);
    rt.frame(0.0);
    let ro_upd = rt.a11y_update().expect("ancestor read_only update");
    assert!(
        ro_upd.nodes.iter().any(|(_, n)| n.role() == Role::TextRun),
        "ancestor read_only toggle must rebuild TextRun sub-nodes rather than reusing stale spelling runs"
    );
    assert!(
        !has_spelling_run(&rt),
        "ancestor read_only must suppress spelling-error TextRun markers"
    );

    // Toggle ancestor read_only back to false: spelling-error TextRun returns.
    rt.update(|s, _| s.ro = false);
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("ancestor writable update");
    assert!(
        has_spelling_run(&rt),
        "clearing ancestor read_only must restore spelling-error TextRun markers"
    );
}
