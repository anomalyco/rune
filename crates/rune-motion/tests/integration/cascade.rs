//! Which parent changes present the subtree again: what moves or redraws the children does,
//! a fill or a corner radius (drawn by the parent alone) doesn't.
use rune_motion::prelude::*;
use rune_motion::{Intent, Sides, flags};

const HZ: f64 = 120.0;
const PARENT: NodeId = NodeId(1);
const CHILD: NodeId = NodeId(2);
const GRANDCHILD: NodeId = NodeId(3);

/// A parent, a child and a grandchild, mounted and at rest.
fn tree() -> Scene {
    let mut s = Scene::new();
    s.insert(PARENT, NodeSpec::new(Rect::new(10.0, 20.0, 200.0, 100.0)), Mount::Initial);
    s.insert(CHILD, NodeSpec::new(Rect::new(5.0, 6.0, 50.0, 40.0)).parent(PARENT), Mount::Initial);
    s.insert(GRANDCHILD, NodeSpec::new(Rect::new(1.0, 2.0, 10.0, 10.0)).parent(CHILD), Mount::Initial);
    s.frame_at(0.0);
    assert!(s.frame_at(1.0 / HZ).changed.is_empty(), "at rest");
    s
}

/// Steps to `until`, returning each frame's changed nodes.
fn walk(s: &mut Scene, until: f64) -> Vec<Vec<Presented>> {
    let mut frames = Vec::new();
    let mut t = 2.0 / HZ;
    while t <= until + 1e-9 {
        frames.push(s.frame_at(t).changed.to_vec());
        t += 1.0 / HZ;
    }
    frames
}

fn find(out: &[Presented], id: NodeId) -> Option<Presented> {
    out.iter().find(|p| p.node == id).copied()
}

/// Every frame that presents the parent presents its subtree too, marked as riding an animated
/// ancestor, with the parent's own intent in the child's ancestor bits.
fn assert_cascades(frames: &[Vec<Presented>], bits: u32, what: &str) {
    let mut seen = 0;
    for (k, out) in frames.iter().enumerate() {
        let Some(parent) = find(out, PARENT) else {
            assert!(find(out, CHILD).is_none(), "{what}: frame {k} presents the child alone");
            continue;
        };
        seen += 1;
        for id in [CHILD, GRANDCHILD] {
            let p = find(out, id).unwrap_or_else(|| panic!("{what}: frame {k} presents the parent but not {id:?}"));
            assert_ne!(p.flags & flags::ANCESTOR_ANIMATED, 0, "{what}: frame {k} {id:?}");
        }
        let child = find(out, CHILD).unwrap();
        let own = (parent.flags >> 8) & 0xff;
        if own != 0 {
            assert_eq!((child.flags >> 16) & own, own, "{what}: frame {k} child carries the parent's intent");
            assert_ne!(own & bits, 0, "{what}: frame {k} parent intent");
        }
    }
    assert!(seen > 3, "{what}: the parent animated for {seen} frames");
}

#[test]
fn subtree_props_present_the_children_with_the_parent() {
    let spring = Spring::new(0.3, 0.0);
    type Start = fn(&mut Scene, Spring);
    let cases: [(&str, u32, Start); 7] = [
        ("offset", Intent::POSITION, |s, a| s.animate(PARENT, prop::OFFSET, Vec2::new(40.0, -12.0), a)),
        ("opacity", Intent::OPACITY, |s, a| s.animate(PARENT, prop::OPACITY, 0.25, a)),
        ("scale", Intent::SIZE, |s, a| s.animate(PARENT, prop::SCALE, 0.5, a)),
        ("rotation", Intent::POSITION, |s, a| s.animate(PARENT, prop::ROTATION, 0.7, a)),
        ("blur", Intent::TRANSITION, |s, a| s.animate(PARENT, prop::BLUR, 8.0, a)),
        ("mask", Intent::REVEAL, |s, a| s.animate(PARENT, prop::MASK, Sides([4.0, 0.0, 4.0, 0.0]), a)),
        ("frame", Intent::POSITION | Intent::SIZE, |s, a| s.set_frame(PARENT, Rect::new(60.0, 80.0, 240.0, 120.0), a)),
    ];
    for (what, bits, start) in cases {
        let mut s = tree();
        start(&mut s, spring);
        let frames = walk(&mut s, 1.5);
        assert_cascades(&frames, bits, what);
    }
}

#[test]
fn a_moving_parent_carries_its_children() {
    let mut s = tree();
    let before = s.presented(CHILD).unwrap().rect;
    s.animate(PARENT, prop::OFFSET, Vec2::new(40.0, -12.0), Spring::new(0.3, 0.0));
    let frames = walk(&mut s, 2.0);
    let mut moved = false;
    for out in &frames {
        let (Some(parent), Some(child)) = (find(out, PARENT), find(out, CHILD)) else { continue };
        assert!((child.rect.x - parent.rect.x - 5.0).abs() <= 0.5);
        assert!((child.rect.y - parent.rect.y - 6.0).abs() <= 0.5);
        moved |= child.rect.x != before.x;
    }
    assert!(moved);
    let after = s.presented(CHILD).unwrap().rect;
    assert_eq!((after.x, after.y), (before.x + 40.0, before.y - 12.0));
}

#[test]
fn a_parent_fill_or_radius_presents_the_parent_alone() {
    type Start = fn(&mut Scene, Spring);
    let cases: [(&str, Start); 3] = [
        ("fill", |s, a| s.animate(PARENT, prop::FILL, Color::rgba(0.2, 0.4, 0.9, 1.0), a)),
        ("radius", |s, a| s.animate(PARENT, prop::RADIUS, Corners([12.0; 4]), a)),
        ("both", |s, a| {
            s.animate(PARENT, prop::FILL, Color::rgba(0.9, 0.1, 0.1, 1.0), a);
            s.animate(PARENT, prop::RADIUS, Corners([6.0, 6.0, 0.0, 0.0]), a);
        }),
    ];
    for (what, start) in cases {
        let mut s = tree();
        let child = s.presented(CHILD).unwrap();
        let grandchild = s.presented(GRANDCHILD).unwrap();
        let parent = s.presented(PARENT).unwrap();
        start(&mut s, Spring::new(0.3, 0.0));
        let frames = walk(&mut s, 2.0);
        let presented = frames.iter().filter(|out| find(out, PARENT).is_some()).count();
        assert!(presented > 3, "{what}: the parent animates");
        for (k, out) in frames.iter().enumerate() {
            assert!(find(out, CHILD).is_none() && find(out, GRANDCHILD).is_none(), "{what}: frame {k} presents the subtree");
            if let Some(p) = find(out, PARENT) {
                assert_eq!((p.rect, p.opacity, p.transform, p.anchor, p.blur, p.mask), (parent.rect, parent.opacity, parent.transform, parent.anchor, parent.blur, parent.mask), "{what}: frame {k}");
            }
        }
        assert_eq!(s.presented(CHILD), Some(child), "{what}: the child is as it was");
        assert_eq!(s.presented(GRANDCHILD), Some(grandchild), "{what}");
        assert_eq!(s.rest(CHILD), None, "{what}: nothing moves the child");
        assert!(!s.frame_at(3.0).animating, "{what}: it settles");
    }
}

#[test]
fn a_fill_beside_a_move_still_presents_the_subtree() {
    let spring = Spring::new(0.3, 0.0);
    let mut s = tree();
    s.animate(PARENT, prop::FILL, Color::rgba(0.2, 0.4, 0.9, 1.0), spring);
    s.frame_at(2.0 / HZ);
    s.animate(PARENT, prop::OFFSET, Vec2::new(0.0, 30.0), spring);
    let frames = walk(&mut s, 1.5);
    assert_cascades(&frames, Intent::POSITION, "fill and offset");
    // A frame set while the fill runs moves the subtree in the frame it's set.
    let mut s = tree();
    s.animate(PARENT, prop::FILL, Color::rgba(0.2, 0.4, 0.9, 1.0), spring);
    s.frame_at(2.0 / HZ);
    s.set_frame(PARENT, Rect::new(30.0, 20.0, 200.0, 100.0), LayoutAnim::INSTANT);
    let out = s.frame_at(3.0 / HZ);
    let child = find(out.changed, CHILD).expect("the child moves with its parent's frame");
    assert_eq!(child.rect.x, 35.0);
    assert!(find(out.changed, GRANDCHILD).is_some());
}

#[test]
fn a_child_fill_presents_the_child_alone() {
    let mut s = tree();
    s.animate(CHILD, prop::FILL, Color::rgba(0.2, 0.4, 0.9, 1.0), Spring::new(0.3, 0.0));
    let frames = walk(&mut s, 1.5);
    assert!(frames.iter().filter(|out| find(out, CHILD).is_some()).count() > 3);
    for out in &frames {
        assert!(find(out, PARENT).is_none() && find(out, GRANDCHILD).is_none());
    }
}
