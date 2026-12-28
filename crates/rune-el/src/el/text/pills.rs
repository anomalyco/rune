//! Input pill builders, pre-placement press interception, and keeping a field's pills and rich
//! marks in step with its text.

use super::*;

/// Context handed to [`El::on_input_press`] before a [`text_input`] moves focus, finishes an
/// active IME composition, updates its caret or selection, or starts a drag-selection gesture.
///
/// Inspect [`Self::offset`] (nearest caret boundary, matching
/// [`Runtime::text_offset_at`](crate::Runtime::text_offset_at) and
/// [`FieldMenuContext::hit_offset`](crate::FieldMenuContext::hit_offset)) or
/// [`Self::glyph_offset`] (strict glyph-box containment, `None` in blank trailing space or
/// above/below lines), plus [`Self::mods`], [`Self::clicks`], [`Self::point`],
/// [`Self::pointer`], and [`Self::touch`], then return `true` to claim the press or `false` to
/// fall through to default caret placement, multi-click, and drag selection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputPress {
    point: PointerPress,
    pointer: PointerEvent,
    offset: Option<usize>,
    glyph_offset: Option<usize>,
    mods: crate::Mods,
    clicks: u32,
}

impl InputPress {
    #[doc(hidden)] pub fn new(
        point: PointerPress,
        pointer: PointerEvent,
        offset: Option<usize>,
        glyph_offset: Option<usize>,
        mods: crate::Mods,
        clicks: u32,
    ) -> Self {
        Self { point, pointer, offset, glyph_offset, mods, clicks }
    }

    /// Press position in window points (suitable for anchoring a popover or context menu).
    pub fn point(&self) -> PointerPress { self.point }

    /// Press position in both element-local layout points (`x`, `y`, `w`, `h`, following
    /// scroll, scale, and rotation) and window points (`window_x`, `window_y`).
    pub fn pointer(&self) -> PointerEvent { self.pointer }

    /// Nearest caret UTF-8 byte offset in [`TextEdit::text`](crate::TextEdit::text) under the
    /// press (matching [`Runtime::text_offset_at`](crate::Runtime::text_offset_at)), following
    /// view-level display transforms, scale, rotation, scrolling, and single-line horizontal
    /// scroll. `None` when the field is secure or has no mappable layout.
    pub fn offset(&self) -> Option<usize> { self.offset }

    /// UTF-8 byte offset in [`TextEdit::text`](crate::TextEdit::text) of the rendered cluster
    /// whose glyph box strictly contains the press point, or `None` when the press landed in
    /// blank space (past a line end, above/below text, or in an empty field), when the field is
    /// secure, or when no layout is available. Unlike [`Self::offset`], clicking the trailing
    /// half of the last glyph in an inline range returns a byte inside that range instead of its
    /// exclusive end boundary, and clicking the trailing half of the character before it stays
    /// outside the range.
    pub fn glyph_offset(&self) -> Option<usize> { self.glyph_offset }

    /// Modifier keys held when the press began.
    pub fn mods(&self) -> crate::Mods { self.mods }

    /// Click count in the current multi-click run (`1` single, `2` double, `3` triple).
    pub fn clicks(&self) -> u32 { self.clicks }

    /// Whether this press originated from a touch tap.
    pub fn touch(&self) -> bool { self.pointer.touch() }
}

impl El {
    /// Intercepts primary pointer presses (left-click or touch tap) on this [`text_input`]
    /// before it moves focus, updates its caret or selection, or starts a drag-selection gesture.
    ///
    /// Return `true` to claim the press (leaving focus, caret, existing selection, and scroll
    /// offset untouched, cancelling any drag selection, clearing the multi-click run, and
    /// suppressing pending [`El::on_link`] activation); return `false` to let normal press,
    /// Shift-extend, double/triple-click, and drag-selection handling proceed unchanged.
    ///
    /// Runs after [`El::on_pill_press`] when a pill did not consume the press, and receives the
    /// full [`Mods`](crate::Mods) state including `Shift` so chords like `Cmd+Shift+click` can
    /// be intercepted while plain `Shift+click` falls through. Skipped when disabled, inert,
    /// behind an active modal, on an active IME composition (so the click commits preedit
    /// normally), or when clicking an outer `role="textbox"` wrapper outside the editor itself.
    /// No-op when this element is not a [`text_input`].
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # struct App { edit: TextEdit, opened: bool }
    /// # let s = App { edit: TextEdit::new("Visit https://example.com"), opened: false };
    /// let _ = text_input(&s.edit, TextStyle::new(14.0, 400.0))
    ///     .on_edit(|s: &mut App| &mut s.edit)
    ///     .on_input_press(|s: &mut App, press, _| {
    ///         if press.mods().cmd && press.glyph_offset().is_some_and(|b| (6..25).contains(&b)) {
    ///             s.opened = true;
    ///             return true;
    ///         }
    ///         false
    ///     });
    /// ```
    pub fn on_input_press<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &InputPress, &mut Tx) -> bool + 'static,
    ) -> Self {
        crate::el::used::mark_edit();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.on_input_press = Some(Rc::new(move |s, press, tx| f(downcast::<S>(s), press, tx)));
        }
        self
    }

    /// The chip colour of each [`Mark::Pill`](crate::Mark::Pill) in a [`text_input`], and its
    /// label and icon colour (`None`: the text's). The chip defaults to the rich style's link
    /// colour at 20% opacity.
    pub fn pill_colors(mut self, bg: Color, fg: Option<Color>) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.pill_colors = Some((bg, fg));
        }
        if self.cold.input.is_some() {
            self.sync_input_rich();
        }
        self
    }
    /// The leading icon for each [`Mark::Pill`](crate::Mark::Pill) chip in a [`text_input`],
    /// by the pill's id (`None`: no icon). The icon takes the label's colour.
    ///
    /// ```
    /// # use rune::{Icon, TextEdit, TextStyle, text_input};
    /// # const FILE: Icon = Icon { name: "file", view: 16.0, body: "" };
    /// # struct App { draft: TextEdit }
    /// # let s = App { draft: TextEdit::default() };
    /// # let body = TextStyle::new(14.0, 400.0);
    /// # let _ =
    /// text_input(&s.draft, body).pill_icon(|id| id.starts_with("file:").then_some(&FILE))
    /// # ;
    /// ```
    ///
    /// The closure may capture state; it runs each time the field is built, so a pill follows
    /// whatever it captured. For colours too, see [`El::pill_style`].
    pub fn pill_icon(mut self, icon: impl Fn(&str) -> Option<&'static crate::Icon> + 'static) -> Self {
        crate::el::used::mark_icon();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.pill_icon = Some(Rc::new(icon));
            self.sync_input_pills();
            self.sync_input_rich();
        }
        self
    }
    /// A leading full-colour [`Pixels`](crate::Pixels) image (such as a service logo or avatar)
    /// for each [`Mark::Pill`](crate::Mark::Pill) chip in a [`text_input`], by the pill's id
    /// (`None`: no image). Drawn in the leading icon's slot and room, scaled to fit while keeping
    /// its aspect ratio, without tinting. When `Some`, it takes precedence over
    /// [`PillStyle::icon`] and [`El::pill_icon`].
    ///
    /// ```
    /// # use std::collections::HashMap;
    /// # use rune::{Pixels, TextEdit, TextStyle, text_input};
    /// # struct App { draft: TextEdit, logos: HashMap<String, Pixels> }
    /// # let s = App { draft: TextEdit::default(), logos: HashMap::new() };
    /// # let body = TextStyle::new(14.0, 400.0);
    /// # let _ =
    /// text_input(&s.draft, body).pill_image({
    ///     let logos = s.logos.clone();
    ///     move |id| logos.get(id).cloned()
    /// })
    /// # ;
    /// ```
    pub fn pill_image(mut self, image: impl Fn(&str) -> Option<crate::Pixels> + 'static) -> Self {
        rune_core::render_used::mark_block_image(); if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.pill_image = Some(Rc::new(image));
            self.sync_input_pills();
            self.sync_input_rich();
        }
        self
    }
    /// The look of each [`Mark::Pill`](crate::Mark::Pill) chip in a [`text_input`] by the
    /// pill's id: chip colour, label colour and icon, so a person and an agent can differ.
    /// What the style leaves unset falls back to [`El::pill_colors`] and [`El::pill_icon`].
    /// The closure may capture app state; it runs each time the field is built, and what it
    /// returns is drawn, so a cached subtree restyles when that state changes.
    ///
    /// ```
    /// # use std::collections::HashSet;
    /// # use rune::{Color, Icon, PillStyle, TextEdit, TextStyle, text_input};
    /// # const PURPLE: Color = Color::WHITE;
    /// # const BOT: Icon = Icon { name: "bot", view: 16.0, body: "" };
    /// # struct App { draft: TextEdit, agents: HashSet<String> }
    /// # let s = App { draft: TextEdit::default(), agents: HashSet::new() };
    /// # let body = TextStyle::new(14.0, 400.0);
    /// # let _ =
    /// text_input(&s.draft, body).pill_style({
    ///     let agents = s.agents.clone();
    ///     move |id| if agents.contains(id) { PillStyle::default().bg(PURPLE).icon(&BOT) } else { PillStyle::default() }
    /// })
    /// # ;
    /// ```
    pub fn pill_style(mut self, style: impl Fn(&str) -> PillStyle + 'static) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.pill_style = Some(Rc::new(style));
            self.sync_input_pills();
            self.sync_input_rich();
        }
        self
    }

    /// Primary press (left-click or tap) on a [`Mark::Pill`](crate::Mark::Pill) chip inside
    /// this [`text_input`], invoked before caret placement. Called with the
    /// pill's id and the press point in window points; return `true` to consume the press
    /// without moving the caret or starting a text-selection drag, or `false` to fall through to
    /// normal caret placement. Skipped while `Shift` is held so `Shift+click` continues to
    /// extend the selection. While hovering a pill in a field with this handler, the cursor
    /// shows [`Cursor::Pointer`].
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # struct App { edit: TextEdit, picked: Option<String> }
    /// # let s = App { edit: TextEdit::new("").rich(), picked: None };
    /// let _ = text_input(&s.edit, TextStyle::new(14.0, 400.0))
    ///     .on_edit(|s: &mut App| &mut s.edit)
    ///     .on_pill_press(|s: &mut App, id, _press, _tx| {
    ///         s.picked = Some(id.to_owned());
    ///         true
    ///     });
    /// ```
    pub fn on_pill_press<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &str, PointerPress, &mut Tx) -> bool + 'static,
    ) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.on_pill_press = Some(Rc::new(move |s, id, press, tx| f(downcast::<S>(s), id, press, tx)));
        }
        self
    }

    /// Secondary press (right-click or macOS control-click) on a [`Mark::Pill`](crate::Mark::Pill)
    /// inside this [`text_input`]. Called with the pill's id and the press point
    /// in window points; return `true` to handle it (opening a pill-specific menu) or `false` to
    /// fall through to the field's standard context menu.
    pub fn on_pill_secondary<S: 'static>(mut self, f: impl Fn(&mut S, &str, PointerPress, &mut Tx) -> bool + 'static) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.on_pill_secondary = Some(Rc::new(move |s, id, press, tx| f(downcast::<S>(s), id, press, tx)));
        }
        self
    }

    /// Extend or customize this [`text_input`]'s built-in context menu across every platform
    /// (native macOS/Windows menus, [`App::on_field_menu`](crate::App::on_field_menu) /
    /// [`App::on_popup_menu`](crate::App::on_popup_menu) fallbacks, and web) without rebuilding
    /// Cut, Copy, Paste, Select All, or spellcheck yourself.
    ///
    /// `build` runs when the field menu opens with the app state, a
    /// [`FieldMenuContext`](crate::FieldMenuContext) (pointer point, hit byte offset, caret,
    /// selection, and misspelled word), and Rune's ready-built [`PopupMenu`](crate::PopupMenu);
    /// return the customized menu. `on_pick` runs when the user selects any item whose id is not
    /// one of Rune's built-in field items (`"cut"`, `"copy"`, `"paste"`, `"select-all"`,
    /// `"learn-spelling"`, `"spellcheck"`, `"no-guesses"`, `"suggestion-*"`, `"language-*"`).
    ///
    /// Returning an empty [`PopupMenu`](crate::PopupMenu) suppresses the popup while keeping
    /// secondary-button focus, caret placement (preserving in-selection clicks), and spellcheck
    /// word selection intact.
    ///
    /// Ignored when the field also sets [`El::on_secondary_press`] (which replaces the field menu
    /// outright) or [`El::without_field_menu`].
    pub fn field_menu<S: 'static>(
        mut self,
        build: impl Fn(&mut S, &crate::FieldMenuContext, crate::PopupMenu) -> crate::PopupMenu + 'static,
        on_pick: impl Fn(&mut S, &str, &crate::FieldMenuContext, &mut Tx) + 'static,
    ) -> Self {
        crate::el::used::mark_edit();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            let build: FieldMenuBuildFn = Rc::new(move |s, ctx, menu| build(downcast::<S>(s), ctx, menu));
            let on_pick: FieldMenuPickFn = Rc::new(move |s, id, ctx, tx| on_pick(downcast::<S>(s), id, ctx, tx));
            inp.field_menu = Some((build, on_pick));
        }
        self
    }

    /// Suppress this [`text_input`]'s built-in context menu across every platform (native
    /// macOS/Windows menus, [`App::on_field_menu`](crate::App::on_field_menu) /
    /// [`App::on_popup_menu`](crate::App::on_popup_menu) fallbacks, Android/iOS floating text
    /// menus, and the browser's web context menu) for mouse secondary-click, macOS Control-click,
    /// the `Menu` key, `Shift+F10`, and touch long-press.
    ///
    /// Secondary-button focus, caret placement (preserving an existing selection when the click
    /// lands inside it), spellcheck word selection on secondary release, [`El::on_pill_secondary`],
    /// and explicit [`El::on_secondary_press`] remain intact. All other fields and pop-up menus in
    /// the window are unchanged.
    ///
    /// To suppress the menu dynamically, attach [`El::field_menu`] and return an empty
    /// [`PopupMenu`](crate::PopupMenu).
    pub fn without_field_menu(mut self) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.field_menu_disabled = true;
        }
        self
    }
    #[doc(hidden)] pub fn sync_input_pills(&mut self) {
        let (Some(inp), Some(t)) = (&self.cold.input, &mut self.text) else { return };
        crate::el::used::mark_clipboard();
        crate::el::used::mark_drag_out();
        if inp.edit.is_plain() {
            if let Some(extra) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
            {
                extra.pills.clear();
            }
            return;
        }
        t.cold.pills = inp
            .edit
            .display_pills()
            .into_iter()
            .map(|(start, end, id)| {
                if let Some(inline) = inp.pill_inline_image.as_ref().and_then(|f| f(id)) {
                    return crate::text::PillChip {
                        start,
                        end,
                        icon: None,
                        icon_anim_rate: None,
                        icon_playback: None,
                        image: None,
                        bg: None,
                        fg: None,
                        ring: None,
                        radius: None,
                        pad_x: None,
                        margin_x: None,
                        bare: Some(Box::new(inline.into_bare())),
                    };
                }
                let st = inp.pill_style.as_ref().map(|f| f(id)).unwrap_or_default();
                let image = inp.pill_image.as_ref().and_then(|f| f(id));
                let icon = if image.is_some() {
                    None
                } else {
                    st.icon.or_else(|| inp.pill_icon.as_ref().and_then(|f| f(id)))
                };
                if icon.is_some() {
                    crate::el::used::mark_icon();
                }
                crate::text::PillChip { start, end, icon, icon_anim_rate: st.icon_anim_rate, icon_playback: st.icon_playback, image, bg: st.bg, fg: st.fg, ring: st.ring, radius: st.radius, pad_x: st.pad_x, margin_x: st.margin_x, bare: None }
            })
            .collect();
    }
    /// Like [`El::spans`], except on a [`text_input`] byte offsets are relative to
    /// [`TextEdit::text_with_preedit`] so ranges can style an active IME composition (for example,
    /// a hashtag or syntax token while an Android keyboard is still composing the word).
    ///
    /// Equal styles that meet across the edge of the preedit are merged into a single [`Span`] so
    /// shaping (such as cursive Arabic joining) is not split. On static text elements, or when no
    /// preedit is active, behaves identically to [`El::spans`].
    #[inline]
    pub fn spans_with_preedit(self, spans: impl Into<Vec<Span>>) -> Self {
        self.spans_with_preedit_inner(spans.into())
    }

    fn spans_with_preedit_inner(mut self, spans: Vec<Span>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decorations = SharedSpans::from_vec(spans);
            inp.decorations_with_preedit = true;
            self.sync_input_rich();
            self
        } else {
            self.spans(spans)
        }
    }

    #[doc(hidden)] pub fn sync_input_rich(&mut self) {
        let (Some(inp), Some(t)) = (&self.cold.input, &mut self.text) else { return };
        let next_rich = (inp.rich_style != crate::edit::RichStyle::default()).then_some(inp.rich_style);
        if t.cold.rich_style != next_rich {
            t.cold.rich_style = next_rich;
        }
        if t.cold.code_block_style != inp.code_block_style {
            t.cold.code_block_style = inp.code_block_style;
        }
        let only_decorations = inp.edit.is_plain()
            && inp.decoration_strikes.is_empty()
            && inp.decoration_double_strikes.is_empty()
            && inp.decoration_double_underlines.is_empty()
            && inp.decoration_overlines.is_empty()
            && inp.decoration_lines.is_empty()
            && inp.decoration_span_boxes.is_empty()
            && inp.line_fills.is_empty()
            && inp.line_widgets.is_empty()
            && inp.line_layouts.is_empty()
            && inp.no_wrap_ranges.is_empty()
            && inp.span_styles.is_empty();
        if only_decorations && (inp.decorations.is_empty() || inp.edit.is_direct_display()) {
            // A plain direct-display field shares compatible spans in O(1) without flattening or
            // expanding compact `ColorSpan`s; plain masked/transformed fields with no decorations
            // also clear directly without building a display map.
            if inp.decorations.is_empty() {
                t.spans.clear();
            } else if spans_compatible(&inp.decorations) {
                t.spans = inp.decorations.clone();
            } else {
                let mut flat = crate::text::flatten_spans(&inp.decorations);
                for s in &mut flat {
                    if s.underline == Some(Color::TRANSPARENT) {
                        s.underline = Some(s.color.unwrap_or(t.color));
                    }
                }
                t.spans = SharedSpans::from_vec(flat);
            }
            let mut cleared_shape = false;
            if let Some(rare) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                if !rare.no_wrap_ranges.is_empty() {
                    rare.no_wrap_ranges.clear();
                    cleared_shape = true;
                }
                if !rare.span_styles.is_empty() {
                    rare.span_styles.clear();
                    cleared_shape = true;
                }
                if let Some(extra) = rare.extra.get_mut_if_some() {
                    extra.strikes.clear();
                    extra.double_strikes.clear();
                    extra.double_underlines.clear();
                    extra.overlines.clear();
                    extra.text_decorations.clear();
                    if !extra.span_boxes.is_empty() {
                        extra.span_boxes.clear();
                        cleared_shape = true;
                    }
                    extra.line_fills.clear();
                    extra.line_widgets.clear();
                    extra.line_layouts.clear();
                    extra.blocks.clear();
                    extra.soft_breaks.clear();
                    extra.pills.clear();
                }
            }
            if cleared_shape {
                t.clear_shape();
            }
            self.sync_input_highlights();
            return;
        }
        #[cfg(feature = "text-edit")]
        let code_box = inp.inline_code_box.map(|sb| {
            if sb.bg_color().is_some() { sb } else { sb.bg(inp.rich_style.code_bg) }
        });
        #[cfg(feature = "text-edit")]
        let mut code_ranges = Vec::new();
        #[cfg(feature = "text-edit")]
        let (mut base_spans, mut strikes, rich_links, blocks) =
            inp.edit.rich_display_specs_for_el(t.style, inp.rich_style, code_box.is_some().then_some(&mut code_ranges));
        #[cfg(not(feature = "text-edit"))]
        let (mut base_spans, mut strikes, rich_links, blocks) =
            inp.edit.rich_display_specs(t.style, inp.rich_style);
        let has_mapped_ranges = !inp.edit.is_masked()
            && (!inp.decorations.is_empty()
                || !inp.decoration_strikes.is_empty()
                || !inp.decoration_double_strikes.is_empty()
                || !inp.decoration_double_underlines.is_empty()
                || !inp.decoration_overlines.is_empty()
                || !inp.decoration_lines.is_empty()
                || !inp.decoration_span_boxes.is_empty()
                || !inp.line_fills.is_empty()
                || !inp.no_wrap_ranges.is_empty()
                || !inp.span_styles.is_empty());
        let needs_widget_map = !inp.line_widgets.is_empty()
            && !inp.edit.is_secure()
            && !inp.single_line
            && (inp.edit.has_concealed() || inp.edit.preedit().is_some());
        let dmap = (has_mapped_ranges || needs_widget_map).then(|| inp.edit.display_map_cow());
        let mut double_strikes = Vec::new();
        let mut double_underlines = Vec::new();
        let mut overlines = Vec::new();
        let mut text_decorations = Vec::new();
        let mut span_boxes = Vec::new();
        let mut line_fills = Vec::new();
        let mut no_wrap_ranges = Vec::new();
        let mut span_styles = Vec::new();
        if has_mapped_ranges && let Some(map) = dmap.as_deref() {
            if inp.decorations_with_preedit
                && let Some((pre, _)) = inp.edit.preedit()
            {
                let (sel_a, sel_b) = inp.edit.range();
                let pre_end = sel_a.saturating_add(pre.len());
                let disp_pre = inp.edit.display_preedit_start();
                let push_merged = |out: &mut Vec<Span>, src: &Span, ds: u32, de: u32| {
                    if ds >= de {
                        return;
                    }
                    if let Some(prev) = out.last_mut()
                        && prev.end == ds
                    {
                        let mut cmp = src.clone();
                        cmp.start = prev.start;
                        cmp.end = prev.end;
                        if *prev == cmp {
                            prev.end = de;
                            return;
                        }
                    }
                    let mut sp = src.clone();
                    sp.start = ds;
                    sp.end = de;
                    out.push(sp);
                };
                for d in inp.decorations.iter_spans() {
                    let (s, e) = (d.start as usize, d.end as usize);
                    if s >= e {
                        continue;
                    }
                    let src = d.as_ref();
                    let (bs, be) = (s.min(sel_a), e.min(sel_a));
                    if bs < be {
                        inp.edit.for_each_display_range_in(map, bs, be, |ds, de| {
                            push_merged(&mut base_spans, src, ds, de);
                        });
                    }
                    let ps = pre.floor_char_boundary(s.max(sel_a).min(pre_end) - sel_a);
                    let pe = pre.floor_char_boundary(e.max(sel_a).min(pre_end) - sel_a);
                    if ps < pe {
                        push_merged(
                            &mut base_spans,
                            src,
                            (disp_pre + ps) as u32,
                            (disp_pre + pe) as u32,
                        );
                    }
                    if e > pre_end {
                        let as_ = sel_b.saturating_add(s.saturating_sub(pre_end));
                        let ae = sel_b.saturating_add(e - pre_end);
                        if as_ < ae {
                            inp.edit.for_each_display_range_in(map, as_, ae, |ds, de| {
                                push_merged(&mut base_spans, src, ds, de);
                            });
                        }
                    }
                }
            } else {
                for d in inp.decorations.iter_spans() {
                    inp.edit.for_each_display_range_in(
                        map,
                        d.start as usize,
                        d.end as usize,
                        |ds, de| {
                            let mut sp = d.as_ref().clone();
                            sp.start = ds;
                            sp.end = de;
                            base_spans.push(sp);
                        },
                    );
                }
            }
            for &(start, end, color) in &inp.decoration_strikes {
                inp.edit.for_each_display_range_in(map, start as usize, end as usize, |ds, de| {
                    strikes.push((ds, de, color));
                });
            }
            double_strikes.reserve(inp.decoration_double_strikes.len());
            for &(start, end, color) in &inp.decoration_double_strikes {
                inp.edit.for_each_display_range_in(map, start as usize, end as usize, |ds, de| {
                    double_strikes.push((ds, de, color));
                });
            }
            double_underlines.reserve(inp.decoration_double_underlines.len());
            for &(start, end, color) in &inp.decoration_double_underlines {
                inp.edit.for_each_display_range_in(map, start as usize, end as usize, |ds, de| {
                    double_underlines.push((ds, de, color));
                });
            }
            overlines.reserve(inp.decoration_overlines.len());
            for &(start, end, color) in &inp.decoration_overlines {
                inp.edit.for_each_display_range_in(map, start as usize, end as usize, |ds, de| {
                    overlines.push((ds, de, color));
                });
            }
            text_decorations.reserve(inp.decoration_lines.len());
            for &d in &inp.decoration_lines {
                inp.edit.for_each_display_range_in(
                    map,
                    d.start as usize,
                    d.end as usize,
                    |ds, de| {
                        text_decorations.push(d.with_range(ds as usize..de as usize));
                    },
                );
            }
            line_fills.reserve(inp.line_fills.len());
            for &fill in &inp.line_fills {
                if !fill.is_visible() {
                    continue;
                }
                let mut first_ds: Option<u32> = None;
                let mut last_de = 0u32;
                inp.edit.for_each_display_range_in(
                    map,
                    fill.start as usize,
                    fill.end as usize,
                    |ds, de| {
                        if first_ds.is_none() {
                            first_ds = Some(ds);
                        }
                        last_de = de;
                    },
                );
                if let Some(ds) = first_ds
                    && ds < last_de
                {
                    line_fills.push(LineFill { start: ds, end: last_de, ..fill });
                }
            }
            no_wrap_ranges.reserve(inp.no_wrap_ranges.len());
            for &(start, end) in &inp.no_wrap_ranges {
                inp.edit.for_each_display_range_in(map, start as usize, end as usize, |ds, de| {
                    no_wrap_ranges.push((ds, de));
                });
            }
            span_styles.reserve(inp.span_styles.len());
            for s in &inp.span_styles {
                inp.edit.for_each_display_range_in(
                    map,
                    s.start() as usize,
                    s.end() as usize,
                    |ds, de| {
                        span_styles.push(s.with_range(ds, de));
                    },
                );
            }
            span_boxes.reserve(inp.decoration_span_boxes.len());
            for b in &inp.decoration_span_boxes {
                let (mut pending, mut had_prev) = (None, false);
                inp.edit.for_each_display_range_in(map, b.start as usize, b.end as usize, |ds, de| {
                    if let Some((ps, pe)) = pending.replace((ds, de)) {
                        let pl = if had_prev { 0.0 } else { b.style.pad_left() };
                        insert_span_box(&mut span_boxes, ps, pe, b.style.pad_x(pl, 0.0).with_open_edges(had_prev, true));
                        had_prev = true;
                    }
                });
                if let Some((ps, pe)) = pending {
                    let style = if had_prev { b.style.pad_x(0.0, b.style.pad_right()).with_open_edges(true, false) } else { b.style };
                    insert_span_box(&mut span_boxes, ps, pe, style);
                }
            }
        }
        #[cfg(feature = "text-edit")]
        if let Some(cb) = code_box.filter(crate::text::SpanBox::has_effect) {
            for (ds, de) in code_ranges {
                insert_span_box(&mut span_boxes, ds, de, cb);
            }
        }
        let pill_fg = t.cold.pill_colors.and_then(|(_, fg)| fg);
        base_spans.extend(t.cold.pills.iter().filter(|p| p.bare.is_none()).filter_map(|p| {
            Some(Span { start: p.start, end: p.end, color: Some(p.fg.or(pill_fg)?), ..Span::default() })
        }));
        let mut flat = crate::text::flatten_spans(&base_spans);
        for s in &mut flat {
            if s.underline == Some(Color::TRANSPARENT) {
                s.underline = Some(s.color.unwrap_or(t.color));
            }
        }
        t.spans = SharedSpans::from_vec(flat);
        t.cold.strikes = strikes;
        t.cold.double_strikes = double_strikes;
        t.cold.double_underlines = double_underlines;
        t.cold.overlines = overlines;
        t.cold.text_decorations = text_decorations;
        let mut line_widgets = Vec::with_capacity(inp.line_widgets.len());
        if !inp.line_widgets.is_empty() && !inp.edit.is_secure() && !inp.single_line {
            let content = t.display_str(Some(inp));
            let content_len = content.len();
            let widget_map = if needs_widget_map { dmap.as_deref() } else { None };
            for &w in &inp.line_widgets {
                let model_at = (w.at as usize).min(inp.edit.text.len());
                let disp = match widget_map {
                    Some(m) => m.model_to_display(model_at),
                    None => model_at,
                };
                let at = content.floor_char_boundary(disp.min(content_len));
                line_widgets.push(crate::text::LineWidgetRun { at: at as u32, ..w });
            }
        }
        let mut line_layouts = if inp.line_layouts.is_empty() || inp.edit.is_secure() {
            Vec::new()
        } else {
            inp.edit.remap_lines(&inp.line_layouts, crate::text::LineLayout::default())
        };
        let ll_len = crate::text::trim_line_layouts(&line_layouts).len();
        line_layouts.truncate(ll_len);
        super::wrap::merge_no_wrap_ranges(&mut no_wrap_ranges);
        t.cold.line_fills = line_fills;
        t.cold.line_widgets = line_widgets;
        t.cold.line_layouts = line_layouts;
        if t.cold.no_wrap_ranges != no_wrap_ranges {
            t.cold.no_wrap_ranges = no_wrap_ranges;
            t.clear_shape();
        }
        if t.cold.span_styles != span_styles {
            t.cold.span_styles = span_styles;
            t.clear_shape();
        }
        if t.cold.span_boxes != span_boxes {
            t.cold.span_boxes = span_boxes;
            t.clear_shape();
        }
        if blocks.is_empty() {
            if t.cold.get().is_some_and(|c| !c.blocks.is_empty()) {
                t.cold.blocks.clear();
            }
        } else {
            t.cold.blocks = blocks;
        }
        t.cold.soft_breaks = inp.edit.display_soft_breaks();
        // Replace links generated from `Mark::Link` while keeping any explicit `.link(...)` calls.
        t.cold.links = rich_links;
        self.sync_input_highlights();
    }

    #[doc(hidden)] pub fn sync_input_highlights(&mut self) {
        let (Some(inp), Some(t)) = (&self.cold.input, &mut self.text) else { return };
        if inp.highlights.is_empty() || inp.edit.is_masked() {
            if t.cold.get().is_some_and(|c| !c.highlights.is_empty()) {
                t.cold.highlights.clear();
            }
            return;
        }
        if !inp.edit.has_display_transforms() && inp.edit.preedit().is_none() {
            t.cold.highlights.clone_from(&inp.highlights);
            return;
        }
        let dmap = inp.edit.display_map_cow();
        let map = dmap.as_ref();
        let mut highlights = Vec::with_capacity(inp.highlights.len());
        for h in &inp.highlights {
            if h.is_caret() {
                let model_at = inp.edit.text.floor_char_boundary((h.start as usize).min(inp.edit.text.len()));
                let disp = map.model_to_display(model_at) as u32;
                // Keep `authored_start..authored_end` via `..h.clone()` so carets inside concealed
                // or replaced spans preserve their exact authored byte offset on readback.
                highlights.push(crate::text::TextHighlight { start: disp, end: disp, ..h.clone() });
            } else {
                inp.edit.for_each_display_range_in(
                    map,
                    h.start as usize,
                    h.end as usize,
                    |ds, de| {
                        highlights.push(crate::text::TextHighlight { start: ds, end: de, ..h.clone() });
                    },
                );
            }
        }
        t.cold.highlights = highlights;
    }
}

fn insert_span_box(out: &mut Vec<crate::text::SpanBoxRun>, start: u32, end: u32, style: crate::text::SpanBox) {
    if start < end
        && let Some(at) = crate::el::pills::disjoint_insert_at(out, start, end, |b| (b.start, b.end))
    {
        crate::el::pills::insert_at(out, at, crate::text::SpanBoxRun { start, end, style });
    }
}

/// Whether `spans` can be assigned directly to a plain direct-display field's `TextSpec::spans`
/// without flattening or resolving `Color::TRANSPARENT` placeholder underlines.
#[inline]
fn spans_compatible(spans: &SharedSpans) -> bool {
    match spans {
        SharedSpans::Empty | SharedSpans::ColorShared(_, _) | SharedSpans::ColorSharedVec(_) => true,
        SharedSpans::SharedCertified(_, p)
        | SharedSpans::OwnedCertified(_, p)
        | SharedSpans::SharedCertifiedVec(_, p) => p.is_direct_compatible(),
        SharedSpans::Shared(rc) => {
            crate::el::text_spec::spans_already_flat(rc)
                && !rc.iter().any(|s| s.underline == Some(Color::TRANSPARENT))
        }
        SharedSpans::Owned(b) => {
            crate::el::text_spec::spans_already_flat(b)
                && !b.iter().any(|s| s.underline == Some(Color::TRANSPARENT))
        }
    }
}
