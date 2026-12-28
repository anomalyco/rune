use super::{Node, Runtime};
use crate::{Anim, Curve, Direction, El, Env, Spring, col, el, memo, text};

/// Every builder call moves an `El`, and flatten moves each into a `Node`, so their sizes are
/// paid per element per rebuild. Fields most elements leave unset live behind a pointer.
#[test]
fn elements_and_nodes_stay_small() {
    let (el, node) = (std::mem::size_of::<El>(), std::mem::size_of::<Node>());
    eprintln!(
        "SIZES El={el} Node={node} NodeCold={} NodeRare={} Handlers={} VisualCold={} ElCold={} TextSpec={} TextCold={} TextStyle={} TextDir={} Visual={} CompactStyle={} PaintRec={}",
        std::mem::size_of::<super::types::NodeCold>(),
        std::mem::size_of::<super::types::NodeRare>(),
        std::mem::size_of::<crate::el::Handlers>(),
        std::mem::size_of::<crate::el::VisualCold>(),
        std::mem::size_of::<crate::el::ElCold>(),
        std::mem::size_of::<crate::el::TextSpec>(),
        std::mem::size_of::<crate::el::TextCold>(),
        std::mem::size_of::<crate::TextStyle>(),
        std::mem::size_of::<crate::text::TextDir>(),
        std::mem::size_of::<crate::el::Visual>(),
        std::mem::size_of::<rune_layout::CompactStyle>(),
        std::mem::size_of::<super::paint::keep::PaintRec>(),
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(el, 160, "El must stay packed at 160 bytes");
        assert_eq!(node, 104, "Node must stay packed at 104 bytes");
        assert_eq!(std::mem::size_of::<crate::el::Visual>(), 32, "Visual must stay packed at 32 bytes");
        assert_eq!(std::mem::size_of::<rune_layout::CompactStyle>(), 48, "CompactStyle must stay packed at 48 bytes");
        assert!(std::mem::size_of::<super::types::NodeCold>() <= 160, "NodeCold must stay compact (<= 160 bytes)");
        assert!(std::mem::size_of::<crate::el::Handlers>() <= 128, "Handlers must stay compact (<= 128 bytes)");
        assert!(std::mem::size_of::<crate::el::VisualCold>() <= 128, "VisualCold must stay compact (<= 128 bytes)");
        assert!(std::mem::size_of::<crate::el::ElCold>() <= 160, "ElCold must stay compact (<= 160 bytes)");
        assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112, "TextSpec must stay packed at 112 bytes");
        assert!(std::mem::size_of::<super::paint::keep::PaintRec>() <= 64, "PaintRec must stay packed to <= 64 bytes");
    }
    assert!(el <= 160 && node <= 104, "El is {el} bytes and Node {node}");
}

#[test]
fn packed_node_interned_tables_preserve_inheritance_memo_reuse_and_gauge() {
    #[derive(Clone)]
    struct S {
        tick: u32,
        fast_hover: bool,
        custom_spring: bool,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let enter = Anim::from(Curve::linear(if s.fast_hover { 0.08 } else { 0.22 }));
        let exit = Anim::from(Curve::linear(if s.fast_hover { 0.12 } else { 0.30 }));
        let spring = if s.custom_spring {
            Spring::new(0.24, 0.1)
        } else {
            Spring::new(0.42, 0.0)
        };
        let memo_rows = memo("memo-root", 0u32, || {
            col().key("memo-root").padding(6.0).children((0..8).map(|i| {
                el().key(format!("row-{i}")).size(40.0, 16.0).padding(6.0)
            }))
        });
        col()
            .key("root")
            .size(200.0, 200.0)
            .motion(spring)
            .hover_motion_within(enter, exit)
            .child(memo_rows)
            .child(el().size(10.0, 10.0))
            .child(text(format!("t{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(
        S { tick: 0, fast_hover: false, custom_spring: false },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    fn find<'a>(rt: &'a Runtime<S>, k: &str) -> &'a Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap()
    }
    let expected_hw = Some((Anim::from(Curve::linear(0.22)), Anim::from(Curve::linear(0.30))));
    let expected_sp = Spring::new(0.42, 0.0);

    // Every memoized descendant inherits deduplicated motion, hover_within, and inset.
    for i in 0..8 {
        let n = find(&rt, &format!("row-{i}"));
        assert_eq!(n.key.as_deref(), Some(format!("row-{i}").as_str()));
        assert_eq!(rt.tree.tables.node_motion(n), expected_sp);
        assert_eq!(rt.tree.tables.node_hover_within(n), expected_hw);
        assert_eq!(rt.tree.tables.node_hover_motion(n), expected_hw);
        assert_eq!(rt.node_inset(n), [6.0; 4]);
    }
    // Keyed plain nodes keep NodeCold empty (zero extra heap box); memo root stays off NodeRare.
    assert!(find(&rt, "row-0").cold.is_empty(), "keyed plain row must not allocate NodeCold");
    assert!(!find(&rt, "memo-root").cold.is_empty());
    assert!(find(&rt, "memo-root").cold.rare.is_empty(), "memo root stays in core NodeCold");

    // Deduplication: 8 rows + memo-root share 1 spring and 1 hover_within (insets live in LayoutStore).
    let (springs, hws) = rt.tree.tables.table_lens();
    assert_eq!((springs, hws), (1, 1));
    assert!(rt.tree.tables.retained_bytes() > 0);
    assert!(rt.tree.retained_bytes(false) >= rt.tree.tables.retained_bytes());

    // Unrelated tick rebuild reuses the memo while preserving inherited motion/hover_within/inset.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.tree.tables.node_motion(find(&rt, "row-3")), expected_sp);
    assert_eq!(rt.tree.tables.node_hover_within(find(&rt, "row-3")), expected_hw);
    assert_eq!(rt.node_inset(find(&rt, "row-3")), [6.0; 4]);

    // Changing ancestor hover_within and motion invalidates memo reuse and updates descendants.
    rt.update(|s, _| {
        s.fast_hover = true;
        s.custom_spring = true;
    });
    rt.frame(1.0 / 60.0);
    let next_hw = Some((Anim::from(Curve::linear(0.08)), Anim::from(Curve::linear(0.12))));
    let next_sp = Spring::new(0.24, 0.1);
    for i in 0..8 {
        let n = find(&rt, &format!("row-{i}"));
        assert_eq!(rt.tree.tables.node_motion(n), next_sp);
        assert_eq!(rt.tree.tables.node_hover_within(n), next_hw);
        assert_eq!(rt.tree.tables.node_hover_motion(n), next_hw);
    }
}

#[test]
fn packed_node_flags_and_moved_stub_preserve_hidden_inert_selection_off_and_flow() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        col()
            .key("root")
            .size(120.0, 80.0)
            .dir(Direction::Rtl)
            .selection_enabled(false)
            .child(el().key("hidden-child").size(20.0, 20.0).hidden(true))
            .child(el().key("inert-child").size(20.0, 20.0).inert())
            .child(el().key("reopened").size(20.0, 20.0).selection_enabled(true))
    }

    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    fn find<'a>(rt: &'a Runtime<()>, k: &str) -> &'a Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap()
    }

    let hidden = find(&rt, "hidden-child");
    assert!(hidden.hidden() && hidden.inert() && hidden.selection_off() && hidden.flow() == crate::el::Flow::Rtl);
    let stub = Node::tombstone();
    assert!(stub.id.0 == 0 && stub.cold.is_empty() && stub.key.is_none());

    let inert = find(&rt, "inert-child");
    assert!(!inert.hidden() && inert.inert() && inert.selection_off() && inert.flow() == crate::el::Flow::Rtl);

    let reopened = find(&rt, "reopened");
    assert!(!reopened.hidden() && !reopened.inert() && !reopened.selection_off() && reopened.flow() == crate::el::Flow::Rtl);
}

#[test]
fn packed_node_tables_overflow_losslessly_past_254_entries() {
    let mut tables = super::types::NodeTables::default();
    let mut springs = Vec::new();
    for i in 0..260u32 {
        let sp = Spring::new(0.1 + i as f32 * 0.005, 0.0);
        let (idx, ov) = tables.intern_motion(sp);
        springs.push((sp, idx, ov));
    }
    // First 253 fit in table indices 2..=254; entries 253..260 overflow losslessly to 255.
    assert_eq!(springs[0].1, 2);
    assert!(springs[0].2.is_none());
    assert_eq!(springs[252].1, 254);
    assert!(springs[252].2.is_none());
    assert_eq!(springs[253].1, super::types::NodeTables::OVERFLOW);
    assert_eq!(springs[253].2, Some(springs[253].0));

    let mut hws = Vec::new();
    for i in 1..=260u32 {
        let pair = (Anim::from(Curve::linear(0.01 * i as f32)), Anim::INSTANT);
        let (idx, ov) = tables.intern_hover_within(Some(pair));
        hws.push((pair, idx, ov));
    }
    assert_eq!(hws[0].1, 1);
    assert_eq!(hws[253].1, 254);
    assert!(hws[253].2.is_none());
    assert_eq!(hws[254].1, super::types::NodeTables::OVERFLOW);
    assert_eq!(hws[254].2.as_deref().copied(), Some(hws[254].0));
}

#[test]
fn packed_node_runtime_overflow_survives_memo_reuse_relayout_and_compacts_on_rest() {
    struct S {
        count: usize,
        tick: u32,
        pad_offset: f32,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let count = s.count;
        let pad_offset = s.pad_offset;
        let items = memo("overflow-insets", (count, pad_offset.to_bits()), move || {
            col().key("items").w_full().children((1..=count).map(|i| {
                text(format!("i{i}"))
                    .key(format!("item-{i}"))
                    .pl(i as f32 + pad_offset)
                    .h(12.0)
            }))
        });
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(items)
            .child(text(format!("tick-{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(
        S { count: 260, tick: 0, pad_offset: 0.0 },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    fn find<'a>(rt: &'a Runtime<S>, k: &str) -> &'a Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap()
    }

    // All 260 distinct insets are read directly from LayoutStore::boxes without table overflow.
    for i in [1usize, 128, 254, 255, 260] {
        let n = find(&rt, &format!("item-{i}"));
        assert_eq!(rt.node_inset(n), [i as f32, 0.0, 0.0, 0.0], "initial item-{i}");
        assert!(!n.has_table_overflow());
    }
    let overflow_epoch = find(&rt, "item-260").epoch();

    // Unrelated tick rebuild reuses the memo while preserving inset and PaintKeep epoch.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    let reused_ov = find(&rt, "item-260");
    assert_eq!(rt.node_inset(reused_ov), [260.0, 0.0, 0.0, 0.0]);
    assert_eq!(reused_ov.epoch(), overflow_epoch, "memo reuse must keep node epoch");

    // Viewport resize relayout keeps exact inset and PaintKeep epoch.
    rt.set_viewport((420.0, 200.0), 1.0);
    rt.frame(2.0 / 60.0);
    let resized_ov = find(&rt, "item-260");
    assert_eq!(rt.node_inset(resized_ov), [260.0, 0.0, 0.0, 0.0]);
    assert_eq!(resized_ov.epoch(), overflow_epoch, "relayout must keep node epoch");

    // Shrink back to 4 live items with fresh insets and verify after rest().
    rt.update(|s, tx| {
        s.count = 4;
        s.pad_offset = 500.0;
        tx.instant();
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.node_inset(find(&rt, "item-1")), [501.0, 0.0, 0.0, 0.0]);
    rt.rest();
    for i in 1..=4 {
        let n = find(&rt, &format!("item-{i}"));
        assert!(!n.has_table_overflow());
        assert_eq!(rt.node_inset(n), [i as f32 + 500.0, 0.0, 0.0, 0.0]);
    }
}

#[test]
fn packed_visual_el_and_node_cold_slots_preserve_parity_and_allocation_discipline() {
    use crate::Color;

    let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    let blue = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
    let green = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

    // 1. Visual: plain elements allocate neither VisualExtra nor VisualCold; border/hover allocates
    // VisualExtra while keeping VisualCold unallocated and get_mut_if_some() returning None.
    let mut plain = el().fill(red).radius(6.0).opacity(0.8);
    assert!(plain.vis.cold.extra_get().is_none(), "plain fill/radius/opacity stays inline");
    assert!(plain.vis.cold.is_empty());
    assert!(plain.vis.cold.get_mut_if_some().is_none());
    assert!(plain.vis.cold.extra_get().is_none(), "get_mut_if_some must not allocate VisualExtra");

    let mut bordered = el().border(2.0, blue).hover(green);
    assert!(bordered.vis.cold.extra_get().is_some());
    assert!(bordered.vis.cold.is_empty(), "border/hover must not allocate VisualCold");
    assert!(bordered.vis.cold.get_mut_if_some().is_none());
    assert!(bordered.vis.cold.is_empty(), "get_mut_if_some must not allocate VisualCold");
    assert_eq!(bordered.vis.border(), blue);
    assert_eq!(bordered.vis.border_width(), 2.0);
    assert_eq!(bordered.vis.hover(), green);

    let cloned_bordered = bordered.clone();
    assert!(crate::el::VisualColdSlot::extra_ptr_eq(&bordered.vis.cold, &cloned_bordered.vis.cold));
    // No-op write keeps Rc shared.
    bordered.vis.set_hover(green);
    assert!(crate::el::VisualColdSlot::extra_ptr_eq(&bordered.vis.cold, &cloned_bordered.vis.cold));

    let mut cold_vis = bordered.backdrop_blur(4.0);
    assert!(!cold_vis.vis.cold.is_empty());
    assert!(cold_vis.vis.cold.get_mut_if_some().is_some());
    assert_eq!(cold_vis.vis.border(), blue);
    assert_eq!(cold_vis.vis.backdrop_blur, 4.0);

    // 2. ElColdSlot + NodeColdSlot: memo root with ElCold preserves cold fields through
    // placeholder, post-memo cold_mut(), and expand_memo(), while plain text nodes keep NodeCold empty.
    fn view(tick: &u32, _: &mut crate::Cx<u32>) -> El {
        let m_cold = memo("m-cold", 1u32, || {
            col().help("from-memo").child(text("inside-memo").key("m-text"))
        });
        let m_extra = memo("m-extra", 1u32, || col().child(text("e").key("e-text")))
            .help("added-after-memo");
        let mut m_expanded = memo("m-expanded", 1u32, || {
            col().help("expanded-tip").child(text("x").key("x-text"))
        });
        assert!(m_expanded.cold.has_memo());
        assert_eq!(m_expanded.cold.help.as_deref(), Some("expanded-tip"));
        m_expanded.expand_memo();
        assert!(!m_expanded.cold.has_memo());
        assert_eq!(m_expanded.cold.help.as_deref(), Some("expanded-tip"));
        assert_eq!(m_expanded.children.len(), 1);
        col()
            .key("root")
            .size(200.0, 200.0)
            .child(el().key("plain-box").size(10.0, 10.0))
            .child(text(format!("plain-text-{tick}")).key("plain-text"))
            .child(text("cold-text").key("cold-text").help("text-tip"))
            .child(m_cold)
            .child(m_extra)
            .child(m_expanded)
    }

    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    fn find<'a>(rt: &'a Runtime<u32>, k: &str) -> &'a Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap()
    }

    for step in 0..2 {
        if step == 1 {
            rt.update(|t, _| *t += 1);
            rt.frame(1.0 / 60.0);
        }
        let plain_box = find(&rt, "plain-box");
        assert!(plain_box.cold.extra().is_none(), "plain keyed container allocates no NodeExtra");
        assert!(plain_box.cold.is_empty());
        assert!(!plain_box.has_text());

        let plain_text = find(&rt, "plain-text");
        assert!(plain_text.has_text());
        assert!(plain_text.cold.is_empty(), "plain text must not allocate NodeCold");
        assert_eq!(plain_text.text_spec().unwrap().content.as_str(), format!("plain-text-{step}"));

        let cold_text = find(&rt, "cold-text");
        assert!(cold_text.has_text());
        assert!(!cold_text.cold.is_empty());
        assert_eq!(cold_text.help.as_deref(), Some("text-tip"));
        assert_eq!(cold_text.text_spec().unwrap().content.as_str(), "cold-text");

        let m_cold_node = find(&rt, "m-cold");
        assert_eq!(m_cold_node.help.as_deref(), Some("from-memo"));
        assert_eq!(find(&rt, "m-text").text_spec().unwrap().content.as_str(), "inside-memo");

        let m_extra_node = find(&rt, "m-extra");
        assert_eq!(m_extra_node.help.as_deref(), Some("added-after-memo"));
        assert_eq!(find(&rt, "e-text").text_spec().unwrap().content.as_str(), "e");

        let m_expanded_node = find(&rt, "m-expanded");
        assert_eq!(m_expanded_node.help.as_deref(), Some("expanded-tip"));
        assert_eq!(find(&rt, "x-text").text_spec().unwrap().content.as_str(), "x");
    }
}

#[test]
fn cold_rare_tails_stay_unallocated_for_hot_builders_and_guard_clearers() {
    use crate::{Align, Color, Cursor, ScrollSpec, Side};

    let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    let blue = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

    // 1. Handlers: hot press/cursor/press_scale stay in Handlers without allocating HandlersRare,
    // and non-modal clearers neither allocate HandlersRare nor CoW-clone shared Handlers.
    let btn = el()
        .on_press(|_: &mut ()| {})
        .cursor(Cursor::Pointer)
        .press_scale(0.98)
        .press_offset(0.0, 1.0);
    let shared_btn = btn.clone();
    let non_modal = btn.modal_click_outside(true).modal_wheel_outside(true).modal_wheel_through(true);
    assert!(
        crate::cold::Cold::ptr_eq(&shared_btn.handlers, &non_modal.handlers),
        "non-modal modifiers must not CoW-clone shared Handlers"
    );
    let h = non_modal.handlers.get().expect("on_press allocates Handlers");
    assert!(h.mid.is_empty(), "hot press/cursor/press_scale must not allocate HandlersMid");
    assert!(h.rare.is_empty(), "hot press/cursor/press_scale must not allocate HandlersRare");
    let dbl = non_modal.on_double_press(|_: &mut ()| {});
    let dbl_h = dbl.handlers.get().unwrap();
    assert!(!dbl_h.mid.is_empty(), "mid handler allocates HandlersMid");
    assert!(dbl_h.rare.is_empty(), "on_double_press must not allocate HandlersRare");
    let dragged = dbl.on_drag(|_: &mut (), _, _| {});
    assert!(!dragged.handlers.get().unwrap().rare.is_empty(), "rare handler allocates HandlersRare");

    // 2. VisualCold: clip_rounded/group_opacity/hover_fill/press_fill stay in VisualCold without
    // allocating VisualRare, and clearers / no-op default setters keep VisualRare unallocated.
    let hot_vis = el()
        .clip_rounded(8.0)
        .group_opacity(0.5, 1.0)
        .hover_fill(red)
        .press_fill(blue)
        .border(1.0, red)
        .clear_mask()
        .clear_motion_blur()
        .pixel_snap_offset(true)
        .blur(0.0)
        .backdrop_blur(0.0)
        .rotate(0.0)
        .hover_scale(1.0)
        .dim(1.0)
        .layer_opacity(1.0)
        .enter_delay(0.0)
        .exit_delay(0.0);
    assert!(!hot_vis.vis.cold.is_empty());
    assert!(hot_vis.vis.cold.rare_get().is_none(), "hot visual fields and clearers must not allocate VisualRare");
    let rare_vis = hot_vis.backdrop_blur(4.0);
    assert!(rare_vis.vis.cold.rare_get().is_some(), "backdrop_blur allocates VisualRare");

    // 3. ElCold: plain help and scroll each stay in ElCold without allocating ElRare (except
    // debug-only scroll_source recording), and no-op rare modifiers keep ElRare unallocated.
    let help_only = el()
        .label("help-btn")
        .help("tip")
        .help_anchor("")
        .aspect_fit(0.0)
        .anchored_margin(4.0);
    assert!(!help_only.cold.is_empty());
    assert!(help_only.cold.rare_get().is_none(), "plain label/help and unanchored margin must not allocate ElRare");

    let scroll_only = el()
        .scroll(ScrollSpec::stick_bottom())
        .anchored_margin(4.0);
    assert!(!scroll_only.cold.is_empty());
    #[cfg(debug_assertions)]
    assert!(
        scroll_only.cold.rare_get().is_some_and(|r| r.scroll_source.is_some()),
        "debug scroll records caller location in ElRare::scroll_source"
    );
    #[cfg(not(debug_assertions))]
    assert!(scroll_only.cold.rare_get().is_none(), "plain scroll and unanchored margin must not allocate ElRare");
    let rare_cold = help_only.anchored("host", Side::Bottom, Align::Start, 4.0);
    assert!(rare_cold.cold.rare_get().is_some(), "anchored allocates ElRare");
}

#[test]
fn runtime_commit_compacts_interior_layout_holes_and_rest_survives_measure_content() {
    struct S {
        show_middle: bool,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let mut root = col().key("root").w_full().h_full();
        if s.show_middle {
            for i in 0..450usize {
                root = root.child(el().key(format!("mid-{i}")).size(20.0, 2.0));
            }
        }
        for i in 0..1100usize {
            root = root.child(el().key(format!("tail-{i}")).size(24.0, 3.0));
        }
        root
    }

    let mut rt = Runtime::new(S { show_middle: true }, view, (240.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.commit.layout.live_count(), 1551);
    let cap_peak = rt.commit.layout.storage_stats().slot_capacity;

    // Drop 450 interior rows ahead of 1100 live tail rows: 450/1551 > 25% interior dead holes
    // (>= 256) while capacity <= 3 * 1101. Active commits retain freed slots in `free` so
    // back-to-back tab switches do not thrash compaction/regrowth; `rt.rest()` compacts them.
    rt.update(|s, tx| {
        s.show_middle = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.layout.live_count(), 1101);

    if rt.commit.layout.supports_subtree_layout() {
        let cap_after = rt.commit.layout.storage_stats().slot_capacity;
        assert!(
            cap_after >= cap_peak && cap_after <= 1101 * 3,
            "active commit must retain capacity <= 3x live for reuse: peak={cap_peak} after={cap_after}"
        );
    }

    let probes = ["root", "tail-0", "tail-500", "tail-1099"];
    let before: Vec<_> = probes
        .iter()
        .map(|k| {
            let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(*k)).unwrap();
            assert!(rt.commit.layout.mounted_style(n.id.0, n.taffy).is_some(), "{k} taffy handle must remain valid");
            (*k, n.id, rt.commit.layout.box_layout(n.taffy))
        })
        .collect();

    // Regression: `measure_content()` on a mutated view state followed by `rest()` and a
    // follow-up frame must never invalidate any present node's `taffy` handle.
    #[cfg(not(target_arch = "wasm32"))]
    {
        rt.state.show_middle = true;
        let _ = rt.measure_content();
        rt.state.show_middle = false;
    }
    rt.rest();
    if rt.commit.layout.supports_subtree_layout() {
        let cap_rest = rt.commit.layout.storage_stats().slot_capacity;
        assert!(
            cap_rest <= 1101 && cap_rest < cap_peak,
            "rest() must compact >25% interior layout holes to live count: peak={cap_peak} rest={cap_rest}"
        );
    }
    for n in rt.tree.iter_present_nodes() {
        assert!(
            rt.commit.layout.mounted_style(n.id.0, n.taffy).is_some(),
            "present node {:?} taffy handle must stay valid after measure_content() + rest()",
            n.key.as_deref()
        );
    }

    rt.set_viewport((320.0, 400.0), 1.0);
    rt.frame(2.0 / 60.0);
    for (k, id, expected_box) in before {
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap();
        assert_eq!(n.id, id);
        assert!(rt.commit.layout.mounted_style(n.id.0, n.taffy).is_some(), "{k} taffy handle stays valid");
        let got = rt.commit.layout.box_layout(n.taffy);
        if k == "root" {
            assert_eq!(got.w, 320.0);
            assert_eq!(got.h, expected_box.h);
        } else {
            assert_eq!(got, expected_box, "{k} layout box must stay exact after relayout");
        }
    }
}

/// `LayerHost<S>` stores both `LayerHostCore` and `Runtime<S>` behind `Box`, so moving or
/// returning `LayerHost<S>` across attach frames never puts `S` or `RuntimeCore` on the stack.
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
#[test]
fn layer_host_stays_compact_and_independent_of_state_size() {
    let unit = std::mem::size_of::<crate::embed::LayerHost<()>>();
    let large = std::mem::size_of::<crate::embed::LayerHost<[u8; 65_536]>>();
    assert_eq!(large, unit, "LayerHost<S> size must not grow with state S");
    #[cfg(target_pointer_width = "64")]
    assert!(unit <= 256, "LayerHost<()> must stay compact on 64-bit (<= 256 bytes), got {unit}");
}

/// `Renderer` boxes both `RendererCore` and `GpuHost`, keeping `Renderer` and `Option<Renderer>`
/// two pointers wide so passing them by value across `Host::create_gpu` and surface-setup fallback
/// branches stays within Windows' 1 MiB default main-thread stack in unoptimized builds (#11769).
#[test]
fn renderer_stays_two_pointers_wide() {
    let expected = 2 * std::mem::size_of::<usize>();
    assert_eq!(std::mem::size_of::<crate::render::Renderer>(), expected);
    assert_eq!(std::mem::size_of::<Option<crate::render::Renderer>>(), expected);
}

/// Passing a pre-boxed 512 KiB state `Box<S>` into `runtime_for_configured` on a 1 MB thread
/// stack must succeed even at `opt-level = 0`, proving `runtime_for_configured` + `Runtime::boxed`
/// + `RuntimeCore::init_at` never copy `S` or `RuntimeCore` through `S`-generic stack frames.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[test]
fn debug_runtime_for_configured_keeps_512_kib_boxed_state_off_1_mb_stack() {
    type HalfMeg = [u8; 512 * 1024];

    let handle = std::thread::Builder::new()
        .name("rune-512k-boxed-state-stack".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            let state: Box<HalfMeg> = vec![1u8; 512 * 1024]
                .into_boxed_slice()
                .try_into()
                .expect("512 KiB boxed slice converts to boxed array in place");
            let spec = crate::AppSpec::new(
                "half-meg-boxed",
                (120.0, 80.0),
                || unreachable!("runtime_for_configured uses caller-supplied Box<S>"),
                |_: &HalfMeg, _: &mut crate::Cx<HalfMeg>| el(),
            );
            let rt = crate::app::runtime_for_configured(
                &spec,
                state,
                spec.size,
                Env::new(true, 1.0),
                std::sync::Arc::new(|| {}),
                None,
            );
            rt.state.iter().map(|&b| usize::from(b)).sum::<usize>()
        })
        .expect("spawn 1 MB stack thread");
    assert_eq!(
        handle.join().expect("512 KiB boxed state launch must not overflow 1 MB stack"),
        512 * 1024
    );
}

/// Full `AppSpec::new` -> `App::new` -> `into_parts` -> `runtime_for_configured` chain with a
/// 64 KiB by-value `init` state (>5x the reported 11.8 KiB iOS state) fits comfortably on a 1 MB
/// thread stack even at `opt-level = 0`.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[test]
fn debug_app_into_parts_and_runtime_for_configured_fit_on_1_mb_stack() {
    struct LargeState {
        bytes: [u8; 64 * 1024],
    }

    let handle = std::thread::Builder::new()
        .name("rune-64k-app-launch-stack".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            let spec = crate::AppSpec::new(
                "large-64k",
                (120.0, 80.0),
                || LargeState { bytes: [1; 64 * 1024] },
                |_: &LargeState, _: &mut crate::Cx<LargeState>| el(),
            );
            let (spec, state, _shared, runtime_config) = crate::App::new(spec).into_parts(None);
            let rt = crate::app::runtime_for_configured(
                &spec,
                state,
                spec.size,
                Env::new(true, 1.0),
                std::sync::Arc::new(|| {}),
                Some(runtime_config),
            );
            rt.state.bytes.iter().map(|&b| usize::from(b)).sum::<usize>()
        })
        .expect("spawn 1 MB stack thread");
    assert_eq!(
        handle.join().expect("64 KiB App::into_parts + runtime_for_configured must not overflow 1 MB stack"),
        64 * 1024
    );
}

#[test]
fn rtl_geom_does_not_double_mirror_across_rebuilds_and_relayouts() {
    struct S {
        tick: u32,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let leaf = memo("rtl-leaf", 0u32, || {
            el().absolute(40.0, 10.0).size(40.0, 20.0).pl(6.0).pr(14.0)
        });
        col()
            .key("root")
            .dir(Direction::Rtl)
            .w_full()
            .h_full()
            .child(leaf)
            .child(text(format!("t{}", s.tick)).key("tick"))
    }
    fn find<'a>(rt: &'a Runtime<S>, k: &str) -> &'a Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap()
    }

    let mut rt = Runtime::new(S { tick: 0 }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let leaf0 = find(&rt, "rtl-leaf");
    let local0 = rt.node_local_of(leaf0);
    let inset0 = rt.node_inset(leaf0);
    let raw0 = rt.commit.layout.box_layout(leaf0.taffy);
    assert_eq!(local0.x, 120.0, "RTL parent must mirror x=40, w=40 inside 200 to 120");
    assert_eq!(raw0.x, 40.0, "LayoutStore::boxes must stay raw un-mirrored solver output");
    assert_eq!(inset0, [raw0.inset[2], raw0.inset[1], raw0.inset[0], raw0.inset[3]]);

    // Unrelated memo-reused rebuild and viewport resize round-trip must never double-mirror.
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((260.0, 100.0), 1.0);
    rt.frame(2.0 / 60.0);
    rt.set_viewport((200.0, 100.0), 1.0);
    rt.frame(3.0 / 60.0);

    let leaf1 = find(&rt, "rtl-leaf");
    assert_eq!(rt.node_local_of(leaf1), local0);
    assert_eq!(rt.node_inset(leaf1), inset0);
    assert_eq!(rt.commit.layout.box_layout(leaf1.taffy).x, raw0.x);
}

#[test]
fn shared_slot_diff_and_release_hidden_preserve_geometry() {
    struct S {
        w: f32,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        col().size(300.0, 100.0).child(el().key("box").size(s.w, 30.0).padding(4.0))
    }
    let mut rt = Runtime::new(S { w: 80.0 }, view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let oi = rt.tree.find_slot(|n| n.key.as_deref() == Some("box")).unwrap();
    let old_taffy = rt.tree.node(oi).taffy;

    rt.update(|s, tx| {
        s.w = 140.0;
        tx.instant();
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    let ni = rt.tree.find_slot(|n| n.key.as_deref() == Some("box")).unwrap();
    assert_eq!(old_taffy, rt.tree.node(ni).taffy, "resized node keeps its SlotId");
    let lay = if measured.owns_layout { &measured.layout } else { &rt.commit.layout };
    assert_eq!(rt.tree.prev_geom(lay).w(rt.tree.node(ni)), 80.0);
    assert_eq!(measured.geom(&rt.tree).w(rt.tree.node(ni)), 140.0);
    rt.core_mut().discard_measured(measured);

    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let bi = rt.tree.find_slot(|n| n.key.as_deref() == Some("box")).unwrap();
    let before_local = rt.node_local(bi);
    assert_eq!(before_local.w, 140.0);
    assert_eq!(rt.node_inset(rt.tree.node(bi)), [4.0; 4]);

    rt.core_mut().release_hidden();
    assert_eq!(rt.commit.layout.storage_stats().slot_capacity, 0);
    assert!(!rt.tree.hidden_boxes.is_empty());
    assert_eq!(rt.node_local(bi), before_local);
    assert_eq!(rt.node_inset(rt.tree.node(bi)), [4.0; 4]);

    rt.invalidate();
    rt.frame(2.0 / 60.0);
    assert!(rt.tree.hidden_boxes.is_empty());
    let bi2 = rt.tree.find_slot(|n| n.key.as_deref() == Some("box")).unwrap();
    assert_eq!(rt.node_local(bi2), before_local);
}

#[test]
fn retained_splice_preserves_container_local_override() {
    struct S {
        phase: u8,
        region: crate::RetainedRegion,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let host = s.region.view("host", |s: &S, _| match s.phase {
            0 => col().key("body").w_full().h_full().child(el().key("c0").size(10.0, 10.0)),
            _ => col().key("body").w_full().h_full().child(el().key("c0").size(10.0, 10.0)).child(el().key("c1").size(10.0, 10.0)),
        }).size(200.0, 40.0);
        col().size(400.0, 200.0).child(host)
    }
    let mut rt = Runtime::new(S { phase: 0, region: crate::RetainedRegion::new() }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let hi = rt.tree.find_slot(|n| n.key.as_deref() == Some("host")).unwrap();
    let base = rt.node_local(hi);
    let pinned = crate::runtime::MRect::new(base.x + 12.0, base.y + 8.0, base.w, base.h);
    {
        let c = rt.core_mut();
        let mut ov = std::mem::take(&mut c.tree.local_overrides);
        super::types::set_local_override(&mut ov, c.tree.node_mut(hi), pinned);
        c.tree.local_overrides = ov;
    }
    rt.update_retained(|s, tx| {
        s.phase = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1, "expected retained splice");
    let hi2 = rt.tree.find_slot(|n| n.key.as_deref() == Some("host")).unwrap();
    assert!(rt.tree.node(hi2).geom_flags.has_local_override());
    assert_eq!(rt.node_local(hi2), pinned);
}

#[test]
fn root_origins_track_cleared_anchor_prune_and_rest_trim() {
    fn view(count: &usize, _: &mut crate::Cx<usize>) -> El {
        let mut root = col().key("root").size(400.0, 300.0);
        for i in 0..*count {
            root = root.child(
                el().key(format!("r-{i}"))
                    .size(40.0, 10.0)
                    .exit_delay(0.1),
            );
        }
        root.child(
            el().key("missing-pop")
                .size(24.0, 12.0)
                .anchored("does-not-exist", crate::Side::Bottom, crate::Align::Start, 4.0),
        )
    }
    let mut rt = Runtime::new(200usize, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.tree.root_origins.len(), rt.tree.slot_cap());
    let pop_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("missing-pop")).unwrap();
    let pop_l = rt.node_local(pop_i);
    assert_eq!((pop_l.w, pop_l.h), (24.0, 12.0));
    assert_eq!(rt.node_target(pop_i), [0.0; 4]);
    let big_cap = rt.tree.root_origins.capacity();
    rt.update(|n, _| *n = 2);
    rt.frame(0.016);
    assert_eq!(rt.tree.root_origins.len(), rt.tree.slot_cap());
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if rt.tree.live_len() == 4 { break; }
    }
    rt.prune_exited();
    assert_eq!(rt.tree.root_origins.len(), rt.tree.slot_cap());
    let r1_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("r-1")).unwrap();
    assert_eq!(rt.node_target(r1_i), [0.0, 10.0, 40.0, 20.0]);
    rt.rest();
    assert!(big_cap >= 200 && rt.tree.root_origins.capacity() <= 64);
}
