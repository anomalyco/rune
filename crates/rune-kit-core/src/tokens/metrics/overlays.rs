//! Transient overlay metrics (`DialogMetrics`, `PopupRowMetrics`, `SelectMetrics`,
//! `PopoverMetrics`, `MenuMetrics`, `PopupBackdrop`) and their [`Kit`] accessors.

use rune::{Color, El, TextStyle};

use super::*;

/// A [`Dialog`](crate::Dialog)'s panel corner radius, header padding, optional title style,
/// surface fill/border, and optional close-button size.
///
/// ```
/// # use rune_kit_core::{DialogMetrics, Kit};
/// let mut k = Kit::neutral(true);
/// k.metrics.dialog = Some(DialogMetrics { padding: 12.0, ..DialogMetrics::kit(&k) });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DialogMetrics {
    pub radius: f32,
    /// Padding on every side of the header. The 16 point viewport margin around the panel stays.
    pub padding: f32,
    /// Override for the title text style. `None` keeps the built-in styles (15/20 with a
    /// description, `k.ty.ui_medium` on a 16 line without).
    pub title: Option<TextStyle>,
    /// Optional panel fill colour (`None` keeps `k.c.layer_01`).
    pub fill: Option<Color>,
    /// Panel border width in points (`0.0` omits the border).
    pub border_width: f32,
    /// Optional panel border colour once [`Self::border_width`] is positive (`None` keeps
    /// `k.c.border_base`).
    pub border_color: Option<Color>,
    /// Optional [`ControlSize`] for the header close [`IconButton`](crate::IconButton). When
    /// `Some(size)` (or when [`Metrics::icon_button`] is explicitly customized), the close
    /// button uses `k.icon_button_metrics(size)` directly instead of the compact 20 × 20 override.
    pub close_button_size: Option<ControlSize>,
}

impl DialogMetrics {
    /// The built-in dialog: `k.radius.md` corners, 16 point header padding, the built-in title
    /// styles, default `k.c.layer_01` fill, no border, and the built-in compact close button.
    pub fn kit(k: &Kit) -> DialogMetrics {
        DialogMetrics {
            radius: k.radius.md,
            padding: 16.0,
            title: None,
            fill: None,
            border_width: 0.0,
            border_color: None,
            close_button_size: None,
        }
    }
}

/// Row height, highlight corner radius, and optional selected-row rest fill shared by compact
/// [`Menu`](crate::Menu) items, [`Select`](crate::Select) listbox rows, and
/// [`PopupList`](crate::PopupList) rows.
///
/// ```
/// # use rune_kit_core::{Kit, PopupRowMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.popup_row = Some(PopupRowMetrics { height: 24.0, ..PopupRowMetrics::kit(&k) });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupRowMetrics {
    pub height: f32,
    pub radius: f32,
    /// Optional rest background fill painted behind selected [`Select`](crate::Select) listbox
    /// options (`None` keeps the built-in transparent rest fill with only the trailing check
    /// mark). Hover and keyboard-highlight fills stay intact on top.
    pub selected_fill: Option<Color>,
}

impl PopupRowMetrics {
    /// The built-in row: 28 points tall with `k.radius.sm` corners and no selected-row fill.
    pub fn kit(k: &Kit) -> PopupRowMetrics {
        PopupRowMetrics { height: 28.0, radius: k.radius.sm, selected_fill: None }
    }
}

/// A [`Select`](crate::Select) trigger's chevron icon size and its bounding box in field
/// appearance.
///
/// ```
/// # use rune_kit_core::{Kit, SelectMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.select = Some(SelectMetrics { chevron: 14.0, ..SelectMetrics::kit(&k) });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectMetrics {
    pub chevron: f32,
    pub chevron_box: f32,
}

impl SelectMetrics {
    /// The built-in chevron: a 16 point icon inside a 20 point box.
    pub fn kit(_k: &Kit) -> SelectMetrics {
        SelectMetrics { chevron: 16.0, chevron_box: 20.0 }
    }
}

/// A [`Popover`](crate::Popover)'s default minimum and maximum surface width, plus the surface
/// border width and colour shared by [`Popover`](crate::Popover) and
/// [`popover::raised`](crate::popover::raised) overlays.
///
/// ```
/// # use rune_kit_core::{Kit, PopoverMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.popover = Some(PopoverMetrics { min_width: 160.0, ..PopoverMetrics::kit(&k) });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopoverMetrics {
    pub min_width: f32,
    pub max_width: f32,
    /// Surface border width in points (`1.0` by default; `0.0` omits the border).
    pub border_width: f32,
    /// Optional surface border colour (`None` keeps `k.alpha(k.c.std_border, 0.5)`).
    pub border_color: Option<Color>,
}

impl PopoverMetrics {
    /// The built-in popover metrics: 200 to 320 points wide with a 1-point half-strength border.
    pub fn kit(_k: &Kit) -> PopoverMetrics {
        PopoverMetrics { min_width: 200.0, max_width: 320.0, border_width: 1.0, border_color: None }
    }
}

/// Where [`MenuItem::checked`](crate::MenuItem::checked) draws its check mark in a
/// [`Menu`](crate::Menu).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MenuCheckPlacement {
    /// Trailing edge of the row, before any submenu chevron (the built-in default).
    #[default]
    Trailing,
    /// Leading column before the item's icon and label (matching Windows and Linux desktop
    /// menus). Whenever any item in a menu is checkable, every row reserves the leading column
    /// so labels align cleanly.
    Leading,
}

/// Theme-wide defaults for a [`Menu`](crate::Menu)'s row padding, space above and below each
/// separator, standard-appearance inner border width, check-mark column placement and ink, and
/// selected row fill. Per-menu builders ([`Menu::padding`](crate::Menu::padding),
/// [`Menu::separator_spacing`](crate::Menu::separator_spacing),
/// [`Menu::inner_border`](crate::Menu::inner_border),
/// [`Menu::check_placement`](crate::Menu::check_placement),
/// [`Menu::check_color`](crate::Menu::check_color),
/// [`Menu::selected_fill`](crate::Menu::selected_fill)) override these for one menu and its
/// open submenus.
///
/// ```
/// # use rune_kit_core::{Kit, MenuCheckPlacement, MenuMetrics};
/// let mut k = Kit::neutral(true);
/// k.metrics.menu = Some(MenuMetrics {
///     padding: 4.0,
///     standard_inner_border: 0.0,
///     check_placement: MenuCheckPlacement::Leading,
///     ..MenuMetrics::kit(&k)
/// });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuMetrics {
    /// Padding around rows in a compact menu.
    pub padding: f32,
    /// Padding around rows in a standard menu.
    pub standard_padding: f32,
    /// Space above a separator in a compact menu.
    pub separator_above: f32,
    /// Space below a separator in a compact menu.
    pub separator_below: f32,
    /// Space above a separator in a standard menu.
    pub standard_separator_above: f32,
    /// Space below a separator in a standard menu.
    pub standard_separator_below: f32,
    /// Inner border width of a standard menu (`0.0` omits the border).
    pub standard_inner_border: f32,
    /// Inner border width of a compact menu (`0.0` omits the border).
    pub border_width: f32,
    /// Optional override for the menu surface border colour (`None` keeps
    /// `k.alpha(k.c.std_border, 0.5)`).
    pub border_color: Option<Color>,
    /// Optional override for the menu surface fill colour (`None` keeps `k.c.layer_01` for
    /// compact menus and `k.c.surface_raised` for standard menus).
    pub fill: Option<Color>,
    /// Where [`MenuItem::checked`](crate::MenuItem::checked) draws its check mark
    /// ([`MenuCheckPlacement::Trailing`] by default).
    pub check_placement: MenuCheckPlacement,
    /// Optional override for the check mark ink colour (`None` keeps `k.c.icon_base` for compact
    /// menus and `k.c.std_icon` for standard menus).
    pub check_color: Option<Color>,
    /// Optional override for the persistent fill colour of a
    /// [`MenuItem::selected`](crate::MenuItem::selected) row (`None` keeps `k.c.pressed`).
    pub selected_fill: Option<Color>,
}

impl MenuMetrics {
    /// The built-in menu spacing: 2 pt padding and separator margins for compact, 4 pt for
    /// standard, a 1 pt standard inner border, trailing check placement, and no compact border or
    /// colour overrides.
    pub fn kit(_k: &Kit) -> MenuMetrics {
        MenuMetrics {
            padding: 2.0,
            standard_padding: 4.0,
            separator_above: 2.0,
            separator_below: 2.0,
            standard_separator_above: 4.0,
            standard_separator_below: 4.0,
            standard_inner_border: 1.0,
            border_width: 0.0,
            border_color: None,
            fill: None,
            check_placement: MenuCheckPlacement::Trailing,
            check_color: None,
            selected_fill: None,
        }
    }
}

/// Backdrop blur and surface tint shared by transient overlay surfaces: [`Menu`](crate::Menu)
/// (and its open submenus), [`Select`](crate::Select)'s listbox, [`PopupList`](crate::PopupList),
/// [`Popover`](crate::Popover), [`Combobox`](crate::Combobox), [`HoverCard`](crate::HoverCard),
/// and [`popover::raised`](crate::popover::raised) surfaces mounted with
/// [`popover::anchored`](crate::popover::anchored).
///
/// Off by default (`Kit::metrics.popup_backdrop == None`), so every overlay keeps its opaque
/// surface fill. Set [`Self::sigma`] to blur what the window draws behind the surface
/// ([`El::backdrop_blur`](rune::El::backdrop_blur)), and lower [`Self::fill_alpha`] (or set
/// [`Self::fill`]) so the surface's fill tints the blur rather than covering it opaquely.
///
/// Under system Reduce Transparency
/// ([`Cx::system_reduced_transparency`](rune::Cx::system_reduced_transparency)), Rune
/// automatically skips the blur pass; leave `popup_backdrop` unset while reduced transparency
/// is active if the surface fill should also stay opaque.
///
/// ```
/// # use rune_kit_core::{Kit, PopupBackdrop};
/// let mut k = Kit::neutral(true);
/// k.metrics.popup_backdrop = Some(PopupBackdrop::frosted(20.0, 0.78));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupBackdrop {
    /// Gaussian backdrop blur standard deviation in points ([`El::backdrop_blur`](rune::El::backdrop_blur)).
    /// `0.0` turns blur off; negative or non-finite values clamp to `0.0`.
    pub sigma: f32,
    /// Opacity multiplier applied to the surface's theme fill (`c.layer_01` or
    /// `c.surface_raised`) when [`Self::fill`] is `None`. Clamped to `0.0..=1.0`; `1.0` keeps
    /// the theme fill unchanged.
    pub fill_alpha: f32,
    /// Optional explicit tint colour replacing the surface's default theme fill. When `Some`,
    /// used as-is (ignoring [`Self::fill_alpha`]).
    pub fill: Option<Color>,
}

impl PopupBackdrop {
    /// No backdrop blur and unchanged theme fill (the built-in default).
    pub const NONE: PopupBackdrop = PopupBackdrop { sigma: 0.0, fill_alpha: 1.0, fill: None };

    /// The built-in default: no backdrop blur and unchanged theme fill.
    pub fn kit(_k: &Kit) -> PopupBackdrop {
        PopupBackdrop::NONE
    }

    /// Frosted surface: blur behind the overlay at `sigma` points and scale the theme's
    /// surface fill opacity by `fill_alpha` (clamped to `0.0..=1.0`).
    pub fn frosted(sigma: f32, fill_alpha: f32) -> PopupBackdrop {
        PopupBackdrop { sigma: non_neg(sigma), fill_alpha: unit_alpha(fill_alpha), fill: None }
    }

    /// Frosted surface with an explicit tint `fill` over a `sigma`-point backdrop blur.
    pub fn tinted(sigma: f32, fill: Color) -> PopupBackdrop {
        PopupBackdrop { sigma: non_neg(sigma), fill_alpha: 1.0, fill: Some(fill) }
    }
}

impl Kit {
    pub(crate) fn dialog_metrics(&self) -> DialogMetrics {
        let m = self.metrics.dialog.unwrap_or_else(|| DialogMetrics::kit(self));
        DialogMetrics {
            radius: non_neg(m.radius),
            padding: non_neg(m.padding),
            title: m.title,
            fill: m.fill,
            border_width: non_neg(m.border_width),
            border_color: m.border_color,
            close_button_size: m.close_button_size,
        }
    }
    pub(crate) fn raw_popup_row_metrics(&self) -> PopupRowMetrics {
        let m = self.metrics.popup_row.unwrap_or_else(|| PopupRowMetrics::kit(self));
        PopupRowMetrics {
            height: non_neg(m.height),
            radius: non_neg(m.radius),
            selected_fill: m.selected_fill,
        }
    }
    pub(crate) fn popup_row_metrics(&self) -> PopupRowMetrics {
        let m = self.raw_popup_row_metrics();
        PopupRowMetrics { height: self.touch_floor(m.height), ..m }
    }
    pub(crate) fn select_metrics(&self) -> SelectMetrics {
        let m = self.metrics.select.unwrap_or_else(|| SelectMetrics::kit(self));
        SelectMetrics { chevron: non_neg(m.chevron), chevron_box: non_neg(m.chevron_box) }
    }
    pub(crate) fn popover_metrics(&self) -> PopoverMetrics {
        let m = self.metrics.popover.unwrap_or_else(|| PopoverMetrics::kit(self));
        let min_width = non_neg(m.min_width);
        let max_width = non_neg(m.max_width).max(min_width);
        PopoverMetrics {
            min_width,
            max_width,
            border_width: non_neg(m.border_width),
            border_color: m.border_color,
        }
    }
    pub(crate) fn menu_metrics(&self) -> MenuMetrics {
        let m = self.metrics.menu.unwrap_or_else(|| MenuMetrics::kit(self));
        MenuMetrics {
            padding: non_neg(m.padding),
            standard_padding: non_neg(m.standard_padding),
            separator_above: non_neg(m.separator_above),
            separator_below: non_neg(m.separator_below),
            standard_separator_above: non_neg(m.standard_separator_above),
            standard_separator_below: non_neg(m.standard_separator_below),
            standard_inner_border: non_neg(m.standard_inner_border),
            border_width: non_neg(m.border_width),
            border_color: m.border_color,
            fill: m.fill,
            check_placement: m.check_placement,
            check_color: m.check_color,
            selected_fill: m.selected_fill,
        }
    }
    pub(crate) fn popup_backdrop(&self) -> PopupBackdrop {
        let b = self.metrics.popup_backdrop.unwrap_or(PopupBackdrop::NONE);
        PopupBackdrop {
            sigma: non_neg(b.sigma),
            fill_alpha: unit_alpha(b.fill_alpha),
            fill: b.fill,
        }
    }
    /// Applies the resolved backdrop blur and surface fill to a transient overlay surface
    /// element, combining [`Metrics::popup_backdrop`] with any per-instance overrides.
    pub(crate) fn apply_popup_surface(
        &self,
        mut e: El,
        base_fill: Color,
        override_sigma: Option<f32>,
        override_fill: Option<Color>,
    ) -> El {
        let b = self.popup_backdrop();
        let sigma = override_sigma.map_or(b.sigma, non_neg);
        let fill = override_fill.or(b.fill).unwrap_or_else(|| {
            if b.fill_alpha >= 1.0 {
                base_fill
            } else {
                self.alpha(base_fill, base_fill.a * b.fill_alpha)
            }
        });
        if sigma > 0.0 {
            e = e.backdrop_blur(sigma);
        }
        e.fill(fill)
    }
}
