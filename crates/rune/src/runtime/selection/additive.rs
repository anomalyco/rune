//! Additive multi-caret pointer clicks, collapsed-caret toggling, and single-caret additive drags
//! (`El::multi_caret_click`).
use super::selectable::{Unit, extend};
use super::*;

/// Whether modifier state `mods` activates additive multi-caret pointer clicks for `mode` on
/// `platform`.
pub(in crate::runtime) const fn multi_caret_click_matches(
    mode: crate::MultiCaretClick,
    mods: crate::Mods,
    platform: crate::KeyPlatform,
) -> bool {
    match mode {
        crate::MultiCaretClick::Off => false,
        crate::MultiCaretClick::Primary => match platform {
            crate::KeyPlatform::Mac => {
                (mods.cmd || mods.logo) && !mods.ctrl && !mods.alt && !mods.shift
            }
            crate::KeyPlatform::Windows | crate::KeyPlatform::Linux => {
                (mods.ctrl || (mods.cmd && !mods.logo)) && !mods.logo && !mods.alt && !mods.shift
            }
        },
        crate::MultiCaretClick::Alt => {
            mods.alt && !mods.shift && !mods.ctrl && !mods.logo && !mods.cmd
        }
    }
}

pub(super) struct DownSelectionArgs {
    pub(super) clicks: u8,
    pub(super) mods: crate::Mods,
    pub(super) touch: bool,
    pub(super) was_composing: bool,
    pub(super) node_is_secure: bool,
    pub(super) mode: crate::MultiCaretClick,
    pub(super) platform: crate::KeyPlatform,
    pub(super) trailing_space: bool,
}

/// Applies `Step::Down` selection placement: Shift-extend, additive multi-caret add/toggle, or
/// standard char/word/paragraph placement.
///
/// Returns `true` when an additive click toggled an existing collapsed caret off and the caller
/// should call `self.edit.drop_input_drag()`.
pub(super) fn apply_down_selection(
    click: &mut super::click::InputClick,
    e: &mut crate::edit::TextEdit,
    h: super::click::Hit,
    args: DownSelectionArgs,
) -> bool {
    if args.mods.shift {
        click.additive_base = None;
        let anchor = e.anchor;
        click.unit = Unit::Char;
        click.origin = (anchor, anchor);
        e.set_selection(anchor, h.caret);
        return false;
    }
    let unit = match args.clicks {
        1 => Unit::Char,
        2 => Unit::Word,
        _ => Unit::Paragraph,
    };
    let origin = super::click::unit_at(e, h, unit);
    // Not after a pill or replacement span: each is an atomic unit of its own.
    let is_atomic = e.pills().any(|(r, _)| (r.start, r.end) == origin)
        || e.replacements().iter().any(|(r, _)| (r.start, r.end) == origin);
    let origin = if unit == Unit::Word && !is_atomic && args.trailing_space {
        super::selectable::with_trailing_space(&e.text, origin)
    } else {
        origin
    };
    let additive = !args.was_composing
        && !args.touch
        && !args.node_is_secure
        && !e.is_secure()
        && e.preedit().is_none()
        && multi_caret_click_matches(args.mode, args.mods, args.platform);
    if additive {
        if args.clicks == 1
            && origin.0 == origin.1
            && e.has_extra_carets()
            && e.remove_collapsed_caret_at(origin.0)
        {
            click.presses.clear();
            click.additive_base = None;
            return true;
        }
        let base = e.snapshot_carets();
        click.unit = unit;
        click.origin = origin;
        e.set_primary_with_saved_carets(origin.0, origin.1, crate::text::affinity_from_parley(h.side), &base);
        click.additive_base = Some(base);
        return false;
    }
    click.additive_base = None;
    click.unit = unit;
    click.origin = origin;
    e.set_selection(origin.0, origin.1);
    // A caret put down where two runs meet stays on the side pressed.
    if origin == (h.caret, h.caret) {
        e.affinity = crate::text::affinity_from_parley(h.side);
    }
    false
}

/// Applies a `Step::Drag` selection update, extending only the newly added caret when an additive
/// drag is active (`click.additive_base` is `Some`), or replacing the selection otherwise.
pub(super) fn apply_drag_selection(
    click: &super::click::InputClick,
    e: &mut crate::edit::TextEdit,
    h: super::click::Hit,
    node_is_secure: bool,
) {
    let at = super::click::unit_at(e, h, click.unit);
    let (anchor, focus) = extend(click.origin, at);
    if !node_is_secure
        && !e.is_secure()
        && let Some(base) = click.additive_base.as_deref()
    {
        e.set_primary_with_saved_carets(anchor, focus, crate::text::affinity_from_parley(h.side), base);
    } else {
        e.set_selection(anchor, focus);
    }
}

impl RuntimeCore {
    /// Whether a pointer press on text field `ji` with the runtime's currently held modifiers
    /// qualifies for additive multi-caret mode (`El::multi_caret_click`).
    pub(in crate::runtime) fn is_additive_multi_caret_down(&self, ji: usize, touch: bool) -> bool {
        if touch || self.tree.node_is_secure(ji) {
            return false;
        }
        let Some(inp) = self.tree.nodes[ji].input.as_deref() else {
            return false;
        };
        if inp.edit.is_secure() || inp.edit.preedit().is_some() {
            return false;
        }
        multi_caret_click_matches(inp.multi_caret_click, self.kbd.held_mods, self.kbd.key_platform)
    }
}

pub(super) fn input_glyph_offset(
    edit: &crate::edit::TextEdit,
    display: &str,
    flow: TextFlow<'_>,
    h: super::click::Hit,
    tx: f32,
    ty: f32,
    s: f32,
) -> Option<usize> {
    if edit.is_secure() || edit.text.is_empty() || display.is_empty() {
        return None;
    }
    let da = h.display_cluster;
    if da >= display.len() || !display.is_char_boundary(da) {
        return None;
    }
    let rest = &display[da..];
    if rest.starts_with(['\n', '\r']) {
        return None;
    }
    let db = rune_text::segmenter::next_grapheme_boundary(display, da);
    if db <= da {
        return None;
    }
    let (px, py) = (tx * s, ty * s);
    let inside = flow
        .range_boxes(da, db, true)
        .into_iter()
        .any(|(bb, _)| px >= bb.x0 as f32 && px <= bb.x1 as f32 && py >= bb.y0 as f32 && py <= bb.y1 as f32);
    if !inside {
        return None;
    }
    Some(edit.replacement_at_display(da).map_or_else(|| edit.model_index(da), |r| r.start))
}