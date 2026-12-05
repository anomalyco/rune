//! Input pill builders, and keeping a field's pills and rich marks in step with its text.

use super::*;

impl El {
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
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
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
    pub(in crate::el) fn sync_input_pills(&mut self) {
        let (Some(inp), Some(t)) = (&self.cold.input, &mut self.text) else { return };
        if inp.edit.is_plain() {
            t.cold.pills.clear();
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
                crate::text::PillChip { start, end, icon, icon_anim_rate: st.icon_anim_rate, icon_playback: st.icon_playback, image, bg: st.bg, fg: st.fg, ring: st.ring, radius: st.radius, pad_x: st.pad_x, margin_x: st.margin_x, bare: None }
            })
            .collect();
    }
    pub(crate) fn sync_input_rich(&mut self) {
        let (Some(inp), Some(t)) = (&self.cold.input, &mut self.text) else { return };
        t.cold.rich_style = Some(inp.rich_style);
        t.cold.code_block_style = inp.code_block_style;
        if inp.edit.is_plain()
            && inp.decorations.is_empty()
            && inp.decoration_strikes.is_empty()
            && inp.decoration_double_strikes.is_empty()
            && inp.decoration_double_underlines.is_empty()
            && inp.decoration_overlines.is_empty()
            && inp.line_fills.is_empty()
            && inp.line_widgets.is_empty()
            && inp.line_layouts.is_empty()
        {
            // A plain field lays out and draws exactly as before rich editing existed.
            t.spans.clear();
            t.cold.strikes.clear();
            t.cold.double_strikes.clear();
            t.cold.double_underlines.clear();
            t.cold.overlines.clear();
            t.cold.line_fills.clear();
            t.cold.line_widgets.clear();
            t.cold.line_layouts.clear();
            t.cold.blocks.clear();
            t.cold.soft_breaks.clear();
            t.cold.pills.clear();
            return;
        }
        let (mut base_spans, mut strikes, rich_links, blocks) =
            inp.edit.rich_display_specs(t.style, inp.rich_style);
        for d in &inp.decorations {
            for (ds, de) in inp.edit.map_range_to_display(d.start as usize, d.end as usize) {
                let mut sp = d.clone();
                sp.start = ds;
                sp.end = de;
                base_spans.push(sp);
            }
        }
        for &(start, end, color) in &inp.decoration_strikes {
            for (ds, de) in inp.edit.map_range_to_display(start as usize, end as usize) {
                strikes.push((ds, de, color));
            }
        }
        let mut double_strikes = Vec::with_capacity(inp.decoration_double_strikes.len());
        for &(start, end, color) in &inp.decoration_double_strikes {
            for (ds, de) in inp.edit.map_range_to_display(start as usize, end as usize) {
                double_strikes.push((ds, de, color));
            }
        }
        let mut double_underlines = Vec::with_capacity(inp.decoration_double_underlines.len());
        for &(start, end, color) in &inp.decoration_double_underlines {
            for (ds, de) in inp.edit.map_range_to_display(start as usize, end as usize) {
                double_underlines.push((ds, de, color));
            }
        }
        let mut overlines = Vec::with_capacity(inp.decoration_overlines.len());
        for &(start, end, color) in &inp.decoration_overlines {
            for (ds, de) in inp.edit.map_range_to_display(start as usize, end as usize) {
                overlines.push((ds, de, color));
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
        let mut line_fills = Vec::with_capacity(inp.line_fills.len());
        for &fill in &inp.line_fills {
            if !fill.is_visible() {
                continue;
            }
            let mapped = inp.edit.map_range_to_display(fill.start as usize, fill.end as usize);
            if let (Some(&(ds, _)), Some(&(_, de))) = (mapped.first(), mapped.last())
                && ds < de
            {
                line_fills.push(LineFill { start: ds, end: de, ..fill });
            }
        }
        t.spans = flat;
        t.cold.strikes = strikes;
        t.cold.double_strikes = double_strikes;
        t.cold.double_underlines = double_underlines;
        t.cold.overlines = overlines;
        let mut line_widgets = Vec::with_capacity(inp.line_widgets.len());
        if !inp.line_widgets.is_empty() && !inp.edit.is_secure() && !inp.single_line {
            let content_len = t.content.len();
            let dmap = (inp.edit.has_concealed() || inp.edit.preedit().is_some()).then(|| inp.edit.display_map());
            for &w in &inp.line_widgets {
                let model_at = (w.at as usize).min(inp.edit.text.len());
                let disp = match &dmap {
                    Some(m) => m.model_to_display(model_at),
                    None => model_at,
                };
                let at = t.content.floor_char_boundary(disp.min(content_len));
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
        t.cold.line_fills = line_fills;
        t.cold.line_widgets = line_widgets;
        t.cold.line_layouts = line_layouts;
        t.cold.blocks = blocks;
        t.cold.soft_breaks = inp.edit.display_soft_breaks();
        // Replace links generated from `Mark::Link` while keeping any explicit `.link(...)` calls.
        t.cold.links = rich_links;
    }
}
