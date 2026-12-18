//! Type-erased handler binding trait and typed [`ComboboxHandlers<S>`] implementation for
//! [`super::Combobox`].

use std::cell::Cell;
use std::rc::Rc;

use rune::{Direction, El, LiveRegion, Tx, TxHandler};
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

impl<S: 'static> ComboboxBind for ComboboxHandlers<S> {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El {
        let access = self.access.clone();
        let search_change = self.search_change.clone();
        trigger.chain_on_press(move |s: &mut S, tx: &mut Tx| {
            let cleared = toggle_combobox(access(s), current.as_deref(), &key, tx);
            if cleared && let Some(cb) = &search_change {
                cb(s, "", tx);
            }
        })
    }

    fn bind_trigger_chip_key(
        &self,
        trigger: El,
        key: String,
        selected: Rc<[String]>,
        copy_value: Option<String>,
        read_only: bool,
    ) -> El {
        let access = self.access.clone();
        trigger.chain_on_key(move |s: &mut S, ev, tx| {
            let state = access(s);
            let effective_open = !read_only && state.is_open();
            if !effective_open && tx.key_on_focused() && is_copy_key(ev, tx) {
                if let Some(text) = copy_value.as_deref().filter(|s| !s.is_empty()) {
                    tx.copy(text);
                    return true;
                }
            }
            handle_combobox_trigger_chip_key_with(state, &key, &selected, ev, tx, effective_open)
        })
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
        let focus_access = self.access.clone();
        let focus_id = id;
        let key_access = self.access.clone();
        let remove = self.remove.clone().or_else(|| self.choose.clone());
        chip.chain_on_focus_change(move |s: &mut S, focused, _tx| {
            focus_access(s).sync_focused_chip(&focus_id, focused);
        })
        .chain_on_key(move |s: &mut S, ev, tx| {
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
            let state = key_access(s);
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
        })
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
        let (edit_access, change_access, key_access) =
            (self.access.clone(), self.access.clone(), self.access.clone());
        let (change_options, change_filter, change_key) =
            (options.clone(), filter.clone(), key.clone());
        let remove = self.remove.clone().or_else(|| self.choose.clone());
        let (choose, search_change) = (self.choose.clone(), self.search_change.clone());
        field
            .on_edit(move |s: &mut S| edit_access(s).search_mut())
            .on_change(move |s: &mut S, tx| {
                let query = {
                    let state = change_access(s);
                    on_combobox_search_change(state, &change_options, &change_filter, &change_key, tx);
                    search_change.as_ref().map(|_| state.search().text.clone())
                };
                if let (Some(cb), Some(query)) = (&search_change, query) {
                    cb(s, &query, tx);
                }
            })
            .on_key(move |s: &mut S, ev, tx| {
                let cfg = ComboboxSearchKeyConfig {
                    close_on_choose,
                    backspace_remove: backspace_remove.as_deref(),
                };
                match handle_combobox_search_key_with(
                    key_access(s),
                    &options,
                    &filter,
                    &key,
                    page,
                    ev,
                    tx,
                    cfg,
                ) {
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
                            if let Some(msg) = &last_remove_announcement {
                                tx.announce(msg.clone(), LiveRegion::Polite);
                            }
                            remove(s, &id, tx);
                        }
                        true
                    }
                }
            })
    }

    fn bind_field_preview(
        &self,
        field: El,
        key: String,
        selected: Rc<[String]>,
        backspace_focuses_chip: bool,
        dir: Rc<Cell<Direction>>,
    ) -> El {
        let access = self.access.clone();
        field.chain_on_key_preview(move |s: &mut S, ev, tx| {
            handle_combobox_search_preview_key(
                access(s),
                &key,
                &selected,
                backspace_focuses_chip,
                dir.get(),
                ev,
                tx,
            )
        })
    }

    fn build_list(&self, list: PopupListCore, k: &Kit, close_on_choose: bool) -> El {
        let (choose_access, choose) = (self.access.clone(), self.choose.clone());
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