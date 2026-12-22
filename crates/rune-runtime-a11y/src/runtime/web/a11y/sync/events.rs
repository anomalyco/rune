//! Schedule-event construction, spatial-motion detection, scroll digests, and authored
//! live-region spoken-text change detection for the web accessibility mirror.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::hash::{Hash, Hasher};

use super::super::{A11yMirror, FrameStamp, RuntimeCore, schedule};
use super::{WebA11ySyncHelpers, is_spatial_prop, mix64, patch_is_current};
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{AnimSource, Node};

#[inline]
pub(super) fn tree_cache_stamp(core: &RuntimeCore) -> (u64, u64, usize) {
    (core.commit.commits, core.tree.nodes_gen(), core.tree.live_len())
}

/// Zero-allocation, order-independent digest of active scroll viewports.
pub(super) fn scroll_digest(core: &RuntimeCore) -> u64 {
    if core.scroll.scrolls.is_empty() {
        return 0;
    }
    // A page hands horizontal scrolling to the DOM, whose container scrolls its own children:
    // its offset changes nothing in the mirror, and hashing it would rewrite the whole page's
    // items on every frame of a horizontal flick.
    let is_page = core.host.page.is_some();
    let mut sum = 0u64;
    let mut xor = 0u64;
    for (id, s) in &core.scroll.scrolls {
        let mut h = mix64(id.0 ^ 0x9e37_79b9_7f4a_7c15);
        h = mix64(h ^ s.offset.to_bits());
        h = mix64(h ^ s.drawn.y().to_bits());
        if !is_page {
            h = mix64(h ^ s.x.offset.to_bits());
            h = mix64(h ^ u64::from(s.drawn_x.to_bits()));
        }
        sum = sum.wrapping_add(h);
        xor ^= h.rotate_left(17);
    }
    mix64(sum ^ xor ^ (core.scroll.scrolls.len() as u64).wrapping_mul(0x517c_c1b7_2722_0a95))
}

#[inline]
fn node_has_spatial_loop(core: &RuntimeCore, n: &Node) -> bool {
    if n.hidden() {
        return false;
    }
    let Some(track) = core.motion.loop_track(n.id) else {
        return false;
    };
    let reduced = core.reduced_motion;
    let now = core.scene.store().node_time(n.id);
    if track.held_still(now, reduced) || !track.active(now) {
        return false;
    }
    track.offset(now, reduced).is_some()
        || track.scale(now, reduced).is_some()
        || track.motion(now, reduced).is_some()
}

/// Whether any active loop drives spatial motion (`Slide`, `Scale`, or translating `Sequence`).
fn has_spatial_loop(core: &RuntimeCore, mirror: Option<&A11yMirror>) -> bool {
    if core.motion.loops_is_empty() {
        return false;
    }
    if let Some(mirror) = mirror
        && mirror.positioned_nodes_stamp == Some(tree_cache_stamp(core))
    {
        mirror
            .loop_nodes
            .iter()
            .any(|&i| core.tree.get_node(i).is_some_and(|n| node_has_spatial_loop(core, n)))
    } else if core.tree.topo_is_synced() {
        core.tree
            .walk_present()
            .chain(core.tree.exiting_slots())
            .any(|i| node_has_spatial_loop(core, core.tree.node(i)))
    } else {
        core.tree.walk_nodes().any(|(_, n)| node_has_spatial_loop(core, n))
    }
}

pub(super) fn has_any_spatial_loop(core: &RuntimeCore) -> bool {
    has_spatial_loop(core, None)
}

/// Whether active motion can move, resize, or rescale any element's drawn box.
///
/// Purely visual motion (opacity shimmers, rotation spinners, opacity fades, word reveals,
/// pulsing carets, animated icons, shader clocks, video) returns `false` so ambient indicators
/// trigger zero a11y rebuilds.
pub(super) fn spatial_moving(core: &RuntimeCore, mirror: Option<&A11yMirror>) -> bool {
    if !core.animating {
        return false;
    }
    let sources = core.motion.anim_sources();
    const ALWAYS_SPATIAL: u16 =
        AnimSource::GROWTH | AnimSource::SCROLL | AnimSource::SCALE_SETTLE | AnimSource::TEXT_FLIGHT;
    if (sources & ALWAYS_SPATIAL) != 0 {
        return true;
    }
    if (sources & AnimSource::LOOP) != 0 && has_spatial_loop(core, mirror) {
        return true;
    }
    if (sources & AnimSource::LIVE) != 0
        && (core.frame.live_size_springs
            || core.paint.drawn_rect_wrote
            || core.scene.store().touched().any(|(_, p)| is_spatial_prop(p)))
    {
        return true;
    }
    (sources & AnimSource::TRACKS) != 0 && core.scene.store().active().any(|(_, p)| is_spatial_prop(p))
}

#[inline]
pub(super) fn is_active_live_region(n: &Node) -> bool {
    matches!(
        n.a11y.live.or_else(|| crate::a11y::roles::default_live(n.role())),
        Some(crate::LiveRegion::Polite | crate::LiveRegion::Assertive)
    )
}

fn hash_node_spoken(n: &Node, h: &mut rune_core::fx::FxHasher) -> bool {
    if n.a11y.hidden || n.hidden() || n.role() == "list-marker" || n.vis.opacity <= 0.01 || n.is_secure() {
        return false;
    }
    let mut has_text = false;
    1u8.hash(h);
    if let Some(label) = n.label.as_deref() {
        label.hash(h);
        has_text |= !label.trim().is_empty();
    } else if n.input.is_none()
        && let Some(spec) = n.text_spec().filter(|t| !t.redacted)
    {
        let content = spec.display_str(None);
        let len = content.len().min(u32::MAX as usize) as u32;
        if let Some(spoken) = spec.extract_slice_for(content, 0, len, crate::el::Extract::SPOKEN) {
            let spoken: &str = spoken.as_ref();
            spoken.hash(h);
            has_text |= !spoken.trim().is_empty();
        }
    }
    if let Some(more) = n.a11y.more.as_deref() {
        if let Some(val) = more.value.as_deref() {
            2u8.hash(h);
            val.hash(h);
            has_text |= !val.trim().is_empty();
        }
        if let Some(range) = more.range {
            3u8.hash(h);
            range.value.to_bits().hash(h);
            has_text = true;
        }
    }
    has_text
}

fn fold_live_region(core: &RuntimeCore, idx: usize, h: &mut rune_core::fx::FxHasher) -> (bool, bool) {
    let Some(root) = core.tree.get_node(idx) else { return (false, false) };
    if root.a11y.hidden || root.hidden() {
        return (false, false);
    }
    let live_tag = match root.a11y.live.or_else(|| crate::a11y::roles::default_live(root.role())) {
        Some(crate::LiveRegion::Polite) => 1u8,
        Some(crate::LiveRegion::Assertive) => 2u8,
        None | Some(crate::LiveRegion::Off) => return (false, false),
    };
    0xFFu8.hash(h);
    root.id.0.hash(h);
    live_tag.hash(h);
    let mut has_text = false;
    if core.tree.topo_is_synced() {
        let rp = core.tree.is_present(idx);
        let mut cur = core.tree.walk_preorder_skip(idx);
        while let Some(j) = cur.next() {
            if rp && core.tree.is_exiting(j) {
                cur.skip_subtree(j);
                continue;
            }
            let n = core.tree.node(j);
            if n.a11y.hidden || n.hidden() {
                cur.skip_subtree(j);
            } else {
                has_text |= hash_node_spoken(n, h);
            }
        }
    } else {
        let slot_cap = core.tree.slot_cap();
        let mut j = idx;
        let mut hidden_root: Option<usize> = None;
        while j < slot_cap {
            if !core.tree.is_alive(j) { j += 1; continue; }
            if j > idx && !core.tree.contains_descendant(idx, j) {
                break;
            }
            if hidden_root.is_some_and(|hr| !core.tree.contains_descendant(hr, j)) {
                hidden_root = None;
            }
            if hidden_root.is_none() {
                let n = core.tree.node(j);
                if n.a11y.hidden || n.hidden() {
                    hidden_root = Some(j);
                } else {
                    has_text |= hash_node_spoken(n, h);
                }
            }
            j += 1;
        }
    }
    (true, has_text)
}

fn live_region_state(core: &RuntimeCore, mirror: &A11yMirror) -> (u64, bool) {
    let mut h = rune_core::fx::FxHasher::default();
    let (mut any, mut has_text) = (false, false);
    if mirror.positioned_nodes_stamp == Some(tree_cache_stamp(core)) {
        if mirror.live_region_nodes.is_empty() {
            return (0, false);
        }
        for &i in &mirror.live_region_nodes {
            let (present, text) = fold_live_region(core, i, &mut h);
            any |= present;
            has_text |= text;
        }
    } else {
        super::super::helpers::core_for_each_preorder_all(core, |i| {
            if is_active_live_region(core.tree.node(i)) {
                let (present, text) = fold_live_region(core, i, &mut h);
                any |= present;
                has_text |= text;
            }
        });
    }
    if !any {
        return (0, false);
    }
    let d = h.finish();
    (if d == 0 { 1 } else { d }, has_text)
}

/// Zero-cost-when-empty digest of active authored live-region (`El::live_region`, `role("alert")`,
/// `role("status")`) spoken content, returning `0` when no visible live region exists.
pub(super) fn live_region_digest(core: &RuntimeCore, mirror: &A11yMirror) -> u64 {
    live_region_state(core, mirror).0
}

/// Builds the [`schedule::ScheduleEvent::Frame`] input for the web host and tests alike.
pub(super) fn frame_event(
    core: &RuntimeCore,
    mirror: &mut A11yMirror,
    now: crate::time::Instant,
    document: bool,
) -> schedule::ScheduleEvent {
    core.refresh_mirror_caches(mirror);
    let sd = scroll_digest(core);
    let pd = core.positioned_digest_for(mirror);
    let lsd = core.live_spatial_digest_for(mirror);
    let moving = spatial_moving(core, Some(mirror));
    let patch_current = patch_is_current(mirror);
    let dirty = core.web_a11y_needs_sync_with_live(mirror, sd, pd, lsd, moving) || !patch_current;
    let urgent_live = dirty
        && (mirror.commits != core.commit.commits
            || mirror.nodes_gen != core.tree.nodes_gen()
            || mirror.live_text_gen != core.frame.live_text_gen
            || mirror.text_fill_gen != core.tree.text_fill_gen
            || !patch_current)
        && {
            let (digest, has_text) = live_region_state(core, mirror);
            if mirror.patch.synced_build_id().is_some() {
                digest != mirror.live_region_digest
            } else {
                has_text
            }
        };
    let cur = FrameStamp {
        commits: core.commit.commits,
        non_virtual_commits: core.commit.non_virtual_commits,
        scroll_digest: sd,
    };
    let prev = mirror.last_frame.replace(cur);
    let frame_scroll_moved = prev.is_some_and(|p| {
        p.scroll_digest != cur.scroll_digest
            || (p.commits != cur.commits && p.non_virtual_commits == cur.non_virtual_commits)
    });
    schedule::ScheduleEvent::Frame {
        now,
        document,
        dirty,
        motion: core.a11y_scroll_active() || frame_scroll_moved || moving,
        non_virtual_commit: cur.non_virtual_commits != mirror.non_virtual_commits,
        urgent_live,
    }
}

/// Builds the [`schedule::ScheduleEvent::SettleDue`] input for the web host and tests alike.
pub(super) fn settle_event(
    core: &RuntimeCore,
    attempt: crate::machine::Attempt,
    now: crate::time::Instant,
) -> schedule::ScheduleEvent {
    schedule::ScheduleEvent::SettleDue {
        attempt,
        now,
        scrolling: core.a11y_scroll_active() || spatial_moving(core, None),
    }
}

/// Builds the [`schedule::ScheduleEvent::IdleDue`] input for the web host and tests alike.
pub(super) fn idle_event(
    core: &RuntimeCore,
    attempt: crate::machine::Attempt,
    now: crate::time::Instant,
) -> schedule::ScheduleEvent {
    schedule::ScheduleEvent::IdleDue {
        attempt,
        now,
        scrolling: core.a11y_scroll_active() || spatial_moving(core, None),
    }
}
