//! A tab's title: its intrinsic width, when the pointer hides it, and how it fades before the
//! status and close slot.

use rune::{El, row, text};

use super::{FADE, Place, SLOT_END, TitleLook, hidden, lead_chrome, slot_side};
use super::super::TabDensity;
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
pub(in super::super) fn title_font(k: &Kit) -> rune::TextStyle {
    rune::TextStyle { weight: k.ty.ui_medium.weight, tracking: 0.0, ..k.ty.ui_compact }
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
pub(in super::super) fn intrinsic_width(title: &str, has_slot: bool, touch_status: bool, font: rune::TextStyle, k: &Kit) -> f32 {
    let raw = rune::text::measure(title, &[], font, None).0;
    let label_w = if raw.is_finite() { raw.max(0.0).ceil() } else { 0.0 };
    lead_chrome(k) + label_w + horizontal_trailing_margin(has_slot, touch_status, k)
}

/// The title: clipped, never ellipsised, fading out before the status and close slot.
pub(super) fn title(title: &str, editor: Option<El>, at: &Place, look: TitleLook, k: &Kit) -> El {
    let TitleLook { vertical, emphasized, has_slot, room } = look;
    let c = &k.c;
    let font = title_font(k);
    let ink = if at.active || editor.is_some() { c.text_base } else { c.text_faint };
    if let Some(field) = editor {
        return row().key("title").grow(1.0).shrink().min_w(0.0).mr(SLOT_END).child(field);
    }
    // A title runs in its own direction (`tab-nav.tsx`'s `dir="auto"`). When placed inside a
    // fading row (`wrap` or `hovered`) the row itself carries `Direction::Auto` so `label`
    // inherits it and the row's logical end fade (`clip_fade_linear(0, 0, FADE, 0)`) always
    // lands at the end of the title's own text, whether the strip runs LTR or RTL.
    let label = text(title.to_owned()).key("label").font(font).color(ink).grow(1.0).shrink().a11y_hidden();
    let fade = k.text_size(FADE);
    let compact = at.density == TabDensity::Compact && has_slot;
    let open = at.density == TabDensity::Compact && !has_slot;
    let end = if vertical { 0.0 } else { PLAIN_END };
    if at.content_width {
        // Content-width tabs reserve the close/status slot at rest so hovering never covers a
        // short label or shifts neighbours. Fade only when the label overflows its clamped box.
        let margin = if has_slot { room } else { PLAIN_END };
        if title_hides_on_hover(at, has_slot, room, k) {
            if emphasized {
                let label = text(title.to_owned()).key("label").font(font).color(c.text_faint).grow(1.0).shrink().a11y_hidden().dir(rune::Direction::Auto);
                return row().key("title").grow(1.0).shrink().min_w(0.0).child(hidden(label.truncate_fade_width(0.0).opacity(0.0)).instant_changes());
            }
            let rest = label.dir(rune::Direction::Auto).truncate_fade_width(fade / font.size);
            return row().key("title").grow(1.0).shrink().min_w(0.0).mr(PLAIN_END).child(hidden(rest.group_opacity(1.0, 0.0)));
        }
        let fitted = label.dir(rune::Direction::Auto).truncate_fade_width(fade / font.size);
        return row().key("title").grow(1.0).shrink().min_w(0.0).mr(margin).child(fitted);
    }
    // A compact tab hides its title while the status or close slot would cover it.
    if compact && emphasized {
        // Hidden in place and in the rest colour, so nothing about it animates unseen.
        let label = text(title.to_owned()).key("label").font(font).color(c.text_faint).grow(1.0).shrink().a11y_hidden().dir(rune::Direction::Auto);
        return row().key("title").grow(1.0).shrink().min_w(0.0).child(hidden(label.truncate_fade_width(0.0).opacity(0.0)).instant_changes());
    }
    let wrap = row().key("title").grow(1.0).shrink().min_w(0.0);
    let clipped = |label: El| label.truncate_fade_width(0.0);
    if emphasized {
        // `mr(room)` is mirrored by the tab's flow (staying clear of the slot), while `wrap`'s
        // own `Direction::Auto` makes `clip_fade_linear` fade at the title's logical end.
        return wrap.mr(if open { end } else { room }).dir(rune::Direction::Auto).clip_fade_linear(0.0, 0.0, fade, 0.0).child(clipped(label));
    }
    // At rest it fades only an overflowing title, 4 points from a horizontal tab's end. A compact
    // tab's hover hides it; a wider tab's hover shows it faded clear of the slot instead, in the
    // same place.
    let rest = label.clone().dir(rune::Direction::Auto).truncate_fade_width(fade / font.size);
    if compact {
        return wrap.mr(end).child(hidden(rest.group_opacity(1.0, 0.0)));
    }
    if open {
        return wrap.mr(end).child(rest);
    }
    let rest = row().key("rest").grow(1.0).shrink().min_w(0.0).mr(end).child(hidden(rest.group_opacity(1.0, 0.0)));
    let hovered = hidden(
        row()
            .key("hovered")
            .pin(Some(0.0), Some(0.0), Some(SLOT_END + slot_side(k)), Some(0.0))
            .dir(rune::Direction::Auto)
            .clip_fade_linear(0.0, 0.0, fade, 0.0)
            .group_opacity(0.0, 1.0)
            .child(clipped(label)),
    );
    wrap.child(rest).child(hovered)
}
