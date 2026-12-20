//! Type-erased handler binding trait and typed [`ComboboxHandlers<S>`] implementation for
//! [`super::Combobox`].

use std::cell::Cell;
use std::rc::Rc;

use rune::{
    BoolHandler, Direction, EditLens, El, KeyHandler, LiveRegion, StateAccess, StateRef, TextEdit,
    Tx, TxHandler,
};
use rune_headless::{
    ComboboxChipKeyOutcome, ComboboxFilter, ComboboxLabels, ComboboxOption,
    ComboboxSearchKeyConfig, ComboboxSearchKeyOutcome, ComboboxState,
    handle_combobox_chip_key_with, handle_combobox_search_key_with,
    handle_combobox_search_preview_key, handle_combobox_trigger_chip_key_with,
    on_combobox_search_change, toggle_combobox,
};

use crate::overlays::popup_list::{PopupHandlers, PopupListCore};
use crate::{Kit, Popover, TextInput};

pub(super) type Access<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ComboboxState>;
pub(super) type Choose<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
pub(super) type SearchChange<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;

type ErasedAccess = Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut ComboboxState>;
type ErasedStrCb = Rc<dyn Fn(StateAccess<'_>, &str, &mut Tx)>;

fn pin_access<F: for<'a> Fn(StateAccess<'a>) -> &'a mut ComboboxState + 'static>(f: F) -> F {
    f
}

fn pin_edit<F: for<'a> Fn(StateAccess<'a>) -> &'a mut TextEdit + 'static>(f: F) -> F {
    f
}

fn erase_access<S: 'static>(f: &Access<S>) -> ErasedAccess {
    let f = Rc::clone(f);
    Rc::new(pin_access(move |s| f(s.downcast::<S>())))
}

fn erase_str_cb<S: 'static>(f: &Choose<S>) -> ErasedStrCb {
    let f = Rc::clone(f);
    Rc::new(move |s: StateAccess<'_>, val: &str, tx: &mut Tx| f(s.downcast::<S>(), val, tx))
}

fn assert_state<S: 'static>(s: StateRef<'_>) {
    s.downcast::<S>();
}

pub(super) trait ComboboxBind {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El;
    fn bind_trigger_chip_key(
        &self,
        trigger: El,
        key: String,
        selected: Rc<[String]>,
        copy_value: Option<String>,
        read_only: bool,
    ) -> El;
    fn chip_remove_handler(&self, id: String) -> Option<TxHandler>;
    fn bind_chip(
        &self,
        chip: El,
        key: String,
        selected: Rc<[String]>,
        index: usize,
        id: String,
        label: String,
        labels: ComboboxLabels,
        read_only: bool,
    ) -> El;
    fn bind_popover(&self, popover: Popover) -> Popover;
    fn bind_field(
        &self,
        field: TextInput,
        options: Rc<[ComboboxOption]>,
        filter: ComboboxFilter,
        key: String,
        page: usize,
        close_on_choose: bool,
        backspace_remove: Option<String>,
        last_remove_announcement: Option<String>,
    ) -> TextInput;
    fn bind_field_preview(
        &self,
        field: El,
        key: String,
        selected: Rc<[String]>,
        backspace_focuses_chip: bool,
        dir: Rc<Cell<Direction>>,
    ) -> El;
    fn build_list(&self, list: PopupListCore, k: &Kit, close_on_choose: bool) -> El;
}

const _: Option<&dyn ComboboxBind> = None;

fn is_copy_key(ev: &rune::KeyEvent, tx: &Tx) -> bool {
    let ext_mod = {
        let ms = tx.key_modifier_state();
        ms.hyper() || ms.xkb_meta()
    };
    !ext_mod
        && ((ev.is_command('c') && !ev.mods.shift && !ev.mods.alt)
            || ev.edit_command_on(tx.key_platform()) == Some('c'))
}

pub(super) struct ComboboxHandlers<S> {
    pub(super) access: Access<S>,
    pub(super) choose: Option<Choose<S>>,
    pub(super) remove: Option<Choose<S>>,
    pub(super) search_change: Option<SearchChange<S>>,
}

struct TriggerChipKeySpec {
    key: String,
    selected: Rc<[String]>,
    copy_value: Option<String>,
    read_only: bool,
}

struct ChipBindSpec {
    key: String,
    selected: Rc<[String]>,
    index: usize,
    id: String,
    label: String,
    labels: ComboboxLabels,
    read_only: bool,
}

struct FieldPreviewSpec {
    key: String,
    selected: Rc<[String]>,
    backspace_focuses_chip: bool,
    dir: Rc<Cell<Direction>>,
}

struct SearchKeySpec {
    options: Rc<[ComboboxOption]>,
    filter: ComboboxFilter,
    key: String,
    page: usize,
    close_on_choose: bool,
    backspace_remove: Option<String>,
    last_remove_announcement: Option<String>,
}

#[inline(never)]
fn bind_trigger_inner(
    trigger: El,
    access: ErasedAccess,
    search_change: Option<ErasedStrCb>,
    current: Option<String>,
    key: String,
) -> El {
    trigger.chain_on_press(TxHandler::from_erased(move |mut s: StateAccess<'_>, tx: &mut Tx| {
        let cleared = toggle_combobox(access(s.reborrow()), current.as_deref(), &key, tx);
        if cleared && let Some(cb) = &search_change {
            cb(s, "", tx);
        }
    }))
}

#[inline(never)]
fn bind_trigger_chip_key_inner(trigger: El, access: ErasedAccess, spec: TriggerChipKeySpec) -> El {
    trigger.chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
        let state = access(s);
        let effective_open = !spec.read_only && state.is_open();
        if !effective_open && tx.key_on_focused() && is_copy_key(ev, tx) {
            if let Some(text) = spec.copy_value.as_deref().filter(|s| !s.is_empty()) {
                tx.copy(text);
                return true;
            }
        }
        handle_combobox_trigger_chip_key_with(state, &spec.key, &spec.selected, ev, tx, effective_open)
    }))
}

#[inline(never)]
fn bind_chip_inner(
    chip: El,
    access: ErasedAccess,
    remove: Option<ErasedStrCb>,
    check_state: fn(StateRef<'_>),
    spec: ChipBindSpec,
) -> El {
    let focus_access = Rc::clone(&access);
    let ChipBindSpec { key, selected, index, id: focus_id, label, labels, read_only } = spec;
    chip.chain_on_focus_change_handler(BoolHandler::from_erased(move |s, focused, _tx| {
        focus_access(s).sync_focused_chip(&focus_id, focused);
    }))
    .chain_on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
        check_state(s.as_state_ref());
        if is_copy_key(ev, tx) && !label.is_empty() {
            tx.copy(label.as_str());
            return true;
        }
        if (read_only || remove.is_none())
            && ev.mods == rune::Mods::default()
            && matches!(ev.key, rune::Key::Backspace | rune::Key::Delete)
        {
            return true;
        }
        let state = access(s.reborrow());
        let effective_open = !read_only && state.is_open();
        match handle_combobox_chip_key_with(
            state,
            &key,
            &selected,
            index,
            &label,
            &labels,
            ev,
            tx,
            effective_open,
        ) {
            ComboboxChipKeyOutcome::Ignored => false,
            ComboboxChipKeyOutcome::Handled => true,
            ComboboxChipKeyOutcome::Remove(remove_id) => {
                if let Some(cb) = &remove {
                    cb(s, &remove_id, tx);
                }
                true
            }
        }
    }))
}

#[inline(never)]
fn step_search_change(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    filter: &ComboboxFilter,
    key: &str,
    want_query: bool,
    tx: &mut Tx,
) -> Option<String> {
    on_combobox_search_change(state, options, filter, key, tx);
    want_query.then(|| state.search().text.clone())
}

#[inline(never)]
fn step_search_key(
    state: &mut ComboboxState,
    spec: &SearchKeySpec,
    has_remove: bool,
    ev: &rune::KeyEvent,
    tx: &mut Tx,
) -> ComboboxSearchKeyOutcome {
    let cfg = ComboboxSearchKeyConfig {
        close_on_choose: spec.close_on_choose,
        backspace_remove: spec.backspace_remove.as_deref(),
    };
    let outcome = handle_combobox_search_key_with(
        state,
        &spec.options,
        &spec.filter,
        &spec.key,
        spec.page,
        ev,
        tx,
        cfg,
    );
    if matches!(outcome, ComboboxSearchKeyOutcome::RemoveLast(_))
        && has_remove
        && let Some(msg) = &spec.last_remove_announcement
    {
        tx.announce(msg.clone(), LiveRegion::Polite);
    }
    outcome
}

#[inline(never)]
fn bind_field_inner(
    field: TextInput,
    access: ErasedAccess,
    choose: Option<ErasedStrCb>,
    remove: Option<ErasedStrCb>,
    search_change: Option<ErasedStrCb>,
    spec: SearchKeySpec,
) -> TextInput {
    let (change_access, key_access) = (Rc::clone(&access), Rc::clone(&access));
    let (change_options, change_filter, change_key) =
        (Rc::clone(&spec.options), spec.filter.clone(), spec.key.clone());
    field
        .on_edit_lens(EditLens::from_erased(pin_edit(move |s| access(s).search_mut())))
        .on_change_handler(TxHandler::from_erased(move |mut s, tx| {
            let query = step_search_change(
                change_access(s.reborrow()),
                &change_options,
                &change_filter,
                &change_key,
                search_change.is_some(),
                tx,
            );
            if let (Some(cb), Some(query)) = (&search_change, query) {
                cb(s, &query, tx);
            }
        }))
        .on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
            let outcome =
                step_search_key(key_access(s.reborrow()), &spec, remove.is_some(), ev, tx);
            match outcome {
                ComboboxSearchKeyOutcome::Ignored => false,
                ComboboxSearchKeyOutcome::Handled => true,
                ComboboxSearchKeyOutcome::Choose(selected) => {
                    if let Some(choose) = &choose {
                        choose(s, &selected, tx);
                    }
                    true
                }
                ComboboxSearchKeyOutcome::RemoveLast(id) => {
                    if let Some(remove) = &remove {
                        remove(s, &id, tx);
                    }
                    true
                }
            }
        }))
}

#[inline(never)]
fn bind_field_preview_inner(field: El, access: ErasedAccess, spec: FieldPreviewSpec) -> El {
    field.chain_on_key_preview_handler(KeyHandler::from_erased(move |s, ev, tx| {
        handle_combobox_search_preview_key(
            access(s),
            &spec.key,
            &spec.selected,
            spec.backspace_focuses_chip,
            spec.dir.get(),
            ev,
            tx,
        )
    }))
}

impl<S: 'static> ComboboxBind for ComboboxHandlers<S> {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El {
        bind_trigger_inner(
            trigger,
            erase_access(&self.access),
            self.search_change.as_ref().map(erase_str_cb),
            current,
            key,
        )
    }

    fn bind_trigger_chip_key(
        &self,
        trigger: El,
        key: String,
        selected: Rc<[String]>,
        copy_value: Option<String>,
        read_only: bool,
    ) -> El {
        bind_trigger_chip_key_inner(
            trigger,
            erase_access(&self.access),
            TriggerChipKeySpec { key, selected, copy_value, read_only },
        )
    }

    fn chip_remove_handler(&self, id: String) -> Option<TxHandler> {
        self.remove
            .clone()
            .or_else(|| self.choose.clone())
            .map(|cb| TxHandler::new(move |s: &mut S, tx: &mut Tx| cb(s, &id, tx)))
    }

    fn bind_chip(
        &self,
        chip: El,
        key: String,
        selected: Rc<[String]>,
        index: usize,
        id: String,
        label: String,
        labels: ComboboxLabels,
        read_only: bool,
    ) -> El {
        let remove = self.remove.as_ref().or(self.choose.as_ref()).map(erase_str_cb);
        bind_chip_inner(
            chip,
            erase_access(&self.access),
            remove,
            assert_state::<S>,
            ChipBindSpec { key, selected, index, id, label, labels, read_only },
        )
    }

    fn bind_popover(&self, popover: Popover) -> Popover {
        let access = self.access.clone();
        popover.on_close(move |s: &mut S| access(s).close())
    }

    fn bind_field(
        &self,
        field: TextInput,
        options: Rc<[ComboboxOption]>,
        filter: ComboboxFilter,
        key: String,
        page: usize,
        close_on_choose: bool,
        backspace_remove: Option<String>,
        last_remove_announcement: Option<String>,
    ) -> TextInput {
        let choose = self.choose.as_ref().map(erase_str_cb);
        let remove = self.remove.as_ref().map(erase_str_cb).or_else(|| choose.clone());
        bind_field_inner(
            field,
            erase_access(&self.access),
            choose,
            remove,
            self.search_change.as_ref().map(erase_str_cb),
            SearchKeySpec {
                options,
                filter,
                key,
                page,
                close_on_choose,
                backspace_remove,
                last_remove_announcement,
            },
        )
    }

    fn bind_field_preview(
        &self,
        field: El,
        key: String,
        selected: Rc<[String]>,
        backspace_focuses_chip: bool,
        dir: Rc<Cell<Direction>>,
    ) -> El {
        bind_field_preview_inner(
            field,
            erase_access(&self.access),
            FieldPreviewSpec { key, selected, backspace_focuses_chip, dir },
        )
    }

    fn build_list(&self, list: PopupListCore, k: &Kit, close_on_choose: bool) -> El {
        let (choose_access, choose) = (Rc::clone(&self.access), self.choose.clone());
        let mut handlers = PopupHandlers::<S>::default();
        handlers.on_choose = Some(Rc::new(move |s: &mut S, id: &str, tx: &mut Tx| {
            if close_on_choose {
                choose_access(s).close();
            }
            if let Some(choose) = &choose {
                choose(s, id, tx);
            }
        }));
        list.build_list(k, &handlers)
    }
}
