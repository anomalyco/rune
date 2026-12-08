//! `El::on_visible`: telling an element when it comes on screen and when it leaves, as a web
//! page's `IntersectionObserver` does, so a demo plays when the reader reaches it and a loop
//! stops when they scroll past. It reads where each frame drew the element, after scroll
//! viewports, ancestor clips, effective opacity, and a web page's own scroll
//! (`App::web_document`).
use super::*;

/// Whether `rect` (`[x, y, w, h]`) counts as on screen in a window `view` points big: half of
/// what the window could show of it shows (all of it if it fits, or a window's height or width
/// of it if it is taller or wider than the window).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn on_screen(rect: [f32; 4], view: (f32, f32)) -> bool {
    on_screen_clipped(rect, NO_CLIP, view)
}

/// Whether `rect` (`[x, y, w, h]`) counts as on screen in a window `view` points big after
/// intersecting composed ancestor scroll/clip bounds `clip` (`[x0, y0, x1, y1]` in window points).
///
/// Each axis of the 50% threshold caps `rect` at `min(view, clip_extent)` so an element taller or
/// wider than its scroll or clip container still counts as visible when covering at least half of
/// that container, while a container peeking slightly into the window edge keeps its threshold.
pub(crate) fn on_screen_clipped(rect: [f32; 4], clip: [f32; 4], view: (f32, f32)) -> bool {
    let clip_w = clip[2] - clip[0];
    let clip_h = clip[3] - clip[1];
    if !(rect[2] > 0.0 && rect[3] > 0.0 && clip_w > 0.0 && clip_h > 0.0 && view.0 > 0.0 && view.1 > 0.0) {
        return false;
    }
    let bx0 = clip[0].max(0.0);
    let by0 = clip[1].max(0.0);
    let bx1 = clip[2].min(view.0);
    let by1 = clip[3].min(view.1);
    let w = (rect[0] + rect[2]).min(bx1) - rect[0].max(bx0);
    let h = (rect[1] + rect[3]).min(by1) - rect[1].max(by0);
    if !(w > 0.0 && h > 0.0) { return false; }
    let need = 0.5 * rect[2].min(view.0).min(clip_w) * rect[3].min(view.1).min(clip_h);
    w * h >= need
}

impl RuntimeCore {
    /// Queues `on_visible` for elements that came on screen or left it since the last frame.
    /// True when it queued any.
    pub(super) fn report_visible(&mut self) -> bool {
        if !self.tree.has_drawn_layout() && self.commit.visible_fired_empty() { return false; }
        let observers = self.node_lists();
        if observers.on_visible.is_empty() && self.commit.visible_fired_empty() { return false; }
        let (last, mut seen) = self.commit.take_visible_fired();
        let mut queued = false;
        // A page draws a band that starts above the window and ends below it; what's on screen is
        // the window inside the band, not the band.
        let (top, view) = self.page_window();
        let s = self.env.scale;
        for &i in &observers.on_visible {
            let n = &self.tree.nodes[i];
            if self.subtree_exiting(i) { continue; }
            let Some(&drawn) = self.paint.drawn.get(i) else { continue };
            let opacity = self.paint.inh_scratch.get(i).map_or(0.0, |h| h.opacity);
            let on = opacity > 0.0
                && self.tree.effective_layer_opacity(i) > 0.0
                && {
                    let raw = self.screen_clip_of_parent(n.parent);
                    let clip = [raw[0] / s, raw[1] / s - top, raw[2] / s, raw[3] / s - top];
                    on_screen_clipped(
                        [drawn[0], drawn[1] - top, drawn[2], drawn[3]],
                        clip,
                        (self.viewport.0, view),
                    )
                };
            seen.insert(n.id, on);
            if last.get(&n.id).copied().unwrap_or(false) != on {
                let path = n.path.clone();
                self.frame.queue.retain(|a| !matches!(a, Action::Visible(p, _) if *p == path));
                self.frame.queue.push(Action::Visible(path, on));
                queued = true;
            }
        }
        self.commit.set_visible_fired(seen, last);
        queued
    }
}

#[cfg(test)]
#[path = "visible_tests.rs"]
mod tests;
