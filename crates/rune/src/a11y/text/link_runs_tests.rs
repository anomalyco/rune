use rune_a11y::{NodeId as AkId, Role};

use crate::{Cx, El, Env, Link, Runtime, col, rich};

const LINK_BODY: &str = "Here is a paragraph with a Example Link for inline link testing.";
const LINK_START: usize = 27;
const LINK_END: usize = 39;
const SPOILER_BODY: &str = "See secret now";

fn dfs_text(tree: &rune_a11y::TreeUpdate, id: AkId, out: &mut String) {
    let Some((_, node)) = tree.nodes.iter().find(|(nid, _)| *nid == id) else {
        return;
    };
    if node.role() == Role::TextRun {
        if let Some(v) = node.value() {
            out.push_str(v);
        }
        return;
    }
    for &cid in node.children() {
        dfs_text(tree, cid, out);
    }
}

fn find_node<'a>(tree: &'a rune_a11y::TreeUpdate, id: AkId) -> &'a rune_a11y::Node {
    &tree.nodes.iter().find(|(nid, _)| *nid == id).unwrap().1
}

fn view_inline_link(with_link: &bool, _: &mut Cx<bool>) -> El {
    let mut p = rich(LINK_BODY, vec![])
        .key("para")
        .w(800.0)
        .selectable(true);
    if *with_link {
        p = p
            .link(Link::new(LINK_START..LINK_END, "https://example.com"))
            .on_link(|_: &mut bool, _, _| {});
    }
    col().size(900.0, 200.0).child(p)
}

#[test]
fn inline_links_wrap_their_own_text_runs_in_reading_order_without_duplication() {
    assert_eq!(&LINK_BODY[LINK_START..LINK_END], "Example Link");

    let mut rt = Runtime::new(true, view_inline_link, (900.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("Links");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());

    let tree = rt.accessibility_tree();
    let (para_id, para) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("para"))
        .map(|(id, n)| (*id, n))
        .expect("para node");
    let children = para.children();
    assert_eq!(children.len(), 3, "expected [prefix_run, link, suffix_run]");
    let r0 = find_node(&tree, children[0]);
    let lnk = find_node(&tree, children[1]);
    let r2 = find_node(&tree, children[2]);
    assert_eq!(
        (r0.role(), r0.value()),
        (Role::TextRun, Some("Here is a paragraph with a "))
    );
    assert_eq!(
        (lnk.role(), lnk.label(), lnk.url()),
        (
            Role::Link,
            Some("Example Link"),
            Some("https://example.com")
        )
    );
    assert_eq!(lnk.children().len(), 1);
    let r1_id = lnk.children()[0];
    let r1 = find_node(&tree, r1_id);
    assert_eq!(
        (r1.role(), r1.value()),
        (Role::TextRun, Some("Example Link"))
    );
    assert_eq!(
        (r2.role(), r2.value()),
        (Role::TextRun, Some(" for inline link testing."))
    );
    assert_eq!(r0.next_on_line(), Some(r1_id));
    assert_eq!(r1.previous_on_line(), Some(children[0]));
    assert_eq!(r1.next_on_line(), Some(children[2]));
    assert_eq!(r2.previous_on_line(), Some(r1_id));

    let mut joined = String::new();
    dfs_text(&tree, para_id, &mut joined);
    assert_eq!(joined, LINK_BODY);

    // Toggling the link off invalidates LineCache and restores a single unsplit TextRun.
    rt.update(|with_link, _| *with_link = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.a11y_update().is_some());
    let tree2 = rt.accessibility_tree();
    let (_, para2) = tree2
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("para"))
        .unwrap();
    assert_eq!(para2.children().len(), 1);
    let only = find_node(&tree2, para2.children()[0]);
    assert_eq!(
        (only.role(), only.value()),
        (Role::TextRun, Some(LINK_BODY))
    );
}

fn view_spoiler(_: &(), _: &mut Cx<()>) -> El {
    col().size(600.0, 200.0).child(
        rich(SPOILER_BODY, vec![])
            .key("msg")
            .w(500.0)
            .selectable(true)
            .link(Link::new(4..10, "spoiler").label("Hidden spoiler")),
    )
}

#[test]
fn inline_link_with_explicit_label_override_stays_unsplit() {
    let mut rt = Runtime::new((), view_spoiler, (600.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("Spoiler");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    let tree = rt.accessibility_tree();
    let (_, msg) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("msg"))
        .unwrap();
    assert_eq!(
        msg.children().len(),
        2,
        "expected [full_run, textless_link]"
    );
    assert_eq!(
        find_node(&tree, msg.children()[0]).value(),
        Some(SPOILER_BODY)
    );
    assert_eq!(find_node(&tree, msg.children()[1]).role(), Role::Link);
    assert!(find_node(&tree, msg.children()[1]).children().is_empty());
}

struct UncopiedCase {
    body: &'static str,
    link_start: usize,
    link_end: usize,
    uncopied: &'static [(usize, usize)],
}

fn view_uncopied(case: &UncopiedCase, _: &mut Cx<UncopiedCase>) -> El {
    let mut p = rich(case.body, vec![])
        .key("para")
        .w(400.0)
        .selectable(true)
        .link(Link::new(
            case.link_start..case.link_end,
            "https://example.com",
        ))
        .on_link(|_: &mut UncopiedCase, _, _| {});
    for &(a, b) in case.uncopied {
        p = p.uncopied(a..b);
    }
    col().size(500.0, 200.0).child(p)
}

#[test]
fn inline_link_adjacent_to_uncopied_delimiter_still_wraps_its_run() {
    for (body, link_start, link_end, uncopied) in [
        ("Go~now", 0, 2, &[(2, 3)][..]),
        ("~Go~now", 1, 3, &[(0, 1), (3, 4)][..]),
    ] {
        let mut rt = Runtime::new(
            UncopiedCase {
                body,
                link_start,
                link_end,
                uncopied,
            },
            view_uncopied,
            (500.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.a11y_activate("Uncopied");
        rt.frame(0.0);
        assert!(rt.a11y_update().is_some());

        let tree = rt.accessibility_tree();
        let (para_id, para) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some("para"))
            .map(|(id, n)| (*id, n))
            .expect("para node");
        assert_eq!(
            para.children().len(),
            2,
            "expected [link, suffix] for {body:?}"
        );
        let lnk = find_node(&tree, para.children()[0]);
        let suffix_id = para.children()[1];
        let suffix = find_node(&tree, suffix_id);
        assert_eq!((lnk.role(), lnk.label()), (Role::Link, Some("Go")));
        assert_eq!(
            lnk.children().len(),
            1,
            "link must wrap its own TextRun for {body:?}"
        );
        let r0_id = lnk.children()[0];
        let r0 = find_node(&tree, r0_id);
        assert_eq!((r0.role(), r0.value()), (Role::TextRun, Some("Go")));
        assert_eq!(
            (suffix.role(), suffix.value()),
            (Role::TextRun, Some("now"))
        );
        assert_eq!(r0.next_on_line(), Some(suffix_id));
        assert_eq!(suffix.previous_on_line(), Some(r0_id));

        let mut joined = String::new();
        dfs_text(&tree, para_id, &mut joined);
        assert_eq!(joined, "Gonow");
    }
}
