//! Styled subtitle overlay widget for active [`rune::SubtitleCue`] values (ASS/SSA and WebVTT).
//!
//! Enable the opt-in `subtitles` feature on `rune-kit` or `rune-kit-core` (kept outside `default`
//! and `studio` so apps without media playback do not pull in `rune/media`).
//!
//! [`SubtitleOverlay`] is stateless and has **no internal frame timer**: the caller passes the
//! currently active cues (for example from `Player::active_styled_cues`), the current playback
//! timestamp `time_secs`, and the video viewport size `[width, height]` in logical points. This
//! preserves `Player`'s idle-free wake contract; apps animating `\move`, `\fad`, or `\k` karaoke
//! simply pass the updated `time_secs` on their own playback frame loop.
//!
//! # Supported features and limitations
//!
//! - **Supported:** `(layer, start, order)` paint ordering, `PlayResX`/`PlayResY` scaling,
//!   `\an1`–`\an9` alignment and margins, vertical stacking of simultaneous unpositioned cues in
//!   the same `(layer, alignment)` slot, `\pos` and `\move` (via `SubtitlePosition::at`), `\fad`
//!   (via `SubtitleFade::opacity_at` and [`El::layer_opacity`]), `\k`-style syllable-step karaoke
//!   color switching (`secondary_color` → `primary_color` from `SubtitleRun::karaoke_ms`),
//!   `BorderStyle::OpaqueBox` and default translucent backdrops for unstyled WebVTT cues,
//!   viewport clipping, and per-run font family, size, weight, italic (including `\i0`),
//!   underline, strikeout, letter spacing, fill color, outline stroke, and drop shadow (with
//!   `\blur`/`\be` mapped to shadow blur) inside a single wrapped text element.
//! - **Cue-level / degraded:** `\frz` rotation, `\fscx`/`\fscy` scaling, `OpaqueBox`, and
//!   outline-free `\blur` apply at the cue level (taken from the first non-empty run). When an
//!   outline is present, `\blur` softens the drop shadow while keeping glyph fills crisp. Smooth
//!   `\kf`/`\K` karaoke sweeps and `\ko` outline reveals are not distinguished from `\k` because
//!   `SubtitleRun` stores only `karaoke_ms`.
//! - **Unsupported (`libass`-only):** `\t(...)` animated transforms, 7-argument `\fade(...)`,
//!   `\clip`/`\iclip`, `\p` vector drawings (already suppressed by the parser), `\org`, 3D
//!   rotations (`\frx`/`\fry`), shearing (`\fax`/`\fay`), per-axis `\xbord`/`\ybord`/`\xshad`/
//!   `\yshad`, `\pbo`, and embedded `[Fonts]`/`[Graphics]`.

mod resolve;

use rune::{Color, El, SubtitleAlign, SubtitleCue, TextStyle, col, el, text};

use resolve::{
    HAlign, ResolvedCue, VAlign, align_origin, anchor_box_origin, resolve_cue, sanitize_dim,
    sort_cue_indices, split_align, text_align,
};

use crate::Kit;

/// Default vertical gap in logical points between stacked unpositioned cues sharing a slot.
const STACK_GAP_PT: f32 = 4.0;
/// Default translucent backdrop for plain (unstyled, `play_res: None`) WebVTT cues.
const DEFAULT_PLAIN_BG: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.7 };

/// Optional appearance and layout overrides for [`SubtitleOverlay`].
///
/// Construct with [`SubtitleOverlayStyle::default`] and customize via builder methods.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SubtitleOverlayStyle {
    /// Multiplier applied to all resolved font sizes (default `1.0`).
    pub font_scale: f32,
    /// Fallback font size in logical points for cues without `play_res` or `font_size` (for
    /// example WebVTT). When `None`, defaults to `5%` of viewport height clamped to `12..=48` pt.
    pub default_font_size: Option<f32>,
    /// Optional font family override applied to every run (replaces cue `font_name` when set).
    pub font_family: Option<String>,
    /// Optional primary fill color override applied to every active run.
    pub primary_color: Option<Color>,
    /// Optional outline color override applied to every run.
    pub outline_color: Option<Color>,
    /// Multiplier applied to outline widths (default `1.0`).
    pub outline_scale: f32,
    /// Multiplier applied to drop-shadow depths (default `1.0`).
    pub shadow_scale: f32,
    /// Multiplier applied to cue margins (default `1.0`).
    pub margin_scale: f32,
    /// Optional backdrop color forced behind every cue (overrides `OpaqueBox` and
    /// [`Self::plain_background`]).
    pub background: Option<Color>,
    /// Backdrop color drawn behind unstyled cues with `play_res: None` (such as WebVTT) that have
    /// no outline or shadow. Defaults to translucent black (`rgba(0, 0, 0, 0.7)`).
    pub plain_background: Option<Color>,
    /// Extra bottom inset in logical points applied to bottom-aligned unpositioned cues (for
    /// example to clear visible video transport controls). Default `0.0`.
    pub bottom_offset: f32,
    /// Fallback `(PlayResX, PlayResY)` used only when a cue has `play_res: None`.
    pub default_play_res: Option<(u32, u32)>,
    /// Global opacity multiplier in `0.0..=1.0`, combined with each cue's `\fad` (default `1.0`).
    pub opacity: f32,
    /// Whether to clip rendered cues to the overlay viewport (default `true`).
    pub clip: bool,
}

impl Default for SubtitleOverlayStyle {
    fn default() -> Self {
        Self {
            font_scale: 1.0,
            default_font_size: None,
            font_family: None,
            primary_color: None,
            outline_color: None,
            outline_scale: 1.0,
            shadow_scale: 1.0,
            margin_scale: 1.0,
            background: None,
            plain_background: Some(DEFAULT_PLAIN_BG),
            bottom_offset: 0.0,
            default_play_res: None,
            opacity: 1.0,
            clip: true,
        }
    }
}

impl SubtitleOverlayStyle {
    /// Multiplies all resolved font sizes by `scale` (non-finite values are ignored; negatives
    /// clamp to `0.0`).
    pub fn font_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() {
            self.font_scale = scale.max(0.0);
        }
        self
    }

    /// Sets the fallback font size in logical points for cues without `play_res` or `font_size`.
    pub fn default_font_size(mut self, size: f32) -> Self {
        if size.is_finite() && size > 0.0 {
            self.default_font_size = Some(size);
        }
        self
    }

    /// Forces `family` on every subtitle run, overriding cue `font_name` (empty/blank strings are
    /// ignored).
    pub fn font_family(mut self, family: impl Into<String>) -> Self {
        let f = family.into();
        if !f.trim().is_empty() {
            self.font_family = Some(f);
        }
        self
    }

    /// Overrides the primary fill color for every active run.
    pub fn primary_color(mut self, color: Color) -> Self {
        self.primary_color = Some(color);
        self
    }

    /// Overrides the outline color for every run.
    pub fn outline_color(mut self, color: Color) -> Self {
        self.outline_color = Some(color);
        self
    }

    /// Multiplies outline widths by `scale` (non-finite values are ignored; negatives clamp to
    /// `0.0`).
    pub fn outline_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() {
            self.outline_scale = scale.max(0.0);
        }
        self
    }

    /// Multiplies drop-shadow depths by `scale` (non-finite values are ignored; negatives clamp to
    /// `0.0`).
    pub fn shadow_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() {
            self.shadow_scale = scale.max(0.0);
        }
        self
    }

    /// Multiplies cue margins by `scale` (non-finite values are ignored; negatives clamp to `0.0`).
    pub fn margin_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() {
            self.margin_scale = scale.max(0.0);
        }
        self
    }

    /// Forces a backdrop box color behind every cue.
    pub fn background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    /// Sets or clears the backdrop box color behind unstyled `play_res: None` cues (such as
    /// WebVTT).
    pub fn plain_background(mut self, color: Option<Color>) -> Self {
        self.plain_background = color;
        self
    }

    /// Shifts bottom-aligned unpositioned cues upward by `points` logical points (for example to
    /// clear transport controls).
    pub fn bottom_offset(mut self, points: f32) -> Self {
        if points.is_finite() {
            self.bottom_offset = points.max(0.0);
        }
        self
    }

    /// Sets a fallback `(PlayResX, PlayResY)` used when a cue has `play_res: None`.
    pub fn default_play_res(mut self, width: u32, height: u32) -> Self {
        if width > 0 && height > 0 {
            self.default_play_res = Some((width, height));
        }
        self
    }

    /// Sets the global opacity multiplier in `0.0..=1.0`, combined with each cue's `\fad`.
    pub fn opacity(mut self, opacity: f32) -> Self {
        if opacity.is_finite() {
            self.opacity = opacity.clamp(0.0, 1.0);
        }
        self
    }

    /// Controls whether cues are clipped to the overlay viewport (default `true`).
    pub fn clip(mut self, clip: bool) -> Self {
        self.clip = clip;
        self
    }
}

/// Non-interactive, out-of-flow subtitle overlay rendered over a video viewport (such as
/// `El::video`).
///
/// Place the returned [`El`] as a sibling after the video inside the same viewport-sized parent
/// container. It positions itself with `absolute(0.0, 0.0)`, marks itself [`El::inert`] so pointer
/// and keyboard events pass through to the video and controls, and applies
/// [`El::instant_changes`] / [`El::instant_entrances`] so `\move`, `\fad`, and karaoke updates
/// land immediately at `time_secs` without triggering extra animation frames.
#[derive(Clone, Debug)]
pub struct SubtitleOverlay<'a> {
    cues: &'a [SubtitleCue],
    time_secs: f64,
    viewport: [f32; 2],
    style: SubtitleOverlayStyle,
    key: Option<String>,
}

impl<'a> SubtitleOverlay<'a> {
    /// Creates a subtitle overlay for `cues` sampled at playback timestamp `time_secs` inside a
    /// `[width, height]` logical-point viewport.
    pub fn new(cues: &'a [SubtitleCue], time_secs: f64, viewport: [f32; 2]) -> Self {
        Self {
            cues,
            time_secs,
            viewport,
            style: SubtitleOverlayStyle::default(),
            key: None,
        }
    }

    /// Replaces the overlay's [`SubtitleOverlayStyle`] overrides.
    pub fn style(mut self, style: SubtitleOverlayStyle) -> Self {
        self.style = style;
        self
    }

    /// Multiplies all resolved font sizes by `scale`.
    pub fn font_scale(mut self, scale: f32) -> Self {
        self.style = self.style.font_scale(scale);
        self
    }

    /// Forces `family` on every subtitle run, overriding cue `font_name`.
    pub fn font_family(mut self, family: impl Into<String>) -> Self {
        self.style = self.style.font_family(family);
        self
    }

    /// Overrides the primary fill color for every active run.
    pub fn primary_color(mut self, color: Color) -> Self {
        self.style = self.style.primary_color(color);
        self
    }

    /// Multiplies outline widths by `scale`.
    pub fn outline_scale(mut self, scale: f32) -> Self {
        self.style = self.style.outline_scale(scale);
        self
    }

    /// Multiplies drop-shadow depths by `scale`.
    pub fn shadow_scale(mut self, scale: f32) -> Self {
        self.style = self.style.shadow_scale(scale);
        self
    }

    /// Forces a backdrop box color behind every cue.
    pub fn background(mut self, color: Color) -> Self {
        self.style = self.style.background(color);
        self
    }

    /// Sets or clears the backdrop box color behind unstyled `play_res: None` cues (such as
    /// WebVTT).
    pub fn plain_background(mut self, color: Option<Color>) -> Self {
        self.style = self.style.plain_background(color);
        self
    }

    /// Shifts bottom-aligned unpositioned cues upward by `points` logical points.
    pub fn bottom_offset(mut self, points: f32) -> Self {
        self.style = self.style.bottom_offset(points);
        self
    }

    /// Sets a fallback `(PlayResX, PlayResY)` used when a cue has `play_res: None`.
    pub fn default_play_res(mut self, width: u32, height: u32) -> Self {
        self.style = self.style.default_play_res(width, height);
        self
    }

    /// Sets the global opacity multiplier in `0.0..=1.0`, combined with each cue's `\fad`.
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.style = self.style.opacity(opacity);
        self
    }

    /// Controls whether cues are clipped to the overlay viewport (default `true`).
    pub fn clip(mut self, clip: bool) -> Self {
        self.style = self.style.clip(clip);
        self
    }

    /// Sets an element key on the overlay root.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Builds the overlay [`El`].
    pub fn build(self, k: &Kit) -> El {
        let vw = sanitize_dim(self.viewport[0]);
        let vh = sanitize_dim(self.viewport[1]);
        let mut root = el()
            .absolute(0.0, 0.0)
            .size(vw, vh)
            .inert()
            .instant_changes()
            .instant_entrances();
        if self.style.clip {
            root = root.clip_soft(0.0);
        }
        if let Some(key) = self.key {
            root = root.key(key);
        }
        if vw <= 0.0
            || vh <= 0.0
            || self.cues.is_empty()
            || self.style.opacity <= 0.0
            || self.style.font_scale <= 0.0
        {
            return root;
        }

        let order = sort_cue_indices(self.cues);
        let mut i = 0;
        while i < order.len() {
            let layer = self.cues[order[i]].layer;
            let mut j = i;
            while j < order.len() && self.cues[order[j]].layer == layer {
                j += 1;
            }
            root = append_layer(root, self.cues, &order[i..j], self.time_secs, [vw, vh], &self.style, k);
            i = j;
        }
        root
    }
}

fn apply_col_align(mut c: El, h: HAlign, v: VAlign) -> El {
    c = match h {
        HAlign::Left => c.items_start(),
        HAlign::Center => c.items_center(),
        HAlign::Right => c.items_end(),
    };
    match v {
        VAlign::Top => c.justify_start(),
        VAlign::Middle => c.justify_center(),
        VAlign::Bottom => c.justify_end(),
    }
}

fn build_cue_el(rc: ResolvedCue, max_w: f32, k: &Kit) -> El {
    let (h, v) = split_align(rc.alignment);
    let mut font = TextStyle::new(rc.base_size, rc.base_weight)
        .family(k.ty.body.family)
        .tracking(rc.base_spacing);
    if rc.base_italic {
        font = font.italic();
    }

    let mut t = text(rc.content)
        .font(font)
        .color(rc.base_color)
        .align(text_align(h))
        .wrap();
    if !rc.spans.is_empty() {
        t = t.spans(rc.spans);
    }
    if !rc.span_styles.is_empty() {
        t = t.span_styles(rc.span_styles);
    }
    if !rc.strikes.is_empty() {
        t = t.strikes(rc.strikes);
    }
    if let Some(st) = rc.uniform_stroke {
        t = t.text_stroke(st.width, st.color);
    } else if !rc.stroke_ranges.is_empty() {
        t = t.text_stroke_ranges(rc.stroke_ranges);
    }
    if let Some(sh) = rc.uniform_shadow {
        t = t.text_shadow(sh.x, sh.y, sh.blur, sh.color);
    } else if !rc.shadow_ranges.is_empty() {
        t = t.text_shadow_ranges(rc.shadow_ranges);
    }

    let mut node = if let Some(bd) = rc.backdrop {
        let mut b = el().fill(bd.color).px(bd.pad_x).py(bd.pad_y).max_w(max_w).child(t);
        if bd.rounded {
            b = b.radius(k.radius.xs);
        }
        if let Some(sh) = bd.shadow {
            b = b.box_shadow(sh);
        }
        b
    } else {
        t.max_w(max_w)
    };

    let has_scale = (rc.scale_xy.0 - 1.0).abs() > 0.0001 || (rc.scale_xy.1 - 1.0).abs() > 0.0001;
    if rc.rotate_rad != 0.0 || has_scale {
        let (ox, oy) = align_origin(h, v);
        node = node.origin(ox, oy);
        if has_scale {
            node = node.scale_xy(rc.scale_xy.0, rc.scale_xy.1);
        }
        if rc.rotate_rad != 0.0 {
            node = node.rotate(rc.rotate_rad);
        }
    }
    if rc.blur_sigma > 0.0 {
        node = node.blur(rc.blur_sigma);
    }
    if rc.alpha < 1.0 {
        node = node.layer_opacity(rc.alpha);
    }
    node
}

fn append_layer(
    mut root: El,
    cues: &[SubtitleCue],
    layer_indices: &[usize],
    time_secs: f64,
    viewport: [f32; 2],
    cfg: &SubtitleOverlayStyle,
    k: &Kit,
) -> El {
    let mut slots: Vec<(SubtitleAlign, Vec<ResolvedCue>)> = Vec::new();
    let mut positioned: Vec<(f32, f32, ResolvedCue)> = Vec::new();

    for &idx in layer_indices {
        let Some(rc) = resolve_cue(&cues[idx], time_secs, viewport, cfg) else {
            continue;
        };
        if let Some((ax, ay)) = rc.anchor {
            positioned.push((ax, ay, rc));
        } else if let Some((_, list)) = slots.iter_mut().find(|(a, _)| *a == rc.alignment) {
            list.push(rc);
        } else {
            slots.push((rc.alignment, vec![rc]));
        }
    }

    for (align, mut list) in slots {
        let (h, v) = split_align(align);
        let edge_mv = list.first().map_or(0.0, |rc| rc.margins.vertical);
        let mut slot = apply_col_align(
            col().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).gap(STACK_GAP_PT),
            h,
            v,
        );
        slot = match v {
            VAlign::Top => slot.pt(edge_mv),
            VAlign::Middle => slot,
            VAlign::Bottom => {
                // Keep the earliest cue anchored nearest the bottom edge and stack newer ones above.
                list.reverse();
                slot.pb(edge_mv + cfg.bottom_offset)
            }
        };
        for rc in list {
            let (ml, mr) = (rc.margins.left, rc.margins.right);
            let max_w = (viewport[0] - ml - mr).max(1.0);
            let cue_el = build_cue_el(rc, max_w, k);
            let row = match h {
                HAlign::Left => col().w_full().pl(ml).pr(mr).items_start(),
                HAlign::Center => col().w_full().pl(ml).pr(mr).items_center(),
                HAlign::Right => col().w_full().pl(ml).pr(mr).items_end(),
            };
            slot = slot.child(row.child(cue_el));
        }
        root = root.child(slot);
    }

    for (ax, ay, rc) in positioned {
        let (h, v) = split_align(rc.alignment);
        let (left, top) = anchor_box_origin(ax, ay, viewport, h, v);
        let cue_el = build_cue_el(rc, viewport[0], k);
        let anchor_box = apply_col_align(
            col().absolute(left, top).size(viewport[0], viewport[1]),
            h,
            v,
        );
        root = root.child(anchor_box.child(cue_el));
    }

    root
}

#[cfg(test)]
mod tests;
