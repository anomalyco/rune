use super::*;
use crate::el::{Align, Side};
use crate::{Runtime, col, el};

fn view(_: &(), _: &mut Cx<()>) -> El {
    let pop = |key: &str, anchor: &str| el().key(key).size(20.0, 20.0).anchored(anchor, Side::Bottom, Align::Start, 4.0);
    col().w_full().h_full()
        .child(el().key("first").size(10.0, 10.0))
        .child(pop("early", "first"))
        // Its own descendant shares the key it names; a later node outside it is the anchor.
        .child(pop("late", "trig").child(el().key("trig").size(4.0, 4.0)))
        .child(el().key("trig").size(10.0, 10.0))
        .child(pop("twice", "dup"))
        .child(col().key("g1").child(el().key("dup").size(10.0, 10.0)))
        .child(col().key("g2").child(el().key("dup").size(10.0, 10.0)))
        .child(pop("lost", "nope"))
        .child(pop("selfish", "selfish"))
        .child(col().key("box").size(200.0, 200.0).child(pop("bounded", "first").anchored_in("box")))
        // Keeps frames painting.
        .child(el().key("spin").size(8.0, 8.0).looping(crate::LoopSpec::rotation(1.0)))
}

fn at(nodes: &[Node], key: &str, parent: Option<&str>) -> usize {
    (0..nodes.len()).find(|&i| nodes[i].key.as_deref() == Some(key)
        && parent.is_none_or(|p| nodes[i].parent.is_some_and(|q| nodes[q].key.as_deref() == Some(p)))).unwrap()
}

#[test]
fn indexed_anchor_lookups_find_what_scans_find() {
    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let nodes = &rt.core().tree.nodes;
    let ix = KeyIndex::of(nodes);
    let find = |overlay: &str, exiting: &dyn Fn(usize) -> bool| {
        let i = at(nodes, overlay, None);
        let a = nodes[i].above.as_ref().unwrap();
        let scanned = anchor_index_live(nodes, i, a, exiting);
        assert_eq!(anchor_index_live_in(nodes, Some(&ix), i, a, exiting), scanned, "{overlay}");
        assert_eq!(anchor_index_in(nodes, Some(&ix), i, a), anchor_index(nodes, i, a), "{overlay}");
        scanned
    };
    let none = |_: usize| false;
    assert_eq!(find("early", &none), Some(at(nodes, "first", None)));
    let late = at(nodes, "late", None);
    let trig = (0..nodes.len()).find(|&i| nodes[i].key.as_deref() == Some("trig") && nodes[i].parent != Some(late)).unwrap();
    assert!(trig > late && nodes[late + 1].key.as_deref() == Some("trig"), "the overlay's own trig sits between it and the anchor");
    assert_eq!(find("late", &none), Some(trig), "a later anchor outside the overlay");
    let (d1, d2) = (at(nodes, "dup", Some("g1")), at(nodes, "dup", Some("g2")));
    assert_eq!(find("twice", &none), Some(d1), "the first of two");
    assert_eq!(find("twice", &|i| i == d1), Some(d2), "a live one before an exiting one");
    assert_eq!(find("twice", &|i| i == d1 || i == d2), Some(d1), "else the first exiting");
    assert_eq!(find("lost", &none), None);
    assert_eq!(find("selfish", &none), None, "never the overlay itself");
    assert_eq!(anchor_index(nodes, late, nodes[late].above.as_ref().unwrap()), Some(trig));

    let b = at(nodes, "bounded", None);
    assert_eq!(boundary_index_live(nodes, Some(&ix), b, none), Some(at(nodes, "box", None)));
    assert_eq!(boundary_index_live(nodes, None, b, none), boundary_index(nodes, b));
}

#[test]
fn painting_anchored_overlays_resolves_through_the_key_index() {
    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let before = rt.core().paint.drawn.clone();
    rt.frame(1.0 / 60.0);
    rt.frame(2.0 / 60.0);
    let core = rt.core();
    assert!(core.key_index_for(&core.tree.nodes).is_some(), "a second paint of the same nodes indexes their keys");
    for (i, n) in core.tree.nodes.iter().enumerate() {
        if n.above.is_some() { assert_eq!(core.paint.drawn[i], before[i], "{:?} draws where scanning put it", n.key); }
    }
    let early = at(&core.tree.nodes, "early", None);
    assert_eq!(core.anchor_of(early), Some(at(&core.tree.nodes, "first", None)));
}
