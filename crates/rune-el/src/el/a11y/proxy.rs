//! Native AccessKit proxy hooks for custom-drawn `Compositor` content (`El::a11y_clip`,
//! `El::a11y_scroll_y`, `El::a11y_selected`, `El::a11y_actions`, `El::a11y_omit_bounds`,
//! `El::a11y_focused`, `El::a11y_modal`).

use crate::a11y;

use super::*;

/// Cold-stored AccessKit proxy state inside [`A11yMore`]. Elements that do not call any
/// proxy setter leave `A11yMore` unallocated and pay zero runtime cost.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct A11yProxy {
    /// `El::a11y_clip`: use this element's presented box as an AccessKit clip viewport.
    pub clip: bool,
    /// `El::a11y_scroll_y`: read-only `[offset, min, max]` in logical points.
    pub scroll_y: Option<[f64; 3]>,
    /// `El::a11y_selected`: explicit AccessKit `selected` override without altering focus groups.
    pub selected: Option<bool>,
    /// `El::a11y_actions`: explicit `[Click, Focus]` advertisement replacing default actions.
    pub actions: Option<[bool; 2]>,
    /// `El::a11y_text_actions`: delegated text-action mask on an unbound `text_input`.
    pub text_actions: a11y::A11yTextActions,
    /// `El::a11y_omit_bounds`: omit this node's bounds from AccessKit; children keep theirs.
    pub omit_bounds: bool,
    /// `El::a11y_focused`: mark this node as the AccessKit focus target.
    pub focused: bool,
    /// `El::a11y_modal`: mark this node as modal in AccessKit without a Rune input trap.
    pub modal: bool,
}

impl El {
    /// Use this element's presented box as a native accessibility viewport. Descendants outside
    /// the box keep their identity and actions with no bounds. Paint and input are unaffected.
    pub fn a11y_clip(mut self) -> Self {
        self.set_a11y_flag(true, presets::PresetId::ProxyClip, |m| m.proxy.clip, |m, v| m.proxy.clip = v);
        self
    }

    /// Report a caller-owned vertical scroll offset and range in points to native accessibility.
    /// Non-finite values and inverted ranges (`min > max`) are ignored (clearing any earlier
    /// proxy range). A native Rune scroller reports its own state. Adds no scrolling,
    /// transforms, clipping, or scroll actions.
    pub fn a11y_scroll_y(mut self, offset: f64, min: f64, max: f64) -> Self {
        let values = [offset, min, max];
        let valid = (values.into_iter().all(f64::is_finite) && min <= max).then_some(values);
        if valid.is_none()
            && self.cold.a11y.more.as_ref().is_none_or(|m| m.proxy.scroll_y.is_none())
        {
            return self;
        }
        self.cold_mut().a11y.more().proxy.scroll_y = valid;
        self
    }

    /// Report a selectable item's (`tab`, `option`, `listitem`, `treeitem`, `row`, `gridcell`)
    /// or button's selected state to native accessibility without altering Rune's focus groups.
    /// Non-selectable roles ignore this setting.
    pub fn a11y_selected(mut self, selected: bool) -> Self {
        self.cold_mut().a11y.more().proxy.selected = Some(selected);
        self
    }

    /// Override the native accessibility actions advertised on this element. `Action::Click` and
    /// `Action::Focus` delegate to an enclosing [`El::on_a11y_action`] without altering pointer
    /// hit-testing or keyboard focusability. An empty slice leaves no default element actions.
    /// Other actions in the slice are ignored; custom actions registered via
    /// [`El::a11y_action`] remain available.
    pub fn a11y_actions(mut self, actions: &[a11y::Action]) -> Self {
        self.cold_mut().a11y.more().proxy.actions =
            Some(crate::a11y::actions::EXPLICIT.map(|action| actions.contains(&action)));
        self
    }

    /// Advertise delegated native accessibility text actions (`Action::SetTextSelection`,
    /// `Action::ReplaceSelectedText`, `Action::SetValue`) on an unbound
    /// [`text_input`](crate::text_input), composing independently with [`El::a11y_actions`] and
    /// default element actions. Pair with [`El::on_a11y_text_action`] on the same element;
    /// declared actions are neither advertised nor accepted without a handler.
    ///
    /// Advertising `Action::ReplaceSelectedText` or `Action::SetValue` alongside a handler clears
    /// the implicit read-only state of an unbound `text_input` while still honoring explicit
    /// `El::read_only(true)` (on the element or an ancestor). `Action::SetTextSelection` remains
    /// suppressed on `.secure()` elements. An unbound `text_input` using delegated text actions
    /// skips pointer hit-testing and implicit text-cursor capture unless it carries explicit
    /// pointer or focus handlers. Bound `text_input`s and non-input elements ignore this setting,
    /// as do unsupported variants in `actions`.
    pub fn a11y_text_actions(mut self, actions: &[a11y::Action]) -> Self {
        self.cold_mut().a11y.more().proxy.text_actions = a11y::A11yTextActions::from_slice(actions);
        self
    }

    /// Leave this node's bounds out of the native accessibility tree. Children keep their bounds.
    pub fn a11y_omit_bounds(mut self) -> Self {
        self.set_a11y_flag(true, presets::PresetId::ProxyOmitBounds, |m| m.proxy.omit_bounds, |m, v| m.proxy.omit_bounds = v);
        self
    }

    /// Mark the native accessibility focus target without moving Rune's keyboard focus. The first
    /// reachable marked node wins. Without one, the tree follows Rune's keyboard focus.
    pub fn a11y_focused(mut self) -> Self {
        self.set_a11y_flag(true, presets::PresetId::ProxyFocused, |m| m.proxy.focused, |m, v| m.proxy.focused = v);
        self
    }

    /// Mark this node as modal in native accessibility. The caller owns input capture and hiding
    /// background semantics. Composes with Rune's existing scoped-modal `Dialog`/`AlertDialog`
    /// rule; use [`El::modal_trap`] for a Rune-owned input trap.
    pub fn a11y_modal(mut self) -> Self {
        self.set_a11y_flag(true, presets::PresetId::ProxyModal, |m| m.proxy.modal, |m, v| m.proxy.modal = v);
        self
    }

    /// Declare this element's drawn box as the pointer hit box checked by the accessibility audit's
    /// `SmallTarget` rule for interactive descendants without their own press handler.
    #[doc(hidden)]
    pub fn a11y_hit_box(mut self) -> Self {
        self.set_a11y_flag(true, presets::PresetId::HitBox, A11yMore::is_hit_box, A11yMore::set_hit_box);
        self
    }
}
