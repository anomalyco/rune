//! Accordion (`@opencode/ui` data-display/accordion): bordered stacked triggers whose content
//! opens below, sharing borders, with rounded outer corners.

use std::f32::consts::PI;
use std::rc::Rc;

use rune::{Color, El, Icon, Key, KeyHandler, Mods, TextStyle, Tx, col, icon, row, spacer, text};

use crate::headless::Disclosure;
use crate::tokens::metrics::non_neg;
use crate::{FocusRingMetrics, Kit, State};

type TitleRender = Box<dyn FnOnce(TextStyle, Color) -> El>;

pub struct AccordionItem {
    key: Option<String>,
    title: String,
    a11y_label: Option<String>,
    title_el: Option<TitleRender>,
    leading: Vec<El>,
    inline_trailing: Vec<El>,
    trailing: Vec<El>,
    chevron: Option<bool>,
    chevron_icon: Option<&'static Icon>,
    chevron_color: Option<Color>,
    header_fill: Option<Color>,
    content_fill: Option<Color>,
    wrap_title: bool,
    grow_header: bool,
    expanded: bool,
    content: Vec<El>,
    state: State,
    disclosure: Disclosure,
}

impl AccordionItem {
    pub fn new(title: impl Into<String>) -> AccordionItem {
        AccordionItem {
            key: None,
            title: title.into(),
            a11y_label: None,
            title_el: None,
            leading: Vec::new(),
            inline_trailing: Vec::new(),
            trailing: Vec::new(),
            chevron: None,
            chevron_icon: None,
            chevron_color: None,
            header_fill: None,
            content_fill: None,
            wrap_title: false,
            grow_header: false,
            expanded: false,
            content: Vec::new(),
            state: State::Rest,
            disclosure: Disclosure::new("", false).trigger_key("trigger").content_key("content"),
        }
    }
    /// Sets a stable element key for this item container (default `"item{index}"`). Blank keys
    /// fall back to the default index-based key.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = crate::nonblank(key);
        self
    }
    /// Overrides the accessible name on the disclosure trigger and expanded content region. Blank
    /// values clear the override and fall back to the [`AccordionItem::new`] title.
    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = crate::nonblank(label);
        self
    }
    /// Renders a custom title element with the header's resolved font and ink colour. The string
    /// passed to [`AccordionItem::new`] stays the accessible label unless overridden with
    /// [`AccordionItem::a11y_label`].
    pub fn title_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.title_el = Some(Box::new(f));
        self
    }
    /// Adds leading content inside the trigger row before the title (such as a status icon or
    /// badge). Pressing it toggles the item; it is hidden from the accessibility tree so the
    /// trigger keeps a single concise accessible name.
    pub fn leading(mut self, e: El) -> Self {
        self.leading.push(e);
        self
    }
    /// Adds content immediately after the trigger inside the header row (before the flex spacer
    /// and any [`AccordionItem::trailing`] controls). Kept as a sibling of the `role="button"`
    /// trigger so interactive controls never nest inside the button.
    pub fn inline_trailing(mut self, e: El) -> Self {
        self.inline_trailing.push(e);
        self
    }
    /// Adds content at the end of the header row, as a sibling of the `role="button"` trigger so
    /// pressing it does not toggle the section.
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing.push(e);
        self
    }
    /// Overrides whether this item draws a trailing disclosure chevron.
    pub fn chevron(mut self, show: bool) -> Self {
        self.chevron = Some(show);
        self
    }
    /// Sets a custom disclosure chevron glyph for this item (defaults to `k.glyph.chevron_down`).
    pub fn chevron_icon(mut self, glyph: &'static Icon) -> Self {
        self.chevron_icon = Some(glyph);
        self
    }
    /// Sets a custom ink colour for this item's disclosure chevron (defaults to `k.c.icon_weaker`).
    pub fn chevron_color(mut self, color: Color) -> Self {
        self.chevron_color = Some(color);
        self
    }
    /// Overrides the resting background fill of this item's header.
    pub fn header_fill(mut self, color: Color) -> Self {
        self.header_fill = Some(color);
        self
    }
    /// Overrides the background fill of this item's expanded content box.
    pub fn content_fill(mut self, color: Color) -> Self {
        self.content_fill = Some(color);
        self
    }
    /// Wraps the default plain title onto multiple lines when it exceeds the available width and
    /// enables [`AccordionItem::grow_header`].
    pub fn wrap(mut self) -> Self {
        self.wrap_title = true;
        self.grow_header = true;
        self
    }
    /// Lets the header row grow taller than `Kit::metrics.disclosure_header_height` when a
    /// wrapping or custom title spans multiple lines.
    pub fn grow_header(mut self) -> Self {
        self.grow_header = true;
        self
    }
    pub fn expanded(mut self, e: bool) -> Self {
        self.expanded = e;
        self.disclosure = self.disclosure.open(e);
        self
    }
    pub fn child(mut self, c: El) -> Self {
        self.content.push(c);
        self
    }
    crate::controls::state_setters!();
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.disclosure = self.disclosure.on_toggle(f);
        self
    }
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.disclosure = self.disclosure.on_toggle_tx(f);
        self
    }
}

pub struct Accordion {
    items: Vec<AccordionItem>,
    width: Option<f32>,
    gap: Option<f32>,
    chevron: Option<bool>,
    radius: Option<f32>,
    border_width: Option<f32>,
    border_color: Option<Color>,
    header_padding: Option<(f32, f32)>,
    header_fill: Option<Color>,
    content_fill: Option<Color>,
    heading_level: u8,
}

impl Accordion {
    pub fn new() -> Accordion {
        Accordion {
            items: Vec::new(),
            width: None,
            gap: None,
            chevron: None,
            radius: None,
            border_width: None,
            border_color: None,
            header_padding: None,
            header_fill: None,
            content_fill: None,
            heading_level: 3,
        }
    }
    pub fn item(mut self, i: AccordionItem) -> Self {
        self.items.push(i);
        self
    }
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }
    /// Vertical gap in points between items (`0.0` stacks items with shared borders; positive
    /// values separate items into rounded cards and disable `-border_width` overlap).
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = Some(non_neg(points));
        self
    }
    /// Enables or disables the trailing disclosure chevron on all items (unless overridden per
    /// item with [`AccordionItem::chevron`]).
    pub fn chevron(mut self, show: bool) -> Self {
        self.chevron = Some(show);
        self
    }
    /// Overrides the corner radius in points (defaults to `Kit::metrics.accordion.radius` /
    /// `k.radius.lg`).
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(non_neg(radius));
        self
    }
    /// Overrides border width and colour (`width == 0.0` removes borders and disables `-bw`
    /// overlap).
    pub fn border(mut self, width: f32, color: Color) -> Self {
        self.border_width = Some(non_neg(width));
        self.border_color = Some(color);
        self
    }
    /// Overrides horizontal and vertical header padding in points (defaults to `12.0, 8.0`).
    pub fn header_padding(mut self, x: f32, y: f32) -> Self {
        self.header_padding = Some((non_neg(x), non_neg(y)));
        self
    }
    /// Overrides the resting background fill of every item header.
    pub fn header_fill(mut self, color: Color) -> Self {
        self.header_fill = Some(color);
        self
    }
    /// Overrides the background fill of every expanded content box.
    pub fn content_fill(mut self, color: Color) -> Self {
        self.content_fill = Some(color);
        self
    }
    /// Sets the ARIA heading level (`1..=6`, default `3`) on each item's `role="heading"` wrapper
    /// around its trigger button (clamped to `1..=6`).
    pub fn heading_level(mut self, level: u8) -> Self {
        self.heading_level = level.clamp(1, 6);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let m = k.accordion_metrics();
        let r = self.radius.unwrap_or(m.radius);
        let gap = self.gap.unwrap_or(m.gap);
        let bw = self.border_width.unwrap_or(m.border_width);
        let border_color = self.border_color.or(m.border_color).unwrap_or(c.border_base);
        let (pad_x, pad_y) = self.header_padding.unwrap_or((m.header_padding_x, m.header_padding_y));
        let default_chevron = self.chevron.unwrap_or(m.chevron);
        let default_header_fill = self.header_fill.or(m.header_fill).unwrap_or(c.bg_base);
        let default_content_fill = self.content_fill.or(m.content_fill).unwrap_or(c.layer_01);
        let overlap = bw > 0.0 && gap == 0.0;
        let header_h = k.disclosure_header_height();
        let heading_level = u32::from(self.heading_level);
        let n = self.items.len();
        let item_keys: Vec<String> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| item.key.clone().unwrap_or_else(|| format!("item{i}")))
            .collect();
        let enabled_items: Rc<[(String, bool)]> = self
            .items
            .iter()
            .zip(&item_keys)
            .filter_map(|(item, key)| {
                let has_siblings = !item.inline_trailing.is_empty() || !item.trailing.is_empty();
                (item.state != State::Disabled).then(|| (key.clone(), has_siblings))
            })
            .collect::<Vec<_>>()
            .into();
        let mut enabled_pos = 0usize;
        let mut root = col().role("group").items_stretch();
        if gap > 0.0 {
            root = root.gap(gap);
        }
        root = match self.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        };
        for (i, (item, item_key)) in self.items.into_iter().zip(item_keys).enumerate() {
            let (first, last) = (i == 0, i + 1 == n);
            let top = if gap > 0.0 || first { r } else { 0.0 };
            let bottom = if (gap > 0.0 || last) && !item.expanded { r } else { 0.0 };
            let content_bottom = if gap > 0.0 || last { r } else { 0.0 };
            let enabled = item.state != State::Disabled;
            let nav = if enabled {
                let pos = enabled_pos;
                enabled_pos += 1;
                (enabled_items.len() > 1).then(|| header_nav_handler(Rc::clone(&enabled_items), pos))
            } else {
                None
            };
            let show_chevron = item.chevron.unwrap_or(default_chevron);
            let hdr_base = item.header_fill.unwrap_or(default_header_fill);
            let hdr_fill = if item.state == State::Hover { c.hover } else { hdr_base };
            let cnt_fill = item.content_fill.unwrap_or(default_content_fill);
            let a11y_label = item.a11y_label.unwrap_or_else(|| item.title.clone());
            let title_node = match item.title_el {
                Some(f) => f(k.ty.text_small, c.text_base).a11y_hidden(),
                None => {
                    let t = text(item.title).key("title").font(k.ty.text_small).color(c.text_base).a11y_hidden();
                    if item.wrap_title { t.wrap().shrink().min_w(0.0) } else { t }
                }
            };
            let chevron_el = show_chevron.then(|| {
                let glyph = item.chevron_icon.unwrap_or(k.glyph.chevron_down);
                let col = item.chevron_color.unwrap_or(c.icon_weaker);
                icon(glyph, k.text_size(14.0))
                    .key("chevron")
                    .color(col)
                    .icon_rotation(if item.expanded { PI } else { 0.0 })
                    .token_motion(k.motion.disclosure)
                    .a11y_hidden()
            });
            let has_siblings = !item.inline_trailing.is_empty() || !item.trailing.is_empty();
            let make_content = || {
                let mut box_el = col().corners([0.0, 0.0, content_bottom, content_bottom]).fill(cnt_fill);
                if bw > 0.0 {
                    box_el = box_el.border(bw, border_color).mt(-bw).pt(bw);
                }
                box_el.children(item.content)
            };
            let (header, content) = if !has_siblings {
                let mut trigger_el = if item.grow_header { row().min_h(header_h) } else { row().h(header_h) }
                    .center_y()
                    .px(pad_x)
                    .py(pad_y)
                    .justify_between()
                    .gap(8.0)
                    .corners([top, top, bottom, bottom])
                    .fill(hdr_fill)
                    .token_motion(k.motion.control);
                if bw > 0.0 {
                    trigger_el = trigger_el.border(bw, border_color);
                }
                if !item.leading.is_empty() {
                    let mut group = row()
                        .key("leading-title")
                        .gap(8.0)
                        .center_y()
                        .child(row().key("leading").gap(8.0).center_y().children(item.leading).a11y_hidden())
                        .child(title_node);
                    if item.grow_header {
                        group = group.shrink().min_w(0.0);
                    }
                    trigger_el = trigger_el.child(group);
                } else {
                    trigger_el = trigger_el.child(title_node);
                }
                if let Some(chev) = chevron_el {
                    trigger_el = trigger_el.child(chev);
                }
                if item.state == State::Rest {
                    trigger_el = k.apply_hover_motion(trigger_el.hover(c.hover));
                }
                let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
                let trigger_el = k.focus_ring(trigger_el, fr.width, fr.offset);
                let (mut trigger, content) = item
                    .disclosure
                    .label(a11y_label)
                    .disabled(!enabled)
                    .trigger(trigger_el)
                    .content_with(make_content)
                    .build_parts();
                if let Some(handler) = nav {
                    trigger = trigger.chain_on_key_handler(handler);
                }
                let heading = col().key("heading").role("heading").level(heading_level).items_stretch().child(trigger);
                (heading, content)
            } else {
                let mut trigger_el = row().center_y().gap(8.0);
                if item.inline_trailing.is_empty() {
                    trigger_el = trigger_el.grow(1.0).min_w(0.0);
                } else if item.grow_header {
                    trigger_el = trigger_el.shrink().min_w(0.0);
                }
                if !item.leading.is_empty() {
                    trigger_el = trigger_el
                        .child(row().key("leading").gap(8.0).center_y().children(item.leading).a11y_hidden());
                }
                trigger_el = trigger_el.child(title_node);
                let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
                let trigger_el = k.focus_ring(trigger_el.radius(k.radius_sm()), fr.width, fr.offset);
                let (mut trigger, content) = item
                    .disclosure
                    .label(a11y_label)
                    .disabled(!enabled)
                    .trigger(trigger_el)
                    .content_with(make_content)
                    .build_parts();
                if let Some(handler) = nav {
                    trigger = trigger.chain_on_key_handler(handler);
                }
                let mut hdr = if item.grow_header { row().min_h(header_h) } else { row().h(header_h) }
                    .key("header")
                    .w_full()
                    .center_y()
                    .px(pad_x)
                    .py(pad_y)
                    .gap(8.0)
                    .corners([top, top, bottom, bottom])
                    .fill(hdr_fill)
                    .token_motion(k.motion.control);
                if bw > 0.0 {
                    hdr = hdr.border(bw, border_color);
                }
                if item.state == State::Rest {
                    hdr = k.apply_hover_motion(hdr.hover(c.hover));
                }
                let mut heading = row().key("heading").role("heading").level(heading_level).center_y();
                if item.inline_trailing.is_empty() {
                    heading = heading.grow(1.0).min_w(0.0);
                } else if item.grow_header {
                    heading = heading.shrink().min_w(0.0);
                }
                hdr = hdr.child(heading.child(trigger));
                if !item.inline_trailing.is_empty() {
                    hdr = hdr
                        .child(row().key("inline-trailing").gap(6.0).center_y().children(item.inline_trailing))
                        .child(spacer());
                }
                if !item.trailing.is_empty() {
                    hdr = hdr.child(row().key("trailing").gap(6.0).center_y().children(item.trailing));
                }
                if let Some(chev) = chevron_el {
                    hdr = hdr.child(chev);
                }
                (hdr, content)
            };
            let mut e = col().key(item_key).items_stretch().child(header);
            if i > 0 && overlap {
                e = e.mt(-bw);
            }
            if let Some(content) = content {
                // The content's own top border would double the trigger's (both translucent):
                // draw it one point up and clip that row away, as CSS's `border-top: 0` does.
                e = e.child(col().key("content-clip").clip_soft(0.0).child(content));
            }
            root = root.child(e);
        }
        root
    }
}

fn push_encoded_segment(out: &mut String, key: &str) {
    let b = key.as_bytes();
    let is_num = b.len() > 1 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_digit);
    let is_portal = b.len() >= 2 && b[0] == b'#' && b[1] == b'p' && b[2..].iter().all(u8::is_ascii_digit);
    let needs_escape =
        b.is_empty() || b.contains(&b'/') || (b[0] == b'#' && (b.get(1) == Some(&b'!') || is_num || is_portal));
    if !out.is_empty() {
        out.push('/');
    }
    if !needs_escape {
        out.push_str(key);
        return;
    }
    out.push_str("#!");
    let mut start = 0;
    for (i, &byte) in b.iter().enumerate() {
        let repl = match byte {
            b'/' => "%2F",
            b'%' => "%25",
            _ => continue,
        };
        out.push_str(&key[start..i]);
        out.push_str(repl);
        start = i + 1;
    }
    out.push_str(&key[start..]);
}

fn header_nav_handler(enabled_items: Rc<[(String, bool)]>, pos: usize) -> KeyHandler {
    KeyHandler::from_erased(move |_, ev, tx| {
        if ev.mods != Mods::default() {
            return false;
        }
        let len = enabled_items.len();
        let next = match &ev.key {
            Key::Down => (pos + 1) % len,
            Key::Up => (pos + len - 1) % len,
            Key::Home => 0,
            Key::End => len - 1,
            _ => return false,
        };
        let cur_suffix = if enabled_items[pos].1 { "/header/heading/trigger" } else { "/heading/trigger" };
        let (next_key, next_siblings) = &enabled_items[next];
        let next_suffix = if *next_siblings { "/header/heading" } else { "/heading" };
        let scoped = tx.focused_path().and_then(|path| {
            let item_path = path.strip_suffix(cur_suffix)?;
            let (acc_path, _) = item_path.rsplit_once('/')?;
            let mut out = String::with_capacity(acc_path.len() + 1 + next_key.len() + next_suffix.len());
            out.push_str(acc_path);
            push_encoded_segment(&mut out, next_key);
            out.push_str(next_suffix);
            Some(out)
        });
        match scoped {
            Some(scope) => tx.focus_in_path(scope, "trigger", true),
            None => tx.focus_in(next_key.as_str(), "trigger", true),
        }
        true
    })
}

impl Default for Accordion {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "accordion_tests.rs"]
mod tests;
