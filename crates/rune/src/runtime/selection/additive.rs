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

#[inline]
fn is_whitespace_cluster(drawn: &str, a: usize, b: usize) -> bool {
    drawn.get(a..b).is_some_and(|s| s.chars().all(char::is_whitespace))
}

fn flow_glyph_byte(
    drawn: &str,
    flow: TextFlow<'_>,
    px: f32,
    py: f32,
    da_hint: usize,
    reject_whitespace: bool,
) -> Option<(usize, usize)> {
    let contains = |a: usize, b: usize| -> bool {
        flow.range_boxes(a, b, true)
            .into_iter()
            .any(|(bb, _)| px >= bb.x0 as f32 && px <= bb.x1 as f32 && py >= bb.y0 as f32 && py <= bb.y1 as f32)
    };
    let rejected = |a: usize, b: usize| -> bool {
        if reject_whitespace {
            is_whitespace_cluster(drawn, a, b)
        } else {
            drawn[a..].starts_with(['\n', '\r'])
        }
    };
    if da_hint < drawn.len() && drawn.is_char_boundary(da_hint) {
        let db = rune_text::segmenter::next_grapheme_boundary(drawn, da_hint);
        if db > da_hint && contains(da_hint, db) {
            return (!rejected(da_hint, db)).then_some((da_hint, db));
        }
    }
    if da_hint > 0 && da_hint <= drawn.len() && drawn.is_char_boundary(da_hint) {
        let prev = rune_text::segmenter::prev_grapheme_boundary(drawn, da_hint);
        if prev < da_hint && contains(prev, da_hint) {
            return (!rejected(prev, da_hint)).then_some((prev, da_hint));
        }
    }
    None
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
    let (da, _) = flow_glyph_byte(display, flow, tx * s, ty * s, h.display_cluster, false)?;
    Some(edit.replacement_at_display(da).map_or_else(|| edit.model_index(da), |r| r.start))
}

impl RuntimeCore {
    /// Strict glyph-box source byte offset under window point `(x, y)` for text or `text_input`
    /// node `i`.
    ///
    /// Returns `None` for secure/redacted text, non-finite coordinates, active IME preedit,
    /// whitespace clusters (spaces, tabs, newlines, Unicode whitespace), blank trailing space,
    /// elision ellipsis, or any point outside a real glyph's shaped box. Projects folded/concealed
    /// `text_input` and static `text` (`CaseSource`) back to the authored UTF-8 source byte offset
    /// without snapping a glyph's trailing half to the next byte.
    pub(in crate::runtime) fn node_glyph_offset_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let n = self.tree.nodes.get(i)?;
        if n.is_secure() || self.tree.node_is_secure(i) {
            return None;
        }
        if let Some(inp) = n.input.as_deref() {
            if inp.edit.is_secure() || inp.edit.preedit().is_some() || inp.edit.text.is_empty() {
                return None;
            }
            if let Some((lines, [gx, gy])) = inp.geometry.as_deref().zip(self.input_geometry_point(i, x, y)) {
                return super::field_lines::geometry_glyph_offset(&inp.edit, lines, gx, gy).filter(|&b| {
                    inp.edit
                        .text
                        .get(b..)
                        .and_then(|s| s.chars().next())
                        .is_some_and(|c| !c.is_whitespace())
                });
            }
            let (spec, laid, [tx, ty]) = (n.text()?, n.text_layout()?, self.input_text_point(i, x, y)?);
            let display = spec.display_str(Some(inp));
            if display.is_empty() {
                return None;
            }
            let flow = laid.view();
            let s = self.env.scale;
            let h = super::click::hit(&inp.edit, flow, tx, ty, s, inp.single_line);
            let (da, _) = flow_glyph_byte(display, flow, tx * s, ty * s, h.display_cluster, true)?;
            return Some(inp.edit.replacement_at_display(da).map_or_else(|| inp.edit.model_index(da), |r| r.start));
        }
        let spec = n.text()?;
        if spec.redacted {
            return None;
        }
        let content = spec.display_str(None);
        if content.is_empty() {
            return None;
        }
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let (rect, ux, uy) = self.unturned_box_and_point(i, x, y);
        let ins = self.tree.tables.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf = super::positioned::PositionedTransform::from_window_box(ins, pt, rect, z);
            let [sx, sy] = tf.to_source(ux, uy)?;
            let (_, Some(da)) = pt.hit(sx, sy) else {
                return None;
            };
            if da >= content.len() || !content.is_char_boundary(da) {
                return None;
            }
            let db = rune_text::segmenter::next_grapheme_boundary(content, da);
            if db <= da || is_whitespace_cluster(content, da, db) {
                return None;
            }
            let mut inside = false;
            pt.for_each_range_box(da, db, |r| {
                if sx >= r[0] && sx <= r[0] + r[2] && sy >= r[1] && sy <= r[1] + r[3] {
                    inside = true;
                }
            });
            if !inside {
                return None;
            }
            return project_static_source_byte(spec, da, db);
        }
        let flow = n.text_layout()?.view();
        let s = self.env.scale;
        let [ox, oy] = super::links::origin(ins, spec, flow, rect, s, z);
        let px_scale = s / z;
        let (px, py) = ((ux - ox) * px_scale, (uy - oy) * px_scale);
        let at = flow.hit(px, py);
        let da_hint = at.before.unwrap_or(at.index);
        let (ca, cb) = if let Some(elision) = n.elided {
            let drawn = elision.drawn_text(spec, content);
            let (da, _) = flow_glyph_byte(&drawn, flow, px, py, da_hint, true)?;
            if da >= elision.head && da < elision.after() {
                return None;
            }
            let ca = elision.content(da);
            if ca >= content.len() || !content.is_char_boundary(ca) {
                return None;
            }
            let cb = rune_text::segmenter::next_grapheme_boundary(content, ca);
            if cb <= ca || is_whitespace_cluster(content, ca, cb) {
                return None;
            }
            (ca, cb)
        } else {
            flow_glyph_byte(content, flow, px, py, da_hint, true)?
        };
        project_static_source_byte(spec, ca, cb)
    }

    /// Runs the `on_hover_offset` handler of node `path` with `offset`.
    /// A leave (`offset.is_none()`) still reaches a node that unmounted, is exiting, or dropped its
    /// handler, via the saved handler from when it heard the enter.
    pub(in crate::runtime) fn dispatch_text_hover_offset(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        offset: Option<usize>,
        tx: &mut Tx,
    ) -> bool {
        let gone = if offset.is_none() { self.pointer.text_hover.take_gone(path) } else { None };
        let live = self.node_index(path).and_then(|i| {
            if offset.is_some() && (self.node_disabled(i) || !self.allowed(i)) {
                return None;
            }
            self.tree.nodes[i].text_spec()?.cold.on_hover_offset.clone()
        });
        let exiting = || {
            offset.is_none().then(|| {
                self.tree
                    .find_path(path, |_| true)
                    .and_then(|i| self.tree.nodes[i].text_spec()?.cold.on_hover_offset.clone())
            })
            .flatten()
        };
        let Some(f) = live.or(gone).or_else(exiting) else {
            return false;
        };
        (f.0)(app.states(), offset, tx);
        true
    }
}

fn project_static_source_byte(spec: &TextSpec, ca: usize, cb: usize) -> Option<usize> {
    if let Some(src) = spec.cold.source.as_deref() {
        let (sa, _) = src.inner_source_range(ca as u32, cb as u32)?;
        let sa = sa as usize;
        (sa < src.text.len() && src.text.is_char_boundary(sa)).then_some(sa)
    } else {
        Some(ca)
    }
}