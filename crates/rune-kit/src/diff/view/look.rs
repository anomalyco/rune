//! Diff palette, colours, typography, and gutter metrics derived from [`Kit`].

use std::hash::{Hash, Hasher};

use rune::{Anim, Color, El, Icon, TextStyle};

use super::DiffView;
use crate::Kit;
use crate::diff::LineKind;
use crate::diff::state::{GAP_H, HEADER_H, LINE_H, NOTE_H};
use crate::syntax::SyntaxTheme;
use crate::tokens::palette::tint;

/// Colours for [`DiffView`].
///
/// [`DiffLook::from_kit`] fills every slot with the exact colours [`DiffView`] uses by default,
/// derived from a [`Kit`]'s palette and semantic text roles
/// ([`TextRole::Added`](crate::TextRole::Added),
/// [`TextRole::Removed`](crate::TextRole::Removed)). [`DiffLook::neutral`] uses
/// [`Kit::neutral`]. Each builder method overrides one slot or group of slots; pass the result
/// to [`DiffView::look`].
///
/// Implements [`Hash`] across every colour slot so overrides invalidate [`DiffView`]'s memoised
/// rows automatically and values can live inside app `memo` keys.
///
/// ```
/// # use rune::Color;
/// # use rune_kit::{Kit, diff::{DiffLook, DiffState, DiffView}};
/// # struct App { diff: DiffState }
/// # let s = &App { diff: DiffState::default() };
/// # let k = Kit::neutral(true);
/// let add_line = Color { r: 0.08, g: 0.22, b: 0.14, a: 1.0 };
/// let add_gutter = Color { r: 0.11, g: 0.30, b: 0.19, a: 1.0 };
/// let add_word = Color { r: 0.16, g: 0.42, b: 0.26, a: 1.0 };
/// let look = DiffLook::from_kit(&k).added(add_line, add_gutter, add_word);
/// # let _ =
/// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
///     .look(look)
///     .build(s, &k)
/// # ;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct DiffLook {
    bg: Color,
    text: Color,
    muted: Color,
    faint: Color,
    border: Color,
    header_bg: Color,
    hover: Color,
    add: Tints,
    del: Tints,
    gap_bg: Color,
    separator: Color,
    empty_bg: Color,
    selected: Color,
    selected_gutter: Color,
    selection: Color,
    accent: Color,
    on_accent: Color,
}

impl DiffLook {
    /// Fills every diff colour from `k`'s palette and semantic text roles — identical to the
    /// defaults [`DiffView`] renders when [`DiffView::look`] is not called.
    pub fn from_kit(k: &Kit) -> DiffLook {
        let c = &k.c;
        let bg = c.bg_base;
        let dark = k.dark;
        let high_contrast = k.is_increased_contrast();
        let floor = k.text_floor();
        let tints = |hue: Color, fg: Color| {
            let gutter = k.change_tint(bg, hue, if dark { 0.2 } else { 0.17 });
            let raw_number = tint(c.text_muted, hue, 0.7);
            let number = if high_contrast { crate::legible(raw_number, gutter, floor) } else { raw_number };
            Tints {
                line: k.change_tint(bg, hue, if dark { 0.13 } else { 0.1 }),
                gutter,
                word: k.change_tint(bg, hue, if dark { 0.32 } else { 0.27 }),
                number,
                bar: hue,
                count: fg,
            }
        };
        let info = c.info.icon;
        DiffLook {
            bg,
            text: c.text_base,
            muted: c.text_muted,
            faint: c.text_faint,
            border: c.border_weak,
            header_bg: c.layer_01,
            hover: k.alpha(c.text_base, if dark { 0.06 } else { 0.035 }),
            add: tints(k.role_color(crate::TextRole::Added), k.roles.added.unwrap_or(c.success.fg)),
            del: tints(k.role_color(crate::TextRole::Removed), k.roles.removed.unwrap_or(c.danger.fg)),
            gap_bg: tint(bg, info, if dark { 0.1 } else { 0.06 }),
            separator: tint(bg, if dark { c.white } else { Color::BLACK }, if dark { 0.05 } else { 0.02 }),
            empty_bg: tint(bg, c.text_base, if dark { 0.03 } else { 0.025 }),
            selected: k.change_tint(bg, info, if dark { 0.2 } else { 0.14 }),
            selected_gutter: k.change_tint(bg, info, if dark { 0.32 } else { 0.26 }),
            selection: k.selection(),
            accent: info,
            on_accent: c.white,
        }
    }

    /// Rune's neutral light or dark diff palette ([`Kit::neutral`]'s tokens), for apps without a
    /// custom [`Kit`].
    pub fn neutral(dark: bool) -> DiffLook {
        DiffLook::from_kit(&Kit::neutral(dark))
    }

    /// Background of the diff viewport, unchanged context lines, context gutters, empty/binary
    /// file notes, and the 2 pt gap between stacked [`FoldRow::LineInfo`](super::FoldRow::LineInfo)
    /// expand buttons.
    pub fn bg(mut self, c: Color) -> Self {
        self.bg = c;
        self
    }

    /// Default code text colour (where syntax highlighting leaves no override), selected line
    /// numbers, file-header path text, and hovered [`FoldRow::LineInfo`](super::FoldRow::LineInfo)
    /// chevrons.
    pub fn text(mut self, c: Color) -> Self {
        self.text = c;
        self
    }

    /// Secondary labels and icons: header collapse triangle, renamed old path and status label,
    /// [`FoldRow::Summary`](super::FoldRow::Summary) expand icons and unchanged count, empty/binary
    /// note messages, and no-newline-at-EOF markers.
    pub fn muted(mut self, c: Color) -> Self {
        self.muted = c;
        self
    }

    /// Unselected context line numbers, [`FoldRow::Summary`](super::FoldRow::Summary) `@@` hunk
    /// headers, rename arrows, file-mode changes, and resting
    /// [`FoldRow::LineInfo`](super::FoldRow::LineInfo) chevrons, counts, and underlines.
    pub fn faint(mut self, c: Color) -> Self {
        self.faint = c;
        self
    }

    /// 1 pt rules bordering file headers and the center divider in split mode.
    pub fn border(mut self, c: Color) -> Self {
        self.border = c;
        self
    }

    /// Background fill of built-in and sticky file headers.
    pub fn header(mut self, bg: Color) -> Self {
        self.header_bg = bg;
        self
    }

    /// Hover overlay painted over diff lines and header/gap buttons.
    pub fn hover(mut self, c: Color) -> Self {
        self.hover = c;
        self
    }

    /// Added line row wash, line-number gutter fill, and inline word-change highlight.
    pub fn added(mut self, line: Color, gutter: Color, word: Color) -> Self {
        self.add.line = line;
        self.add.gutter = gutter;
        self.add.word = word;
        self
    }

    /// 3 pt vertical marker bar at the left edge of added lines.
    pub fn added_bar(mut self, c: Color) -> Self {
        self.add.bar = c;
        self
    }

    /// Line-number text colour on unselected added lines.
    pub fn added_number(mut self, c: Color) -> Self {
        self.add.number = c;
        self
    }

    /// `+N` addition count and `Added` file-status label colour in file headers.
    pub fn added_count(mut self, c: Color) -> Self {
        self.add.count = c;
        self
    }

    /// Removed line row wash, line-number gutter fill, and inline word-change highlight.
    pub fn removed(mut self, line: Color, gutter: Color, word: Color) -> Self {
        self.del.line = line;
        self.del.gutter = gutter;
        self.del.word = word;
        self
    }

    /// 3 pt vertical marker bar at the left edge of removed lines.
    pub fn removed_bar(mut self, c: Color) -> Self {
        self.del.bar = c;
        self
    }

    /// Line-number text colour on unselected removed lines.
    pub fn removed_number(mut self, c: Color) -> Self {
        self.del.number = c;
        self
    }

    /// `−N` deletion count and `Deleted` file-status label colour in file headers.
    pub fn removed_count(mut self, c: Color) -> Self {
        self.del.count = c;
        self
    }

    /// Background fill of [`FoldRow::Summary`](super::FoldRow::Summary) folded unchanged-range
    /// rows.
    pub fn gap(mut self, bg: Color) -> Self {
        self.gap_bg = bg;
        self
    }

    /// Background fill of [`FoldRow::LineInfo`](super::FoldRow::LineInfo) folded unchanged-range
    /// rows and their expand buttons.
    pub fn separator(mut self, bg: Color) -> Self {
        self.separator = bg;
        self
    }

    /// Background fill of empty placeholder halves opposite single-sided lines in split mode.
    pub fn empty(mut self, bg: Color) -> Self {
        self.empty_bg = bg;
        self
    }

    /// Selected line row tint and gutter fill.
    pub fn selected(mut self, line: Color, gutter: Color) -> Self {
        self.selected = line;
        self.selected_gutter = gutter;
        self
    }

    /// Selection highlight for selectable code text ([`El::selection_color`](rune::El::selection_color)).
    pub fn selection(mut self, c: Color) -> Self {
        self.selection = c;
        self
    }

    /// Background (`bg`) and glyph (`icon`) colours of the hovered-line `+` comment button.
    pub fn accent(mut self, bg: Color, icon: Color) -> Self {
        self.accent = bg;
        self.on_accent = icon;
        self
    }
}

/// Colours and type, from the kit's palette so themes restyle them.
pub(super) struct Look {
    pub(super) font: TextStyle,
    pub(super) label: TextStyle,
    pub(super) small: TextStyle,
    /// [`FoldRow::LineInfo`]'s count: the interface face at the code's size, on the row's height.
    pub(super) separator_text: TextStyle,
    /// [`FoldRow::LineInfo`]'s row: the background 2% toward black, 5% toward white in dark
    /// (OpenCode's `--diffs-bg-separator-override`).
    pub(super) separator: Color,
    /// The advance of a mono column.
    pub(super) adv: f32,
    pub(super) bg: Color,
    pub(super) text: Color,
    pub(super) muted: Color,
    pub(super) faint: Color,
    pub(super) border: Color,
    pub(super) header_bg: Color,
    pub(super) hover: Color,
    pub(super) hover_motion: Option<(Anim, Anim)>,
    pub(super) add: Tints,
    pub(super) del: Tints,
    pub(super) gap_bg: Color,
    pub(super) empty_bg: Color,
    pub(super) selected: Color,
    pub(super) selected_gutter: Color,
    pub(super) selection: Color,
    pub(super) accent: Color,
    pub(super) on_accent: Color,
    pub(super) focus: Color,
    pub(super) triangle_down: &'static Icon,
    pub(super) triangle_right: &'static Icon,
    pub(super) syntax: SyntaxTheme,
    pub(super) text_floor: f32,
    pub(super) scale: f32,
    /// Changes when anything above does, for memoised rows.
    pub(super) version: u64,
}

/// What an app overrides in a [`Look`] through [`DiffView`]'s builder.
#[derive(Default)]
pub(super) struct LookSpec {
    look: Option<DiffLook>,
    syntax_theme: Option<SyntaxTheme>,
    pub(super) code_font: Option<TextStyle>,
}

/// A line height of 0 means 1.25 × size in [`TextStyle`]; rows need the number.
fn resolve_line_height(font: TextStyle) -> TextStyle {
    let line_height = if font.line_height > 0.0 { font.line_height } else { (font.size * 1.25).ceil() };
    TextStyle { line_height, ..font }
}

impl<S: 'static> DiffView<S> {
    /// Override the diff's colour palette (by default [`DiffLook::from_kit`]).
    ///
    /// Syntax token colours remain controlled separately by [`Self::syntax_theme`]. Every slot in
    /// [`DiffLook`] hashes into the row memo version, so changing colours refreshes memoised rows
    /// without mutating [`DiffState`](super::DiffState).
    ///
    /// ```
    /// # use rune::Color;
    /// # use rune_kit::{Kit, diff::{DiffLook, DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// let header_bg = Color { r: 0.12, g: 0.13, b: 0.16, a: 1.0 };
    /// let look = DiffLook::from_kit(&k).header(header_bg);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .look(look)
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn look(mut self, look: DiffLook) -> Self {
        self.look.look = Some(look);
        self
    }

    /// Override the syntax highlighting palette (by default [`SyntaxTheme::from_kit`]).
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// use rune::Color;
    /// use rune_kit::syntax::{Syntax, SyntaxTheme};
    ///
    /// let theme = SyntaxTheme::from_kit(&k).with(Syntax::Keyword, Color { r: 0.9, g: 0.3, b: 0.6, a: 1.0 });
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .syntax_theme(theme)
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn syntax_theme(mut self, theme: SyntaxTheme) -> Self {
        self.look.syntax_theme = Some(theme);
        self
    }

    /// The face code and line numbers draw in (by default the kit's mono at 13 pt on 20 pt
    /// lines). Each code line is the font's line height tall (1.25 × size when it is 0), and
    /// horizontal scroll extents and line-number gutters follow the font's measured glyph widths.
    ///
    /// ```
    /// # use rune_kit::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// use rune::TextStyle;
    ///
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .code_font(TextStyle { size: 12.0, line_height: 20.0, ..k.ty.mono })
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn code_font(mut self, font: TextStyle) -> Self {
        self.look.code_font = Some(font);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub(super) struct Tints {
    pub(super) line: Color,
    pub(super) gutter: Color,
    pub(super) word: Color,
    pub(super) number: Color,
    pub(super) bar: Color,
    pub(super) count: Color,
}

impl Look {
    pub(super) fn new(k: &Kit, spec: LookSpec) -> Look {
        let colors = spec.look.unwrap_or_else(|| DiffLook::from_kit(k));
        let font = spec.code_font.map_or(TextStyle { size: k.text_size(13.0), line_height: k.text_size(LINE_H), ..k.ty.mono }, resolve_line_height);
        let mut look = Look {
            font,
            label: TextStyle { size: k.text_size(13.0), line_height: k.text_size(20.0), ..k.ty.ui_medium },
            small: TextStyle { size: k.text_size(12.0), line_height: k.text_size(16.0), ..k.ty.mono },
            separator_text: TextStyle { size: font.size, line_height: k.text_size(GAP_H), ..k.ty.ui },
            separator: colors.separator,
            adv: crate::diff::state::mono_advance(font),
            bg: colors.bg,
            text: colors.text,
            muted: colors.muted,
            faint: colors.faint,
            border: colors.border,
            header_bg: colors.header_bg,
            hover: colors.hover,
            hover_motion: k.motion.hover,
            add: colors.add,
            del: colors.del,
            gap_bg: colors.gap_bg,
            empty_bg: colors.empty_bg,
            selected: colors.selected,
            selected_gutter: colors.selected_gutter,
            selection: colors.selection,
            accent: colors.accent,
            on_accent: colors.on_accent,
            focus: k.c.border_focus,
            triangle_down: k.glyph.triangle_down,
            triangle_right: k.glyph.triangle_right,
            syntax: spec.syntax_theme.unwrap_or_else(|| SyntaxTheme::from_kit(k)),
            text_floor: k.text_floor(),
            scale: k.text_scale(),
            version: 0,
        };
        let mut h = std::hash::DefaultHasher::new();
        colors.hash(&mut h);
        look.focus.hash(&mut h);
        look.font.hash(&mut h);
        look.adv.to_bits().hash(&mut h);
        look.syntax.hash(&mut h);
        look.text_floor.to_bits().hash(&mut h);
        look.scale.to_bits().hash(&mut h);
        crate::tokens::kit::hash_anim_pair(look.hover_motion, &mut h);
        look.version = h.finish();
        look
    }

    pub(super) fn apply_hover_motion(&self, e: El) -> El {
        match self.hover_motion {
            Some((enter, exit)) => e.token_hover_motion(enter, exit),
            None => e,
        }
    }

    pub(super) fn tints(&self, kind: LineKind) -> Option<&Tints> {
        match kind {
            LineKind::Added => Some(&self.add),
            LineKind::Removed => Some(&self.del),
            LineKind::Context => None,
        }
    }

    pub(super) fn gutter_fill(&self, kind: LineKind, selected: bool) -> Color {
        match (selected, self.tints(kind)) {
            (true, _) => self.selected_gutter,
            (false, Some(t)) => t.gutter,
            (false, None) => self.bg,
        }
    }

    /// The height of a code line: the code font's line height.
    pub(super) fn line_h(&self) -> f32 { self.font.line_height }

    /// Where the 16 pt comment button sits in a line's gutter: centred on the first line.
    pub(super) fn plus_y(&self) -> f32 { ((self.line_h() - self.glyph(16.0)) / 2.0).max(0.0) }

    pub(super) fn glyph(&self, points: f32) -> f32 { if self.scale == 1.0 { points } else { points * self.scale } }

    pub(super) fn header_h(&self) -> f32 { self.glyph(HEADER_H) }

    pub(super) fn gap_h(&self) -> f32 { self.glyph(GAP_H) }

    pub(super) fn note_h(&self) -> f32 { self.glyph(NOTE_H) }

    /// One line-number column for numbers of `digits` digits.
    pub(super) fn number_w(&self, digits: u32) -> f32 {
        (digits as f32 * self.adv + 16.0).ceil()
    }
}

#[cfg(test)]
#[path = "look_tests.rs"]
mod tests;
