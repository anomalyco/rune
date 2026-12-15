//! Collapsible (`@opencode/ui` components/collapsible): a disclosure trigger row (32 points tall
//! by default, or scaled with [`Collapsible::control_size`]) with an arrow that shows on hover or
//! when open, and content below.
//!
//! The arrow can stay visible ([`Collapsible::arrow_always`]), sit at the row's start
//! ([`Collapsible::arrow_start`]) or end ([`Collapsible::arrow_end`]), and take its own size
//! ([`Collapsible::arrow_size`]). Multi-line titles can wrap cleanly and expand the header past
//! its minimum height ([`Collapsible::wrap`], [`Collapsible::grow_header`]). Leading status or
//! kind visuals go inside the trigger before the title ([`Collapsible::leading`]), rich title
//! layouts replace the default plain text while keeping or overriding the accessible label
//! ([`Collapsible::title_with`], [`Collapsible::a11y_label`]), and interactive controls such as a
//! reset button or a switch go after the trigger in the same header row
//! ([`Collapsible::trailing`]), outside the trigger button so they keep their own presses.

use std::f32::consts::FRAC_PI_2;

use rune::{Color, El, TextStyle, Tx, col, el, icon, row, spacer, text};

use crate::headless::Disclosure;
use crate::{ControlSize, Kit, State};

type TitleRender = Box<dyn FnOnce(TextStyle, Color) -> El>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ArrowPlace {
    #[default]
    AfterTitle,
    Start,
    End,
}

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
            arrow_size: k.text_size(14.0),
            arrow_box: k.text_size(24.0),
            font: k.ty.text_small_medium,
        };
    };
    let height = crate::tokens::metrics::non_neg(k.button_metrics(size).height);
    let (gap, arrow_size, arrow_box, font) = match size {
        ControlSize::Mini => (4.0, k.text_size(10.0), k.text_size(16.0), k.ty.small_medium),
        ControlSize::Small => (6.0, k.text_size(12.0), k.text_size(16.0), k.ty.small_medium),
        ControlSize::Regular => (6.0, k.text_size(12.0), k.text_size(20.0), k.ty.text_small_medium),
        ControlSize::Large | ControlSize::ExtraLarge => {
            (8.0, k.text_size(14.0), k.text_size(24.0), k.ty.text_small_medium)
        }
    };
    HeaderMetrics { height, gap, arrow_size, arrow_box, font }
}

pub struct Collapsible {
    title: String,
    a11y_label: Option<String>,
    title_el: Option<TitleRender>,
    open: bool,
    ghost: bool,
    arrow_always: bool,
    arrow_place: ArrowPlace,
    grow_header: bool,
    wrap_title: bool,
    arrow_size: Option<f32>,
    size: Option<ControlSize>,
    leading: Vec<El>,
    trailing: Vec<El>,
    content: Vec<El>,
    state: State,
    disclosure: Disclosure,
}

impl Collapsible {
    #[inline]
    pub fn new(title: impl Into<String>, open: bool) -> Collapsible {
        Collapsible::new_inner(title.into(), open)
    }

    fn new_inner(title: String, open: bool) -> Collapsible {
        Collapsible {
            title,
            a11y_label: None,
            title_el: None,
            open,
            ghost: false,
            arrow_always: false,
            arrow_place: ArrowPlace::default(),
            grow_header: false,
            wrap_title: false,
            arrow_size: None,
            size: None,
            leading: Vec::new(),
            trailing: Vec::new(),
            content: Vec::new(),
            state: State::Rest,
            disclosure: Disclosure::new("", open).trigger_key("trigger").content_key("content"),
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
    /// Puts the arrow at the start of the trigger row (before any [`Collapsible::leading`]
    /// content and the title) instead of right after the title. Mirrors automatically in
    /// right-to-left layouts; calling this after [`Collapsible::arrow_end`] moves the arrow to
    /// the start.
    pub fn arrow_start(mut self) -> Self {
        self.arrow_place = ArrowPlace::Start;
        self
    }
    /// Puts the arrow at the end of the trigger row (before any [`Collapsible::trailing`]
    /// content) instead of right after the title. Calling this after [`Collapsible::arrow_start`]
    /// moves the arrow to the end.
    pub fn arrow_end(mut self) -> Self {
        self.arrow_place = ArrowPlace::End;
        self
    }
    /// Lets the header row grow taller than its minimum height (`Kit::metrics.disclosure_header_height`
    /// or the active [`Collapsible::control_size`] height) when a wrapping title or custom
    /// [`Collapsible::title_with`] spans multiple lines, while keeping single-line headers at the
    /// exact minimum height. Also allows the trigger and inner header row to shrink horizontally
    /// so wrapping titles break lines cleanly without crushing the arrow or [`Collapsible::trailing`]
    /// controls.
    pub fn grow_header(mut self) -> Self {
        self.grow_header = true;
        self
    }
    /// Wraps the default plain title onto multiple lines when it exceeds the available header
    /// width, and enables [`Collapsible::grow_header`] so the header grows to fit. When
    /// [`Collapsible::title_with`] provides a custom title, the header still grows while the
    /// custom title keeps control of its own wrapping.
    pub fn wrap(mut self) -> Self {
        self.wrap_title = true;
        self.grow_header = true;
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
    /// Overrides the accessible name on the disclosure trigger and opened content region,
    /// independent of the visible title passed to [`Collapsible::new`] or rendered by
    /// [`Collapsible::title_with`]. Blank values clear the override and fall back to the
    /// [`Collapsible::new`] title.
    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = crate::nonblank(label);
        self
    }
    /// Draws the title with `f`, given the font and ink colour the header would set its text in:
    /// a rich label with styled spans, a muted path, or an inline summary. The string given to
    /// [`Collapsible::new`] stays the accessible label for the trigger and opened content region
    /// unless overridden with [`Collapsible::a11y_label`].
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit_core::{Collapsible, ControlSize, Kit};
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
        self.disclosure = self.disclosure.on_toggle(f);
        self
    }
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.disclosure = self.disclosure.on_toggle_tx(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let m = header_metrics(k, self.size);
        let show = self.arrow_always || self.open || self.state == State::Hover;
        let arrow_size = self.arrow_size.unwrap_or(m.arrow_size);
        let arrow_box = arrow_size.max(m.arrow_box);
        let arrow = el()
            .key("arrow")
            .size(arrow_box, arrow_box)
            .center()
            .opacity(if show { 1.0 } else { 0.0 })
            .child(
                icon(k.glyph.triangle_right, arrow_size)
                    .color(c.icon_weaker)
                    .icon_rotation(if self.open { FRAC_PI_2 } else { 0.0 })
                    // A collapsed disclosure points along the line: right in LTR, left in RTL.
                    .mirror_in_rtl()
                    .token_motion(k.motion.disclosure),
            );
        let enabled = self.state != State::Disabled;
        let title = match self.title_el {
            Some(f) => f(m.font, c.std_text),
            None => {
                let t = text(self.title.clone()).key("title").font(m.font).color(c.std_text);
                if self.wrap_title { t.wrap().shrink().min_w(0.0) } else { t }
            }
        };
        let leading =
            (!self.leading.is_empty()).then(|| row().key("leading").gap(m.gap).center_y().children(self.leading));
        let mut inner = row().gap(m.gap).center_y();
        match self.arrow_place {
            ArrowPlace::Start => {
                inner = inner.child(arrow);
                if let Some(leading) = leading {
                    inner = inner.child(leading);
                }
                inner = inner.child(title);
            }
            ArrowPlace::AfterTitle => {
                if let Some(leading) = leading {
                    inner = inner.child(leading);
                }
                inner = inner.child(title).child(arrow);
            }
            ArrowPlace::End => {
                if let Some(leading) = leading {
                    inner = inner.child(leading);
                }
                inner = inner.w_full().child(title).child(spacer()).child(arrow);
                if self.grow_header {
                    inner = inner.min_w(0.0);
                }
            }
        }
        if self.grow_header && self.arrow_place != ArrowPlace::End {
            inner = inner.shrink().min_w(0.0);
        }
        let has_trailing = !self.trailing.is_empty();
        let trigger_base = if self.grow_header { row().min_h(m.height) } else { row().h(m.height) }.center_y();
        let trigger_base = if has_trailing {
            let t = trigger_base.grow(1.0).min_w(0.0);
            if self.grow_header { t.shrink().min_w(0.0) } else { t }
        } else {
            trigger_base.w_full()
        };
        let trigger_el = k.focus_ring(trigger_base.radius(k.radius_sm()).child(inner.a11y_hidden()), 2.0, 2.0);
        let a11y_label = self.a11y_label.unwrap_or(self.title);
        let (trigger, content) = self
            .disclosure
            .label(a11y_label)
            .disabled(!enabled)
            .trigger(trigger_el)
            .content_with(|| col().w_full().children(self.content))
            .build_parts();
        let header = if has_trailing {
            let trailing = row().key("trailing").gap(m.gap).center_y().children(self.trailing);
            let header_row = row().key("header").w_full();
            let header_row = if self.grow_header { header_row.min_h(m.height) } else { header_row.h(m.height) };
            header_row.gap(m.gap).center_y().child(trigger).child(trailing)
        } else {
            trigger
        };
        let mut root = col().role("group").w_full().radius(k.radius_md()).child(header);
        if let Some(content) = content {
            root = root.child(content);
        }
        root
    }
}

#[cfg(test)]
#[path = "collapsible_tests.rs"]
mod tests;
