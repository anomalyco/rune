//! Keyboard paging and scroll-view key routing on [`RuntimeCore`].
use super::*;
use crate::runtime::scroll::snap as scroll_snap;

impl RuntimeCore {
    /// Page Up and Page Down scroll by most of a viewport, and Home and End to the top and
    /// bottom, as an NSScrollView does, when nothing else took the key. The scroll view is the
    /// nearest one around the focused element, else around the pointer, else the first in the
    /// tree, skipping any whose content fits (nothing to scroll): a chat's short composer passes
    /// the keys to the message list beside it. A view that overflows keeps them even at the edge
    /// a key moves toward, where it does nothing, as an NSTextView does; an app that wants
    /// another view paged there routes the key itself with `Tx::scroll_page`.
    pub(in crate::runtime) fn page_scroll(&mut self, app: &dyn AppDriver, ev: &KeyEvent) -> bool {
        use crate::Key::*;
        if ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || ev.mods.logo { return false; }
        // A step's key (`Play::press`) pages only the stage, never the playground around it.
        let staged = app.playground().is_some_and(|p| p.pressing());
        // A focused field in a virtual row that scrolled out has no node: page its list.
        let focused = self.kbd.focus.path().and_then(|path| {
            std::iter::successors(Some(path), |p| p.rsplit_once('/').map(|(head, _)| head))
                .find_map(|p| self.tree.find_path(p, |_| true))
        });
        if let Some(f) = focused
            && self.kbd.focus.is(&self.tree.nodes[f].path)
            && (!staged || self.under(f, crate::runtime::tooling_hooks::is_playground_stage))
            && self.scroller_key(f, ev)
        {
            return true;
        }
        if !matches!(ev.key, PageUp | PageDown | Home | End) { return false; }
        let pageable = |i: usize| self.pageable(i) && (!staged || self.under(i, crate::runtime::tooling_hooks::is_playground_stage));
        let around = |from: usize| std::iter::successors(Some(from), |&i| self.tree.nodes[i].parent()).find(|&i| pageable(i));
        let i = focused.and_then(around)
            .or_else(|| self.pointer.pos.and_then(|(x, y)| self.scroll_at(x, y)).and_then(|id| self.tree.node_index.get(&id).copied()).and_then(around))
            .or_else(|| (0..self.tree.nodes.len()).find(|&i| pageable(i)));
        let Some(i) = i else { return false };
        let directional = matches!(ev.key, PageUp | PageDown);
        if !self.page_to_axis_dyn_mode(i, false, crate::ScrollSource::Direct, directional, &mut |offset, max, page| match ev.key { PageUp => offset - page, PageDown => offset + page, Home => 0.0, _ => max }) { return false; }
        log_event!(self, "page {:?}", ev.key);
        true
    }

    /// Up and Down by a line of 40 points and Space (Shift+Space back) by a page on a focused
    /// vertical scroll view, Left and Right by a line of 40 points (following `Flow` direction)
    /// on a focused horizontal (`scroll_x` / `scroll_xy`) scroll view, and Page Up/Down/Home/End
    /// on x when a focused scroll view overflows only horizontally.
    fn scroller_key(&mut self, i: usize, ev: &KeyEvent) -> bool {
        use crate::Key::*;
        const LINE: f64 = 40.0;
        let can_y = self.pageable_axis(i, false);
        let can_x = self.pageable_axis(i, true);
        if !can_y && !can_x { return false; }
        let space = ev.key == Text(" ".into());
        let page_x = !can_y && can_x && matches!(ev.key, PageUp | PageDown | Home | End);
        if ev.mods.shift && !space && !page_x { return false; }
        let moved = match &ev.key {
            Up if can_y => self.page_to(i, |offset, _, _| offset - LINE),
            Down if can_y => self.page_to(i, |offset, _, _| offset + LINE),
            _ if can_y && space && ev.mods.shift => self.page_to(i, |offset, _, page| offset - page),
            _ if can_y && space => self.page_to(i, |offset, _, page| offset + page),
            Left | Right if can_x => {
                let id = self.tree.nodes[i].id;
                let phys = if ev.key == Left { LINE } else { -LINE };
                let Some(delta) = self.scroll.scrolls.get(&id).map(|st| st.x.toward(phys)) else {
                    return false;
                };
                self.page_to_x(i, true, |offset, _, _| offset + delta)
            }
            PageUp | PageDown | Home | End if page_x => {
                let directional = matches!(ev.key, PageUp | PageDown);
                self.page_to_x(i, directional, |offset, max, page| match ev.key {
                    PageUp => offset - page,
                    PageDown => offset + page,
                    Home => 0.0,
                    _ => max,
                })
            }
            _ => return false,
        };
        if moved { log_event!(self, "scroll {:?}", ev.key); }
        moved
    }

    /// A focused scroll view that presses nothing passes Space on to scroll itself.
    pub(in crate::runtime) fn scrolls_on_space(&self, i: usize) -> bool {
        self.tree.nodes[i].handlers.on_press.is_none() && self.pageable(i)
    }

    /// Whether focused scroll viewport `i` uses arrow `key` to scroll itself rather than
    /// yielding it to enclosing directional focus navigation.
    pub(in crate::runtime) fn scroller_owns_arrow(&self, i: usize, key: &crate::Key) -> bool {
        match key {
            crate::Key::Up | crate::Key::Down => self.pageable_axis(i, false),
            crate::Key::Left | crate::Key::Right => self.pageable_axis(i, true),
            _ => false,
        }
    }

    /// Whether node `i` is a live scroll view whose content overflows it vertically.
    pub(in crate::runtime) fn pageable(&self, i: usize) -> bool {
        self.pageable_axis(i, false)
    }

    /// Whether node `i` is a live scroll view whose content overflows it on `horizontal` (or vertical).
    pub(in crate::runtime) fn pageable_axis(&self, i: usize, horizontal: bool) -> bool {
        self.is_scroll_viewport(i, horizontal)
            && self.scroll.scrolls.get(&self.tree.nodes[i].id).is_some_and(|st| {
                (if horizontal { st.x.max } else { st.max }) > 0.5
            })
    }

    /// Moves scroll view `i` to `to(offset, max, page)`, clamped, a page being 90% of its
    /// height. The hand moved it: any fling or glide stops, and a `stick_bottom` view that
    /// lands on its end follows it again.
    #[inline]
    pub(in crate::runtime) fn page_to(&mut self, i: usize, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        self.page_to_with(i, crate::ScrollSource::Direct, to)
    }

    #[inline]
    pub(in crate::runtime) fn page_to_with(&mut self, i: usize, source: crate::ScrollSource, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        let mut to = Some(to);
        self.page_to_axis_dyn_mode(i, false, source, true, &mut |offset, max, page| to.take().expect("page_to runs once")(offset, max, page))
    }

    #[inline]
    pub(super) fn page_to_x(&mut self, i: usize, directional: bool, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        let mut to = Some(to);
        self.page_to_axis_dyn_mode(i, true, crate::ScrollSource::Direct, directional, &mut |offset, max, page| to.take().expect("page_to_x runs once")(offset, max, page))
    }

    fn page_to_axis_dyn_mode(&mut self, i: usize, horizontal: bool, source: crate::ScrollSource, directional: bool, to: &mut dyn FnMut(f64, f64, f64) -> f64) -> bool {
        self.release_hover_hold();
        self.drop_scroll_holds();
        let id = self.tree.nodes[i].id;
        self.interrupt_scroll_coast(Some((id, horizontal)));
        if horizontal {
            let raw_page = f64::from(self.tree.nodes[i].local.w * 0.9);
            let page = if raw_page.is_finite() && raw_page > 0.0 { raw_page } else { 0.0 };
            let Some((before, max, raw)) = self.scroll.scrolls.get(&id).map(|st| {
                let max = scroll_snap::clamp_max(st.x.max);
                let cur = scroll_snap::clean_intended(st.x.offset, max);
                let target = to(cur, max, page);
                let raw = if target.is_finite() { target.clamp(0.0, max) } else { cur };
                (cur, max, raw)
            }) else { return false };
            let snapped = self.snap_step_target(i, true, before, raw, max, (raw - before).signum(), directional && raw != before);
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
            st.x.offset = snapped;
            st.x.motion = XMotion::Rest;
            st.moved();
            if (st.x.offset - before).abs() > 1e-6 { st.note_source(source); }
            return true;
        }
        let raw_page = f64::from(self.tree.nodes[i].local.h * 0.9);
        let page = if raw_page.is_finite() && raw_page > 0.0 { raw_page } else { 0.0 };
        let stick = self.tree.nodes[i].scroll.is_some_and(|s| s.stick_bottom);
        self.cancel_glide_reveal_for(id);
        let Some((before, max, raw)) = self.scroll.scrolls.get_mut(&id).map(|st| {
            let max = scroll_snap::clamp_max(st.max);
            st.max = max;
            if !st.offset.is_finite() { st.offset = 0.0; }
            if !st.slack.height().is_finite() { st.slack = scroll_bottom::Slack::landed(st.slack.window); }
            st.fold_slack();
            let cur = scroll_snap::clean_intended(st.offset, max);
            let target = to(cur, max, page);
            let raw = if target.is_finite() { target.clamp(0.0, max) } else { cur };
            (cur, max, raw)
        }) else { return false };
        let snapped = self.snap_step_target(i, false, before, raw, max, (raw - before).signum(), directional && raw != before);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
        st.offset = snapped;
        st.moved();
        if (st.offset - before).abs() > 1e-6 { st.note_source(source); }
        st.land(stick);
        true
    }
}
