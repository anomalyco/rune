//! Moving-layout hover hold state, scratch buffers, and track helpers for `hover.rs`.
use super::*;

/// Hover under a pointer that hasn't moved while layout carries content under it: a row
/// expanding and the rows below sliding, a growth stack, a flight, a glide the app asked for.
/// As on macOS, where tracking areas enter and exit as the mouse moves and re-sync once layout
/// settles, hover doesn't light each row that passes: it waits for the motion to settle or the
/// pointer to move. What leaves the tree or turns inert lets go at once, and presses are never
/// held.
#[derive(Default)]
pub(in crate::runtime) struct HoverHold {
    pub(super) hold: Hold,
    /// Scratch for the hover tracks `update_interaction` would change.
    pub(super) flips: Vec<Flip>,
    /// True when `flips` and `candidates` were just computed by `refresh_hover_for_build`.
    pub(super) flips_ready: bool,
    /// Scratch for what `hover_within` would become.
    pub(super) within: Within,
    /// Visible (`paint.seen`) plus active/special node indices reused across hover passes.
    pub(super) candidates: Vec<u32>,
    /// Nodes whose hover or press track target is currently non-rest, kept so an element that
    /// scrolls offscreen still visits `update_interaction` to untint back to rest.
    pub(super) active_tracks: Vec<NodeId>,
    /// Innermost `El::hover_alone` node actively shadowing ancestors (including paintless nodes
    /// with no `P_HOVER` track), kept across capture while the pointer stays over it.
    pub(super) active_alone: Option<NodeId>,
    /// `active_alone` candidate precomputed alongside `flips` during `refresh_hover_for_build`.
    pub(super) pending_alone: Option<NodeId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Hold {
    /// Hover follows the pointer, and moving layout may hold it.
    #[default]
    Free,
    /// The last pass held hover: moving layout carried an element whose hover would change.
    Held,
    /// The pointer moved, pressed or a hand scrolled while layout moved: hover follows the
    /// pointer until the motion settles.
    Released,
}

impl HoverHold {
    /// The last pass held hover.
    pub(in crate::runtime) fn held(&self) -> bool { self.hold == Hold::Held }

    /// Hover follows the pointer until layout settles.
    pub(in crate::runtime) fn released(&self) -> bool { self.hold == Hold::Released }

    /// Notes whether this pass held hover. Released, nothing holds it.
    pub(super) fn set_held(&mut self, held: bool) {
        if self.hold != Hold::Released { self.hold = if held { Hold::Held } else { Hold::Free }; }
    }

    /// The hand moved: with layout `moving`, hover follows the pointer until it settles.
    pub(super) fn release(&mut self, moving: bool) {
        if self.hold != Hold::Released { self.hold = if moving { Hold::Released } else { Hold::Free }; }
    }

    /// Layout settled: a released hold may hold again.
    pub(super) fn settled(&mut self) {
        if self.hold == Hold::Released { self.hold = Hold::Free; }
    }
}

/// Node `i`'s hover track: where it would go, how, whether that changes it, and whether it
/// lands now whatever the hold (a leave from an element turned inert). `member`: the track is
/// the element's own group-style one (`El::group_motion`, `P_GROUP_LIT`), not its hover.
#[derive(Clone, Copy)]
pub(super) struct Flip {
    pub(super) i: usize,
    pub(super) id: NodeId,
    pub(super) on: bool,
    pub(super) anim: Anim,
    pub(super) changed: bool,
    pub(super) now: bool,
    pub(super) member: bool,
}

/// What `hover_within` would become: the `on_hover_change` elements the pointer is inside
/// (one node per path), and those of them entering.
#[derive(Default)]
pub(super) struct Within {
    pub(super) inside: Vec<usize>,
    pub(super) entering: Vec<usize>,
}

/// Viewport `s` moves content under a still pointer on its own at `now`: a glide, an app's
/// instant scrolls frame after frame (a glide it steps itself), or slack letting rows down.
pub(super) fn scroll_carries(s: &ScrollState, now: f64) -> bool {
    s.glide().is_some() || s.mode.wheel().is_some() || s.x.carried() || s.hold_at(now) || s.slack.moving()
}

pub(super) fn retain_active_track(scene: &mut Scene, n: &Node, exiting: bool, id: NodeId, changed: &mut bool) -> bool {
    let (ps, po) = n.handlers.get().map_or((false, false), |h| (h.press_scale.is_some(), h.press_offset.is_some()));
    let mut keep = false;
    for (prop, rest, cap) in [
        (P_HOVER, 0.0, n.vis.tracks_hover_paint() || n.vis_flags.hover_group()),
        (P_GROUP_LIT, 0.0, n.vis.cold.get().is_some_and(|c| c.group_motion.is_some())),
        (P_PRESS, 0.0, n.vis.tracks_press()), (P_PRESS_SCALE, 1.0, ps), (P_PRESS_OX, 0.0, po), (P_PRESS_OY, 0.0, po),
    ] {
        if scene.store().target(id, prop).unwrap_or(rest) != rest {
            if cap || exiting { keep = true; } else { scene.set(id, prop, rest); *changed = true; }
        }
    }
    keep
}

pub(super) fn track_active_id(active: &mut Vec<NodeId>, id: NodeId) {
    if !active.contains(&id) { active.push(id); }
}
