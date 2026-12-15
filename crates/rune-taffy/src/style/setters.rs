//! Builder setters for [`CompactStyle`].

mod placement;

use super::*;

type TemplateTrack = GridTemplateComponent<<Style as CoreStyle>::CustomIdent>;

fn build_grid_tracks(tracks: &[(f32, f32)]) -> Vec<TemplateTrack> {
    tracks
        .iter()
        .map(|&(min, share)| {
            let min = if min.is_finite() { min.max(0.0) } else { 0.0 };
            if share.is_finite() && share > 0.0 {
                minmax(length(min), fr(share))
            } else {
                length(min)
            }
        })
        .collect()
}

fn build_auto_tracks(count: RepetitionCount, min_size: f32) -> Vec<TemplateTrack> {
    if min_size.is_finite() && min_size > 0.0 {
        vec![repeat(count, vec![minmax(length(min_size), fr(1.0))])]
    } else {
        vec![fr(1.0)]
    }
}

macro_rules! compact_setters {
    (size_dim: $( $name:ident($ty:ty) => ($idx:ident, $field:ident . $axis:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, d: $ty) {
                self.set_size_slot($idx, d.into_raw(), |s| s.$field.$axis = d);
            }
        )*
    };
    (f16_lpa: $( $name:ident($ty:ty) => ($idx:ident, $field:ident . $axis:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, d: $ty) {
                self.set_f16_lpa_slot($idx, d.into_raw(), |s| s.$field.$axis = d);
            }
        )*
    };
    (pad: $( $name:ident => ($idx:ident, $side_idx:expr, $bit:expr, $side:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, p: f32) {
                if !self.is_full() {
                    if !self.has_cold_padding()
                        && let Some(h) = pack_f16_exact(p)
                    {
                        self.f16_vals[$idx] = h;
                        self.len_tags &= !(1 << $bit);
                        return;
                    }
                    let cur_pad = self.inline_pad_raw();
                    self.modify_box_model(|bm| {
                        bm.ensure_padding(cur_pad);
                        bm.set_padding_side($side_idx, p);
                    });
                } else {
                    self.modify_cold_preserve_display(|s| s.padding.$side = LengthPercentage::length(p));
                }
            }
        )*
    };
    (f16: $( $name:ident => ($hot:ident, $cold:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, v: f32) {
                if self.extra.is_none()
                    && let Some(h) = pack_f16_exact(v)
                {
                    self.$hot = h;
                    return;
                }
                if !self.is_full() {
                    self.modify_box_model(|bm| bm.$cold = v);
                } else {
                    self.modify_cold_preserve_display(|s| s.$cold = v);
                }
            }
        )*
    };
    (sync: $( $name:ident($ty:ty) => ($hot:ident $(& $mask:expr)?, $pack:ident, $cold:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, v: $ty) {
                self.$hot = $( (self.$hot & $mask) | )? $pack(v);
                self.sync_full(|s| s.$cold = v);
            }
        )*
    };
    (cold_bm: $( $(#[$meta:meta])* $name:ident($v:ident: $ty:ty) if $is_default:expr => ($bm:ident => $bm_set:expr, $field:ident); )*) => {
        $(
            $(#[$meta])*
            #[inline(always)]
            pub fn $name(&mut self, $v: $ty) {
                if self.extra.is_none() && $is_default {
                    return;
                }
                if !self.is_full() {
                    self.modify_box_model(|$bm| $bm_set);
                } else {
                    self.modify_cold_preserve_display(|s| s.$field = $v);
                }
            }
        )*
    };
    (margin: $( $name:ident => $( ($side:ident, $idx:expr) ),+; )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, m: f32) {
                if self.extra.is_none() && m == 0.0 {
                    return;
                }
                if !self.is_full() {
                    self.modify_box_model(|bm| { $( bm.set_margin_side($idx, m); )+ });
                } else {
                    let v = LengthPercentageAuto::length(m);
                    self.modify_cold_preserve_display(|s| { $( s.margin.$side = v; )+ });
                }
            }
        )*
    };
    (grid_axis: $( ($field:ident, $equal:ident, $grid:ident, $tracks:ident, $fit:ident, $fill:ident, $axis:literal, $other:literal); )*) => {
        $(
            #[inline(always)]
            pub fn $equal(&mut self, n: usize) {
                self.modify_grid_preserve_hidden(|s| s.$field = vec![fr(1.0); n.max(1)]);
            }
            #[doc = concat!("A grid of these ", $axis, ", each `(min, share)`: `minmax(min, share fr)`, or exactly `min`\nwith no share. Existing ", $other, " tracks are preserved (or remain automatic).")]
            #[inline(always)]
            pub fn $grid(&mut self, tracks: &[(f32, f32)]) {
                self.modify_grid_preserve_hidden(|s| s.$field = build_grid_tracks(tracks));
            }
            #[doc = concat!("A grid of these ", $axis, " using full CSS Grid [`TrackSizingFunction`]s (`auto`,\n`min-content`, `max-content`, `fit-content`, `fr`, fixed lengths, or `minmax`). Existing\n", $other, " tracks are preserved (or remain automatic).")]
            #[inline(always)]
            pub fn $tracks(&mut self, tracks: &[TrackSizingFunction]) {
                crate::register_css_grid_layout();
                self.modify_cold_preserve_display(|s| {
                    s.display = Display::Grid;
                    s.$field = tracks.iter().copied().map(GridTemplateComponent::Single).collect();
                });
            }
            #[inline(always)]
            pub fn $fit(&mut self, min_size: f32) {
                self.modify_grid_preserve_hidden(|s| s.$field = build_auto_tracks(RepetitionCount::AutoFit, min_size));
            }
            #[inline(always)]
            pub fn $fill(&mut self, min_size: f32) {
                self.modify_grid_preserve_hidden(|s| s.$field = build_auto_tracks(RepetitionCount::AutoFill, min_size));
            }
        )*
    };
}

impl CompactStyle {
    #[inline(always)]
    fn set_size_slot(&mut self, idx: usize, raw: CompactLength, cold_set: impl FnOnce(&mut Style)) {
        if !self.is_full() {
            let (v, t) = pack_raw_len(raw);
            if let Some(code) = encode_dim_tag(t) {
                self.size_vals[idx] = if code >= 2 { 0 } else { v };
                let shift = idx * 2;
                self.len_tags = (self.len_tags & !(0b11 << shift)) | (code << shift);
                return;
            }
        }
        self.modify_cold_preserve_display(cold_set);
    }

    #[inline(always)]
    fn set_f16_lpa_slot(
        &mut self,
        f16_idx: usize,
        raw: CompactLength,
        cold_set: impl FnOnce(&mut Style),
    ) {
        if !self.is_full() {
            let (v, t) = pack_raw_len(raw);
            if let Some(code) = encode_dim_tag(t) {
                let shift = (f16_idx + 2) * 2;
                if code >= 2 {
                    self.f16_vals[f16_idx] = 0;
                    self.len_tags = (self.len_tags & !(0b11 << shift)) | (code << shift);
                    return;
                } else if let Some(h) = pack_f16_bits_exact(v) {
                    self.f16_vals[f16_idx] = h;
                    self.len_tags = (self.len_tags & !(0b11 << shift)) | (code << shift);
                    return;
                }
            }
        }
        self.modify_cold_preserve_display(cold_set);
    }

    #[inline(always)]
    fn modify_grid_preserve_hidden(&mut self, f: impl FnOnce(&mut Style)) {
        crate::register_css_grid_layout();
        self.modify_cold_preserve_display(|s| {
            if s.display != Display::None {
                s.display = Display::Grid;
            }
            f(s);
        });
    }

    /// Mirrors a hot-field write into a full cold style, if there is one.
    #[inline(always)]
    fn sync_full(&mut self, f: impl FnOnce(&mut Style)) {
        if let Some(rc) = &mut self.extra
            && matches!(rc.as_ref(), ColdStyle::Full(_))
        {
            let ColdStyle::Full(s) = Rc::make_mut(rc) else {
                unreachable!();
            };
            f(s);
        }
    }

    compact_setters! {
        size_dim:
        set_width(Dimension) => (IDX_SIZE_W, size.width);
        set_height(Dimension) => (IDX_SIZE_H, size.height);
    }

    compact_setters! {
        f16_lpa:
        set_min_width(LengthPercentageAuto) => (F16_MIN_W, min_size.width);
        set_min_height(LengthPercentageAuto) => (F16_MIN_H, min_size.height);
        set_max_width(LengthPercentageAuto) => (F16_MAX_W, max_size.width);
        set_max_height(LengthPercentageAuto) => (F16_MAX_H, max_size.height);
    }

    #[inline(always)]
    pub fn set_size(&mut self, size: Size<Dimension>) {
        self.set_width(size.width);
        self.set_height(size.height);
    }

    compact_setters! {
        pad:
        set_pad_left => (F16_PAD_L, 0, 12, left);
        set_pad_right => (F16_PAD_R, 1, 13, right);
        set_pad_top => (F16_PAD_T, 2, 14, top);
        set_pad_bottom => (F16_PAD_B, 3, 15, bottom);
    }

    #[inline(always)]
    pub fn set_padding_all(&mut self, p: f32) {
        if !self.is_full() {
            if !self.has_cold_padding()
                && let Some(h) = pack_f16_exact(p)
            {
                self.f16_vals[F16_PAD_L..=F16_PAD_B].fill(h);
                self.len_tags &= !0xF000;
                return;
            }
            self.modify_box_model(|bm| bm.set_padding_all_lengths(p));
        } else {
            let lp = LengthPercentage::length(p);
            self.modify_cold_preserve_display(|s| {
                s.padding = Rect {
                    left: lp,
                    right: lp,
                    top: lp,
                    bottom: lp,
                };
            });
        }
    }

    #[inline(always)]
    pub fn set_gap(&mut self, column: f32, row: f32) {
        if self.extra.is_none()
            && let (Some(cw), Some(rh)) = (pack_f16_exact(column), pack_f16_exact(row))
        {
            self.gap_w_f16 = cw;
            self.gap_h_f16 = rh;
            self.mode_flags &= !(MODE_GAP_W_PCT | MODE_GAP_H_PCT);
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| bm.set_gap_lengths(column, row));
        } else {
            self.modify_cold_preserve_display(|s| {
                s.gap = Size {
                    width: LengthPercentage::length(column),
                    height: LengthPercentage::length(row),
                };
            });
        }
    }

    #[inline(always)]
    pub fn set_grow(&mut self, g: f32) {
        if self.extra.is_none()
            && let Some(gb) = pack_f16_exact(g)
        {
            self.flex_grow_f16 = gb;
            self.flex_shrink_f16 = ONE_F16;
            self.mode_flags |= MODE_BASIS_ZERO;
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| {
                bm.flex_grow = g;
                bm.flex_shrink = 1.0;
                bm.set_flex_basis_raw(0, 0);
            });
        } else {
            self.modify_cold_preserve_display(|s| {
                s.flex_grow = g;
                s.flex_shrink = 1.0;
                s.flex_basis = Dimension::ZERO;
            });
        }
    }

    compact_setters! {
        f16:
        set_flex_grow => (flex_grow_f16, flex_grow);
        set_flex_shrink => (flex_shrink_f16, flex_shrink);
    }

    #[inline(always)]
    pub fn set_flex_basis(&mut self, basis: Dimension) {
        let (bits, tag) = pack_raw_len(basis.into_raw());
        if self.extra.is_none() {
            if tag as usize == CompactLength::AUTO_TAG {
                self.mode_flags &= !MODE_BASIS_ZERO;
                return;
            }
            if tag as usize == CompactLength::LENGTH_TAG && bits == 0 {
                self.mode_flags |= MODE_BASIS_ZERO;
                return;
            }
        }
        if !self.is_full()
            && let Some(code) = encode_dim_tag(tag)
        {
            self.modify_box_model(|bm| bm.set_flex_basis_raw(bits, code));
            return;
        }
        self.modify_cold_preserve_display(|s| s.flex_basis = basis);
    }

    /// Sets CSS `display`, lazily registering the CSS Grid or Block solver when
    /// `Display::Grid`, `Display::Block`, or `Display::FlowRoot` is selected.
    #[inline(always)]
    pub fn set_display(&mut self, display: Display) {
        match display {
            Display::Grid => {
                crate::register_css_grid_layout();
                self.modify_cold_preserve_display(|s| s.display = Display::Grid);
                return;
            }
            Display::Block | Display::FlowRoot => {
                crate::register_block_layout();
            }
            Display::Flex | Display::None => {}
        }
        if !self.is_full() {
            self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | encode_display(display);
        } else {
            self.modify_cold_preserve_display(|s| s.display = display);
        }
    }

    #[inline(always)]
    pub fn set_flex_wrap(&mut self, wrap: FlexWrap) {
        if let Some(code) = encode_wrap(wrap) {
            self.box_flags = (self.box_flags & !(0b11 << 2)) | (code << 2);
            self.sync_full(|s| s.flex_wrap = wrap);
            return;
        }
        self.modify_cold_preserve_display(|s| s.flex_wrap = wrap);
    }

    #[inline(always)]
    pub fn set_overflow(&mut self, x: Overflow, y: Overflow) {
        self.box_flags =
            (self.box_flags & 0x0F) | (encode_overflow(x) << 4) | (encode_overflow(y) << 6);
        self.sync_full(|s| s.overflow = Point { x, y });
    }

    compact_setters! {
        sync:
        set_flex_direction(FlexDirection) => (box_flags & !0b11, encode_dir, flex_direction);
        set_align_items(AlignItems) => (align_items_u8, pack_align_items, align_items);
        set_align_self(Option<AlignSelf>) => (align_self_u8, pack_align_self, align_self);
        set_justify_content(JustifyContent) => (justify_content_u8 & JUSTIFY_WHOLE_ROWS, pack_align_content, justify_content);
        set_align_content(AlignContent) => (align_content_u8, pack_align_content, align_content);
    }

    compact_setters! {
        cold_bm:
        set_justify_items(j: JustifyItems) if j == JustifyItems::NORMAL => (bm => bm.justify_items_u8 = pack_align_items(j), justify_items);
        set_justify_self(j: Option<JustifySelf>) if j.is_none() => (bm => bm.justify_self_u8 = pack_align_self(j), justify_self);
        set_grid_auto_flow(flow: GridAutoFlow) if flow == GridAutoFlow::Row => (bm => bm.grid_auto_flow = flow, grid_auto_flow);
        set_aspect_ratio(ratio: Option<f32>) if ratio.is_none() => (bm => bm.aspect_ratio = ratio, aspect_ratio);
        /// Sets CSS `contain` flags (e.g. `Contain::LAYOUT`, `Contain::PAINT`, `Contain::CONTENT`).
        set_contain(contain: Contain) if contain == Contain::NONE => (bm => bm.contain = contain, contain);
    }

    #[inline(always)]
    pub fn set_whole_rows(&mut self) {
        self.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
    }

    compact_setters! {
        grid_axis:
        (grid_template_columns, set_equal_columns, set_grid_columns, set_grid_column_tracks, set_auto_fit_columns, set_auto_fill_columns, "columns", "row");
        (grid_template_rows, set_equal_rows, set_grid_rows, set_grid_row_tracks, set_auto_fit_rows, set_auto_fill_rows, "rows", "column");
    }

    /// Border widths in points, `[top, right, bottom, left]`, which the box's padding and
    /// content lay out inside.
    #[inline(always)]
    pub fn set_border(&mut self, [top, right, bottom, left]: [f32; 4]) {
        if self.extra.is_none() && top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 {
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| bm.set_border_lengths([left, right, top, bottom]));
            return;
        }
        let l = LengthPercentage::length;
        self.modify_cold_preserve_display(|s| {
            s.border = Rect {
                left: l(left),
                right: l(right),
                top: l(top),
                bottom: l(bottom),
            };
        });
    }

    compact_setters! {
        margin:
        set_margin_left => (left, 0);
        set_margin_right => (right, 1);
        set_margin_top => (top, 2);
        set_margin_bottom => (bottom, 3);
        set_margin_x => (left, 0), (right, 1);
        set_margin_y => (top, 2), (bottom, 3);
    }
}
