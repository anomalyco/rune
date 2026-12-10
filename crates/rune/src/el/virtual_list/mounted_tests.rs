use super::*;

#[test]
fn virtual_list_commit_mounted_matches_fresh_sets_through_window_and_key_changes() {
    let mut list = VirtualList { indexed: true, ..Default::default() };
    list.set_estimate(20.0);
    let mut keys: Vec<_> = (0..100).map(|i| format!("row-{i}")).collect();
    for step in 0..300 {
        // Include replacements/reorders with unchanged window indices, and sticky headers
        // outside the contiguous window. An index-only shortcut would retain stale keys.
        match step % 4 {
            0 => keys.rotate_left(3),
            1 => keys[step % 100] = format!("new-{step}"),
            2 => keys.reverse(),
            _ => {}
        }
        list.set_keys(keys.clone(), step as u64, None);
        let start = (step * 17) % 75;
        list.range = start..start + 25;
        list.pinned_header = (start > 0 && step % 2 == 0).then_some(0);
        let expected: HashSet<String> = list.mounted_indices().map(|i| list.keys[i].as_str().to_owned()).collect();
        list.commit_mounted();
        assert_eq!(list.shown, expected);
        assert_eq!(list.mounted, Some(Mounted::of(&list)));

        let before = crate::tooling::test_alloc::allocs();
        list.commit_mounted();
        assert_eq!(crate::tooling::test_alloc::allocs() - before, 0, "unchanged window allocates nothing");
    }
    list.range = 0..0;
    list.pinned_header = None;
    list.indexed = false;
    list.commit_mounted();
    assert!(list.shown.is_empty());
    assert!(list.mounted.is_none());
}

#[test]
fn virtual_list_commit_mounted_releases_oversized_window_storage() {
    let mut list = VirtualList::default();
    list.set_keys((0..10_000).map(|i| format!("r{i}")).collect(), 0, None);
    list.range = 0..10_000;
    list.commit_mounted();
    list.range = 9_975..10_000;
    list.commit_mounted();
    assert_eq!(list.shown.len(), 25);
    assert!(list.shown.capacity() < 200);
}
