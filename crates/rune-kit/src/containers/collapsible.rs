//! Collapsible (`@opencode/ui` components/collapsible): a disclosure trigger row (32 points tall
//! by default, or scaled with [`Collapsible::control_size`]) with an arrow that shows on hover or
//! when open, and content below.
//!
//! The arrow can stay visible ([`Collapsible::arrow_always`]), sit at the row's end
//! ([`Collapsible::arrow_end`]) and take its own size ([`Collapsible::arrow_size`]). Leading
//! status or kind visuals go inside the trigger before the title ([`Collapsible::leading`]),
//! rich title layouts replace the default plain text while keeping the accessible label
//! ([`Collapsible::title_with`]), and interactive controls such as a reset button or a switch go
//! after the trigger in the same header row ([`Collapsible::trailing`]), outside the trigger
//! button so they keep their own presses.

use rune::{Color, El, TextStyle, Tx, col, el, icon, row, spacer, text};

use crate::{Acts, ControlSize, Kit, State};

type TitleRender = Box<dyn FnOnce(TextStyle, Color) -> El>;

struct HeaderMetrics {
    height: f32,
    gap: f32,
    arrow_size: f32,
    arrow_box: f32,
    font: TextStyle,
}

fn header_metrics(k: &Kit, size: Option<ControlSize>) -> HeaderMetrics {
    let Some(size) = size else {
        return HeaderMetrics {
            height: k.disclosure_header_height(),
            gap: 8.0,
            arrow_size: 14.0,
            arrow_box: 24.0,
            font: k.ty.text_small_medium,
        };
    };
    let height = crate::tokens::metrics::non_neg(k.button_metrics(size).height);
    let (gap, arrow_size, arrow_box, font) = match size {
        ControlSize::Mini => (4.0, 10.0, 16.0, k.ty.small_medium),
        ControlSize::Small => (6.0, 12.0, 16.0, k.ty.small_medium),
        ControlSize::Regular => (6.0, 12.0, 20.0, k.ty.text_small_medium),
        ControlSize::Large | ControlSize::ExtraLarge => (8.0, 14.0, 24.0, k.ty.text_small_medium),
    };
    HeaderMetrics { height, gap, arrow_size, arrow_box, font }
}

pub struct Collapsible {
    title: String,
    title_el: Option<TitleRender>,
    open: bool,
    ghost: bool,
    arrow_always: bool,
    arrow_end: bool,
    arrow_size: Option<f32>,
    size: Option<ControlSize>,
    leading: Vec<El>,
    trailing: Vec<El>,
    content: Vec<El>,
    state: State,
    acts: Acts,
}

impl Collapsible {
    pub fn new(title: impl Into<String>, open: bool) -> Collapsible {
        Collapsible {
            title: title.into(),
            title_el: None,
            open,
            ghost: false,
            arrow_always: false,
            arrow_end: false,
            arrow_size: None,
            size: None,
            leading: Vec::new(),
            trailing: Vec::new(),
            content: Vec::new(),
            state: State::Rest,
            acts: Acts::default(),
        }
    }
    pub fn ghost(mut self) -> Self {
        self.ghost = true;
        self
    }
    /// Scales the header row to a [`ControlSize`], taking its height from `Kit::metrics.button`
    /// (`Mini` 16 pt, `Small` 20 pt, `Regular` 24 pt, `Large` 28 pt, `ExtraLarge` 36 pt by
    /// default) so headers line up with neighbouring buttons at the same size. Compact sizes also
    /// scale the header gap, title font, and default arrow box so disclosure rows fit cleanly in
    /// dense lists and notice cards. Without this call, the header stays at
    /// `Kit::metrics.disclosure_header_height` (32 pt by default).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = Some(size);
        self
    }
    /// Draws the arrow while closed and not hovered too, so a closed section reads as one that
    /// opens. By default the arrow shows only when open or under the pointer.
    pub fn arrow_always(mut self) -> Self {
        self.arrow_always = true;
        self
    }
    /// Puts the arrow at the end of the trigger row (before any [`Collapsible::trailing`]
    /// content) instead of right after the title.
    pub fn arrow_end(mut self) -> Self {
        self.arrow_end = true;
        self
    }
    /// The arrow icon's size in points; else `14.0` (or `10.0` / `12.0` at compact
    /// [`Collapsible::control_size`]s). Its box stays at least the size's arrow box (`24.0` by
    /// default, `16.0` for `Mini`/`Small`, `20.0` for `Regular`), or the icon's size when larger.
    pub fn arrow_size(mut self, size: f32) -> Self {
        self.arrow_size = Some(crate::tokens::metrics::non_neg(size));
        self
    }
    /// Adds leading content inside the trigger row before the title, such as a status spinner,
    /// checkmark, or kind icon. Unlike [`Collapsible::trailing`], it sits inside the trigger so
    /// pressing it toggles the section, and is hidden from the accessibility tree so the trigger
    /// keeps the plain [`Collapsible::new`] title as its accessible label.
    pub fn leading(mut self, e: El) -> Self {
        self.leading.push(e);
        self
    }
    /// Draws the title with `f`, given the font and ink colour the header would set its text in:
    /// a rich label with styled spans, a muted path, or an inline summary. The string given to
    /// [`Collapsible::new`] stays the accessible label for the trigger and opened content region.
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit::{Collapsible, ControlSize, Kit};
    /// # let k = Kit::neutral(true);
    /// let muted = k.c.text_muted;
    /// # let _ =
    /// Collapsible::new("Read lib.rs — 42 lines", false)
    ///     .control_size(ControlSize::Small)
    ///     .title_with(move |font, ink| {
    ///         row()
    ///             .gap(6.0)
    ///             .center_y()
    ///             .child(text("Read lib.rs").font(font).color(ink))
    ///             .child(text("42 lines").font(font).color(muted))
    ///     })
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn title_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.title_el = Some(Box::new(f));
        self
    }
    /// Adds content at the end of the header row, such as a reset button or a switch. It sits
    /// beside the trigger, not inside it, so pressing it does not toggle the section.
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing.push(e);
        self
    }
    pub fn child(mut self, c: El) -> Self {
        self.content.push(c);
        self
    }
    crate::controls::state_setters!();
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let m = header_metrics(k, self.size);
        let show = self.arrow_always || self.open || self.state == State::Hover;
        let arrow_size = self.arrow_size.unwrap_or(m.arrow_size);
        let arrow_box = arrow_size.max(m.arrow_box);
        let glyph = if self.open { k.glyph.triangle_down } else { k.glyph.triangle_right };
        let arrow = el()
            .key("arrow")
            .size(arrow_box, arrow_box)
            .center()
            .opacity(if show { 1.0 } else { 0.0 })
            .child(icon(glyph, arrow_size).color(c.icon_weaker));
        let enabled = self.state != State::Disabled;
        let title = match self.title_el {
            Some(f) => f(m.font, c.std_text),
            None => text(self.title.clone()).key("title").font(m.font).color(c.std_text),
        };
        let mut inner = row().gap(m.gap).center_y();
        if !self.leading.is_empty() {
            inner = inner.child(row().key("leading").gap(m.gap).center_y().children(self.leading));
        }
        inner = inner.child(title);
        inner = if self.arrow_end { inner.w_full().child(spacer()).child(arrow) } else { inner.child(arrow) };
        let has_trailing = !self.trailing.is_empty();
        let trigger = disclosure_trigger(k, &self.title, self.open, enabled, m.height, 2.0, self.acts, |base| {
            let trigger = if has_trailing { base.grow(1.0).min_w(0.0) } else { base.w_full() };
            trigger.radius(k.radius_sm()).child(inner.a11y_hidden())
        });
        let header = if has_trailing {
            let trailing = row().key("trailing").gap(m.gap).center_y().children(self.trailing);
            row().key("header").w_full().h(m.height).gap(m.gap).center_y().child(trigger).child(trailing)
        } else {
            trigger
        };
        let mut root = col().role("group").w_full().radius(k.radius_md()).child(header);
        if self.open {
            root = root.child(col().key("content").role("region").label(self.title).w_full().children(self.content));
        }
        root
    }
}

/// Shared accessible trigger row for disclosure controls (`Collapsible`, `AccordionItem`):
/// keyed `"trigger"`, button role, accessible label, expanded/focusable/disabled flags,
/// header height, vertical centering, focus ring, and press handlers.
#[allow(clippy::too_many_arguments)]
pub(super) fn disclosure_trigger(
    k: &Kit,
    title: &str,
    expanded: bool,
    enabled: bool,
    height: f32,
    ring_offset: f32,
    acts: Acts,
    decorate: impl FnOnce(El) -> El,
) -> El {
    let base = row()
        .key("trigger")
        .role("button")
        .label(title)
        .expanded(expanded)
        .focusable(enabled)
        .disabled(!enabled)
        .h(height)
        .center_y();
    let trigger = k.focus_ring(decorate(base), 2.0, ring_offset);
    acts.apply(trigger, enabled)
}
