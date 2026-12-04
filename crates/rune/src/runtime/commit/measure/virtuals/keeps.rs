//! Keeping a virtual list's mounted rows with its memo across a commit: whether the rows still
//! match, and replaying what they read so the memo holds.

/// Whether a window picked now keeps the rows the last commit mounted: the memo holds, the
/// window is unchanged, and no focused or selected row is built off screen.
pub(super) fn keeps_mounted(v: &crate::el::virtual_list::VirtualList, list_path: &str, held: bool, same: bool, focused: Option<&str>) -> bool {
    held && same
        && v.mounted == Some(crate::el::virtual_list::Mounted::of(v))
        && !has_offscreen_focus(v, list_path, focused)
        && !has_offscreen_pin(v)
}

/// Marks the kept rows as the memo's and replays what they read, returning which mount quietly.
pub(super) fn replay_kept_rows(v: &mut crate::el::virtual_list::VirtualList, list_path: &str, commits: u64) -> Vec<bool> {
    let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
    v.row_reads.replay();
    crate::memo::keep_rows(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(list_path, &v.keys[i])));
    quiet
}

fn has_offscreen_focus(v: &crate::el::virtual_list::VirtualList, list_path: &str, focused: Option<&str>) -> bool {
    let under = |f: &str| f.strip_prefix(list_path).is_some_and(|rest| rest.starts_with('/'));
    v.focused_row
        .as_deref()
        .filter(|_| focused.is_some_and(under))
        .and_then(|key| v.index_of(key))
        .is_some_and(|i| !v.is_mounted(i))
}

fn has_offscreen_pin(v: &crate::el::virtual_list::VirtualList) -> bool {
    !v.selection.pins.texts().is_empty()
        || v.selection.pins.rows().iter().filter_map(|key| v.index_of(key)).any(|i| !v.is_mounted(i))
}
