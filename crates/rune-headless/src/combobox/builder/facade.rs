//! Generic [`Combobox<S>`] façade over the type-erased [`ErasedCombobox`].

use std::marker::PhantomData;
use std::rc::Rc;

use rune::{El, HasPopup, Transition, Tx};

use super::ErasedCombobox;
use crate::combobox::{
    ComboboxChipRemove, ComboboxChipState, ComboboxFilter, ComboboxLabels, ComboboxOption,
    ComboboxOptionState, ComboboxState,
};
use crate::popover::delegate_builder_methods;
use crate::{FloatingPlacement, Placement, pin_lens};

/// Composable headless searchable combobox builder built on [`Popover`](crate::Popover),
/// [`ListboxItem`](crate::ListboxItem), [`FloatingPlacement`], and [`crate::list_nav`].
///
/// Thin state-typed wrapper over [`ErasedCombobox`].
pub struct Combobox<S>(ErasedCombobox, PhantomData<fn(&mut S)>);

impl<S: 'static> Combobox<S> {
    /// Creates a headless combobox keyed `key` reading from `state` and routing mutations through
    /// `access`.
    pub fn new(
        key: impl Into<String>,
        state: &ComboboxState,
        options: &[ComboboxOption],
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ComboboxState + 'static,
    ) -> Self {
        let lens = Rc::new(pin_lens(move |s| access(s.downcast::<S>())));
        Self(ErasedCombobox::new(key, state, options, lens), PhantomData)
    }

    /// Unwraps the underlying type-erased [`ErasedCombobox`].
    pub fn into_erased(self) -> ErasedCombobox {
        self.0
    }

    delegate_builder_methods!(
        0 => "ErasedCombobox";
        ((impl Into<String>): label, placeholder, search_label, boundary, scope)
        ((Option<&str>): current, current_label)
        ((bool): external_filter, disabled, invalid, read_only, modal_wheel_outside, controls, wire_trigger_role, multiple, close_on_choose, backspace_focuses_chip)
        ((El): trigger, search_input, surface, list_container, empty_content, footer)
        (filter(predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static))
        (filter_with(rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static))
        (filter_mode(filter: ComboboxFilter))
        (page_size(page: usize))
        (placement(placement: Placement))
        (gap(gap: f32))
        (margin(margin: f32))
        (floating(floating: FloatingPlacement))
        (transition(transition: Transition))
        (wrap_anchored(wrap: impl FnOnce(El) -> El + 'static))
        (has_popup(popup: Option<HasPopup>))
        (labels(labels: ComboboxLabels))
        (render_option(render: impl Fn(ComboboxOptionState<'_>) -> El + 'static))
        (render_chip(render: impl Fn(ComboboxChipState<'_>) -> El + 'static))
        (render_chip_with(render: impl Fn(ComboboxChipState<'_>, ComboboxChipRemove) -> El + 'static))
        (build_trigger() -> El)
        (build(layer: &mut Vec<El>) -> El)
    );

    /// Pushes only the open popover's dismiss scrim and anchored dialog into `layer`.
    pub fn build_overlay(self, layer: &mut Vec<El>) {
        self.0.build_overlay(layer);
    }

    /// Sets the ordered list of currently selected option IDs for multi-select mode.
    pub fn selected<T: AsRef<str>>(mut self, ids: impl IntoIterator<Item = T>) -> Self {
        self.0 = self.0.selected(ids);
        self
    }

    /// Sets optional display labels matching [`Self::selected`] by index.
    pub fn selected_labels<T: AsRef<str>>(mut self, labels: impl IntoIterator<Item = T>) -> Self {
        self.0 = self.0.selected_labels(labels);
        self
    }

    /// Called when an enabled option is chosen via click or `Enter`.
    pub fn on_choose(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.0 = self
            .0
            .on_choose_handler(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }

    /// Called when a selected chip is removed via its remove button or by pressing `Backspace`
    /// while the search field is empty. Falls back to [`Self::on_choose`] when unset.
    pub fn on_remove(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.0 = self
            .0
            .on_remove_handler(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }

    /// Called with the updated query when the search field changes, and with `""` when toggling
    /// open clears a prior non-empty query.
    pub fn on_search_change(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.0 = self
            .0
            .on_search_change_handler(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
}
