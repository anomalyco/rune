//! Link builders: pressable byte ranges, link cursor, click, secondary, hover and focus callbacks.

use super::*;

impl El {
    /// Make a byte range of this text pressable (see [`Link`]). Only the range's shaped glyph
    /// boxes take the pointer, which shows a hand over them; the rest of the text stays
    /// transparent to input. Each link is a Tab stop that Enter or Space presses.
    pub fn link(mut self, link: Link) -> Self {
        crate::el::used::mark_selection();
        if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            t.cold.links.push(link);
            if !self.cold.focus.opt_out && !self.cold.focus.disabled {
                self.cold_mut().focus.enabled = true;
            }
        }
        self
    }
    /// Apply a paint-only [`LinkPaint`](crate::text::LinkPaint) to UTF-8 byte `range` while the
    /// pointer hovers its shaped glyphs, without making the range pressable, focusable, a Tab stop,
    /// or an accessibility link node.
    ///
    /// Unlike [`El::on_hover_offset`], the look updates on pointer enter and leave without
    /// rebuilding the view or reshaping text, and the text keeps its normal cursor and lets
    /// primary presses pass through to ancestors. Empty ranges and empty paints are ignored.
    pub fn span_hover(mut self, range: std::ops::Range<usize>, paint: crate::text::LinkPaint) -> Self {
        if range.start >= range.end || paint.is_empty() {
            return self;
        }
        crate::el::used::mark_selection();
        if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            let start = range.start.min(u32::MAX as usize) as u32;
            let end = range.end.min(u32::MAX as usize) as u32;
            if start < end {
                t.cold.span_hovers.push((start, end, paint));
            }
        }
        self
    }
    /// Appends multiple paint-only hover ranges; see [`El::span_hover`].
    #[inline]
    pub fn span_hovers(
        self,
        ranges: impl IntoIterator<Item = (std::ops::Range<usize>, crate::text::LinkPaint)>,
    ) -> Self {
        let mut iter = ranges.into_iter();
        self.span_hovers_inner(&mut iter)
    }

    fn span_hovers_inner(
        mut self,
        ranges: &mut dyn Iterator<Item = (std::ops::Range<usize>, crate::text::LinkPaint)>,
    ) -> Self {
        let Some(t) = &mut self.text else { return self };
        let mut marked = false;
        for (range, paint) in ranges {
            if range.start >= range.end || paint.is_empty() {
                continue;
            }
            let start = range.start.min(u32::MAX as usize) as u32;
            let end = range.end.min(u32::MAX as usize) as u32;
            if start >= end {
                continue;
            }
            if !marked {
                crate::el::used::mark_selection();
                crate::el::TextSpec::ensure_unsealed_isolates(t);
                marked = true;
            }
            t.cold.span_hovers.push((start, end, paint));
        }
        self
    }
    /// The pointer's shape over this text's links while the text is [`El::selectable`] (or sets no
    /// cursor of its own): the hand unless this names another, such as [`Cursor::Default`] for a
    /// link that reads as plain text. Selectable text keeps the I-beam for itself, so
    /// [`El::cursor`] can't say this. Text that isn't selectable and sets a cursor shows that over
    /// its links, and a text field's links keep the hand.
    pub fn link_cursor(mut self, cursor: Cursor) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.link_cursor = Some(cursor);
        }
        self
    }
    /// Called with a [`Link`]'s id when it is clicked, or pressed with Enter or Space while
    /// focused. Read [`Tx::link_rect`] inside the handler for the activated link's first drawn
    /// line box `[left, top, width, height]` in window points (for anchoring a popover or preview
    /// card beside the link on both pointer and keyboard activation). A middle click on a link
    /// calls it too, as a browser opens a link in a new tab: [`Tx::button`] is then
    /// [`PointerButton::Middle`](crate::PointerButton::Middle), for a handler whose link only
    /// opens in place to ignore.
    pub fn on_link<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link = Some(LinkFn(Rc::new(move |s, id, tx| f(downcast::<S>(s), id, tx))));
        }
        self
    }
    /// Called with a [`Link`]'s id and the point (window points) when a secondary press
    /// (right-click, macOS control-click) lands on its glyphs: a menu for that link. It takes
    /// the press, so ancestors' [`El::on_secondary_press`] and the text's Copy menu don't see
    /// it; elsewhere in the text they still do.
    pub fn on_link_secondary<S: 'static>(mut self, f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_secondary = Some(LinkSecondaryFn(Rc::new(move |s, id, p, tx| f(downcast::<S>(s), id, p, tx))));
        }
        self
    }
    /// Called when the pointer enters, switches between, or leaves this text's [`Link`] spans:
    /// `(Some(id), Some([left, top, width, height]))` in window points for the hovered link's
    /// hit line box on enter or switch, and `(None, None)` when hover ends (pointer leaves the
    /// link or window, link scrolls away under a stationary pointer, an overlying hit cover
    /// occludes it, or the text unmounts, rebuilds, or becomes disabled/inert).
    ///
    /// Moving within the same link does not re-fire. Read [`Tx::pressing`] inside the handler
    /// to tell whether a mouse button is held down (for example while drag-selecting text).
    /// Disabled links and touch gestures never report hover. Windows without an `on_link_hover`
    /// handler pay no pointer-move work.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Link, Runtime, col, text};
    /// # #[derive(Default)] struct S { hovered: Option<(String, [f32; 4])> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text("Open the docs")
    ///         .link(Link::new(9..13, "https://example.com/docs"))
    ///         .on_link_hover(|s: &mut S, url, rect, _| {
    ///             s.hovered = url.zip(rect).map(|(u, r)| (u.to_owned(), r));
    ///         }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("https://example.com/docs").unwrap();
    /// # rt.pointer_move(x, y);
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.hovered.as_ref().map(|(u, _)| u.as_str()), Some("https://example.com/docs"));
    /// # rt.pointer_leave();
    /// # rt.frame(0.0);
    /// # assert!(rt.state.hovered.is_none());
    /// ```
    pub fn on_link_hover<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_hover = Some(LinkHoverFn(Rc::new(move |s, id, rect, tx| {
                f(downcast::<S>(s), id, rect, tx)
            })));
        }
        self
    }
    /// Called when keyboard or programmatic focus enters, switches between, or leaves this text's
    /// [`Link`] spans: `(Some(id), Some([left, top, width, height]))` in window points for the
    /// focused link's first drawn line box on enter or switch (or `(Some(id), None)` when the
    /// link has no drawn line box), and `(None, None)` when focus leaves this text's links (Tab
    /// or Shift+Tab leaves the text, focus moves elsewhere or blurs, or the text or link
    /// unmounts, rebuilds, or becomes disabled/inert).
    ///
    /// Fires once per transition: moving from one link to another inside the same text calls the
    /// handler directly with the new link without an intervening `(None, None)`. Switching between
    /// links in two different text elements leaves the first before entering the second. Read
    /// [`Tx::focus_visible`] inside the handler to tell whether keyboard focus visuals show.
    /// Texts without `on_link_focus` pay no extra work.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Key, KeyEvent, Link, Mods, Runtime, col, text};
    /// # #[derive(Default)] struct S { focused: Option<(String, [f32; 4])> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text("Open the docs")
    ///         .link(Link::new(9..13, "https://example.com/docs"))
    ///         .on_link_focus(|s: &mut S, url, rect, _| {
    ///             s.focused = url.zip(rect).map(|(u, r)| (u.to_owned(), r));
    ///         }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.focused.as_ref().map(|(u, _)| u.as_str()), Some("https://example.com/docs"));
    /// # rt.update(|_, tx| tx.blur());
    /// # rt.frame(0.0);
    /// # assert!(rt.state.focused.is_none());
    /// ```
    pub fn on_link_focus<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_focus = Some(LinkFocusFn(Rc::new(move |s, id, rect, tx| {
                f(downcast::<S>(s), id, rect, tx)
            })));
        }
        self
    }
    /// Called when the pointer moves onto a different authored UTF-8 source byte offset in this
    /// text or text field (`Some(byte)`), or with `None` when the pointer moves over blank space,
    /// newlines, an elision ellipsis, or leaves the text (including scroll-under-pointer,
    /// occlusion, disabled/inert, touch, pointer drag, or unmount).
    ///
    /// Fires only on transitions: moving inside the same glyph or across empty space neither
    /// invokes the handler nor schedules a redraw. Secure texts and active IME preedits never
    /// report byte offsets. Windows without an `on_hover_offset` handler pay no pointer-move work.
    pub fn on_hover_offset<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<usize>, &mut Tx) + 'static,
    ) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_hover_offset = Some(HoverOffsetFn(Rc::new(move |s, offset, tx| {
                f(downcast::<S>(s), offset, tx)
            })));
        }
        self
    }
    /// Whether right-clicking (or pressing the context-menu key on) an inline [`Link`] span with
    /// a real address opens Rune's default Open Link / Copy Link context menu (`true` by default).
    ///
    /// The default menu appears only for non-redacted `role("link")` spans that carry an explicit
    /// [`Link::href`] or an `id` passing `open_url::check` (`http:`, `https:`, `mailto:`), and
    /// yields to [`El::on_link_secondary`](crate::El::on_link_secondary) and any element or
    /// ancestor [`El::on_secondary_press`](crate::El::on_secondary_press). Pass `false` to opt out
    /// while keeping plain selectable-text Copy.
    ///
    /// ```
    /// use rune::{Link, text};
    ///
    /// let _plain = text("See https://example.com")
    ///     .link(Link::new(4..23, "https://example.com"))
    ///     .link_menu(false);
    /// ```
    pub fn link_menu(mut self, on: bool) -> Self {
        if on {
            crate::el::used::mark_selection();
        }
        if let Some(t) = &mut self.text {
            t.flags.set(crate::el::text_spec::TextFlags::NO_LINK_MENU, !on);
        }
        self
    }
}
