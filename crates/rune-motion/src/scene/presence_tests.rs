use super::*;

#[test]
fn a_child_under_a_removed_parent_roots_instead_of_panicking() {
    let mut scene = Scene::new();
    let gone = NodeId(7);
    scene.insert(gone, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.unmount(gone);
    assert!(scene.slot(gone).is_none(), "the parent is gone from the scene");
    let child = NodeId(8);
    scene.insert(child, NodeSpec::new(Rect::new(0.0, 0.0, 5.0, 5.0)).parent(gone), Mount::Initial);
    let i = scene.slot(child).expect("the child still mounts");
    assert!(scene.nodes[i].alive);
    assert_eq!(scene.nodes[i].parent, NONE, "a stale parent id roots the node");
}
