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

#[inline]
pub(super) fn park_env(m: &crate::runtime::commit::Measurement<'_>) -> crate::runtime::commit::parked_virtuals::VirtualParkEnv {
    let icon_swap = crate::memo::hash_of(&crate::text::icon::swap_state());
    crate::runtime::commit::parked_virtuals::VirtualParkEnv::new(
        m.env.scale,
        m.zoom,
        m.system_text_scale,
        m.languages_gen,
        icon_swap,
        m.viewport,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn known_heights_key(
    env: crate::runtime::commit::parked_virtuals::VirtualParkEnv,
    version: Option<u64>,
    whole_rows: bool,
    horizontal: bool,
    el_bound_w: f32,
    scroll_bound_w: f32,
    scroll_bound: f32,
    committed_cross: Option<f32>,
) -> crate::el::virtual_list::KnownHeightsKey {
    use crate::el::virtual_list::norm_f32_bits;
    let bound_bits = if horizontal {
        (norm_f32_bits(scroll_bound), env.viewport_bits.1, 0)
    } else {
        (norm_f32_bits(el_bound_w), norm_f32_bits(scroll_bound_w), env.viewport_bits.0)
    };
    crate::el::virtual_list::KnownHeightsKey {
        version,
        whole_rows,
        scale_bits: env.scale_bits,
        zoom_bits: env.zoom_bits,
        text_scale_bits: env.text_scale_bits,
        languages_gen: env.languages_gen,
        icon_swap: env.icon_swap,
        bound_bits,
        committed_cross_bits: committed_cross.filter(|&c| c > 0.0 && c.is_finite()).map(norm_f32_bits),
    }
}
