//! A tab's title: its intrinsic width, when the pointer hides it, and how it fades before the
//! status and close slot.

use rune::{Color, El, TextStyle, row, text};

use super::super::TabDensity;
use super::{FADE, Place, SLOT_END, TitleLook, hidden, lead_chrome, slot_side};
use crate::Kit;

/// Trailing title margin on a horizontal tab with no close button or status mark.
const PLAIN_END: f32 = 4.0;

/// Whether the tab's title is omitted or hides under the pointer (so automatic tooltips attach
/// to the tab slot instead of the inner title label).
pub(super) fn title_hides_on_hover(at: &Place, has_slot: bool, room: f32, k: &Kit) -> bool {
    match at.density {
        TabDensity::IconOnly => true,
        TabDensity::Compact => {
            has_slot && (!at.content_width || at.width.is_some_and(|w| w - lead_chrome(k) - room <= 0.0))
        }
        TabDensity::Full => false,
    }
}

/// The title font: `text-[13px] font-medium` with zero tracking (compact UI type has -0.04).
pub(in super::super) fn title_font(k: &Kit) -> TextStyle {
    TextStyle { weight: k.ty.ui_medium.weight, tracking: 0.0, ..k.ty.ui_compact }
}

/// Trailing title margin for a horizontal content-sized tab: reserves the close/status slot at
/// rest so hovering a short tab neither covers its label nor shifts neighbours.
fn horizontal_trailing_margin(has_slot: bool, touch_status: bool, k: &Kit) -> f32 {
    if !has_slot {
        PLAIN_END
    } else {
        SLOT_END + slot_side(k) * if touch_status { 2.0 } else { 1.0 }
    }
}

/// Intrinsic width in points of an unpinned horizontal tab from its shaped label and reserved
/// trailing slot, before clamping to the strip's min/max bounds.
pub(in super::super) fn intrinsic_width(title: &str, has_slot: bool, touch_status: bool, font: TextStyle, k: &Kit) -> f32 {
    let raw = rune::text::measure(title, &[], font, None).0;
    let label_w = if raw.is_finite() { raw.max(0.0).ceil() } else { 0.0 };
    lead_chrome(k) + label_w + horizontal_trailing_margin(has_slot, touch_status, k)
}

#[inline(never)]
fn flex_row(key: &'static str) -> El {
    row().key(key).grow(1.0).shrink().min_w(0.0)
}

// Keep the title container in the strip's own direction so its end fade always lands on the
// trailing close/status edge (left in RTL, right in LTR) rather than colliding with the
// leading avatar, while isolating the title text so mixed LTR/RTL runs keep their own order.
#[inline(never)]
fn make_label(title: &str, font: TextStyle, color: Color) -> El {
    text(title)
        .key("label")
        .font(font)
        .color(color)
        .grow(1.0)
        .shrink()
        .a11y_hidden()
        .isolate(0..title.len(), rune::Direction::Auto)
}

#[cold]
#[inline(never)]
fn editor_title(field: El) -> El {
    flex_row("title").mr(SLOT_END).child(field)
}

/// Hidden in place and in the rest colour, so nothing about it animates unseen.
#[cold]
#[inline(never)]
fn hidden_title(title: &str, font: TextStyle, color: Color) -> El {
    flex_row("title").child(hidden(make_label(title, font, color).truncate_fade_width(0.0).opacity(0.0)).instant_changes())
}

#[cold]
#[inline(never)]
fn hover_hide_title(label: El, mr: f32, fade_em: f32) -> El {
    flex_row("title").mr(mr).child(hidden(label.truncate_fade_width(fade_em).group_opacity(1.0, 0.0)))
}

#[inline(never)]
fn fitted_title(label: El, mr: f32, fade_em: f32) -> El {
    flex_row("title").mr(mr).child(label.truncate_fade_width(fade_em))
}

#[inline(never)]
fn clipped_rest_title(label: El, mr: f32, fade: f32) -> El {
    // X-only linear fade preserves tall diacritics (Myanmar, Khmer, Thai) vertically, and
    // inheriting the strip's direction mirrors the fade onto the trailing close/status edge.
    flex_row("title").mr(mr).clip_fade_x_linear(0.0, fade).child(label.truncate_fade_width(0.0))
}

#[inline(never)]
fn split_hover_title(rest_label: El, hover_label: El, rest_mr: f32, hover_right: f32, clip_fade: Option<f32>) -> El {
    let rest = flex_row("rest").mr(rest_mr).child(hidden(rest_label.group_opacity(1.0, 0.0)));
    let hovered = row().key("hovered").pin(Some(0.0), Some(0.0), Some(hover_right), Some(0.0));
    let hovered = match clip_fade {
        Some(fade) => hovered.clip_fade_x_linear(0.0, fade),
        None => hovered,
    };
    flex_row("title").child(rest).child(hidden(hovered.group_opacity(0.0, 1.0).child(hover_label)))
}

/// The title: clipped, never ellipsised, fading out before the status and close slot.
#[inline(never)]
pub(super) fn title(title: &str, editor: Option<El>, at: &Place, look: TitleLook, k: &Kit) -> El {
    if let Some(field) = editor {
        return editor_title(field);
    }
    let TitleLook { vertical, slot_at_rest, has_slot, room, italic } = look;
    let font = title_font(k);
    let font = if italic { font.italic() } else { font };
    let hide = if at.content_width {
        title_hides_on_hover(at, has_slot, room, k)
    } else {
        at.density == TabDensity::Compact && has_slot
    };
    // A compact tab hides its title while the status or close slot would cover it.
    if hide && slot_at_rest {
        return hidden_title(title, font, k.c.text_faint);
    }
    let ink = if at.active { k.c.text_base } else { k.c.text_faint };
    let label = make_label(title, font, ink);
    let fade = k.text_size(FADE);
    let end = if vertical && !at.content_width { 0.0 } else { PLAIN_END };
    if hide {
        return hover_hide_title(label, end, fade / font.size);
    }
    if at.content_width {
        // Content-width tabs reserve the close/status slot at rest so hovering never covers a
        // short label or shifts neighbours. Fade only when the label overflows its clamped box.
        let fade_em = fade / font.size;
        if !has_slot || slot_at_rest {
            return fitted_title(label, if has_slot { room } else { PLAIN_END }, fade_em);
        }
        // The slot is empty at rest: a clamped title runs to the tab's end, and makes room for
        // the close button only while the pointer shows it.
        let rest = label.clone().key("label-rest").truncate_fade_width(fade_em);
        return split_hover_title(rest, label.truncate_fade_width(fade_em), PLAIN_END, room, None);
    }
    if slot_at_rest {
        return clipped_rest_title(label, if has_slot { room } else { end }, fade);
    }
    // At rest it fades only an overflowing title, 4 points from a horizontal tab's end. A wider
    // tab's hover shows it faded clear of the slot instead, in the same place.
    let fade_em = fade / font.size;
    if !has_slot {
        return fitted_title(label, end, fade_em);
    }
    let rest = label.clone().truncate_fade_width(fade_em);
    split_hover_title(rest, label.truncate_fade_width(0.0), end, SLOT_END + slot_side(k), Some(fade))
}
