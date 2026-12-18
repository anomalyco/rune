use rune_a11y::{NodeId as AkId, Role};

use crate::{Cx, Env, Link, Runtime, col, rich};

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

#[test]
fn inline_links_wrap_their_own_text_runs_in_reading_order_without_duplication() {
    let body = "Here is a paragraph with a Example Link for inline link testing.";
    let ls = body.find("Example Link").unwrap();
    let le = ls + "Example Link".len();

    let mut rt = Runtime::new(
        true,
        move |with_link: &bool, _: &mut Cx<bool>| {
            let mut p = rich(body, vec![]).key("para").w(800.0).selectable(true);
            if *with_link {
                p = p
                    .link(Link::new(ls..le, "https://example.com"))
                    .on_link(|_: &mut bool, _, _| {});
            }
            col().size(900.0, 200.0).child(p)
        },
        (900.0, 200.0),
        Env::new(true, 1.0),
    );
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
    let node = |id: AkId| &tree.nodes.iter().find(|(nid, _)| *nid == id).unwrap().1;
    let r0 = node(children[0]);
    let lnk = node(children[1]);
    let r2 = node(children[2]);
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
    let r1 = node(r1_id);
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
    assert_eq!(joined, body);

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
    let only = &tree2
        .nodes
        .iter()
        .find(|(nid, _)| *nid == para2.children()[0])
        .unwrap()
        .1;
    assert_eq!((only.role(), only.value()), (Role::TextRun, Some(body)));
}

#[test]
fn inline_link_with_explicit_label_override_stays_unsplit() {
    let body = "See secret now";
    let mut rt = Runtime::new(
        (),
        move |_: &(), _: &mut Cx<()>| {
            col().size(600.0, 200.0).child(
                rich(body, vec![])
                    .key("msg")
                    .w(500.0)
                    .selectable(true)
                    .link(Link::new(4..10, "spoiler").label("Hidden spoiler")),
            )
        },
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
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
    let node = |id: AkId| &tree.nodes.iter().find(|(nid, _)| *nid == id).unwrap().1;
    assert_eq!(node(msg.children()[0]).value(), Some(body));
    assert_eq!(node(msg.children()[1]).role(), Role::Link);
    assert!(node(msg.children()[1]).children().is_empty());
}
