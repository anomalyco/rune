//! Configurable [`El::focus_group`] axis, wrap behavior, and move callback types and builders.

use std::rc::Rc;

use crate::el::{El, Tx};
use crate::states::{StateAccess, downcast};

/// Arrow-key axes handled by a roving [`El::focus_group`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusGroupAxis {
    /// Role-based default: `menu`, `listbox`, `list`, and `tree` respond to `Up`/`Down` only;
    /// other roles (such as `tablist`, `radiogroup`, and `toolbar`) respond to both `Up`/`Down`
    /// and `Left`/`Right`.
    #[default]
    Auto,
    /// Only `Left` and `Right` navigate items (respecting `Flow::Rtl`); `Up` and `Down` pass
    /// through unconsumed.
    Horizontal,
    /// Only `Up` and `Down` navigate items; `Left` and `Right` pass through unconsumed.
    Vertical,
    /// Both `Up`/`Down` and `Left`/`Right` navigate items (respecting `Flow::Rtl`).
    Both,
}

/// Target item delivered to [`El::on_focus_group_move`] and [`El::on_focus_group_move_handler`]
/// after roving navigation moves focus inside an [`El::focus_group`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusGroupMove {
    /// Zero-based index of the newly focused item within the focus group (logical row index in a
    /// virtual focus group).
    pub index: usize,
    /// Key of the newly focused item, when keyed (`El::key` or the virtual row key).
    pub key: Option<String>,
}

#[doc(hidden)] pub type FocusGroupMoveFn =
    Rc<dyn Fn(crate::states::States<'_>, FocusGroupMove, &mut Tx)>;

impl El {
    /// Overrides which arrow-key axes navigate items inside an [`El::focus_group`].
    ///
    /// [`FocusGroupAxis::Auto`] (the default) preserves role-based behavior (`menu`, `listbox`,
    /// `list`, and `tree` use `Up`/`Down`; other roles use both axes). [`FocusGroupAxis::Horizontal`]
    /// and [`FocusGroupAxis::Vertical`] leave perpendicular arrow keys unconsumed so outer
    /// [`El::directional_focus`], scrollers, or app key handlers can handle them. Horizontal arrows
    /// follow the group's resolved text direction (`Flow::Rtl` mirrors `Left` and `Right`).
    ///
    /// ```
    /// use rune::{El, FocusGroupAxis, el, row};
    ///
    /// let _tabs: El = row()
    ///     .role("tablist")
    ///     .focus_group()
    ///     .focus_group_axis(FocusGroupAxis::Horizontal)
    ///     .child(el().key("a").role("tab").focusable(true))
    ///     .child(el().key("b").role("tab").focusable(true));
    /// ```
    #[inline]
    pub fn focus_group_axis(mut self, axis: FocusGroupAxis) -> Self {
        if axis != FocusGroupAxis::Auto || !self.cold.focus.is_empty() {
            self.cold_mut().focus.group_axis = axis;
        }
        self
    }

    /// Overrides whether arrow navigation wraps around at the ends of an [`El::focus_group`].
    ///
    /// When unset, `list`, `tree`, and `grid` clamp at their ends while other roles wrap. Pass
    /// `true` to wrap across both ends or `false` to clamp at the first and last items, across
    /// both eager and virtual focus groups.
    #[inline]
    pub fn focus_group_wrap(mut self, wrap: bool) -> Self {
        self.cold_mut().focus.group_wrap = Some(wrap);
        self
    }

    /// Remembers the last focused item of this [`El::focus_group`] so `Tab` returning into the
    /// group lands back on that item when it is still focusable and neither `focused` nor
    /// [`Self::focus_group_active`] overrides it (`false` by default).
    #[inline]
    pub fn focus_group_memory(mut self, remember: bool) -> Self {
        self.update_focus_extra(|f| f.group_memory = remember);
        self
    }

    /// Nominates the item with [`El::key`] (or full node path) `key` as this [`El::focus_group`]'s
    /// single `Tab` entry stop without altering `aria-selected` or `aria-checked` (unlike
    /// [`El::focus_selected`]). Falls through to remembered/selected/first when missing or disabled.
    #[inline]
    pub fn focus_group_active(mut self, key: impl Into<String>) -> Self {
        let s = key.into();
        let val = (!s.is_empty()).then(|| std::sync::Arc::<str>::from(s));
        self.update_focus_extra(|f| f.group_active = val);
        self
    }

    /// Enables or disables wrap-around at the outer edge of an [`El::directional_focus`] container
    /// (`false` by default, leaving edge presses to bubble to enclosing containers or handlers).
    #[inline]
    pub fn directional_focus_wrap(mut self, wrap: bool) -> Self {
        self.update_focus_extra(|f| f.directional_wrap = wrap);
        self
    }

    /// Controls whether this focusable element participates as a roving item of an enclosing
    /// [`El::focus_group`] (`true` by default).
    ///
    /// Pass `false` for auxiliary sibling controls inside a focus-group container (such as a
    /// sibling close button beside a `role="tab"` inside a `role="none"` wrapper) so they stay
    /// independent `Tab` stops instead of joining the roving arrow-key group.
    #[inline]
    pub fn focus_group_item(mut self, member: bool) -> Self {
        let opt_out = !member;
        if opt_out || !self.cold.focus.is_empty() {
            self.cold_mut().focus.group_opt_out = opt_out;
        }
        self
    }

    /// Runs `f` with the newly focused item's [`FocusGroupMove`] whenever roving navigation moves
    /// focus inside this [`El::focus_group`] (arrows, `Home`, `End`, `PageUp`/`PageDown`, and
    /// type-select), across both eager and virtual focus groups.
    ///
    /// Does not fire when navigation stays on the same item (such as clamping at an end). Honors
    /// [`Tx::live_only`](crate::Tx::live_only) and [`Tx::local_only`](crate::Tx::local_only).
    ///
    /// ```
    /// use rune::{El, FocusGroupMove, Tx, col, el};
    ///
    /// struct App { active: usize }
    /// let _list: El = col()
    ///     .role("listbox")
    ///     .focus_group()
    ///     .on_focus_group_move(|s: &mut App, mv: FocusGroupMove, _tx: &mut Tx| {
    ///         s.active = mv.index;
    ///     })
    ///     .child(el().key("a").role("option").focusable(true))
    ///     .child(el().key("b").role("option").focusable(true));
    /// ```
    pub fn on_focus_group_move<S: 'static>(
        mut self,
        f: impl Fn(&mut S, FocusGroupMove, &mut Tx) + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus.on_group_move =
            Some(Rc::new(move |s, mv, tx| f(downcast::<S>(s), mv, tx)));
        self
    }

    /// [`El::on_focus_group_move`] delivering the active state via [`StateAccess`] so non-generic
    /// components can observe roving focus moves without naming the root app state type.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a stage state is absent, or
    /// [`StateAccess::downcast`] when `S` is required.
    pub fn on_focus_group_move_handler(
        mut self,
        f: impl Fn(StateAccess<'_>, FocusGroupMove, &mut Tx) + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus.on_group_move =
            Some(Rc::new(move |s, mv, tx| f(StateAccess::new(s), mv, tx)));
        self
    }
}

impl FocusGroupMove {
    #[doc(hidden)]
    pub fn from_parts(index: usize, key: Option<String>) -> Self {
        Self { index, key }
    }
}
