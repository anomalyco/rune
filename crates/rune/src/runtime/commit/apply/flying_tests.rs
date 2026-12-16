use super::*;

#[test]
fn flying_index_covers_empty_inline_map_and_rebuild() {
    let rect = MRect::new(0.0, 0.0, 10.0, 10.0);

    // 1. Empty
    let mut idx = FlyingIndex::new(&[]);
    assert!(idx.is_empty());
    assert!(!idx.contains(NodeId(1)));
    assert_eq!(idx.position(NodeId(1)), None);

    // 2. Inline (<= 8 entries, including duplicate NodeId preserving first position)
    let small = vec![(NodeId(10), rect), (NodeId(20), rect), (NodeId(10), rect)];
    idx.rebuild(&small);
    assert!(!idx.is_empty());
    assert!(idx.contains(NodeId(10)));
    assert!(idx.contains(NodeId(20)));
    assert!(!idx.contains(NodeId(30)));
    assert_eq!(idx.position(NodeId(10)), Some(0));
    assert_eq!(idx.position(NodeId(20)), Some(1));

    // 3. Map (> 8 entries)
    let mut large: Vec<(NodeId, MRect)> = (1..=16).map(|n| (NodeId(n * 3), rect)).collect();
    large.push((NodeId(3), rect)); // duplicate preserves earliest index 0
    idx.rebuild(&large);
    assert!(!idx.is_empty());
    for (pos, &(id, _)) in large[..16].iter().enumerate() {
        assert!(idx.contains(id));
        assert_eq!(idx.position(id), Some(pos));
    }
    assert!(!idx.contains(NodeId(999)));
    assert_eq!(idx.position(NodeId(999)), None);

    // 4. Shrink back to Empty on landing
    idx.rebuild(&[]);
    assert!(idx.is_empty());
    assert!(!idx.contains(NodeId(3)));
}