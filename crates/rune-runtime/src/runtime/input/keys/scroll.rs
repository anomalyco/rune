//! Keyboard paging and scroll-view key routing on [`RuntimeCore`].
use super::*;
use crate::runtime::scroll::snap as scroll_snap;

impl RuntimeCore {
    /// Default keyboard scrolling and `Tx::scroll_page` configuration for this runtime.
    #[inline]
    #[doc(hidden)] pub fn key_scroll(&self) -> crate::KeyScroll {
        self.scroll.key_scroll
    }

    /// Sets the default keyboard scrolling and `Tx::scroll_page` configuration for this runtime.
    #[inline]
    #[doc(hidden)] pub fn set_key_scroll(&mut self, spec: crate::KeyScroll) {
        self.scroll.key_scroll = spec;
    }

    #[inline]
    fn key_scroll_for(&self, i: usize) -> crate::KeyScroll {
        self.tree
            .node(i)
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.key_scroll)
            .unwrap_or(self.scroll.key_scroll)
    }

    /// Page Up and Page Down scroll by most of a viewport, and Home and End to the top and
    /// bottom, as an NSScrollView does, when nothing else took the key. The scroll view is the
    /// nearest one around the focused element, else around the pointer, else the first in the
    /// tree, skipping any whose content fits (nothing to scroll): a chat's short composer passes
    /// the keys to the message list beside it. A view that overflows keeps them even at the edge
    /// a key moves toward, where it does nothing, as an NSTextView does; an app that wants
    /// another view paged there routes the key itself with `Tx::scroll_page`.
    #[doc(hidden)] pub fn page_scroll(&mut self, app: &dyn AppDriver, ev: &KeyEvent) -> bool {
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
            && self.kbd.focus.is(&self.tree.node(f).path)
            && (!staged || self.under(f, crate::runtime::tooling_hooks::is_playground_stage))
            && self.scroller_key(f, ev)
        {
            return true;
        }
        if !matches!(ev.key, PageUp | PageDown | Home | End) { return false; }
        let pageable = |i: usize| self.pageable(i) && (!staged || self.under(i, crate::runtime::tooling_hooks::is_playground_stage));
        let around = |from: usize| std::iter::successors(Some(from), |&i| self.tree.node(i).parent()).find(|&i| pageable(i));
        let i = focused.and_then(around)
            .or_else(|| self.pointer.pos.and_then(|(x, y)| self.scroll_at(x, y)).and_then(|id| self.tree.slot_of_id(id)).and_then(around))
            .or_else(|| self.tree.walk_present().find(|&i| pageable(i)));
        let Some(i) = i else { return false };
        let directional = matches!(ev.key, PageUp | PageDown);
        if !self.page_to_axis_dyn_mode(i, false, crate::ScrollSource::Direct, directional, false, &mut |offset, max, page| match ev.key { PageUp => offset - page, PageDown => offset + page, Home => 0.0, _ => max }) { return false; }
        log_event!(self, "page {:?}", ev.key);
        true
    }

    /// Up and Down by a line of 40 points and Space (Shift+Space back) by a page on a focused
    /// vertical scroll view, Left and Right by a line of 40 points (following `Flow` direction)
    /// on a focused horizontal (`scroll_x` / `scroll_xy`) scroll view, and Page Up/Down/Home/End
    /// on x when a focused scroll view overflows only horizontally.
    fn scroller_key(&mut self, i: usize, ev: &KeyEvent) -> bool {
        use crate::Key::*;
        let can_y = self.pageable_axis(i, false);
        let can_x = self.pageable_axis(i, true);
        if !can_y && !can_x { return false; }
        let line = self.key_scroll_for(i).line_points();
        let space = ev.key == Text(" ".into());
        let page_x = !can_y && can_x && matches!(ev.key, PageUp | PageDown | Home | End);
        if ev.mods.shift && !space && !page_x { return false; }
        let moved = match &ev.key {
            Up if can_y => self.page_to(i, |offset, _, _| offset - line),
            Down if can_y => self.page_to(i, |offset, _, _| offset + line),
            _ if can_y && space && ev.mods.shift => self.page_to(i, |offset, _, page| offset - page),
            _ if can_y && space => self.page_to(i, |offset, _, page| offset + page),
            Left | Right if can_x => {
                let id = self.tree.node(i).id;
                let phys = if ev.key == Left { line } else { -line };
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
    #[doc(hidden)] pub fn scrolls_on_space(&self, i: usize) -> bool {
        self.tree.node(i).handlers.on_press.is_none() && self.pageable(i)
    }

    /// Whether focused scroll viewport `i` uses arrow `key` to scroll itself rather than
    /// yielding it to enclosing directional focus navigation.
    #[doc(hidden)] pub fn scroller_owns_arrow(&self, i: usize, key: &crate::Key) -> bool {
        match key {
            crate::Key::Up | crate::Key::Down => self.pageable_axis(i, false),
            crate::Key::Left | crate::Key::Right => self.pageable_axis(i, true),
            _ => false,
        }
    }

    /// Whether node `i` is a live scroll view whose content overflows it vertically.
    #[doc(hidden)] pub fn pageable(&self, i: usize) -> bool {
        self.pageable_axis(i, false)
    }

    /// Whether node `i` is a live scroll view whose content overflows it on `horizontal` (or vertical).
    #[doc(hidden)] pub fn pageable_axis(&self, i: usize, horizontal: bool) -> bool {
        self.is_scroll_viewport(i, horizontal)
            && self.scroll.scrolls.get(&self.tree.node(i).id).is_some_and(|st| {
                (if horizontal { st.x.max } else { st.max }) > 0.5
            })
    }

    /// Moves scroll view `i` to `to(offset, max, page)`, clamped, a page being 90% of its
    /// height. The hand moved it: any fling or glide stops, and a `stick_bottom` view that
    /// lands on its end follows it again.
    #[inline]
    #[doc(hidden)] pub fn page_to(&mut self, i: usize, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        self.page_to_with(i, crate::ScrollSource::Direct, to)
    }

    #[inline]
    #[doc(hidden)] pub fn page_to_with(&mut self, i: usize, source: crate::ScrollSource, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        self.page_to_with_instant(i, source, false, to)
    }

    #[inline]
    #[doc(hidden)] pub fn page_to_with_instant(&mut self, i: usize, source: crate::ScrollSource, instant: bool, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        let mut to = Some(to);
        self.page_to_axis_dyn_mode(i, false, source, true, instant, &mut |offset, max, page| to.take().expect("page_to runs once")(offset, max, page))
    }

    #[inline]
    #[doc(hidden)] pub fn page_to_x(&mut self, i: usize, directional: bool, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        let mut to = Some(to);
        self.page_to_axis_dyn_mode(i, true, crate::ScrollSource::Direct, directional, false, &mut |offset, max, page| to.take().expect("page_to_x runs once")(offset, max, page))
    }

    fn page_to_axis_dyn_mode(&mut self, i: usize, horizontal: bool, source: crate::ScrollSource, directional: bool, instant: bool, to: &mut dyn FnMut(f64, f64, f64) -> f64) -> bool {
        self.release_hover_hold();
        self.drop_scroll_holds();
        let id = self.tree.node(i).id;
        let cfg = self.key_scroll_for(i);
        let glide = cfg
            .glide_curve()
            .and_then(scroll_offset::sanitize_glide_curve)
            .filter(|_| !instant && !self.reduced_motion && !self.settled);
        let direct = source == crate::ScrollSource::Direct;
        self.interrupt_scroll_coast(Some((id, horizontal)));
        if horizontal {
            let view_w = self.node_w(self.tree.node(i));
            let page = cfg.page_points(view_w);
            let Some((cur, base, max, raw)) = self.scroll.scrolls.get(&id).map(|st| {
                let max = scroll_snap::clamp_max(st.x.max);
                let cur = scroll_snap::clean_intended(st.x.offset, max);
                let base = if glide.is_some() {
                    match st.x.motion {
                        XMotion::Glide { aim, .. } => scroll_offset::clamp_axis_offset(aim, max),
                        _ => cur,
                    }
                } else {
                    cur
                };
                let target = to(base, max, page);
                let raw = if target.is_finite() { target.clamp(0.0, max) } else { base };
                (cur, base, max, raw)
            }) else { return false };
            let snapped = self.snap_step_target(i, true, base, raw, max, (raw - base).signum(), directional && raw != base);
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
            if let Some(curve) = glide && (snapped - cur).abs() > 0.5 {
                let prev_v = match st.x.motion {
                    XMotion::Glide { v, .. } => v,
                    XMotion::Wheel(c) => c.velocity() as f32,
                    _ => 0.0,
                };
                let vw = f64::from(view_w);
                if vw.is_finite() && vw > 0.0 {
                    let reach = scroll_bottom::GLIDE_REACH * vw;
                    let before = st.x.offset;
                    st.x.offset = st.x.offset.clamp(snapped - reach, snapped + reach);
                    if (st.x.offset - before).abs() > 1e-6 { st.note_source(source); }
                }
                scroll_offset::start_glide_x(st, curve, snapped, snapped, prev_v, direct);
                st.moved();
            } else {
                st.x.offset = snapped;
                st.x.motion = XMotion::Rest;
                st.tween[0] = None;
                st.moved();
                if (st.x.offset - cur).abs() > 1e-6 { st.note_source(source); }
            }
            return true;
        }
        let view_h = self.node_h(self.tree.node(i));
        let page = cfg.page_points(view_h);
        let stick = self.tree.node(i).scroll.is_some_and(|s| s.stick_bottom);
        self.cancel_glide_reveal_for(id);
        let Some((cur, base, max, raw)) = self.scroll.scrolls.get_mut(&id).map(|st| {
            let max = scroll_snap::clamp_max(st.max);
            st.max = max;
            if !st.offset.is_finite() { st.offset = 0.0; }
            if !st.slack.height().is_finite() { st.slack = scroll_bottom::Slack::landed(st.slack.window); }
            st.fold_slack();
            let cur = scroll_snap::clean_intended(st.offset, max);
            let base = if glide.is_some() {
                match st.mode {
                    ScrollMode::Glide { to, .. } => scroll_offset::clamp_axis_offset(to.offset().unwrap_or(max), max),
                    _ => cur,
                }
            } else {
                cur
            };
            let target = to(base, max, page);
            let raw = if target.is_finite() { target.clamp(0.0, max) } else { base };
            (cur, base, max, raw)
        }) else { return false };
        let snapped = self.snap_step_target(i, false, base, raw, max, (raw - base).signum(), directional && raw != base);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
        if let Some(curve) = glide && (snapped - cur).abs() > 0.5 {
            if snapped < st.max - 1e-6 { st.drop_slack_away_from_end(snapped); }
            let prev_v = st.glide().or_else(|| st.mode.wheel().map(|c| c.velocity() as f32)).unwrap_or(0.0);
            let vh = f64::from(view_h);
            if vh.is_finite() && vh > 0.0 {
                let reach = scroll_bottom::GLIDE_REACH * vh;
                let before = st.offset;
                st.offset = st.offset.clamp(snapped - reach, snapped + reach);
                if (st.offset - before).abs() > 1e-6 { st.note_source(source); }
            }
            scroll_offset::start_glide_y(st, curve, GlideTo::Offset(snapped), snapped, prev_v, direct);
            st.moved();
        } else {
            st.offset = snapped;
            st.moved();
            if (st.offset - cur).abs() > 1e-6 { st.note_source(source); }
            st.land(stick);
        }
        true
    }
}
