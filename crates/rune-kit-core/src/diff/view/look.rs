//! Diff palette, colours, typography, and gutter metrics derived from [`Kit`].

use std::hash::{Hash, Hasher};

use rune::{Anim, Color, El, Icon, TextStyle};

use super::DiffView;
use crate::Kit;
use crate::diff::LineKind;
use crate::diff::state::{GAP_H, HEADER_H, LINE_H, NOTE_H};
use crate::syntax::SyntaxTheme;
use crate::tokens::palette::tint;

macro_rules! look_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p; self }
        look_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p); self }
        look_setters!($($rest)*);
    };
    ($(#[$m:meta])* [pair] $f:ident($a:ident: $A:ty, $b:ident: $B:ty) => ($($pa:ident).+, $($pb:ident).+); $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $a: $A, $b: $B) -> Self { self.$($pa).+ = $a; self.$($pb).+ = $b; self }
        look_setters!($($rest)*);
    };
    ($(#[$m:meta])* [triple] $f:ident($a:ident: $A:ty, $b:ident: $B:ty, $c:ident: $C:ty) => ($($pa:ident).+, $($pb:ident).+, $($pc:ident).+); $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $a: $A, $b: $B, $c: $C) -> Self {
            self.$($pa).+ = $a;
            self.$($pb).+ = $b;
            self.$($pc).+ = $c;
            self
        }
        look_setters!($($rest)*);
    };
}

/// Colours and typography for [`DiffView`].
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
/// # use rune_kit_core::{Kit, diff::{DiffLook, DiffState, DiffView}};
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
    code_font: Option<TextStyle>,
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
            code_font: None,
        }
    }

    /// Rune's neutral light or dark diff palette ([`Kit::neutral`]'s tokens), for apps without a
    /// custom [`Kit`].
    pub fn neutral(dark: bool) -> DiffLook {
        DiffLook::from_kit(&Kit::neutral(dark))
    }

    look_setters! {
        /// Background of the diff viewport, unchanged context lines, context gutters, empty/binary
        /// file notes, and the 2 pt gap between stacked [`FoldRow::LineInfo`](super::FoldRow::LineInfo)
        /// expand buttons.
        [set] bg(c: Color) => bg;
        /// Default code text colour (where syntax highlighting leaves no override), selected line
        /// numbers, file-header path text, and hovered [`FoldRow::LineInfo`](super::FoldRow::LineInfo)
        /// chevrons.
        [set] text(c: Color) => text;
        /// Secondary labels and icons: header collapse triangle, renamed old path and status label,
        /// [`FoldRow::Summary`](super::FoldRow::Summary) expand icons and unchanged count, empty/binary
        /// note messages, and no-newline-at-EOF markers.
        [set] muted(c: Color) => muted;
        /// Unselected context line numbers, [`FoldRow::Summary`](super::FoldRow::Summary) `@@` hunk
        /// headers, rename arrows, file-mode changes, and resting
        /// [`FoldRow::LineInfo`](super::FoldRow::LineInfo) chevrons, counts, and underlines.
        [set] faint(c: Color) => faint;
        /// 1 pt rules bordering file headers and the center divider in split mode.
        [set] border(c: Color) => border;
        /// Background fill of built-in and sticky file headers.
        [set] header(bg: Color) => header_bg;
        /// Hover overlay painted over diff lines and header/gap buttons.
        [set] hover(c: Color) => hover;
        /// Added line row wash, line-number gutter fill, and inline word-change highlight.
        [triple] added(line: Color, gutter: Color, word: Color) => (add.line, add.gutter, add.word);
        /// 3 pt vertical marker bar at the left edge of added lines.
        [set] added_bar(c: Color) => add.bar;
        /// Line-number text colour on unselected added lines.
        [set] added_number(c: Color) => add.number;
        /// `+N` addition count and `Added` file-status label colour in file headers.
        [set] added_count(c: Color) => add.count;
        /// Removed line row wash, line-number gutter fill, and inline word-change highlight.
        [triple] removed(line: Color, gutter: Color, word: Color) => (del.line, del.gutter, del.word);
        /// 3 pt vertical marker bar at the left edge of removed lines.
        [set] removed_bar(c: Color) => del.bar;
        /// Line-number text colour on unselected removed lines.
        [set] removed_number(c: Color) => del.number;
        /// `−N` deletion count and `Deleted` file-status label colour in file headers.
        [set] removed_count(c: Color) => del.count;
        /// Background fill of [`FoldRow::Summary`](super::FoldRow::Summary) folded unchanged-range
        /// rows.
        [set] gap(bg: Color) => gap_bg;
        /// Background fill of [`FoldRow::LineInfo`](super::FoldRow::LineInfo) folded unchanged-range
        /// rows and their expand buttons.
        [set] separator(bg: Color) => separator;
        /// Background fill of empty placeholder halves opposite single-sided lines in split mode.
        [set] empty(bg: Color) => empty_bg;
        /// Selected line row tint and gutter fill.
        [pair] selected(line: Color, gutter: Color) => (selected, selected_gutter);
        /// Selection highlight for selectable code text ([`El::selection_color`](rune::El::selection_color)).
        [set] selection(c: Color) => selection;
        /// Background (`bg`) and glyph (`icon`) colours of the hovered-line `+` comment button.
        [pair] accent(bg: Color, icon: Color) => (accent, on_accent);
        /// Face code and line numbers draw in (by default the kit's mono at 13 pt on 20 pt lines).
        /// Each code line is the font's line height tall (1.25 × size when it is 0), and horizontal
        /// scroll extents and line-number gutters follow the font's measured glyph widths.
        /// Overridden by [`DiffView::code_font`] when both are set.
        [some] code_font(font: TextStyle) => code_font;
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

impl LookSpec {
    pub(super) fn resolved_code_font(&self) -> Option<TextStyle> {
        self.code_font.or_else(|| self.look.and_then(|l| l.code_font))
    }
}

/// A line height of 0 means 1.25 × size in [`TextStyle`]; rows need the number.
fn resolve_line_height(font: TextStyle) -> TextStyle {
    let line_height = if font.line_height > 0.0 { font.line_height } else { (font.size * 1.25).ceil() };
    TextStyle { line_height, ..font }
}

impl<S: 'static> DiffView<S> {
    look_setters! {
        /// Override the diff's colour palette (by default [`DiffLook::from_kit`]).
        ///
        /// Syntax token colours remain controlled separately by [`Self::syntax_theme`]. Every slot in
        /// [`DiffLook`] hashes into the row memo version, so changing colours refreshes memoised rows
        /// without mutating [`DiffState`](super::DiffState).
        ///
        /// ```
        /// # use rune::Color;
        /// # use rune_kit_core::{Kit, diff::{DiffLook, DiffState, DiffView}};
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
        [some] look(look: DiffLook) => look.look;
        /// Override the syntax highlighting palette (by default [`SyntaxTheme::from_kit`]).
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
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
        [some] syntax_theme(theme: SyntaxTheme) => look.syntax_theme;
        /// The face code and line numbers draw in (by default the kit's mono at 13 pt on 20 pt
        /// lines). Each code line is the font's line height tall (1.25 × size when it is 0), and
        /// horizontal scroll extents and line-number gutters follow the font's measured glyph widths.
        ///
        /// ```
        /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView}};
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
        [some] code_font(font: TextStyle) => look.code_font;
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
        let font = spec.code_font.or(colors.code_font).map_or(
            TextStyle { size: k.text_size(13.0), line_height: k.text_size(LINE_H), ..k.ty.mono },
            resolve_line_height,
        );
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
    pub(super) fn line_h(&self) -> f32 {
        self.font.line_height
    }

    /// Where the 16 pt comment button sits in a line's gutter: centred on the first line.
    pub(super) fn plus_y(&self) -> f32 {
        ((self.line_h() - self.glyph(16.0)) / 2.0).max(0.0)
    }

    pub(super) fn glyph(&self, points: f32) -> f32 {
        if self.scale == 1.0 { points } else { points * self.scale }
    }

    pub(super) fn header_h(&self) -> f32 {
        self.glyph(HEADER_H)
    }

    pub(super) fn gap_h(&self) -> f32 {
        self.glyph(GAP_H)
    }

    pub(super) fn note_h(&self) -> f32 {
        self.glyph(NOTE_H)
    }

    /// One line-number column for numbers of `digits` digits.
    pub(super) fn number_w(&self, digits: u32) -> f32 {
        (digits as f32 * self.adv + 16.0).ceil()
    }
}

#[cfg(test)]
#[path = "look_tests.rs"]
mod tests;
