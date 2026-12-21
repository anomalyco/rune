//! Tooltips (`El::help`), as SwiftUI's `.help`. Help elements are hit-tested on their own, so
//! they take no hover or press from anything. The pointer resting on one for `help_delay`
//! shows its tooltip under the element; a press, scroll or key hides it until the pointer
//! leaves the element, as does the pointer leaving; a scroll hides it at once, with no fade out.
//! The tooltip draws over everything and follows its element while that moves under the pointer. A text's links can carry their own
//! help (`Link::help`), hit-tested on their glyphs and shown under the link, and so can its
//! inline icons (`InlineIcon::help`), hit-tested on the icon's square and shown under it.
//!
//! A macOS window shows AppKit's own tooltips instead (`set_native_help`): the host registers
//! [`Runtime::help_regions`] with its view and AppKit owns the delay, look and hiding, unless
//! the view sets its own look (`Cx::help_look`), which Rune draws everywhere.
//!
//! Where the tooltip is in its life is one [`Tip`], stepped by [`step`] once a frame with what
//! the pointer is over, and on a dismissal; it mirrors `@opencode/ui`'s tooltip machine
//! (`ui/src/overlays/tooltip/machine.ts`) with Kobalte's open and skip delays. A press on the
//! element dismisses its tooltip; a popup or modal over the element suppresses it until
//! the pointer leaves. The look's fade (`HelpLook::fade`) plays as the tooltip opens and
//! closes, the closing one fading out under the next.
use super::*;

#[doc(hidden)] pub mod cut;
#[doc(hidden)] pub mod draw;
#[doc(hidden)] pub mod machine;
use machine::*;

#[derive(Default)]
#[doc(hidden)] pub struct HelpState {
    #[doc(hidden)] pub state: Tip,
    /// Suppressed target carried across `Over::Forced` frames while another element holds `help_open`.
    forced_suppressed: Option<Target>,
    /// The tooltip showing this frame: its text and box in points.
    #[doc(hidden)] pub tip: Option<(String, [f32; 4])>,
    /// Painted tooltip backgrounds this frame (leaving fade-out first, then active).
    drawn_surfaces: [Option<crate::runtime::Occluder>; 2],
    /// The open tooltip as it last drew, for its fade out.
    #[doc(hidden)] pub drawn: Option<Drawn>,
    /// A closed tooltip fading out, and when (clock seconds) it closed.
    #[doc(hidden)] pub leaving: Option<(Drawn, f64)>,
    /// The host shows system tooltips from `help_regions`.
    #[doc(hidden)] pub native: bool,
    #[doc(hidden)] pub regions: Vec<([f32; 4], String)>,
    /// Instance range `instances_start..instances_end` painted by the last `update_help` pass.
    #[doc(hidden)] pub instances_start: usize,
    #[doc(hidden)] pub instances_end: usize,
    /// Detached tooltip instances omitted from `instances` while shown in a floating host popup.
    detached: Vec<Instance>,
    /// True while the open tooltip last painted with `alpha < 1.0` or `scale != 1.0`, so its
    /// final landing frame still runs the overlay-only redraw to settle onto atlas masks.
    fade_in_unsettled: bool,
}

/// A help hit's or target's `link` in `ICON_HELP..TEXT_HELP` names an inline icon of the text,
/// by its pill's index, not one of its links.
#[doc(hidden)] pub const ICON_HELP: usize = 1 << 24;

/// A help hit's or target's `link` from here on names a range-scoped text tooltip
/// (`El::text_help`), by its index in `TextCold::helps`.
#[doc(hidden)] pub const TEXT_HELP: usize = 1 << 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpKind {
    Node,
    Link(usize),
    Icon(usize),
    Text(usize),
}

#[inline]
fn decode_help(link: Option<usize>) -> HelpKind {
    match link {
        None => HelpKind::Node,
        Some(k) if k >= TEXT_HELP => HelpKind::Text(k - TEXT_HELP),
        Some(k) if k >= ICON_HELP => HelpKind::Icon(k - ICON_HELP),
        Some(k) => HelpKind::Link(k),
    }
}

#[inline]
fn union_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// A tooltip as drawn: its text, per-keycap icons, the box it hangs from (window points,
/// x0 y0 x1 y1), the side of that box it asks for, and its opacity.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct Drawn {
    #[doc(hidden)] pub text: String,
    #[doc(hidden)] pub icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    #[doc(hidden)] pub anchor: [f32; 4],
    #[doc(hidden)] pub side: crate::Side,
    #[doc(hidden)] pub alpha: f32,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub secure: bool,
}

fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

type RectScratch = rune_core::SmallVec<[f32; 4], 8>;

/// Appends `a` minus `b` (x0 y0 x1 y1), as up to four rects, into `out`: the bands above and
/// below `b`, then the pieces left and right of it.
#[inline]
fn subtract_into(a: [f32; 4], b: [f32; 4], out: &mut RectScratch) {
    if !overlaps(a, b) {
        out.push(a);
        return;
    }
    let (y0, y1) = (b[1].max(a[1]), b[3].min(a[3]));
    for r in [
        [a[0], a[1], a[2], y0],
        [a[0], y1, a[2], a[3]],
        [a[0], y0, b[0].max(a[0]), y1],
        [b[2].min(a[2]), y0, a[2], y1],
    ] {
        if r[2] > r[0] && r[3] > r[1] {
            out.push(r);
        }
    }
}

/// `a` minus `b` (x0 y0 x1 y1), as up to four rects: the bands above and below `b`, then the
/// pieces left and right of it.
#[doc(hidden)] pub fn subtract(a: [f32; 4], b: [f32; 4]) -> Vec<[f32; 4]> {
    let mut out = RectScratch::new();
    subtract_into(a, b, &mut out);
    out.into_vec()
}

impl capture::PointerState {
    /// The host shows AppKit's tooltips: on macOS, while the view keeps the system look.
    #[inline]
    #[doc(hidden)] pub fn native_help(&self, custom_look: bool) -> bool { self.help.native && !custom_look }

    /// The host shows the system's own tooltips for [`Runtime::help_regions`], so Rune draws none.
    #[cfg(target_os = "macos")]
    #[inline]
    #[doc(hidden)] pub fn set_native_help(&mut self, on: bool) { self.help.native = on; }

    /// Each visible help element's rect (window points, x0 y0 x1 y1) and text, in paint order,
    /// for a host that shows system tooltips.
    #[inline]
    #[doc(hidden)] pub fn help_regions(&self) -> &[([f32; 4], String)] { &self.help.regions }

    /// The tooltip Rune shows now: its text and box (window points, x y w h).
    #[inline]
    #[doc(hidden)] pub fn help_tooltip(&self) -> Option<(&str, [f32; 4])> {
        self.help.tip.as_ref().map(|(t, r)| (t.as_str(), *r))
    }
    #[inline]
    #[doc(hidden)] pub fn help_occluders(&self) -> &[Option<crate::runtime::Occluder>; 2] { &self.help.drawn_surfaces }

    /// Remaining seconds in an active tooltip fade-in or fade-out, or `None` when settled.
    #[inline]
    fn tooltip_fade_remaining(&self, clock: f64, fade: [f64; 2]) -> Option<f64> {
        let opening = match self.help.state {
            Tip::Open { since, .. } if clock < since + fade[0] => Some(since + fade[0] - clock),
            _ => None,
        };
        let leaving = self
            .help
            .leaving
            .as_ref()
            .and_then(|(_, at)| (clock < *at + fade[1]).then_some(*at + fade[1] - clock));
        match (opening, leaving) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// The open tooltip fades in, or a closed one fades out, so frames keep coming.
    #[inline]
    #[doc(hidden)] pub fn tooltip_fading(&self, clock: f64, fade: [f64; 2]) -> bool {
        self.tooltip_fade_remaining(clock, fade).is_some()
    }

    /// Next wake deadline on the runtime clock for a waiting tooltip, or `None`.
    #[inline]
    #[doc(hidden)] pub fn help_wake_deadline(&self, clock: f64) -> Option<f64> {
        match self.help.state {
            Tip::Waiting { since, open, .. } if self.pos.is_some() && clock + 1e-6 < since + open => Some(since + open),
            _ => None,
        }
    }

    /// Whether a waiting tooltip's delay has elapsed by `clock`.
    #[inline]
    #[doc(hidden)] pub fn help_wait_due(&self, clock: f64) -> bool {
        matches!(self.help.state, Tip::Waiting { since, open, .. } if clock + 1e-6 >= since + open)
    }

    /// Whether a closed tooltip is currently fading out.
    #[inline]
    #[doc(hidden)] pub fn help_leaving(&self) -> bool {
        self.help.leaving.is_some()
    }

    /// Whether the tooltip overlay needs another fade redraw (mid fade-in, landing onto `k == 1.0`,
    /// or fading out a closed tooltip).
    #[inline]
    #[doc(hidden)] pub fn tooltip_fade_overlay_active(&self, clock: f64, fade: [f64; 2]) -> bool {
        self.tooltip_fading(clock, fade) || self.help.leaving.is_some() || self.help.fade_in_unsettled
    }

    /// Instance slice `[start, end)` painted by the last [`RuntimeCore::update_help`] pass.
    #[inline]
    #[doc(hidden)] pub fn help_instance_range(&self) -> (usize, usize) {
        (self.help.instances_start, self.help.instances_end)
    }

    /// Hashes paint-visible tooltip state into an `IdlePaintStamp` hasher.
    #[inline]
    #[doc(hidden)] pub fn hash_help_paint_state(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        std::mem::discriminant(&self.help.state).hash(h);
        self.help.drawn.is_some().hash(h);
        self.help.leaving.is_some().hash(h);
        if let Some(target) = self.help.state.target() {
            h.write_u8(1);
            target.path.hash(h);
            target.link.hash(h);
        } else {
            h.write_u8(0);
        }
    }

    /// A tooltip waits for a frame at or after its delay to draw, fades in/out, or still needs its landing frame.
    #[inline]
    #[doc(hidden)] pub fn tooltip_waiting(&self, clock: f64, fade: [f64; 2]) -> bool {
        matches!(self.help.state, Tip::Waiting { since, open, .. } if clock + 1e-6 < since + open)
            || self.tooltip_fading(clock, fade)
            || self.help.fade_in_unsettled
    }

    /// Steps the tooltip's state. `help_wake_deadline` exposes `Tip::Waiting` directly to
    /// `wake_deadline`, so resetting, leaving or dismissing leaves no stale wake behind.
    fn step_help(&mut self, event: Event, delays: Delays, clock: f64, fade_out: bool) {
        for effect in step(&mut self.help.state, event, delays) {
            if matches!(effect, Effect::FadeOut) {
                self.help.tip = None;
                self.help.leaving = self.help.drawn.take().filter(|_| fade_out).map(|d| (d, clock));
            }
        }
        if self.help.leaving.is_none() && !matches!(self.help.state, Tip::Open { .. }) { self.help.detached.clear(); }
    }
}

impl RuntimeCore {
    /// The look tooltips draw in now: the view's, or the system's for this window.
    #[doc(hidden)] pub fn help_look(&self) -> super::HelpLook {
        self.commit.defaults.help.unwrap_or_else(|| super::HelpLook::system(self.surface_dark()))
    }

    /// The host shows the system's own tooltips for [`Runtime::help_regions`], so Rune draws none.
    #[cfg(target_os = "macos")]
    #[inline]
    #[doc(hidden)] pub fn set_native_help(&mut self, on: bool) { self.pointer.set_native_help(on); }

    /// Each visible help element's rect (window points, x0 y0 x1 y1) and text, in paint order,
    /// for a host that shows system tooltips.
    #[inline]
    pub fn help_regions(&self) -> &[([f32; 4], String)] { self.pointer.help_regions() }

    /// The tooltip Rune shows now: its text and box (window points, x y w h).
    #[inline]
    pub fn help_tooltip(&self) -> Option<(&str, [f32; 4])> { self.pointer.help_tooltip() }

    /// Whether the currently open tooltip belongs to a secure element or secure container.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline] #[doc(hidden)] pub fn help_tooltip_is_secure(&self) -> bool {
        self.pointer.help.state.target().is_some_and(|t| self.tree.element_is_secure(&t.path))
    }
    /// Whether an active or fading-out tooltip currently exists.
    #[inline] #[doc(hidden)] pub fn has_visible_help(&self) -> bool {
        self.pointer.help.tip.is_some() || matches!(self.pointer.help.state, Tip::Open { .. }) || self.pointer.help.leaving.is_some()
    }
    /// Clamped `[start, end)` tooltip instance range still stored inside `self.instances`.
    #[inline] #[doc(hidden)] pub fn help_instance_range(&self) -> std::ops::Range<usize> {
        let (s, e) = self.pointer.help_instance_range();
        s.min(e.min(self.instances.len()))..e.min(self.instances.len())
    }
    /// Active and leaving tooltip instances for this frame (detached popup slice if omitted).
    #[inline] #[doc(hidden)] pub fn help_instances(&self) -> &[Instance] {
        if !self.has_visible_help() { return &[]; }
        if !self.pointer.help.detached.is_empty() { return &self.pointer.help.detached; }
        let r = self.help_instance_range();
        if r.is_empty() { &[] } else { &self.instances[r] }
    }
    /// Device-pixel bounds `[x0, y0, x1, y1]` (including shadow/arrow bleed) of active/leaving tooltips.
    #[doc(hidden)] pub fn help_instances_bounds_px(&self) -> Option<[f32; 4]> {
        self.help_instances().iter().filter_map(Instance::quad_bounds)
            .filter(|b| b.iter().all(|v| v.is_finite()) && b[2] > b[0] && b[3] > b[1]).reduce(union_rect)
    }
    /// Whether either the open or fading-out tooltip originates from a secure element.
    #[inline] #[doc(hidden)] pub fn help_instances_are_secure(&self) -> bool {
        self.help_tooltip_is_secure() || self.pointer.help.leaving.as_ref().is_some_and(|(d, _)| d.secure)
    }
    /// Moves the tooltip slice out of `self.instances` while a floating host popup presents it.
    #[doc(hidden)] pub fn detach_help_instances(&mut self) -> bool {
        let r = self.help_instance_range();
        if r.is_empty() { return false; }
        let start = r.start;
        self.pointer.help.detached.clear();
        self.pointer.help.detached.extend(self.instances.drain(r.clone()));
        if self.track_marks && r.end <= self.marks.len() { self.marks.drain(r); }
        self.pointer.help.instances_end = start;
        self.invalidate_upload_prefix();
        true
    }
    /// Restores previously detached tooltip instances into `self.instances` for inline rendering.
    #[doc(hidden)] pub fn restore_detached_help_instances(&mut self) -> bool {
        let count = self.pointer.help.detached.len();
        if count == 0 { return false; }
        let at = self.pointer.help.instances_start.min(self.instances.len());
        self.instances.splice(at..at, self.pointer.help.detached.drain(..));
        if self.track_marks && at <= self.marks.len() { self.marks.splice(at..at, std::iter::repeat_n(0, count)); }
        (self.pointer.help.instances_start, self.pointer.help.instances_end) = (at, at + count);
        self.invalidate_upload_prefix();
        true
    }

    /// A tooltip waits for a frame at or after its delay to draw, or fades in or out.
    #[doc(hidden)] pub fn tooltip_waiting(&self) -> bool {
        let fade = if self.reduced_motion { [0.0; 2] } else { self.help_look().fade };
        self.pointer.tooltip_waiting(self.clock, fade)
    }

    /// Whether a Rune-drawn tooltip is actively fading in or out and needs display-rate frames.
    #[inline]
    #[doc(hidden)] pub fn tooltip_fading(&self) -> bool {
        !self.reduced_motion
            && !self.pointer.native_help(self.commit.defaults.help.is_some())
            && self.pointer.tooltip_fading(self.clock, self.help_look().fade)
    }

    /// The open and skip delays for `node` (and `link`), honouring `El::help_delay` / `TextHelp::delay` when set.
    fn help_delays(&self, node: Option<usize>, link: Option<usize>, look: &super::HelpLook) -> Delays {
        let open = match decode_help(link) {
            HelpKind::Node => node.and_then(|i| self.tree.get_node(i)?.cold.get()?.help_delay),
            HelpKind::Text(k) => node.and_then(|i| self.tree.get_node(i)?.text_spec()?.cold.helps.get(k)?.delay),
            HelpKind::Link(_) | HelpKind::Icon(_) => None,
        };
        Delays { open: open.unwrap_or_else(|| look.delay.unwrap_or(self.help_delay)), skip: look.skip }
    }

    /// Resolves an `El::help_anchor` key for help node `i`, preferring a live (non-exiting,
    /// mounted) match inside `i`'s own subtree so repeated controls can use a local key (such as
    /// `"face"`), then falling back to window-wide [`Self::live_named`] (plain key, full path,
    /// or key path such as `"row-3/face"`, matching [`PopupAnchor::Key`](crate::PopupAnchor::Key)).
    fn help_anchor_node(&self, i: usize, key: &str) -> Option<usize> {
        if key.is_empty() { return None; }
        let has_slash = key.contains('/');
        let matches = |j: usize| self.live_node_matches(j, key, has_slash);
        let i_present = self.tree.is_present(i);
        self.tree
            .walk_preorder(i)
            .skip(1)
            .find(|&j| !(i_present && self.tree.is_exiting(j)) && matches(j))
            .or_else(|| self.live_named(None, key))
    }

    /// Drawn border box `[x0, y0, x1, y1]` (window points) of node `i`'s `El::help_anchor`
    /// target, or `None` when unset, missing, exiting, unmounted, or not drawn (empty rect).
    fn help_anchor_box(&self, i: usize) -> Option<[f32; 4]> {
        let key = self.tree.node(i).cold.get()?.help_anchor.as_deref()?;
        let j = self.help_anchor_node(i, key)?;
        let d = self.paint.drawn.get(j).copied().filter(|r| r[2] > 0.0 || r[3] > 0.0)?;
        Some(self.offset_rect_for_presented(j, [d[0], d[1], d[0] + d[2], d[1] + d[3]]))
    }

    /// During `build`: the line boxes of node `i`'s links that have help, for border box
    /// `rect` and clipped to `clip` (points, x0 y0 x1 y1), after the first `seq` hits.
    #[doc(hidden)] pub fn push_link_help_hits(&mut self, i: usize, rect: [f32; 4], clip: [f32; 4], seq: usize) {
        let id = self.tree.node(i).id;
        for (k, r) in self.link_boxes_matching(i, rect, |l| l.help.is_some()) {
            let c = [r[0].max(clip[0]), r[1].max(clip[1]), r[2].min(clip[2]), r[3].min(clip[3])];
            self.hit.push_help_hit(id, c, seq, Some(k));
        }
    }

    /// Line boxes in window points `(x0, y0, x1, y1)` for every `TextHelp` range of node `i`.
    #[doc(hidden)] pub fn text_help_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        let n = self.tree.node(i);
        let Some(spec) = n.text_spec() else { return Vec::new() };
        if spec.cold.helps.is_empty() || n.is_secure() { return Vec::new(); }
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        self.span_boxes_indexed(n, rect, z, spec.cold.helps.iter().enumerate().map(|(k, h)| (k, h.start, h.end)))
    }

    /// Line boxes in window points `(x0, y0, x1, y1)` for `TextHelp` range `k` of node `i`.
    #[doc(hidden)] pub fn text_help_boxes_for(&self, i: usize, k: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        let n = self.tree.node(i);
        if n.is_secure() { return Vec::new(); }
        let Some(h) = n.text_spec().and_then(|spec| spec.cold.helps.get(k)) else { return Vec::new() };
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        self.span_boxes_indexed(n, rect, z, std::iter::once((k, h.start, h.end)))
    }

    /// Anchor box for `TextHelp` range `k` of node `i`, preferring this frame's clipped help hit
    /// rects so partially scrolled ranges anchor to their visible box with zero extra layout queries.
    fn text_help_anchor_box(&self, i: usize, k: usize, rect: [f32; 4]) -> Option<[f32; 4]> {
        let id = self.tree.node(i).id;
        let tag = Some(TEXT_HELP + k);
        self.hit.help_hits().iter()
            .filter(|&&(hid, _, _, link)| hid == id && link == tag)
            .filter_map(|&(_, r, _, _)| { let w = self.hit_screen_rect(id, r); (w[2] > w[0] && w[3] > w[1]).then_some(w) })
            .reduce(union_rect)
            .or_else(|| self.text_help_boxes_for(i, k, rect).into_iter().map(|(_, r)| r).reduce(union_rect))
    }

    /// During `build`: the line boxes of node `i`'s `El::text_help` ranges, for border box `rect`
    /// and clipped to `clip` (points, x0 y0 x1 y1), after the first `seq` hits.
    #[doc(hidden)] pub fn push_text_help_hits(&mut self, i: usize, rect: [f32; 4], clip: [f32; 4], seq: usize) {
        let id = self.tree.node(i).id;
        for (k, r) in self.text_help_boxes(i, rect) {
            let c = [r[0].max(clip[0]), r[1].max(clip[1]), r[2].min(clip[2]), r[3].min(clip[3])];
            self.hit.push_help_hit(id, c, seq, Some(TEXT_HELP + k));
        }
    }

    /// During `build`: the squares of node `i`'s inline icons that have help, for border box
    /// `rect` and clipped to `clip` (points, x0 y0 x1 y1), after the first `seq` hits.
    #[doc(hidden)] pub fn push_icon_help_hits(&mut self, i: usize, rect: [f32; 4], clip: [f32; 4], seq: usize) {
        let id = self.tree.node(i).id;
        for (k, r) in self.inline_icon_boxes(i, rect) {
            if self.help_text(i, Some(ICON_HELP + k)).is_none() { continue; }
            let c = [r[0].max(clip[0]), r[1].max(clip[1]), r[2].min(clip[2]), r[3].min(clip[3])];
            self.hit.push_help_hit(id, c, seq, Some(ICON_HELP + k));
        }
    }

    /// The help text of node `i`, or of its link, inline icon, or `text_help` range `link`.
    #[doc(hidden)] pub fn help_text(&self, i: usize, link: Option<usize>) -> Option<&str> {
        match decode_help(link) {
            HelpKind::Text(k) => self.tree.node(i).text()?.cold.helps.get(k).map(|h| h.text.as_str()),
            HelpKind::Icon(k) => self.tree.node(i).text()?.cold.pills.get(k)?.bare.as_deref()?.help.as_deref(),
            HelpKind::Link(k) => self.tree.node(i).text()?.cold.links.get(k)?.help.as_deref(),
            HelpKind::Node => self.node_help_text(i),
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn clear_help_hits(&mut self) {
        self.hit.clear_help_hits();
        crate::runtime::hooks::paint::set_keep_off_once(&mut self.paint);
    }

    /// A press or key: hide the tooltip, fading out, until the pointer leaves its element.
    #[doc(hidden)] pub fn dismiss_help(&mut self) { self.dismiss_help_fading(true); }

    /// A scroll: hide the tooltip at once until the pointer leaves its element. A fading one
    /// would stay where it was while its element scrolls away, so none fades out, and one
    /// still fading from before goes too.
    #[doc(hidden)] pub fn dismiss_help_on_scroll(&mut self) { self.pointer.help.leaving = None; self.dismiss_help_fading(false); }

    fn pointer_help_pos(&self) -> Option<(f32, f32)> {
        let ok = !self.pointer.left() && !self.pointer.is_touch_input() && (!self.pointer.is_touch_coasting() || self.pointer.any_button_down());
        ok.then_some(self.pointer.pos).flatten().filter(|&(x, y)| self.in_viewport(x, y))
    }

    fn suppressed_target_active(&self, target: &Target) -> bool {
        if !self.host.popups.is_empty() { return true; }
        if let Some((x, y)) = self.pointer_help_pos() {
            if self.held_hover().is_some() {
                if self.hover_live(&target.path).is_some() { return true; }
            } else if let Some((i, link, _)) = self.help_under(x, y) {
                let at = self.help_target_ref(i, link);
                if target.matches(at) { return true; }
                if !self.pointer.captured() || self.pointer.help.state.target().is_some_and(|t| t.matches(at)) {
                    return false;
                }
            }
        }
        self.focused_help().is_some_and(|(i, link)| target.matches(self.help_target_ref(i, link)))
    }

    fn dismiss_help_target_ref(&self) -> Option<TargetRef<'_>> {
        let existing = self.pointer.help.forced_suppressed.as_ref().or_else(|| self.pointer.help.state.target()).map(TargetRef::from_target);
        if !self.host.popups.is_empty() { return existing; }
        let mut over_nothing = false;
        if let Some((x, y)) = self.pointer_help_pos() {
            if self.held_hover().is_some() { return existing; }
            match self.help_under(x, y) {
                Some((i, link, true)) => return Some(self.help_target_ref(i, link)),
                Some((i, link, false)) if existing == Some(self.help_target_ref(i, link)) => return existing,
                Some(_) | None => over_nothing = true,
            }
        }
        if let Some((i, link)) = self.focused_help() { return Some(self.help_target_ref(i, link)); }
        if over_nothing { None } else { existing }
    }

    fn dismiss_help_fading(&mut self, fade: bool) {
        let has_state = self.pointer.help.state.target().is_some() || self.pointer.help.forced_suppressed.is_some();
        let skip = !has_state
            && (self.pointer.native_help(self.commit.defaults.help.is_some())
                || (!self.hit.has_help_hits() && !self.has_retained_help_hits() && !self.kbd.focus.keyboard()));
        if !skip {
            let target = self.dismiss_help_target_ref();
            let same = matches!(&self.pointer.help.state, Tip::Suppressed { target: t } if target.is_some_and(|at| t.matches(at)));
            if !same && (has_state || target.is_some()) {
                let target = target.map(TargetRef::into_owned);
                self.pointer.help.forced_suppressed = None;
                let look = self.help_look();
                let delays = Delays { open: look.delay.unwrap_or(self.help_delay), skip: look.skip };
                let fade_out = fade && look.fade[1] > 0.0 && !self.reduced_motion;
                self.pointer.step_help(Event::Dismiss(target), delays, self.clock, fade_out);
            }
        }
        if !fade || !self.has_visible_help() { self.pointer.help.detached.clear(); }
    }

    /// The topmost help element under (x, y), and whether the pointer reaches it: not behind a
    /// modal, and nothing interactive drawn over it (not inside it) is there too.
    fn help_under(&self, x: f32, y: f32) -> Option<(usize, Option<usize>, bool)> {
        let (id, seq, link) = self.top_help_at(x, y, |id, r, link| {
            self.hit_contains(id, r, x, y)
                && self.tree.node_index.get(&id).is_some_and(|&h| !self.subtree_exiting(h) && (link.is_some() || self.node_help_text(h).is_some()))
        })?;
        let h = *self.tree.node_index.get(&id)?;
        let over = self.top_hit_index_at(x, y);
        let covered = over.is_some_and(|(k, top)| {
            k >= seq && self.tree.node_index.get(&top).is_some_and(|&t| !std::iter::successors(Some(t), |&p| self.tree.node(p).parent()).any(|p| p == h))
        });
        Some((h, link, self.allowed(h) && !covered))
    }

    #[inline]
    fn help_target_ref(&self, i: usize, link: Option<usize>) -> TargetRef<'_> {
        TargetRef { path: &self.tree.node(i).path, link }
    }

    fn focused_help(&self) -> Option<(usize, Option<usize>)> {
        if !self.kbd.focus.keyboard() || !self.help_look().on_focus { return None; }
        let i = self.focused_index().filter(|&i| self.allowed(i) && !self.subtree_exiting(i))?;
        let link = self.link_focus().filter(|&k| self.help_text(i, Some(k)).is_some());
        (link.is_some() || self.node_help_text(i).is_some()).then_some((i, link))
    }

    /// Whether the current pointer position changes what the tooltip machine sees, so a host
    /// that skips frames for unchanged pixels still starts, hides or switches a tooltip.
    #[doc(hidden)] pub fn help_changes(&self) -> bool {
        let tip = &self.pointer.help.state;
        if self.pointer.native_help(self.commit.defaults.help.is_some())
            || (!self.hit.has_help_hits() && !self.has_retained_help_hits() && tip.target().is_none())
        {
            return false;
        }
        let tip_matches = |at: TargetRef<'_>| tip.target().is_some_and(|t| t.matches(at));
        match self.help_over_ref().0 {
            OverRef::Forced(at) => !matches!(tip, Tip::Open { target, .. } if target.matches(at))
                || self.pointer.help.forced_suppressed.as_ref().is_some_and(|b| !self.suppressed_target_active(b)),
            OverRef::Focused(at) => !tip_matches(at),
            OverRef::Help(at, pos) => match tip {
                Tip::Waiting { target, at: wait_at, .. } if target.matches(at) => {
                    moved_past_rest(*wait_at, pos)
                }
                _ => !tip_matches(at),
            },
            OverRef::Covered(at) if tip_matches(at) => !matches!(tip, Tip::Suppressed { .. }),
            OverRef::Away if matches!(tip, Tip::Suppressed { .. }) => false,
            OverRef::Away | OverRef::Nothing | OverRef::Covered(_) => tip.target().is_some(),
        }
    }

    /// What the pointer is over for the tooltip (borrowed, zero-alloc), and the node of a help
    /// element it reaches.
    #[doc(hidden)] pub fn help_over_ref(&self) -> (OverRef<'_>, Option<usize>) {
        // A tooltip held open shows first (a Copy button's "Copied").
        // Noted as the frame's help hits were pushed (`HitState::help_held`): no walk, and no
        // lookup at all when nothing is held open, as almost always.
        if let Some(i) = self
            .hit
            .help_held
            .and_then(|id| self.tree.node_index.get(&id).copied())
            .filter(|&i| self.node_help_text(i).is_some())
        {
            return (OverRef::Forced(self.help_target_ref(i, None)), Some(i));
        }
        let (over, under) = self.pointer_help_over_ref();
        // With the pointer on no help element, the one the keyboard focused shows its own.
        if matches!(over, OverRef::Nothing | OverRef::Away)
            && let Some((i, link)) = self.focused_help()
        {
            return (OverRef::Focused(self.help_target_ref(i, link)), Some(i));
        }
        (over, under)
    }

    /// What the pointer is over for the tooltip (borrowed, zero-alloc).
    fn pointer_help_over_ref(&self) -> (OverRef<'_>, Option<usize>) {
        // A menu is up or about to open and has the pointer: the element it came from keeps
        // its tooltip hidden.
        let active = || self.pointer.help.forced_suppressed.as_ref().or_else(|| self.pointer.help.state.target());
        if !self.host.popups.is_empty() {
            return (active().map_or(OverRef::Away, |t| OverRef::Covered(TargetRef::from_target(t))), None);
        }
        if !self.pointer.hovers() {
            return (OverRef::Away, None);
        }
        let Some((x, y)) = self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y)) else {
            return (OverRef::Away, None);
        };
        // While moving layout holds hover, the tooltip keeps its element, and nothing sliding
        // under the pointer starts a wait.
        if self.held_hover().is_some() {
            let kept = active().and_then(|t| Some((self.hover_live(&t.path)?, t.link)));
            return kept.map_or((OverRef::Nothing, None), |(i, k)| (OverRef::Help(self.help_target_ref(i, k), (x, y)), Some(i)));
        }
        let Some((i, link, reaches)) = self.help_under(x, y) else {
            return (OverRef::Nothing, None);
        };
        let at = self.help_target_ref(i, link);
        // A press holds the pointer: a drag across other elements starts no tooltip.
        let keep = self.pointer.help.state.target().is_some_and(|t| t.matches(at))
            || self.pointer.help.forced_suppressed.as_ref().is_some_and(|t| t.matches(at));
        if self.pointer.captured() && !keep {
            return (OverRef::Nothing, None);
        }
        if reaches {
            (OverRef::Help(at, (x, y)), Some(i))
        } else {
            (OverRef::Covered(at), None)
        }
    }

    /// Populates `parts` with the pieces of help element `h`'s rect `r` that nothing interactive
    /// drawn over it (not inside it), from hit `seq` on, covers, reusing `scratch` to ping-pong.
    fn unoccluded(
        &self,
        h: usize,
        r: [f32; 4],
        seq: usize,
        parts: &mut RectScratch,
        scratch: &mut RectScratch,
    ) {
        parts.clear();
        let r = self.hit_screen_rect(self.tree.node(h).id, r);
        if !(r[2] > r[0] && r[3] > r[1]) { return; }
        parts.push(r);
        for &(id, o) in self.hit.hits_since(seq) {
            let o = self.hit_screen_rect(id, o);
            if !(o[2] > o[0] && o[3] > o[1]) || !parts.iter().any(|p| overlaps(*p, o)) { continue; }
            let Some(&t) = self.tree.node_index.get(&id) else { continue };
            if std::iter::successors(Some(t), |&p| self.tree.node(p).parent()).any(|p| p == h) { continue; }
            scratch.clear();
            for &p in parts.iter() {
                subtract_into(p, o, scratch);
            }
            std::mem::swap(parts, scratch);
            if parts.is_empty() { break; }
        }
    }

    /// After `build`'s hits: track the rest, show or hide the tooltip and draw it.
    #[doc(hidden)] pub fn update_help(&mut self) {
        self.pointer.help.instances_start = self.instances.len();
        self.pointer.help.detached.clear();
        self.pointer.help.fade_in_unsettled = false;
        self.pointer.help.regions.clear();
        self.pointer.help.drawn_surfaces = [None, None];
        if self.pointer.native_help(self.commit.defaults.help.is_some()) {
            // Nothing behind a modal, and only where nothing else is drawn over the element.
            // Detach before borrowing `self` so retained capacity survives across frames while a
            // panic leaves `self.pointer.help.regions` cleanly empty.
            let mut regions = std::mem::take(&mut self.pointer.help.regions);
            regions.clear();
            let (mut parts, mut scratch) = (RectScratch::new(), RectScratch::new());
            for &(id, r, seq, link) in self.hit.help_hits() {
                let Some(&i) = self.tree.node_index.get(&id) else { continue };
                let Some(text) = self.help_text(i, link) else { continue };
                if self.subtree_exiting(i) || !self.allowed(i) { continue; }
                let words = crate::el::help_words(text);
                self.unoccluded(i, r, seq, &mut parts, &mut scratch);
                if let Some((&last, rest)) = parts.split_last() {
                    for &p in rest {
                        regions.push((p, (*words).to_owned()));
                    }
                    regions.push((last, words.into_owned()));
                }
            }
            self.pointer.help.regions = regions;
            self.pointer.help.tip = None;
            self.pointer.help.state = Tip::Idle;
            self.pointer.help.forced_suppressed = None;
            self.pointer.help.drawn = None;
            self.pointer.help.leaving = None;
            self.pointer.help.instances_end = self.instances.len();
            return;
        }
        let (over_ref, under) = self.help_over_ref();
        let over = over_ref.into_owned();
        let look = self.help_look();
        let delays = self.help_delays(under, over.target().and_then(|t| t.link), &look);
        let fade_out = look.fade[1] > 0.0 && !self.reduced_motion;
        let stashed = self.pointer.help.forced_suppressed.take().or_else(|| match &self.pointer.help.state {
            Tip::Suppressed { target } if matches!(over, Over::Forced(_)) => Some(target.clone()),
            _ => None,
        });
        let event = match (&over, stashed) {
            (Over::Forced(a), Some(b)) => {
                if b != *a && self.suppressed_target_active(&b) { self.pointer.help.forced_suppressed = Some(b); }
                Event::Frame { over, now: self.clock }
            }
            (Over::Help(t, _) | Over::Covered(t) | Over::Focused(t), Some(b)) if *t == b => Event::Dismiss(Some(b)),
            _ => Event::Frame { over, now: self.clock },
        };
        self.pointer.step_help(event, delays, self.clock, fade_out);
        let prev_tip = self.pointer.help.tip.take();
        let motion = !self.reduced_motion;
        // The closed tooltip fades out first, under the next one.
        if let Some((d, at)) = self.pointer.help.leaving.take() {
            let t = if motion && look.fade[1] > 0.0 { ((self.clock - at) / look.fade[1]) as f32 } else { 1.0 };
            if t < 1.0 {
                let e = rune_motion::Easing::EASE_IN.eval(t);
                let scale = d.scale + (look.fade_scale - d.scale) * e;
                self.draw_tooltip_pose(&d, d.alpha * (1.0 - e), scale);
                self.pointer.help.leaving = Some((d, at));
            }
        }
        let prev_drawn = self.pointer.help.drawn.take();
        if let Tip::Open { target, since } = &self.pointer.help.state {
            let (link, since) = (target.link, *since);
            let node = under.or_else(|| self.hover_live(&target.path));
            let resolved = node.and_then(|i| {
                let raw = self.help_text(i, link)?;
                let mut text = prev_drawn.map(|d| d.text).unwrap_or_default();
                if text != raw {
                    text.clear();
                    text.push_str(raw);
                }
                Some((i, text))
            });
            if let Some((i, text)) = resolved {
                let e = self.drawn_box(i);
                let kind = decode_help(link);
                let anchor = match kind {
                    HelpKind::Text(k) => self.text_help_anchor_box(i, k, e),
                    HelpKind::Icon(k) => self.inline_icon_boxes(i, e).into_iter().filter(|(j, _)| *j == k).map(|(_, r)| r).reduce(union_rect),
                    HelpKind::Link(k) => self.link_boxes_for(i, k, e).into_iter().map(|(_, r)| r).reduce(union_rect),
                    HelpKind::Node => self.help_anchor_box(i),
                };
                let box_rect = anchor.unwrap_or(e);
                if box_rect[2] <= box_rect[0] && box_rect[3] <= box_rect[1] {
                    let path = &self.tree.node(i).path;
                    if self.paint.note_unresolved_anchor(path, "<tooltip>") {
                        eprintln!("rune: tooltip on {path:?} skipped because its anchor rect is empty (never drawn at origin)");
                    }
                } else {
                    let explicit_side = match kind {
                        HelpKind::Node => self.tree.node(i).cold.get().and_then(|c| c.help_side),
                        HelpKind::Text(k) => self.tree.node(i).text_spec().and_then(|t| t.cold.helps.get(k)?.side),
                        HelpKind::Link(_) | HelpKind::Icon(_) => None,
                    };
                    let side = explicit_side
                        .unwrap_or_else(|| if self.tree.node(i).flow() == crate::el::Flow::Rtl { crate::el::mirror_side(look.side) } else { look.side });
                    let t = if motion && look.fade[0] > 0.0 { ((self.clock - since) / look.fade[0]) as f32 } else { 1.0 };
                    let e_in = rune_motion::Easing::EASE_OUT.eval(t.clamp(0.0, 1.0));
                    let icons = if link.is_none() { self.node_help_icons(i, text.len()) } else { Vec::new() };
                    let secure = self.tree.node_is_secure(i);
                    let d = Drawn { text, icons, anchor: box_rect, side, alpha: e_in, scale: look.fade_scale + (1.0 - look.fade_scale) * e_in, secure };
                    let [x, y, w, h] = self.draw_tooltip(&d);
                    self.pointer.help.fade_in_unsettled =
                        motion && (t < 1.0 || (d.scale - 1.0).abs() > 1e-4);
                    let words = crate::el::help_words(&d.text);
                    let tip_text = match prev_tip {
                        Some((mut buf, _)) => {
                            if buf != *words {
                                buf.clear();
                                buf.push_str(&words);
                            }
                            buf
                        }
                        None => words.into_owned(),
                    };
                    self.pointer.help.tip = Some((tip_text, [x, y, w, h]));
                    self.pointer.help.drawn = Some(d);
                }
            }
        }
        if motion
            && let Some(remaining) = self.pointer.tooltip_fade_remaining(self.clock, look.fade)
        {
            self.wake_for_tooltip_fade(self.clock + remaining.min(crate::frame::clock::RESUME_STEP));
        }
        self.pointer.help.instances_end = self.instances.len();
    }
}
