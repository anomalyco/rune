use super::{Node, Runtime};
use crate::{Anim, Curve, Direction, El, Env, Spring, col, el, memo, text};

/// Every builder call moves an `El`, and flatten moves each into a `Node`, so their sizes are
/// paid per element per rebuild. Fields most elements leave unset live behind a pointer.
#[test]
fn elements_and_nodes_stay_small() {
    let (el, node) = (std::mem::size_of::<El>(), std::mem::size_of::<Node>());
    eprintln!(
        "SIZES El={el} Node={node} NodeCold={} NodeRare={} TextSpec={} TextCold={} TextStyle={} TextDir={} Visual={} CompactStyle={} PaintRec={}",
        std::mem::size_of::<super::types::NodeCold>(),
        std::mem::size_of::<super::types::NodeRare>(),
        std::mem::size_of::<crate::el::TextSpec>(),
        std::mem::size_of::<crate::el::TextCold>(),
        std::mem::size_of::<crate::TextStyle>(),
        std::mem::size_of::<crate::text::TextDir>(),
        std::mem::size_of::<crate::el::Visual>(),
        std::mem::size_of::<rune_taffy::CompactStyle>(),
        std::mem::size_of::<super::paint::keep::PaintRec>(),
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(el, 192, "El must stay 192 bytes");
        assert_eq!(node, 144, "Node must stay packed at 144 bytes");
        assert!(std::mem::size_of::<super::types::NodeCold>() <= 160, "NodeCold must stay compact (<= 160 bytes)");
        assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112, "TextSpec must stay packed at 112 bytes");
    }
    assert!(el <= 192 && node <= 144, "El is {el} bytes and Node {node}");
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
        let memo_rows = memo("packed-rows", 0u32, || {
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
            .child(el().size(10.0, 10.0)) // unkeyed plain node: empty NodeCold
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
        rt.tree.nodes.iter().find(|n| n.key() == Some(k)).unwrap()
    }
    let expected_hw = Some((Anim::from(Curve::linear(0.22)), Anim::from(Curve::linear(0.30))));
    let expected_sp = Spring::new(0.42, 0.0);

    // Every memoized descendant inherits deduplicated motion, hover_within, and inset.
    for i in 0..8 {
        let n = find(&rt, &format!("row-{i}"));
        assert_eq!(n.key(), Some(format!("row-{i}").as_str()));
        assert_eq!(rt.tree.tables.node_motion(n), expected_sp);
        assert_eq!(rt.tree.tables.node_hover_within(n), expected_hw);
        assert_eq!(rt.tree.tables.node_hover_motion(n), expected_hw);
        assert_eq!(rt.tree.tables.node_inset(n), [6.0; 4]);
    }
    // Unkeyed plain sibling allocates no NodeCold; keyed row allocates NodeCold without NodeRare.
    let unkeyed = rt.tree.nodes.iter().find(|n| n.key().is_none()).expect("unkeyed node");
    assert!(unkeyed.cold.is_empty(), "unkeyed plain node keeps NodeCold empty");
    assert!(find(&rt, "row-0").cold.rare.is_empty(), "keyed row keeps NodeRare empty");

    // Deduplication: 8 rows + memo-root share 1 spring, 1 hover_within, and 1 non-zero inset.
    let (springs, hws, insets) = rt.tree.tables.table_lens();
    assert_eq!((springs, hws, insets), (1, 1, 1));
    assert!(rt.tree.tables.retained_bytes() > 0);
    assert!(rt.tree.retained_bytes(false) >= rt.tree.tables.retained_bytes());

    // Unrelated tick rebuild reuses the memo while preserving inherited motion/hover_within/inset.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.tree.tables.node_motion(find(&rt, "row-3")), expected_sp);
    assert_eq!(rt.tree.tables.node_hover_within(find(&rt, "row-3")), expected_hw);
    assert_eq!(rt.tree.tables.node_inset(find(&rt, "row-3")), [6.0; 4]);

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
        rt.tree.nodes.iter().find(|n| n.key() == Some(k)).unwrap()
    }

    let hidden = find(&rt, "hidden-child");
    assert!(hidden.hidden && hidden.inert && hidden.selection_off() && hidden.flow == crate::el::Flow::Rtl);
    let stub = Node::moved_stub(hidden);
    assert!(stub.is_moved_stub());
    assert!(stub.cold.is_empty() && stub.key().is_none());
    assert_eq!(stub.hidden, hidden.hidden);
    assert_eq!(stub.selection_off(), hidden.selection_off());
    assert_eq!(stub.flow, hidden.flow);

    let inert = find(&rt, "inert-child");
    assert!(!inert.hidden && inert.inert && inert.selection_off() && inert.flow == crate::el::Flow::Rtl);

    let reopened = find(&rt, "reopened");
    assert!(!reopened.hidden && !reopened.inert && !reopened.selection_off() && reopened.flow == crate::el::Flow::Rtl);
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

    let mut insets = Vec::new();
    for i in 1..=260u32 {
        let ins = [i as f32, 0.0, 0.0, 0.0];
        let (idx, ov) = tables.intern_inset(ins);
        insets.push((ins, idx, ov));
    }
    assert_eq!(insets[0].1, 1);
    assert_eq!(insets[253].1, 254);
    assert!(insets[253].2.is_none());
    assert_eq!(insets[254].1, super::types::NodeTables::OVERFLOW);
    assert_eq!(insets[254].2, Some(insets[254].0));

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