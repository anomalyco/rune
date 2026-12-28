//! `El::pill` and `El::pills`: rounded chips around byte ranges of static text, drawn and
//! wrapped like a [`text_input`](crate::text_input)'s [`Mark::Pill`](crate::Mark::Pill) chips.
use std::ops::Range;
use std::rc::Rc;

use crate::Color;
use crate::el::{El, PillStyle, SharedSpans};
use crate::text::{BareIcon, PillChip, Replace, Span};

impl El {
    /// Draws bytes `range` of a [`text`](crate::text()) or [`rich`](crate::rich) element as a
    /// pill: a rounded chip in `style`'s colour (default: the rich style's link colour at 20%,
    /// or [`El::pill_colors`]) with its label in `style`'s text colour and its icon before it,
    /// the way a field draws a [`Mark::Pill`](crate::Mark::Pill). The label never splits across
    /// lines, and the chip's padding takes room in the line, so the text around it moves aside.
    /// Selection and copy treat the label as text. Ranges are authored UTF-8 bytes on char
    /// boundaries; empty, out-of-range or overlapping ones are skipped. On a field this does
    /// nothing: style its pills with [`El::pill_style`].
    ///
    /// ```
    /// # use rune::{Color, PillStyle, text};
    /// # let (chip, ink) = (Color::WHITE, Color::BLACK);
    /// # let _ =
    /// text("ask @reviewer to look").pill(4..13, PillStyle::new().bg(chip).fg(ink))
    /// # ;
    /// ```
    pub fn pill(self, range: Range<usize>, style: PillStyle) -> Self {
        self.pills([(range, style)])
    }

    /// [`El::pill`] for several ranges.
    #[inline]
    pub fn pills(self, pills: impl IntoIterator<Item = (Range<usize>, PillStyle)>) -> Self {
        let mut iter = pills.into_iter();
        self.pills_inner(&mut iter)
    }

    fn pills_inner(mut self, pills: &mut dyn Iterator<Item = (Range<usize>, PillStyle)>) -> Self {
        let Some(t) = self.static_text_mut() else { return self };
        let mut added_fg = false;
        for (r, st) in pills {
            let ok = r.start < r.end && t.content.is_char_boundary(r.start) && t.content.is_char_boundary(r.end) && r.end <= t.content.len();
            if !ok {
                continue;
            }
            let (start, end) = (r.start as u32, r.end as u32);
            let Some(at) = disjoint_insert_at(&t.cold.pills, start, end, |p| (p.start, p.end)) else {
                continue;
            };
            if st.icon.is_some() {
                crate::el::used::mark_icon();
            }
            added_fg |= st.fg.is_some();
            insert_at(&mut t.cold.pills, at, PillChip {
                start,
                end,
                icon: st.icon,
                icon_anim_rate: st.icon_anim_rate,
                icon_playback: st.icon_playback,
                image: None,
                bg: st.bg,
                fg: st.fg,
                ring: st.ring,
                radius: st.radius,
                pad_x: st.pad_x,
                margin_x: st.margin_x,
                bare: None,
            });
        }
        sync_pill_colors(t, added_fg);
        self
    }

    /// [`El::pill`] with a leading full-colour [`Pixels`](crate::Pixels) image (such as a
    /// service logo or avatar) drawn in the leading icon's slot and room, scaled to fit without
    /// tinting. Takes precedence over `style.icon(..)`. On a field this does nothing: attach
    /// [`El::pill_image`] instead.
    ///
    /// ```
    /// # use rune::{Color, PillStyle, Pixels, text};
    /// # let chip = Color::WHITE;
    /// # let border = Color::WHITE;
    /// # let gmail_logo = Pixels::new();
    /// # let _ =
    /// text("open @Gmail now").pill_with_image(
    ///     5..11,
    ///     PillStyle::new().bg(chip).ring(border, 1.0).radius(999.0),
    ///     gmail_logo,
    /// )
    /// # ;
    /// ```
    pub fn pill_with_image(mut self, range: Range<usize>, style: PillStyle, image: crate::Pixels) -> Self {
        rune_core::render_used::mark_block_image(); let Some(t) = self.static_text_mut() else { return self };
        let ok = range.start < range.end
            && t.content.is_char_boundary(range.start)
            && t.content.is_char_boundary(range.end)
            && range.end <= t.content.len();
        if !ok {
            return self;
        }
        let (start, end) = (range.start as u32, range.end as u32);
        let Some(at) = disjoint_insert_at(&t.cold.pills, start, end, |p| (p.start, p.end)) else {
            return self;
        };
        insert_at(&mut t.cold.pills, at, PillChip {
            start,
            end,
            icon: None,
            icon_anim_rate: None,
            icon_playback: None,
            image: Some(image),
            bg: style.bg,
            fg: style.fg,
            ring: style.ring,
            radius: style.radius,
            pad_x: style.pad_x,
            margin_x: style.margin_x,
            bare: None,
        });
        sync_pill_colors(t, style.fg.is_some());
        self
    }
}

impl El {
    /// Sets `icon` inline in a [`text`](crate::text()) or [`rich`](crate::rich) element, before
    /// byte `at` (a char boundary), in room of its own that moves the text after it aside. It
    /// stays on the line of the word that follows it, as an icon before a link does on a web
    /// page, and sits centred on that word's letters. Its glyph takes `icon`'s colour or the
    /// element's; an image (a site's favicon) draws as it is. Selection and copy skip it. With no
    /// word after `at`, or over a pill, it draws nothing. It is decoration unless it has a name
    /// ([`InlineIcon::label`]) or a tooltip ([`InlineIcon::help`]).
    ///
    /// ```
    /// # use rune::{Icon, InlineIcon, Span, rich};
    /// # const GLOBE: Icon = Icon { name: "globe", view: 16.0, body: "" };
    /// # let spans: Vec<Span> = Vec::new();
    /// # let _ =
    /// rich("see the docs", spans).inline_icon(8, InlineIcon::glyph(&GLOBE).size(14.0).gap(4.0))
    /// # ;
    /// ```
    pub fn inline_icon(mut self, at: usize, icon: InlineIcon) -> Self {
        let Some(t) = self.static_text_mut() else { return self };
        if at >= t.content.len() || !t.content.is_char_boundary(at) {
            return self;
        }
        let word = t.content[at..].find(char::is_whitespace).unwrap_or(t.content.len() - at);
        if word == 0 {
            return self;
        }
        let (start, word_end) = (at as u32, (at + word) as u32);
        let Some((at, end, trim_prev)) = inline_icon_slot(&t.cold.pills, start, word_end) else {
            return self;
        };
        let InlineIcon { icon, anim_rate, playback, image, size, gap, radius, color, label, help } = icon;
        if icon.is_some() {
            crate::el::used::mark_icon();
        }
        let bare = Some(Box::new(BareIcon { size, gap, radius, image, replace: None, label, help }));
        insert_inline_icon(&mut t.cold.pills, at, trim_prev, PillChip { start, end, icon, icon_anim_rate: anim_rate, icon_playback: playback, image: None, bg: None, fg: color, ring: None, radius: None, pad_x: None, margin_x: None, bare });
        self
    }

    /// Draws `image` in place of bytes `range` of a [`text`](crate::text()) or
    /// [`rich`](crate::rich) element, standing on the baseline as a glyph does (rendered math
    /// in a sentence). The bytes take no room and draw nothing, but selection, copy and search
    /// still see them. A line grows to fit a taller or deeper image, and one too wide for the
    /// rest of a line moves whole to the next. Ranges are UTF-8 bytes on char boundaries with
    /// no newline; empty, out-of-range or overlapping ones are skipped. On a field this does
    /// nothing: attach [`El::pill_inline_image`] instead.
    ///
    /// ```
    /// # use rune::{InlineImage, Pixels, text};
    /// # let pixels = Pixels::new();
    /// # let _ =
    /// text("so $e^x$ grows").inline_image(3..8, InlineImage::new(pixels, 14.0, 9.0, 0.5))
    /// # ;
    /// ```
    pub fn inline_image(mut self, range: Range<usize>, image: InlineImage) -> Self {
        rune_core::render_used::mark_block_image(); let Some(t) = self.static_text_mut() else { return self };
        let c = &t.content;
        let ok = range.start < range.end
            && range.end <= c.len()
            && c.is_char_boundary(range.start)
            && c.is_char_boundary(range.end)
            && !c.as_bytes()[range.clone()].contains(&b'\n');
        if !ok {
            return self;
        }
        let (start, end) = (range.start as u32, range.end as u32);
        let Some(at) = disjoint_insert_at(&t.cold.pills, start, end, |p| (p.start, p.end)) else {
            return self;
        };
        let bare = Some(Box::new(image.into_bare()));
        insert_at(&mut t.cold.pills, at, PillChip { start, end, icon: None, icon_anim_rate: None, icon_playback: None, image: None, bg: None, fg: None, ring: None, radius: None, pad_x: None, margin_x: None, bare });
        t.clear_shape();
        self
    }

    /// Draws an [`InlineImage`] in place of a [`Mark::Pill`](crate::Mark::Pill)'s
    /// label inside a [`text_input`](crate::text_input), by the pill's id (`None`: draw the pill
    /// as a regular chip).
    ///
    /// Like [`El::inline_image`] on static text, the image stands on the baseline at its own
    /// width, ascent and descent, growing the line when taller and moving whole to the next line
    /// when too wide. The pill stays atomic (the caret steps over it and delete removes it whole),
    /// and its label stays in the field's text for copy, paste and accessibility. When `Some`,
    /// this replaces the pill's chip, label, [`El::pill_style`], [`El::pill_image`] and
    /// [`El::pill_icon`].
    ///
    /// ```
    /// # use std::collections::HashMap;
    /// # use rune::{InlineImage, Pixels, TextEdit, TextStyle, text_input};
    /// # struct App { draft: TextEdit, emoji: HashMap<String, Pixels> }
    /// # let s = App { draft: TextEdit::default(), emoji: HashMap::new() };
    /// # let body = TextStyle::new(14.0, 400.0);
    /// # let _ =
    /// text_input(&s.draft, body).pill_inline_image({
    ///     let emoji = s.emoji.clone();
    ///     move |id| emoji.get(id).cloned().map(|px| InlineImage::new(px, 18.0, 14.0, 4.0))
    /// })
    /// # ;
    /// ```
    pub fn pill_inline_image(mut self, image: impl Fn(&str) -> Option<InlineImage> + 'static) -> Self {
        rune_core::render_used::mark_block_image(); if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.pill_inline_image = Some(Rc::new(image));
            self.sync_input_pills();
            self.sync_input_rich();
        }
        self
    }

    /// Reserves an atomic in-flow [`InlineBox`](crate::InlineBox) before UTF-8 byte offset `at`
    /// of a [`text`](crate::text()) or [`rich`](crate::rich) element and lays `child` out inside
    /// that room, like a CSS `display: inline-block` element.
    ///
    /// `child` is sized to `slot`'s width and height, moves and wraps whole with the text line,
    /// grows line height when taller than the line, and receives its own painting, hit testing,
    /// keyboard focus, and accessibility node. Selection and copy over the surrounding text skip
    /// the box. When `truncate` or `max_lines` cuts the text before `at`, the elided child is
    /// hidden from painting, hit testing, focus, and accessibility.
    ///
    /// `at` may equal `text.len()` (for a trailing badge or arrow, or an empty string). When
    /// combined with [`El::live_text`], each live update keeps the box in flow and repositions
    /// `child` inside the element's fixed box without rebuilding the view: a box authored at
    /// `at == placeholder.len()` on a non-empty placeholder stays anchored at the end as the live
    /// string grows or shrinks, while any earlier offset stays at byte `at` clamped down to the
    /// nearest UTF-8 char boundary in the new string. On a [`text_input`](crate::text_input), a
    /// non-text element, or an out-of-range / non-char-boundary `at`, this is a no-op.
    ///
    /// ```
    /// # use rune::{Color, InlineAlign, InlineBox, el, text};
    /// # let chip_bg = Color::WHITE.alpha(0.12);
    /// let slot = InlineBox::new(72.0, 18.0).align(InlineAlign::TextCenter);
    /// let badge = el().fill(chip_bg).radius(4.0).child(text("config.toml"));
    /// let _line = text("Open  and edit it.").wrap().inline(5, slot, badge);
    /// ```
    pub fn inline(mut self, at: usize, slot: crate::text::InlineBox, child: El) -> Self {
        if self.cold.input.is_some() {
            return self;
        }
        let memo_len = self.memo_children().map_or(0, |m| m.children.len());
        let has_memo = self.cold.has_memo();
        let Some(t) = self.text.as_mut() else { return self };
        crate::el::TextSpec::ensure_unsealed_isolates(t);
        if at > t.content.len() || !t.content.is_char_boundary(at) {
            return self;
        }
        let anchor = crate::el::InlineAnchor {
            at: at as u32,
            trailing: at == t.content.len() && !t.content.is_empty(),
        };
        let child = child.w(slot.width()).h(slot.height());
        let at32 = at as u32;
        self.flags.propagate_from(child.flags);
        if !has_memo && self.children.len() == t.cold.inline_boxes.len() {
            let pos = t.cold.inline_boxes.partition_point(|b| b.at <= at32);
            self.children.insert(pos, child);
            for b in &mut t.cold.inline_boxes[pos..] {
                b.child += 1;
            }
            t.cold.inline_boxes.insert(pos, crate::text::InlineBoxRun { at: at32, slot, child: pos as u32 });
            t.cold.inline_anchors.insert(pos, anchor);
        } else {
            self.flags.set(crate::el::ElFlags::MEMO_EXTENDED, has_memo);
            let ord = memo_len + self.children.len();
            self.children.push(child);
            t.cold.inline_boxes.push(crate::text::InlineBoxRun { at: at32, slot, child: ord as u32 });
            t.cold.inline_anchors.push(anchor);
        }
        t.clear_shape();
        self
    }

    /// Places `child` (such as a chat timestamp or read receipt) at the trailing edge of this
    /// text element's last line when it fits alongside the line's text with at least `gap` points
    /// between them, or on a new line directly below the text aligned to the trailing edge when it
    /// does not fit or when the last line is right-to-left.
    ///
    /// Measured and placed in the single layout pass with zero extra text shaping, so the element's
    /// height is exact on frame 1 (growing only when `child` is taller than the last line or moves
    /// to its own line below). `child` keeps full painting, hit testing, keyboard focus, and
    /// accessibility; selection and copy over the paragraph do not include it. Calling this again
    /// replaces the previous trailing element. On a [`text_input`](crate::text_input) or non-text
    /// element, this is a no-op.
    ///
    /// ```
    /// # use rune::{TextStyle, text};
    /// let meta = TextStyle::new(11.0, 400.0).lh(14.0);
    /// let _msg = text("See you at noon!")
    ///     .w(240.0)
    ///     .wrap()
    ///     .trailing_on_last_line(8.0, text("12:34").font(meta));
    /// ```
    pub fn trailing_on_last_line(mut self, gap: f32, child: El) -> Self {
        if self.cold.input.is_some() {
            return self;
        }
        let memo_len = self.memo_children().map_or(0, |m| m.children.len());
        let has_memo = self.cold.has_memo();
        let Some(t) = self.text.as_mut() else { return self };
        let gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };
        if let Some(prev) = t.cold.trailing_last_line
            && !has_memo
            && (prev.child as usize) < self.children.len()
        {
            self.children[prev.child as usize] = child;
            t.cold.trailing_last_line = Some(crate::el::TrailingLastLine { gap, child: prev.child });
            self.recompute_propagated_flags();
        } else {
            self.flags.propagate_from(child.flags);
            self.flags.set(crate::el::ElFlags::MEMO_EXTENDED, has_memo);
            let ord = memo_len + self.children.len();
            self.children.push(child);
            t.cold.trailing_last_line = Some(crate::el::TrailingLastLine { gap, child: ord as u32 });
        }
        self
    }

    /// Reserves a full-width vertical gap of `height` logical points immediately below the visual
    /// line holding UTF-8 byte offset `at` of a multi-line [`text_input`](crate::text_input), and
    /// lays `child` out inside that gap (block widgets such as rendered images, diagrams, or
    /// tables in a Markdown editor).
    ///
    /// The gap is display-only: the field's text, selection, copy, undo, IME composition, and
    /// accessible value are unchanged. Subsequent lines, carets, selection rectangles, and pointer
    /// hit-tests shift down by the cumulative height of preceding widgets, and Up/Down arrow
    /// navigation skips cleanly across the gap. Presses, hover, and focus inside the gap reach
    /// `child` (and its interactive descendants) directly instead of moving the field's caret, and
    /// `child` scrolls and reflows in lockstep with the text.
    ///
    /// `at` is a UTF-8 byte offset in the field's [`TextEdit::text`](crate::TextEdit::text)
    /// (`0..=text.len()` on a char boundary) and shifts automatically across concealed ranges and
    /// any active IME preedit. Multiple widgets on the same line stack top-to-bottom in call order.
    /// On a non-`text_input`, [`El::single_line`], [`El::secure`], non-positive or non-finite
    /// `height`, or an out-of-range / non-char-boundary `at`, this is a no-op.
    ///
    /// For content whose height depends on the field's width (such as Markdown tables or wrapped
    /// layouts), use [`El::line_widget_auto`] or [`El::line_widget_with_height`].
    ///
    /// ```
    /// # use rune::{Color, TextEdit, TextStyle, el, text_input};
    /// let edit = TextEdit::new("![diagram](chart.svg)\nNext paragraph");
    /// let body = TextStyle::new(14.0, 400.0);
    /// let preview = el().key("chart-0").fill(Color::WHITE.alpha(0.08));
    /// let _field = text_input(&edit, body).w(320.0).line_widget(0, 120.0, preview);
    /// ```
    #[inline]
    pub fn line_widget(self, at: usize, height: f32, child: El) -> Self {
        self.line_widget_with_height(at, crate::text::LineWidgetHeight::Fixed(height), child)
    }

    /// Like [`El::line_widget`], measuring `child` at the text field's available content width
    /// ([`LineWidgetHeight::Auto`](crate::LineWidgetHeight::Auto)) and reserving its exact
    /// laid-out height immediately below the visual line holding UTF-8 byte offset `at`.
    ///
    /// Whenever the field's width, display scale, fonts, or `child`'s content changes, `child` is
    /// re-measured on the same frame so following lines, carets, selection rectangles, hit-testing,
    /// and scroll bounds stay aligned with zero overlap.
    ///
    /// On a non-`text_input`, [`El::single_line`], [`El::secure`], or an out-of-range /
    /// non-char-boundary `at`, this is a no-op.
    ///
    /// ```
    /// # use rune::{TextEdit, TextStyle, col, text, text_input};
    /// let edit = TextEdit::new("| A | B |\nNext paragraph");
    /// let body = TextStyle::new(14.0, 400.0);
    /// let table = col().key("tbl-0").child(text("Rendered table").font(body).wrap());
    /// let _field = text_input(&edit, body).w(320.0).line_widget_auto(0, table);
    /// ```
    #[inline]
    pub fn line_widget_auto(self, at: usize, child: El) -> Self {
        self.line_widget_with_height(at, crate::text::LineWidgetHeight::Auto, child)
    }

    /// Like [`El::line_widget`], selecting between a fixed height
    /// ([`LineWidgetHeight::Fixed`](crate::LineWidgetHeight::Fixed)) and automatic layout-measured
    /// height ([`LineWidgetHeight::Auto`](crate::LineWidgetHeight::Auto)).
    ///
    /// ```
    /// # use rune::{LineWidgetHeight, TextEdit, TextStyle, col, text, text_input};
    /// let edit = TextEdit::new("| A | B |\nNext paragraph");
    /// let body = TextStyle::new(14.0, 400.0);
    /// let table = col().key("tbl-0").child(text("Rendered table").font(body).wrap());
    /// let _field = text_input(&edit, body)
    ///     .w(320.0)
    ///     .line_widget_with_height(0, LineWidgetHeight::Auto, table);
    /// ```
    pub fn line_widget_with_height(
        mut self,
        at: usize,
        height: crate::text::LineWidgetHeight,
        child: El,
    ) -> Self {
        let mut iter = std::iter::once((at, height, child));
        self.line_widgets_inner(&mut iter);
        self
    }

    /// Attaches multiple line widgets in one pass, matching repeated calls to
    /// [`El::line_widget_with_height`] while rebuilding the field's rich-text mapping only once.
    ///
    /// Entries with a non-positive or non-finite fixed height, or an out-of-range /
    /// non-char-boundary UTF-8 byte offset, are skipped individually. On a non-`text_input`,
    /// [`El::single_line`], or [`El::secure`] element, this is a no-op.
    pub fn line_widgets(
        mut self,
        widgets: impl IntoIterator<Item = (usize, crate::text::LineWidgetHeight, El)>,
    ) -> Self {
        let mut iter = widgets.into_iter();
        self.line_widgets_inner(&mut iter);
        self
    }

    fn line_widgets_inner(
        &mut self,
        widgets: &mut dyn Iterator<Item = (usize, crate::text::LineWidgetHeight, El)>,
    ) {
        let can_attach = self.text.is_some()
            && self.cold.input.as_deref().is_some_and(|inp| !inp.single_line && !inp.edit.is_secure());
        if !can_attach {
            return;
        }
        let (lower, _) = widgets.size_hint();
        let reserve = lower.min(4096);
        if reserve > 0 {
            self.children.reserve(reserve);
            if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
                inp.line_widgets.reserve(reserve);
            }
        }
        let memo_len = self.memo_children().map_or(0, |m| m.children.len());
        let has_memo = self.cold.has_memo();
        let mut added = false;
        for (at, height, child) in widgets {
            let (fixed_height, auto) = match height {
                crate::text::LineWidgetHeight::Fixed(h) => {
                    if !h.is_finite() || h <= 0.0 {
                        continue;
                    }
                    (h, false)
                }
                crate::text::LineWidgetHeight::Auto => (0.0, true),
            };
            let valid = self.cold.input.as_deref().is_some_and(|inp| {
                at <= inp.edit.text.len() && inp.edit.text.is_char_boundary(at)
            });
            if !valid {
                continue;
            }
            let child = if auto { child.w_full() } else { child.w_full().h(fixed_height) };
            self.flags.propagate_from(child.flags);
            self.flags.set(crate::el::ElFlags::MEMO_EXTENDED, has_memo);
            let ord = memo_len + self.children.len();
            self.children.push(child);
            if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
                inp.line_widgets.push(crate::text::LineWidgetRun {
                    at: at as u32,
                    height: fixed_height,
                    child: ord as u32,
                    auto,
                });
            }
            added = true;
        }
        if added {
            self.sync_input_rich();
            if let Some(t) = self.text.as_mut() {
                t.clear_shape();
            }
        }
    }

    #[doc(hidden)] pub fn drop_widget_children(&mut self, mut ords: Vec<usize>) {
        rune_core::sort::sort_usize(&mut ords);
        ords.dedup();
        let mut removed = false;
        for ord in ords.into_iter().rev() {
            if ord < self.children.len() {
                self.children.remove(ord);
                removed = true;
            }
        }
        if removed {
            self.recompute_propagated_flags();
        }
    }

    /// Recomputes bottom-up subtree markers (`HAS_VIRTUAL`, `HAS_PORTAL`, `HAS_RETAINED`) after
    /// replacing or removing a child in place so cleared features do not stay sticky.
    #[doc(hidden)] pub fn recompute_propagated_flags(&mut self) {
        use crate::el::ElFlags;
        let own_virtual = self.cold.get().is_some_and(|c| c.virtual_estimate.is_some() || c.virtual_items.is_some())
            || self.cold.memo_ref().is_some_and(|b| b.children.has_virtual || b.root.flags.has(ElFlags::HAS_VIRTUAL));
        let own_portal = self.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| !p.portals.is_empty()))
            || self.cold.memo_ref().is_some_and(|b| b.has_portal);
        let own_retained = self.cold.get().is_some_and(|c| c.retained.is_some())
            || self.cold.memo_ref().is_some_and(|b| b.has_retained);
        self.flags.set(ElFlags::HAS_VIRTUAL, own_virtual);
        self.flags.set(ElFlags::HAS_PORTAL, own_portal);
        self.flags.set(ElFlags::HAS_RETAINED, own_retained);
        for child in &self.children {
            self.flags.propagate_from(child.flags);
        }
    }
}

/// An image set in text by [`El::inline_image`] or in a field pill by [`El::pill_inline_image`]:
/// `width` points wide, `ascent` points above the baseline and `descent` below it, the image
/// scaled to fit that box. Fractional point metrics are kept without rounding to whole device
/// pixels so formulas and inline pictures sit accurately on the text baseline.
#[derive(Clone, Debug)]
pub struct InlineImage {
    pixels: crate::Pixels,
    width: f32,
    ascent: f32,
    descent: f32,
    rise: f32,
    bleed: f32,
    label: Option<String>,
    help: Option<String>,
}

fn points(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

impl InlineImage {
    pub fn new(pixels: crate::Pixels, width: f32, ascent: f32, descent: f32) -> Self {
        rune_core::render_used::mark_block_image(); Self { pixels, width: points(width), ascent: points(ascent), descent: points(descent), rise: 0.0, bleed: 0.0, label: None, help: None }
    }
    /// Shifts the image vertically relative to the text baseline in points: positive values raise
    /// the box upward above the baseline and negative values lower it below. Non-finite values
    /// become `0.0`.
    pub fn rise(mut self, points: f32) -> Self {
        self.rise = if points.is_finite() { points } else { 0.0 };
        self
    }
    /// Draws the image `points` past each edge of its box, for an image with clear margins
    /// (rendered math's padding) that the line shouldn't make room for.
    pub fn bleed(mut self, points: f32) -> Self {
        self.bleed = self::points(points);
        self
    }
    /// Accessible text spoken by assistive technology in place of the replaced bytes (such as a
    /// formula's TeX source or an inline image's alt text). Substituted directly into the text's
    /// accessible value, name-from-content and `TextRun`s without emitting a duplicate sibling
    /// `Role::Image` node. Selection, copy and find still see the replaced bytes. An empty label
    /// is treated as none.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        let label = label.into();
        self.label = (!label.is_empty()).then_some(label);
        self
    }
    /// A tooltip shown while the pointer rests on the image, matching [`El::help`] (like an HTML
    /// `title` attribute): after the same delay, in the same look, anchored under the image. Takes
    /// precedence over any help on its enclosing element without emitting a separate accessibility
    /// `Role::Image` node. An empty text is treated as none.
    pub fn help(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.help = (!text.is_empty()).then_some(text);
        self
    }
    #[doc(hidden)] pub fn into_bare(self) -> BareIcon {
        let Self { pixels, width, ascent, descent, rise, bleed, label, help } = self;
        BareIcon {
            size: 0.0,
            gap: 0.0,
            radius: 0.0,
            image: Some(pixels),
            replace: Some(Replace { width, ascent, descent, rise, bleed }),
            label,
            help,
        }
    }
}

/// An icon set inline in text by [`El::inline_icon`]: a glyph or an image, `size` points square
/// (14 by default), `gap` points before the text after it (4).
#[derive(Clone, Debug)]
pub struct InlineIcon {
    icon: Option<&'static crate::Icon>,
    anim_rate: Option<crate::AnimRate>,
    playback: Option<crate::AnimPlayback>,
    image: Option<crate::Pixels>,
    size: f32,
    gap: f32,
    radius: f32,
    color: Option<Color>,
    label: Option<String>,
    help: Option<String>,
}

impl InlineIcon {
    /// `icon`, drawn in [`Self::color`] or the element's text colour.
    pub fn glyph(icon: &'static crate::Icon) -> Self {
        crate::el::used::mark_icon();
        Self { icon: Some(icon), anim_rate: None, playback: None, image: None, size: 14.0, gap: 4.0, radius: 0.0, color: None, label: None, help: None }
    }
    /// An image (decoded pixels, such as a site's favicon), scaled to fit the square.
    pub fn image(pixels: crate::Pixels) -> Self {
        rune_core::render_used::mark_block_image(); Self { icon: None, anim_rate: None, playback: None, image: Some(pixels), size: 14.0, gap: 4.0, radius: 0.0, color: None, label: None, help: None }
    }
    /// Its side in points.
    pub fn size(mut self, points: f32) -> Self {
        self.size = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }
    /// Its room after it, before the text, in points.
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }
    /// An image's corner radius in points.
    pub fn radius(mut self, points: f32) -> Self {
        self.radius = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }
    /// A glyph's colour.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }
    /// Animation sampling frequency in Hz for a monochrome animated SVG glyph (default `30.0`
    /// Hz, or the enclosing element's [`El::icon_anim_fps`]). Pass
    /// [`Cycle::DISPLAY_RATE`](crate::Cycle::DISPLAY_RATE) (`0.0`) to follow the display refresh
    /// rate while active, or a positive rate (clamped to `>= 1.0` Hz) for timer-paced sampling.
    /// Ignored for raster [`Self::image`] icons.
    pub fn anim_fps(mut self, fps: f32) -> Self {
        self.anim_rate = Some(crate::AnimRate::from_fps(fps));
        self
    }
    /// Application-controlled playback for a monochrome animated SVG glyph (default
    /// [`AnimPlayback::AUTO`](crate::AnimPlayback::AUTO), or the enclosing element's [`El::icon_playback`]). Ignored for
    /// raster [`Self::image`] icons.
    pub fn playback(mut self, playback: crate::AnimPlayback) -> Self {
        self.playback = Some(playback);
        self
    }
    /// Holds a monochrome animated SVG glyph at normalized `progress` in `0.0..=1.0`
    /// (shorthand for `self.playback(AnimPlayback::progress(progress))`). Ignored for raster
    /// [`Self::image`] icons.
    pub fn progress(mut self, progress: f32) -> Self {
        self.playback = Some(crate::AnimPlayback::progress(progress));
        self
    }
    /// Its name for assistive technology, as an `<img>`'s `aria-label`: the text's element
    /// gains an image named `label` in the accessibility tree, where the icon draws. Without
    /// one the icon is decoration and a reader skips it. An empty name is none.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        let label = label.into();
        self.label = (!label.is_empty()).then_some(label);
        self
    }
    /// A tooltip shown while the pointer rests on the icon, as [`El::help`] shows an element's
    /// (an HTML `title`): after the same delay, in the same look, under the icon. It is the
    /// icon's own, over any help its element has. A named icon also reads it as its description
    /// when it says something its name doesn't. An empty text is none.
    pub fn help(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.help = (!text.is_empty()).then_some(text);
        self
    }
    /// Horizontal room (in points) this icon reserves ahead of the following text (`size + gap`).
    #[doc(hidden)]
    pub fn extra_width(&self) -> f32 {
        self.size + self.gap
    }
}

impl PillStyle {
    /// Horizontal room (in points) this pill adds around its label at `font_size` points:
    /// both outer margins, both inner horizontal paddings, and (when `has_image` or
    /// [`Self::icon`] is set) the leading visual slot and its gap.
    #[doc(hidden)]
    pub fn extra_width(self, font_size: f32, has_image: bool) -> f32 {
        let pm = crate::text::PillMetrics::new(font_size);
        let margin = self.margin_x.map_or(pm.margin, |v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let pad = self.pad_x.map_or(pm.pad, |v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let visual = if has_image || self.icon.is_some() { pm.icon + pm.icon_gap } else { 0.0 };
        2.0 * (margin + pad) + visual
    }
}

/// Returns the insertion index for `[start, end)` in a sorted, non-overlapping slice
/// (`prev.end <= next.start`), or `None` when any entry satisfies `s < end && start < e`.
///
/// Checks the tail in `O(1)` for sorted appends; otherwise runs one `partition_point` for the
/// first entry with `end > start` (`O(log N)`). Every earlier entry has `end <= start`, so only
/// `items[at]` can overlap `[start, end)`.
#[inline]
pub(crate) fn disjoint_insert_at<T>(
    items: &[T],
    start: u32,
    end: u32,
    bounds: impl Fn(&T) -> (u32, u32),
) -> Option<usize> {
    if items.last().is_none_or(|last| bounds(last).1 <= start) {
        return Some(items.len());
    }
    let at = items.partition_point(|item| bounds(item).1 <= start);
    if items.get(at).is_some_and(|item| bounds(item).0 < end) {
        return None;
    }
    Some(at)
}

/// Returns `(insert_at, end, trim_prev)` for a bare inline icon at `start` whose following
/// non-whitespace run ends at `word_end`, trimming an enclosing bare icon and clamping `end` to
/// the next entry so touching icons stay disjoint in any call order. Returns `None` when `start`
/// lands at or inside a pill, an inline image, or another icon's start byte.
fn inline_icon_slot(pills: &[PillChip], start: u32, word_end: u32) -> Option<(usize, u32, bool)> {
    if pills.last().is_none_or(|last| last.end <= start) {
        return Some((pills.len(), word_end, false));
    }
    let idx = pills.partition_point(|p| p.end <= start);
    let Some(cur) = pills.get(idx) else { return Some((idx, word_end, false)) };
    if cur.start == start {
        return None;
    }
    if cur.start < start {
        if !cur.bare.as_deref().is_some_and(|b| b.replace.is_none()) {
            return None;
        }
        let end = pills.get(idx + 1).map_or(word_end, |next| word_end.min(next.start));
        return Some((idx + 1, end, true));
    }
    Some((idx, word_end.min(cur.start), false))
}

fn insert_inline_icon(pills: &mut Vec<PillChip>, at: usize, trim_prev: bool, chip: PillChip) {
    if trim_prev {
        pills[at - 1].end = chip.start;
    }
    insert_at(pills, at, chip);
}

/// Pushes at the tail in `O(1)` or inserts at `at` otherwise.
#[inline]
pub(crate) fn insert_at<T>(items: &mut Vec<T>, at: usize, value: T) {
    if at == items.len() {
        items.push(value);
    } else {
        items.insert(at, value);
    }
}

/// Re-applies pill foreground colours to `t.spans`, skipping the clone and flatten when no new
/// pill carried `fg` and `t.spans` is already empty or flat (preserving `Shared`/`ColorShared`).
fn sync_pill_colors(t: &mut crate::cold::SharedBox<crate::el::TextSpec>, added_fg: bool) {
    if !added_fg
        && (t.spans.is_empty()
            || t.spans.proof().is_sorted_disjoint()
            || (!t.spans.is_color_shared() && crate::el::spans_already_flat(&t.spans)))
    {
        return;
    }
    let next = if t.spans.is_color_shared() {
        let expanded = t.spans.to_spans_vec();
        with_pill_colors(&expanded, &t.cold.pills)
    } else {
        with_pill_colors(&t.spans, &t.cold.pills)
    };
    t.spans = SharedSpans::from_vec(next);
}

/// `spans` with each pill's label colour over it.
#[doc(hidden)] pub fn with_pill_colors(spans: &[Span], pills: &[PillChip]) -> Vec<Span> {
    if pills.iter().all(|p| p.fg.is_none()) {
        return crate::text::flatten_spans(spans);
    }
    let mut all = Vec::with_capacity(spans.len() + pills.len());
    all.extend_from_slice(spans);
    all.extend(pills.iter().filter_map(|p| Some(Span { start: p.start, end: p.end, color: Some(p.fg?), ..Span::default() })));
    crate::text::flatten_spans(&all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{rich, rich_shared, text};
    use crate::text::ColorSpan;

    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
    const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
    const ICON: crate::Icon = crate::Icon { name: "dot", view: 16.0, body: "" };

    #[test]
    fn pills_sorted_reverse_touching_and_first_writer_wins() {
        let sorted = text("0123456789")
            .pill(0..3, PillStyle::new().bg(RED))
            .pill(3..6, PillStyle::new().bg(GREEN))
            .pill(6..9, PillStyle::new().bg(BLUE))
            .pill(1..4, PillStyle::new().bg(BLUE).fg(RED))
            .pill(3..6, PillStyle::new().bg(RED).fg(GREEN))
            .pill(5..8, PillStyle::new().bg(RED));
        let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = sorted
            .text
            .as_deref()
            .unwrap()
            .cold
            .pills
            .iter()
            .map(|p| (p.start, p.end, p.bg, p.fg))
            .collect();
        assert_eq!(got, [(0, 3, Some(RED), None), (3, 6, Some(GREEN), None), (6, 9, Some(BLUE), None)]);
        assert!(sorted.text.as_deref().unwrap().spans.is_empty());

        let rev = text("0123456789").pills([
            (6..9, PillStyle::new().bg(BLUE)),
            (0..3, PillStyle::new().bg(RED)),
            (3..6, PillStyle::new().bg(GREEN)),
            (2..7, PillStyle::new().fg(RED)),
            (4..4, PillStyle::new().fg(RED)),
        ]);
        let rev_got: Vec<(u32, u32, Option<Color>)> = rev
            .text
            .as_deref()
            .unwrap()
            .cold
            .pills
            .iter()
            .map(|p| (p.start, p.end, p.bg))
            .collect();
        assert_eq!(rev_got, [(0, 3, Some(RED)), (3, 6, Some(GREEN)), (6, 9, Some(BLUE))]);

        // Rejected-only call keeps `TextCold` unallocated.
        let bad = text("abc").pills([(1..1, PillStyle::new().fg(RED)), (0..9, PillStyle::new().fg(RED))]);
        assert!(bad.text.as_deref().unwrap().cold.get().is_none());
    }

    #[test]
    fn pills_sync_colors_preserves_fg_and_skips_redundant_flatten() {
        // Earlier pill `fg` survives a chained pill without `fg` and matches `with_pill_colors`.
        let base = vec![Span::new(0, 8).color(BLUE)];
        let chained = rich("aa bb cc", base.clone())
            .pill(0..2, PillStyle::new().fg(RED))
            .pill(3..5, PillStyle::new())
            .pill(0..2, PillStyle::new().fg(GREEN));
        let spec = chained.text.as_deref().unwrap();
        assert_eq!(spec.spans.as_slice(), with_pill_colors(&base, &spec.cold.pills).as_slice());

        // Flat shared `Rc<[Span]>` stays zero-copy when no pill sets `fg`.
        let rc: Rc<[Span]> = Rc::from([Span::new(0, 8).color(BLUE)]);
        let shared = SharedSpans::from_shared(Rc::clone(&rc));
        let kept = rich_shared("aa bb cc", rc)
            .pill(0..2, PillStyle::new())
            .pill_with_image(3..5, PillStyle::new(), crate::Pixels::new());
        assert!(kept.text.as_deref().unwrap().spans.ptr_eq(&shared));

        // Adding a pill with `fg` applies it over the shared span.
        let colored = kept.pill_with_image(6..8, PillStyle::new().fg(RED), crate::Pixels::new());
        let cspec = colored.text.as_deref().unwrap();
        assert_eq!(cspec.spans.color_at(0), Some(BLUE));
        assert_eq!(cspec.spans.color_at(6), Some(RED));

        // Compact `ColorShared` stays compact without `fg` and expands when `fg` is added.
        let cs: Rc<[ColorSpan]> = Rc::from([ColorSpan::new(0, 8, BLUE)]);
        let compact = text("aa bb cc").color_spans_shared(cs).pill(0..2, PillStyle::new());
        assert!(compact.text.as_deref().unwrap().spans.is_color_shared());
        let expanded = compact.pill(3..5, PillStyle::new().fg(RED));
        let espec = expanded.text.as_deref().unwrap();
        assert_eq!(espec.spans.color_at(0), Some(BLUE));
        assert_eq!(espec.spans.color_at(3), Some(RED));

        // Pre-existing non-flat spans are still flattened even when the new pill has no `fg`.
        let mut unflat = text("aa bb");
        unflat.text.as_mut().unwrap().spans =
            SharedSpans::from_vec(vec![Span::new(0, 5).color(BLUE), Span::new(2, 4).color(GREEN)]);
        let flat = unflat.pill(0..2, PillStyle::new());
        assert_eq!(
            flat.text.as_deref().unwrap().spans.as_slice(),
            &[Span::new(0, 2).color(BLUE), Span::new(2, 4).color(GREEN), Span::new(4, 5).color(BLUE)],
        );
    }

    #[test]
    fn inline_icon_and_image_keep_sorted_order_and_reject_overlaps() {
        let mut el = text("aa bb cc")
            .inline_icon(6, InlineIcon::glyph(&ICON))
            .inline_image(0..2, InlineImage::new(crate::Pixels::new(), 10.0, 8.0, 2.0))
            .pill_with_image(3..5, PillStyle::new().bg(RED), crate::Pixels::new());
        el.text.as_mut().unwrap().key_shape(1.0);
        let keyed = el.text.as_deref().unwrap().shape();
        let el = el
            .inline_icon(0, InlineIcon::glyph(&ICON))
            .inline_image(3..5, InlineImage::new(crate::Pixels::new(), 10.0, 8.0, 2.0))
            .pill_with_image(6..8, PillStyle::new().bg(BLUE), crate::Pixels::new());
        let spec = el.text.as_deref().unwrap();
        let ranges: Vec<(u32, u32, Option<Color>)> =
            spec.cold.pills.iter().map(|p| (p.start, p.end, p.bg)).collect();
        assert_eq!(ranges, [(0, 2, None), (3, 5, Some(RED)), (6, 8, None)]);
        assert_eq!(spec.shape(), keyed);
    }

    #[test]
    fn inline_icon_color_does_not_tint_spans_after_plain_pill() {
        let el = text("aa bb").inline_icon(0, InlineIcon::glyph(&ICON).color(RED)).pill(3..5, PillStyle::new());
        assert!(el.text.as_deref().unwrap().spans.is_empty());
    }

    #[test]
    fn touching_inline_icons_split_word_in_any_order_and_respect_pills() {
        let items = [(0, RED), (6, GREEN), (11, BLUE)];
        let orders = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        let want = [(0, 6, Some(RED)), (6, 11, Some(GREEN)), (11, 16, Some(BLUE))];
        for order in orders {
            let mut el = text("alpha/beta/gamma");
            for i in order {
                let (at, color) = items[i];
                el = el.inline_icon(at, InlineIcon::glyph(&ICON).color(color));
            }
            // Duplicate offset keeps the first icon.
            el = el.inline_icon(6, InlineIcon::glyph(&ICON).color(RED));
            let got: Vec<(u32, u32, Option<Color>)> = el
                .text
                .as_deref()
                .unwrap()
                .cold
                .pills
                .iter()
                .map(|p| (p.start, p.end, p.fg))
                .collect();
            assert_eq!(got, want, "order={order:?}");
        }

        // Icons at or inside a regular pill or inline image are still refused; icons strictly
        // before or after a touching pill stay disjoint.
        let with_pill = text("alpha/beta")
            .pill(0..5, PillStyle::new().bg(RED))
            .inline_icon(0, InlineIcon::glyph(&ICON))
            .inline_icon(2, InlineIcon::glyph(&ICON))
            .inline_icon(6, InlineIcon::glyph(&ICON).color(GREEN));
        let got_pill: Vec<(u32, u32, bool)> = with_pill
            .text
            .as_deref()
            .unwrap()
            .cold
            .pills
            .iter()
            .map(|p| (p.start, p.end, p.bare.is_some()))
            .collect();
        assert_eq!(got_pill, [(0, 5, false), (6, 10, true)]);

        let before_pill = text("alpha/beta")
            .pill(6..10, PillStyle::new().bg(RED))
            .inline_icon(0, InlineIcon::glyph(&ICON).color(GREEN));
        let got_before: Vec<(u32, u32, bool)> = before_pill
            .text
            .as_deref()
            .unwrap()
            .cold
            .pills
            .iter()
            .map(|p| (p.start, p.end, p.bare.is_some()))
            .collect();
        assert_eq!(got_before, [(0, 6, true), (6, 10, false)]);

        let with_img = text("abcd")
            .inline_image(0..4, InlineImage::new(crate::Pixels::new(), 10.0, 8.0, 2.0))
            .inline_icon(2, InlineIcon::glyph(&ICON));
        let got_img: Vec<(u32, u32)> =
            with_img.text.as_deref().unwrap().cold.pills.iter().map(|p| (p.start, p.end)).collect();
        assert_eq!(got_img, [(0, 4)]);

        // Multi-byte UTF-8 boundaries split cleanly.
        let body = "café/naïve";
        let second = body.find("naïve").unwrap();
        let utf8 = text(body)
            .inline_icon(0, InlineIcon::glyph(&ICON))
            .inline_icon(second, InlineIcon::glyph(&ICON));
        let got_utf8: Vec<(u32, u32)> =
            utf8.text.as_deref().unwrap().cold.pills.iter().map(|p| (p.start, p.end)).collect();
        assert_eq!(got_utf8, [(0, second as u32), (second as u32, body.len() as u32)]);
    }
}
