//! Drawing a tooltip (`draw_tooltip`): laying out its rows of words and
//! keycaps, placing it against its box, and painting its card, arrow, text and keycaps.
use super::*;

/// One laid-out keycap in a tooltip row: either shaped text or a vector icon.
#[doc(hidden)] pub enum TipCap {
    Text(Arc<str>, std::rc::Rc<crate::text::BrokenParagraph>, f32),
    Icon { icon: &'static crate::Icon, size: f32, width: f32 },
}

impl TipCap {
    #[inline]
    #[doc(hidden)] pub fn width(&self) -> f32 {
        match *self { TipCap::Text(_, _, w) | TipCap::Icon { width: w, .. } => w }
    }
}

/// One row of a tooltip as laid out: its words (when it has any) `tw` by `th` points, its
/// keycaps and their width with the lead before them, and the row's height.
#[doc(hidden)] pub struct TipRow {
    #[doc(hidden)] pub words_text: Arc<str>,
    #[doc(hidden)] pub layout: std::rc::Rc<crate::text::BrokenParagraph>,
    #[doc(hidden)] pub tw: f32,
    #[doc(hidden)] pub th: f32,
    #[doc(hidden)] pub ch: f32,
    #[doc(hidden)] pub caps: Vec<TipCap>,
    #[doc(hidden)] pub keys_w: f32,
}

impl RuntimeCore {
    /// Draws `d`'s text (and its keycaps) in a tooltip in the current look under its box
    /// (above it when there's no room below), or on the side it asks for (the opposite one when
    /// there's no room there), kept inside the window. Returns the tooltip's box at full size
    /// (window points, x y w h); it draws at `d.alpha`, scaled by `d.scale` about the middle
    /// of the edge that faces its box.
    #[doc(hidden)] pub fn draw_tooltip(&mut self, d: &Drawn) -> [f32; 4] {
        self.draw_tooltip_pose(d, d.alpha, d.scale)
    }

    /// Like [`Self::draw_tooltip`], overriding `d.alpha` and `d.scale` without cloning `d`.
    #[doc(hidden)] pub fn draw_tooltip_pose(&mut self, d: &Drawn, alpha: f32, scale: f32) -> [f32; 4] {
        let e = d.anchor;
        debug_assert!(e[2] > e[0] || e[3] > e[1], "draw_tooltip called with empty anchor rect {e:?}");
        let s = self.env.scale;
        let look = self.help_look();
        let key = look.key;
        let [pad_x, pad_y] = look.padding;
        let (vw, vh) = self.viewport;
        let margin = if look.margin.is_finite() { look.margin.max(0.0) } else { 0.0 };
        let wrap = look.max_w.unwrap_or(vw - 2.0 * margin - 2.0 * pad_x).max(1.0);
        // Each row (`El::help_row`) is its words, then its keycaps.
        let mut rows = Vec::new();
        let mut key_idx: u32 = 0;
        for row in d.text.split(crate::el::HELP_ROW) {
            let mut parts = row.split(crate::el::HELP_KEY);
            let words = parts.next().unwrap_or_default();
            let caps: Vec<_> = parts.map(|k| {
                let explicit = d.icons.iter().find(|&&(idx, _)| idx == key_idx).map(|&(_, ic)| ic);
                key_idx += 1;
                let resolved = explicit.or_else(|| key.icon.and_then(|f| f.call(k)).map(|icon| crate::el::HelpKeyIcon { icon, size: None }));
                if let Some(ic) = resolved {
                    let size = ic.size.or(key.icon_size).unwrap_or_else(|| key.font.size.min(key.height));
                    let width = size.ceil().max(key.height);
                    TipCap::Icon { icon: ic.icon, size, width }
                } else {
                    let label = if key.upper { k.to_uppercase() } else { k.to_owned() };
                    let l = self.text.layout_rich(&label, &[], key.font, s, None);
                    let w = ((l.full_width() / s).ceil() + 2.0 * key.pad_x).max(key.height);
                    TipCap::Text(Arc::from(label), l, w)
                }
            }).collect();
            let keys_w = if caps.is_empty() { 0.0 } else {
                caps.iter().map(TipCap::width).sum::<f32>() + key.gap * (caps.len() - 1) as f32 + if words.is_empty() { 0.0 } else { key.lead }
            };
            let layout = self.text.layout_rich(words, &[], look.font, s, Some((wrap - keys_w).max(1.0) * s));
            let (tw, th) = if words.is_empty() { (0.0, 0.0) } else { ((layout.full_width() / s).ceil(), (layout.height() / s).ceil()) };
            let ch = if caps.is_empty() { th } else { th.max(key.height) };
            rows.push(TipRow { words_text: Arc::from(words), layout, tw, th, ch, caps, keys_w });
        }
        let gaps = look.row_gap * rows.len().saturating_sub(1) as f32;
        let w = rows.iter().map(|r| r.tw + r.keys_w).fold(0.0, f32::max) + 2.0 * pad_x;
        let h = rows.iter().map(|r| r.ch).sum::<f32>() + gaps + 2.0 * pad_y;
        let [below, over] = [look.gap[0] + look.arrow, look.gap[1] + look.arrow];
        // On a line (`HelpLook::sit_on_line`), how far under its place the tooltip sits: the
        // line's baseline less its first row's, where the row centres its words beside keycaps.
        let drop = look.line.and_then(|strut| {
            let first = rows.first().filter(|r| !r.words_text.is_empty())?;
            let line = self.text.layout_rich(" ", &[], strut, s, None).lines().next()?.metrics().baseline;
            let words = first.layout.lines().next()?.metrics().baseline;
            let base = pad_y * s + ((first.ch - first.th) * 0.5 * s).round() + words;
            Some(((line - base) / s).max(0.0))
        }).unwrap_or(0.0);
        let (x, y, placed) = match d.side {
            // Beside it, centred down it: right of it unless only the left has room, and the
            // other way round (`placement="right"` / `"left"`).
            side @ (crate::Side::Left | crate::Side::Right) => {
                let (left, right) = (e[0] - over - w, e[2] + over);
                let (fits_left, fits_right) = (left >= margin, right + w <= vw - margin);
                let on_left = if side == crate::Side::Left { fits_left || !fits_right } else { fits_left && !fits_right };
                let (x, placed) = if on_left { (left, crate::Side::Left) } else { (right, crate::Side::Right) };
                (x, (e[1] + e[3] - h) * 0.5, placed)
            }
            side => {
                let below_y = e[3] + below + drop;
                let above_over = e[1] - over - h;
                let above_below = e[1] - below - h;
                let (y, placed) = if side == crate::Side::Top {
                    if above_over >= margin || below_y + h > vh - margin {
                        (above_over, crate::Side::Top)
                    } else {
                        (below_y, crate::Side::Bottom)
                    }
                } else if below_y + h > vh - margin && above_below >= margin {
                    (above_below, crate::Side::Top)
                } else {
                    (below_y, crate::Side::Bottom)
                };
                ((e[0] + e[2] - w) * 0.5, y, placed)
            }
        };
        let max_x = (vw - w - margin).max(margin);
        let max_y = (vh - h - margin).max(margin);
        let x = if x.is_finite() { x.clamp(margin, max_x) } else { margin };
        let y = if y.is_finite() { y.clamp(margin, max_y) } else { margin };
        let full = [x * s, y * s, w * s, h * s].map(|v| v.round());
        if !full.iter().all(|v| v.is_finite()) || full[2] < 0.0 || full[3] < 0.0 {
            return [0.0; 4];
        }
        // Scales about the middle of the edge facing the element (Kobalte's transform origin).
        let k = scale;
        let pivot = if x >= e[2] {
            [full[0], ((e[1] + e[3]) * 0.5 * s).clamp(full[1], full[1] + full[3])]
        } else if x + w <= e[0] {
            [full[0] + full[2], ((e[1] + e[3]) * 0.5 * s).clamp(full[1], full[1] + full[3])]
        } else {
            [((e[0] + e[2]) * 0.5 * s).clamp(full[0], full[0] + full[2]), if y >= e[3] { full[1] } else { full[1] + full[3] }]
        };
        let at_k = |p: [f32; 2]| [pivot[0] + (p[0] - pivot[0]) * k, pivot[1] + (p[1] - pivot[1]) * k];
        let rect_k = |r: [f32; 4]| { let [x, y] = at_k([r[0], r[1]]); [x, y, r[2] * k, r[3] * k] };
        let r = rect_k(full);
        if let Some(slot) = self.pointer.help.drawn_surfaces.iter_mut().find(|slot| slot.is_none()) {
            *slot = crate::runtime::elements::tooltip_occluder(r, look.radius * k, look.fill, alpha, s);
        }
        if self.paint.is_snapshot() {
            if d.secure {
                return [x, y, w, h];
            }
            let has_shadow = look.shadows.iter().flatten().any(|sh| sh.color.a > 0.0);
            let out = self.snapshot_tooltip(r, [x, y, w, h], look.radius * k, look.fill, look.ring, alpha, s, has_shadow, look.arrow > 0.0, false);
            self.snapshot_tooltip_rows(&rows, full, pivot, wrap, k, alpha, s, &look);
            return out;
        }
        let srgb = self.paint.srgb_blend;
        let radii = [look.radius * s * k; 4];
        let cast = crate::runtime::paint::state::Caster {
            rect: r, radii, shape: radii, k_px: s, opacity: alpha, srgb, clip: NO_CLIP, fade: [0.0; 4], hole: None,
            frame_hole: false, opaque: look.fill.a >= 1.0,
        };
        for sh in look.shadows.iter().flatten().filter(|sh| sh.color.a > 0.0) {
            crate::runtime::hooks::paint::push_shadow(&mut self.instances, sh, sh.color, &cast);
        }
        let (ring_w, ring) = look.ring.map_or((0.0, Color::TRANSPARENT), |(rw, c)| ((rw * s).max(1.0), c));
        let fill = premul(look.fill, alpha, srgb);
        self.instances.push(Instance {
            rect: r,
            radii,
            fill,
            border: premul(ring, alpha, srgb),
            params: [ring_w, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: crate::render::pack_fade([0.0; 4], NO_CLIP, NO_CLIP),
        });
        if look.arrow > 0.0 {
            let cr = (look.radius * s).min(full[2] * 0.5).min(full[3] * 0.5);
            let tri = match placed {
                crate::Side::Top | crate::Side::Bottom => {
                    let (lo, hi) = (full[0] + cr, full[0] + full[2] - cr);
                    let hb = (look.arrow * s).min((hi - lo).max(0.0) * 0.5);
                    (hb > 0.0).then(|| {
                        let (cmin, cmax) = (lo + hb, hi - hb);
                        let cx = if cmin < cmax { ((e[0] + e[2]) * 0.5 * s).clamp(cmin, cmax) } else { (lo + hi) * 0.5 };
                        let (base_y, tip_y) = if placed == crate::Side::Top {
                            (full[1] + full[3], full[1] + full[3] + hb)
                        } else {
                            (full[1], full[1] - hb)
                        };
                        ([cx - hb, base_y], [cx + hb, base_y], [cx, tip_y])
                    })
                }
                crate::Side::Left | crate::Side::Right => {
                    let (lo, hi) = (full[1] + cr, full[1] + full[3] - cr);
                    let hb = (look.arrow * s).min((hi - lo).max(0.0) * 0.5);
                    (hb > 0.0).then(|| {
                        let (cmin, cmax) = (lo + hb, hi - hb);
                        let cy = if cmin < cmax { ((e[1] + e[3]) * 0.5 * s).clamp(cmin, cmax) } else { (lo + hi) * 0.5 };
                        let (base_x, tip_x) = if placed == crate::Side::Left {
                            (full[0] + full[2], full[0] + full[2] + hb)
                        } else {
                            (full[0], full[0] - hb)
                        };
                        ([base_x, cy - hb], [base_x, cy + hb], [tip_x, cy])
                    })
                }
            };
            if let Some((a, b, c)) = tri {
                let (a, b, c) = (at_k(a), at_k(b), at_k(c));
                let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
                let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
                self.instances.push(Instance {
                    rect: [x0, y0, x1 - x0, y1 - y0],
                    radii: [a[0], a[1], b[0], b[1]],
                    fill,
                    border: [0.0; 4],
                    // Base edge a->b meets the tooltip card hard; slanted legs b->c and c->a are antialiased.
                    params: [6.0, KIND_TRIANGLE, 0.0, 1.0],
                    uv: [c[0], c[1], 0.0, 0.0],
                    clip: NO_CLIP,
                    fade: crate::render::pack_fade([0.0; 4], NO_CLIP, NO_CLIP),
                });
            }
        }
        let mut top = full[1] + pad_y * s;
        // In a right-to-left app a row reads from the right: its words, then its keycaps to their
        // left, as the mirrored tooltip of a browser in Arabic or Hebrew does.
        let rtl = crate::labels::rtl();
        for row in &rows {
            let mut at = full[0] + pad_x * s;
            let words_at = if rtl { full[0] + full[2] - pad_x * s - row.tw * s } else { at };
            if !row.words_text.is_empty() {
                // Right-to-left words align to the right of the width they broke at: back into the box.
                let shift = if row.layout.is_rtl() { (wrap - row.keys_w).max(1.0) * s - row.layout.full_width() } else { 0.0 };
                self.draw_tip_text(&row.layout, at_k([words_at - shift, top + ((row.ch - row.th) * 0.5 * s).round()]), k, look.ink, alpha);
                if !rtl { at += (row.tw + key.lead) * s; }
            }
            // Right to left, the keycaps end the lead short of the words (`keys_w` holds it).
            if rtl { at = words_at - row.keys_w * s; }
            for cap_item in &row.caps {
                let cw = cap_item.width();
                let cap = [at, top + ((row.ch - key.height) * 0.5 * s).round(), cw * s, key.height * s].map(|v| v.round());
                self.instances.push(Instance {
                    rect: rect_k(cap),
                    radii: [key.radius * s * k; 4],
                    fill: premul(key.fill, alpha, srgb),
                    border: [0.0; 4],
                    params: [0.0, KIND_RECT, 0.0, 1.0],
                    uv: [0.0; 4],
                    clip: NO_CLIP,
                    fade: crate::render::pack_fade([0.0; 4], NO_CLIP, NO_CLIP),
                });
                match cap_item {
                    TipCap::Text(_, l, _) => {
                        let lw = l.full_width();
                        let origin = [cap[0] + ((cap[2] - lw) * 0.5).round(), cap[1] + ((cap[3] - l.height()) * 0.5).round()];
                        self.draw_tip_text(l, at_k(origin), k, key.ink, alpha);
                    }
                    TipCap::Icon { icon, size, .. } => {
                        let exact = *size * s;
                        if exact > 1e-4 {
                            let origin = [cap[0] + ((cap[2] - exact) * 0.5).round(), cap[1] + ((cap[3] - exact) * 0.5).round()];
                            crate::runtime::hooks::draw_tip_icon(self, icon, exact, at_k(origin), k, key.ink, alpha);
                        }
                    }
                }
                at += (cw + key.gap) * s;
            }
            top += (row.ch + look.row_gap) * s;
        }
        [x, y, w, h]
    }

    /// Draws a tooltip's shaped text with its top left at `origin` (device pixels), scaled by
    /// `k` and at `alpha`.
    fn draw_tip_text(&mut self, layout: &crate::text::BrokenParagraph, origin: [f32; 2], k: f32, ink: Color, alpha: f32) {
        let srgb = self.paint.srgb_blend;
        self.paint.glyph_scratch.clear();
        self.text.set_glyph_inks(ink, &[]);
        let prev_emit = self.text.emit();
        let outline_scaled = (k - 1.0).abs() > 1e-4 && self.text.draws_outlines();
        if outline_scaled {
            self.text.set_emit(self.text.moving_emit());
        }
        self.text.glyphs_for_layout_scaled(layout, origin, k, false, &mut self.paint.glyph_scratch);
        if outline_scaled {
            self.text.set_emit(prev_emit);
        }
        for q in &self.paint.glyph_scratch {
            self.instances.extend(glyph_or_image(q, &self.text, &mut self.images, premul(ink, alpha, srgb), NO_CLIP, [0.0; 4]));
        }
    }

    /// Draws an icon keycap's vector icon `exact` device pixels across with its top left at
    /// `pos`, scaled by `k` and at `alpha`.
    #[doc(hidden)] pub fn draw_tip_icon_impl(&mut self, icon: &'static crate::Icon, exact: f32, pos: [f32; 2], k: f32, ink: Color, alpha: f32) {
        let srgb = self.paint.srgb_blend;
        if self.text.icon_kind(icon) == crate::text::IconKind::Color {
            let px = exact.round().max(1.0) as u32;
            let drawn = exact * k;
            if let Some(pixels) = self.text.color_icon(icon, px, ink, false)
                && let Some(image) = self.images.place(pixels, [drawn, drawn])
            {
                self.instances.push(Instance {
                    rect: [pos[0], pos[1], drawn, drawn],
                    radii: [0.0; 4],
                    fill: [0.0, 0.0, 0.0, premul(ink, alpha, srgb)[3]],
                    border: [0.0; 4],
                    params: [image.page as f32, KIND_IMAGE, crate::runtime::paint::blend::placed_image_flags(&image) as f32, 1.0],
                    uv: image.rect.map(|v| v as f32),
                    clip: NO_CLIP,
                    fade: crate::render::pack_fade([0.0; 4], NO_CLIP, NO_CLIP),
                });
            }
            return;
        }
        let canvas = (exact - 1.0 / 64.0).ceil().max(1.0) as u32;
        if let Some(q) = self.text.icon_quad_sized(icon, (canvas, exact), pos, crate::text::Facing::Upright) {
            self.instances.push(icon_inst(&q, pos, canvas as f32 * k, 0.0, premul(ink, alpha, srgb), NO_CLIP, [0.0; 4]));
        }
    }
}
